//! FTP and FTPS (explicit or implicit TLS): logging in, and the file operations behind
//! [`super::Remote`].
//!
//! An FTP connection carries one file transfer at a time, so several transfers in
//! parallel need several connections: they come from a small pool, opened as needed
//! (one per file the site copies at once, or per part of a file copied in parts if
//! that is more, plus [`BROWSING_CONNECTIONS`]) and reused. A
//! pooled connection the server has closed meanwhile (servers drop idle ones) is
//! replaced and the operation retried once. A server that refuses another connection
//! while others are open is taken to allow no more: the pool shrinks for the rest of
//! the session, and the operation waits for a connection in use instead of failing.

use std::future::Future;
use std::io;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::{Duration, Instant, SystemTime};

use jiff::Timestamp;
use secrecy::{ExposeSecret, SecretString};
use suppaftp::list::{File, ListParser};
use suppaftp::tokio::AsyncRustlsStream;
use suppaftp::tokio::{AsyncRustlsConnector, AsyncRustlsFtpStream, TransferStream};
use suppaftp::types::FileType;
use suppaftp::{FtpError, Mode, Status};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use super::tls::{self, RejectedSlot};
use super::{CONNECT_TIMEOUT, ConnectError, RemoteMeta, RemoteReader, RemoteWriter, path_text};
use crate::checksum::{Checksum, first_checksum_in};
use crate::path::RemotePath;
use crate::sites::{FtpEncryption, Site};

/// Connections kept for browsing (listings, lookups) on top of one for each file the
/// site copies at once, so the panes keep working during a transfer.
const BROWSING_CONNECTIONS: usize = 2;
/// How long active mode waits for the server to connect back.
const ACTIVE_MODE_TIMEOUT: Duration = Duration::from_secs(15);
/// How long to wait for the server's reply once a file's bytes have all been sent
/// ("226 Transfer complete"). It normally comes at once; when it does not, the control
/// connection was most likely lost while the file was moving, and would never bring it.
const TRANSFER_REPLY_TIMEOUT: Duration = if cfg!(test) {
    Duration::from_secs(1)
} else {
    Duration::from_secs(60)
};
/// The control connection is silent while a file moves, possibly for hours; routers and
/// servers drop connections idle for long. TCP keepalive probes after this long idle keep
/// it open, and tell when it was lost anyway.
const KEEPALIVE_IDLE: Duration = Duration::from_secs(60);
/// Between keepalive probes that went unanswered.
const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(30);

/// One FTP connection (with or without TLS; the type is the same).
type Connection = AsyncRustlsFtpStream;

/// How to open a connection to the server.
struct Settings {
    host: String,
    port: u16,
    user: String,
    password: SecretString,
    encryption: FtpEncryption,
    passive: bool,
    /// TLS settings, for encrypted sites.
    tls: Option<Arc<rustls::ClientConfig>>,
    /// "TLS if available" found the server does not offer TLS: further connections
    /// go straight to plain FTP.
    plain_fallback: AtomicBool,
    /// The server said it does not know MLSD (or MLST): further listings (or lookups)
    /// go straight to the older way, saving a refused command each time.
    no_mlsd: AtomicBool,
    no_mlst: AtomicBool,
    /// The server knows neither HASH nor XSHA256: checksums are not asked for again.
    no_hash: AtomicBool,
}

/// An FTP server: its settings and a pool of open connections.
pub(super) struct Ftp {
    settings: Arc<Settings>,
    pool: Arc<Pool>,
}

/// Open connections not in use, and the limit on how many may exist.
struct Pool {
    idle: Mutex<Vec<Connection>>,
    /// One per connection allowed; each connection holds one while it exists in use.
    slots: Arc<Semaphore>,
    /// How many connections are allowed: the slots, counting those held. Lowered when
    /// the server refuses one.
    limit: AtomicUsize,
    /// One per connection file transfers may hold at once: the limit less
    /// [`BROWSING_CONNECTIONS`], so however many transfers run (several jobs, a file in
    /// parts), listings and other commands still find a connection.
    streams: Arc<Semaphore>,
    /// How many connections file transfers may hold: the streams, counting those held.
    stream_limit: AtomicUsize,
}

/// What a connection is leased for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Use {
    /// A command answered at once (a listing, a rename): any connection.
    Command,
    /// A file's bytes, or a checksum the server reads the whole file for: held long,
    /// so only within the connections left for transfers.
    Stream,
}

/// How many connections transfers may hold out of `limit`: all but those kept for
/// browsing, and at least one.
fn stream_limit(limit: usize) -> usize {
    limit.saturating_sub(BROWSING_CONNECTIONS).max(1)
}

/// A connection checked out of the pool; it goes back when dropped (unless discarded).
struct Lease {
    connection: Option<Connection>,
    pool: Arc<Pool>,
    /// Holding it counts against the pool's limit.
    _slot: OwnedSemaphorePermit,
    /// For a [`Use::Stream`]: holding it counts against the transfers' share.
    _stream: Option<OwnedSemaphorePermit>,
    /// Came from the pool (so it may have been closed by the server meanwhile).
    reused: bool,
    /// A command or file transfer on it has not been seen to the end: the server's reply
    /// to it is still due, and might never come, so the connection is not trusted with
    /// another command and is closed instead of going back to the pool. Set before a
    /// command is sent, so that one given up partway (its future dropped, as when a copy
    /// is stopped) cannot leave its reply to be read as the answer to the next command.
    owes_reply: bool,
}

impl Lease {
    fn connection(&mut self) -> &mut Connection {
        // Only `discard` takes the connection, and it consumes the lease.
        self.connection.as_mut().expect("leased connection")
    }

    /// Drop the connection instead of returning it to the pool (it is broken).
    fn discard(mut self) {
        self.connection = None;
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        if self.owes_reply {
            tracing::debug!("closing an FTP connection whose reply is still due");
            return;
        }
        if let (Some(connection), Ok(mut idle)) = (self.connection.take(), self.pool.idle.lock()) {
            idle.push(connection);
        }
    }
}

/// Connect to an FTP site and log in.
///
/// # Returns
///
/// The server and the user's home folder
///
/// # Errors
///
/// Returns a [`ConnectError`] describing the step that failed
pub(super) async fn connect(
    site: &Site,
    password: Option<SecretString>,
) -> Result<(Ftp, RemotePath), ConnectError> {
    // FTP servers commonly accept "anonymous" with any password (often an email address).
    let password = match password {
        Some(password) => password,
        None if site.user.eq_ignore_ascii_case("anonymous") => SecretString::from("shuttlescp@"),
        None => return Err(ConnectError::PasswordRequired),
    };
    let encryption = site.ftp.encryption;
    let (tls, rejected) = match encryption {
        FtpEncryption::None => (None, RejectedSlot::default()),
        FtpEncryption::ExplicitIfAvailable
        | FtpEncryption::ExplicitTls
        | FtpEncryption::ImplicitTls => {
            let (config, rejected) =
                tls::client_config(&site.host, site.port).map_err(ConnectError::Ftp)?;
            (Some(config), rejected)
        }
    };
    let settings = Arc::new(Settings {
        host: site.host.clone(),
        port: site.port,
        user: site.user.clone(),
        password,
        encryption,
        passive: site.ftp.passive,
        tls,
        plain_fallback: AtomicBool::new(false),
        no_mlsd: AtomicBool::new(false),
        no_mlst: AtomicBool::new(false),
        no_hash: AtomicBool::new(false),
    });
    tracing::info!(
        "connecting to {}:{} (FTP, {:?}, {} mode)",
        site.host,
        site.port,
        encryption,
        if site.ftp.passive {
            "passive"
        } else {
            "active"
        }
    );
    let mut first = open(&settings).await.map_err(|error| {
        // A refused certificate shows up as a TLS error; say which certificate.
        match rejected.lock().ok().and_then(|mut slot| slot.take()) {
            Some(refused) => ConnectError::UntrustedCertificate {
                host: site.host.clone(),
                port: site.port,
                fingerprint: refused.fingerprint,
                reason: refused.reason,
            },
            None => error,
        }
    })?;
    if encryption == FtpEncryption::None || settings.plain_fallback.load(Ordering::Relaxed) {
        tracing::warn!(
            "{}: plain FTP sends the password and files unencrypted",
            site.host
        );
    }
    let home = first.pwd().await.map_err(|error| {
        ConnectError::Ftp(crate::tr!("connect-ftp-home", reason = error.to_string()))
    })?;
    // Enough for whole files or for one file in parts, whichever needs more.
    let limit = site.files_at_once().max(site.parts_per_file()) + BROWSING_CONNECTIONS;
    let pool = Arc::new(Pool {
        idle: Mutex::new(vec![first]),
        slots: Arc::new(Semaphore::new(limit)),
        limit: AtomicUsize::new(limit),
        streams: Arc::new(Semaphore::new(stream_limit(limit))),
        stream_limit: AtomicUsize::new(stream_limit(limit)),
    });
    Ok((Ftp { settings, pool }, RemotePath::new(home)))
}

/// Open and log in one connection.
async fn open(settings: &Settings) -> Result<Connection, ConnectError> {
    let host = settings.host.clone();
    let network = |error: FtpError| ConnectError::Network {
        host: host.clone(),
        reason: error.to_string(),
    };
    let address = (settings.host.as_str(), settings.port);
    let connector = settings.tls.as_ref().map(|config| {
        AsyncRustlsConnector::from(tokio_rustls::TlsConnector::from(Arc::clone(config)))
    });
    let mut connection = match (settings.encryption, connector) {
        (FtpEncryption::ImplicitTls, Some(connector)) => timed(
            &settings.host,
            Connection::connect_secure_implicit(address, connector, &settings.host),
        )
        .await?
        .map_err(network)?,
        (
            encryption @ (FtpEncryption::ExplicitTls | FtpEncryption::ExplicitIfAvailable),
            Some(connector),
        ) if !settings.plain_fallback.load(Ordering::Relaxed) => {
            let plain = timed(&settings.host, Connection::connect(address))
                .await?
                .map_err(network)?;
            match timed(&settings.host, plain.into_secure(connector, &settings.host)).await? {
                Ok(secure) => secure,
                // The server refused AUTH TLS: it does not offer TLS.
                Err(FtpError::UnexpectedResponse(response)) => {
                    let reply = String::from_utf8_lossy(&response.body).trim().to_owned();
                    if encryption == FtpEncryption::ExplicitTls {
                        return Err(ConnectError::Ftp(crate::tr!(
                            "connect-ftp-no-tls",
                            reply = reply,
                            choice = FtpEncryption::ExplicitIfAvailable.label()
                        )));
                    }
                    tracing::warn!(
                        "{} does not offer TLS ({reply}); continuing with plain FTP",
                        settings.host
                    );
                    settings.plain_fallback.store(true, Ordering::Relaxed);
                    // Asking for TLS used up that connection; start a plain one.
                    timed(&settings.host, Connection::connect(address))
                        .await?
                        .map_err(network)?
                }
                Err(other) => return Err(network(other)),
            }
        }
        _ => timed(&settings.host, Connection::connect(address))
            .await?
            .map_err(network)?,
    };
    keep_alive(&connection, &settings.host).await;
    if settings.encryption == FtpEncryption::ImplicitTls {
        // Explicit TLS negotiates data-channel protection while switching to TLS; with
        // implicit TLS it must be asked for, or files would travel unencrypted (or the
        // server would refuse them).
        for command in ["PBSZ 0", "PROT P"] {
            connection
                .custom_command(command, &[Status::CommandOk])
                .await
                .map_err(|error| ConnectError::Ftp(format!("{command}: {}", describe(&error))))?;
        }
    }
    connection
        .login(settings.user.as_str(), settings.password.expose_secret())
        .await
        .map_err(|error| match error {
            FtpError::UnexpectedResponse(response) => {
                // Servers also refuse here for reasons other than a wrong password,
                // such as too many connections; their reply tells which.
                let reply = String::from_utf8_lossy(&response.body).trim().to_owned();
                tracing::warn!("{} refused the login: {reply}", settings.host);
                ConnectError::AuthenticationFailed
            }
            other => network(other),
        })?;
    // Exact bytes, not text with line endings converted.
    connection
        .transfer_type(FileType::Binary)
        .await
        .map_err(|error| ConnectError::Ftp(error.to_string()))?;
    // Ask for UTF-8 names; servers that always use UTF-8 (or do not know) may refuse.
    let _ = connection.opts("UTF8", Some("ON")).await;
    if settings.passive {
        connection.set_mode(Mode::Passive);
        // Use the server's address for data connections even if it reports a private
        // one (a common misconfiguration behind NAT).
        connection.set_passive_nat_workaround(true);
    } else {
        connection = connection.active_mode(ACTIVE_MODE_TIMEOUT);
    }
    Ok(connection)
}

/// Turn on TCP keepalive for the control connection (see [`KEEPALIVE_IDLE`]). Without
/// it, the connection still works; only a long transfer may lose it.
async fn keep_alive(connection: &Connection, host: &str) {
    let keepalive = socket2::TcpKeepalive::new()
        .with_time(KEEPALIVE_IDLE)
        .with_interval(KEEPALIVE_INTERVAL);
    let socket = connection.get_ref().await;
    if let Err(error) = socket2::SockRef::from(&*socket).set_tcp_keepalive(&keepalive) {
        tracing::debug!("{host}: cannot turn on keepalive: {error}");
    }
}

/// Wait for `future`, giving up after [`CONNECT_TIMEOUT`].
async fn timed<T>(host: &str, future: impl Future<Output = T>) -> Result<T, ConnectError> {
    tokio::time::timeout(CONNECT_TIMEOUT, future)
        .await
        .map_err(|_| ConnectError::Timeout(host.to_owned()))
}

/// Start downloading `path` from `offset` on.
async fn start_download(
    connection: &mut Connection,
    path: String,
    offset: u64,
) -> Result<TransferStream<AsyncRustlsStream>, FtpError> {
    if offset > 0 {
        connection.resume_transfer(to_usize(offset)?).await?;
    }
    connection.retr_as_stream(path).await
}

/// Start uploading to `path`: from scratch, or after its first `offset` bytes by
/// appending (APPE) to it, as it is exactly that long.
async fn start_upload(
    connection: &mut Connection,
    path: String,
    offset: u64,
) -> Result<TransferStream<AsyncRustlsStream>, FtpError> {
    if offset > 0 {
        connection.append_with_stream(path).await
    } else {
        connection.put_with_stream(path).await
    }
}

/// An FTP command run on a leased connection.
type Operation<T> = dyn for<'a> Fn(&'a mut Connection) -> Pin<Box<dyn Future<Output = Result<T, FtpError>> + Send + 'a>>
    + Send
    + Sync;

impl Ftp {
    /// Take a connection from the pool, or open a new one (waiting while the pool's
    /// limit is in use; a [`Use::Stream`] first waits for the transfers' share). If the
    /// server refuses a new one while others are open, the limit is lowered for the rest
    /// of the session and this waits for one of those.
    async fn lease(&self, use_: Use) -> Result<Lease, String> {
        let host = &self.settings.host;
        loop {
            // The transfers' share first, so a transfer waiting for it holds no slot a
            // listing could have.
            let stream = match use_ {
                Use::Command => None,
                Use::Stream => Some(
                    Arc::clone(&self.pool.streams)
                        .acquire_owned()
                        .await
                        .map_err(|error| error.to_string())?,
                ),
            };
            let slot = Arc::clone(&self.pool.slots)
                .acquire_owned()
                .await
                .map_err(|error| error.to_string())?;
            let idle = self.pool.idle.lock().ok().and_then(|mut idle| idle.pop());
            if let Some(connection) = idle {
                return Ok(self.lease_of(connection, slot, stream, true));
            }
            let limit = self.pool.limit.load(Ordering::Relaxed);
            // Counting this one, which already holds its slot.
            let number = limit.saturating_sub(self.pool.slots.available_permits());
            let opening = Instant::now();
            match open(&self.settings).await {
                Ok(connection) => {
                    tracing::debug!(
                        "opened connection {number} (of at most {limit}) to {host} in {:.2} s",
                        opening.elapsed().as_secs_f64()
                    );
                    return Ok(self.lease_of(connection, slot, stream, false));
                }
                // Others are open, so the server is there: it most likely allows no more
                // connections from one client. Do with fewer from now on.
                Err(error) if number > 1 => {
                    slot.forget();
                    let lower = self.pool.limit.fetch_sub(1, Ordering::Relaxed) - 1;
                    // The transfers' share shrinks with it, still leaving the browsing
                    // connections, when this is a transfer's (whose place it gives up).
                    if let Some(stream) = stream
                        && self.pool.stream_limit.load(Ordering::Relaxed) > stream_limit(lower)
                    {
                        stream.forget();
                        self.pool.stream_limit.fetch_sub(1, Ordering::Relaxed);
                    }
                    tracing::warn!(
                        "{host} refused connection {number} ({error}); using at most {lower} \
                         from now on"
                    );
                }
                Err(error) => {
                    tracing::warn!(
                        "cannot open connection {number} (of at most {limit}) to {host}: {error}"
                    );
                    return Err(error.to_string());
                }
            }
        }
    }

    /// A lease of `connection`, holding `slot`.
    fn lease_of(
        &self,
        connection: Connection,
        slot: OwnedSemaphorePermit,
        stream: Option<OwnedSemaphorePermit>,
        reused: bool,
    ) -> Lease {
        Lease {
            connection: Some(connection),
            pool: Arc::clone(&self.pool),
            _slot: slot,
            _stream: stream,
            reused,
            owes_reply: false,
        }
    }

    /// Run `operation` on a leased connection. If a reused connection turns out to be
    /// closed, it is replaced and the operation tried once more.
    ///
    /// # Arguments
    ///
    /// * `what` - Describes the operation for error messages, e.g. "cannot delete x"
    async fn run<T>(&self, what: &str, operation: &Operation<T>) -> Result<T, String> {
        self.run_as(Use::Command, what, operation).await
    }

    /// [`Self::run`], on a connection leased for `use_`.
    async fn run_as<T>(
        &self,
        use_: Use,
        what: &str,
        operation: &Operation<T>,
    ) -> Result<T, String> {
        loop {
            let mut lease = self
                .lease(use_)
                .await
                .map_err(|error| format!("{what}: {error}"))?;
            lease.owes_reply = true;
            let result = operation(lease.connection()).await;
            lease.owes_reply = !in_step(&result);
            match result {
                Ok(value) => return Ok(value),
                Err(error) if lease.reused && is_broken(&error) => {
                    tracing::debug!("FTP connection closed by the server ({error}); reconnecting");
                    lease.discard();
                }
                Err(error) => return Err(format!("{what}: {}", describe(&error))),
            }
        }
    }

    pub(super) async fn stat(&self, path: &RemotePath) -> Result<RemoteMeta, String> {
        let text = path_text(path);
        let found = if self.settings.no_mlst.load(Ordering::Relaxed) {
            None
        } else {
            let mlst_path = text.clone();
            let found = self
                .run(
                    &crate::i18n::cannot_bare("read", &text),
                    &move |connection| {
                        let path = mlst_path.clone();
                        Box::pin(async move {
                            unless_unsupported(connection.mlst(Some(path.as_str())).await)
                        })
                    },
                )
                .await;
            if matches!(found, Ok(None)) {
                tracing::debug!("the server has no MLST; looking items up in listings from now on");
                self.settings.no_mlst.store(true, Ordering::Relaxed);
            }
            found.ok().flatten()
        };
        match found {
            Some(line) => ListParser::parse_mlst(&line)
                .map(|file| meta(&file, unix_from_facts(&line)))
                .map_err(|error| crate::i18n::cannot("read", &text, &error)),
            // Servers without MLST: look the item up in its folder's listing.
            None => {
                let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
                    // The root folder.
                    return Ok(RemoteMeta {
                        is_dir: true,
                        ..RemoteMeta::default()
                    });
                };
                self.read_dir(&parent)
                    .await?
                    .into_iter()
                    .find(|(entry, _)| entry == name)
                    .map(|(_, meta)| meta)
                    .ok_or_else(|| {
                        crate::i18n::cannot("read", &text, crate::tr!("error-no-such-item"))
                    })
            }
        }
    }

    pub(super) async fn read_dir(
        &self,
        dir: &RemotePath,
    ) -> Result<Vec<(String, RemoteMeta)>, String> {
        let text = path_text(dir);
        let what = crate::i18n::cannot_bare("open", &text);
        let lines = if self.settings.no_mlsd.load(Ordering::Relaxed) {
            None
        } else {
            let mlsd_path = text.clone();
            let lines = self
                .run(&what, &move |connection| {
                    let path = mlsd_path.clone();
                    Box::pin(async move {
                        unless_unsupported(connection.mlsd(Some(path.as_str())).await)
                    })
                })
                .await;
            if matches!(lines, Ok(None)) {
                tracing::debug!("the server has no MLSD; listing with LIST from now on");
                self.settings.no_mlsd.store(true, Ordering::Relaxed);
            }
            lines.ok().flatten()
        };
        // Each file with the Unix details read from its own line.
        let files: Vec<(File, UnixDetails)> = match lines {
            Some(lines) => lines
                .iter()
                .filter_map(|line| {
                    let file = ListParser::parse_mlsd(line).ok()?;
                    Some((file, unix_from_facts(line)))
                })
                .collect(),
            // Servers without MLSD: parse the older, free-form LIST output.
            None => {
                let list_path = text.clone();
                self.run(&what, &move |connection| {
                    let path = list_path.clone();
                    Box::pin(async move { connection.list(Some(path.as_str())).await })
                })
                .await?
                .iter()
                .filter_map(|line| {
                    let file = ListParser::parse_posix(line)
                        .or_else(|_| ListParser::parse_dos(line))
                        .ok()?;
                    Some((file, unix_from_ls(line)))
                })
                .collect()
            }
        };
        Ok(files
            .into_iter()
            .filter(|(file, _)| file.name() != "." && file.name() != "..")
            .map(|(file, unix)| (file.name().to_owned(), meta(&file, unix)))
            .collect())
    }

    /// Whether `path` (a symbolic link) leads to a folder: one CWD into it, which needs
    /// no data connection, unlike a listing. Every path used is absolute, so leaving a
    /// pooled connection in that folder is harmless.
    pub(super) async fn leads_to_folder(&self, path: &RemotePath) -> bool {
        let text = path_text(path);
        self.run(
            &crate::i18n::cannot_bare("open", &text),
            &move |connection| {
                let path = text.clone();
                Box::pin(async move { connection.cwd(path.as_str()).await })
            },
        )
        .await
        .is_ok()
    }

    pub(super) async fn open_at(
        &self,
        path: &RemotePath,
        offset: u64,
    ) -> Result<RemoteReader, String> {
        let text = path_text(path);
        let mut lease = self.lease(Use::Stream).await?;
        lease.owes_reply = true;
        let started = start_download(lease.connection(), text.clone(), offset).await;
        lease.owes_reply = owes_after_start(&started);
        let stream = match started {
            Ok(stream) => stream,
            Err(error) if lease.reused && is_broken(&error) => {
                lease.discard();
                lease = self.lease(Use::Stream).await?;
                lease.owes_reply = true;
                let started = start_download(lease.connection(), text.clone(), offset).await;
                lease.owes_reply = owes_after_start(&started);
                started.map_err(|error| crate::i18n::cannot("open", &text, describe(&error)))?
            }
            Err(error) => return Err(crate::i18n::cannot("open", &text, describe(&error))),
        };
        Ok(Box::pin(FtpReader {
            stream: Some(stream),
            lease: Some(lease),
            finishing: None,
        }))
    }

    pub(super) async fn open_write_at(
        &self,
        path: &RemotePath,
        offset: u64,
    ) -> Result<RemoteWriter, String> {
        let text = path_text(path);
        let mut lease = self.lease(Use::Stream).await?;
        lease.owes_reply = true;
        let started = start_upload(lease.connection(), text.clone(), offset).await;
        lease.owes_reply = owes_after_start(&started);
        let stream = match started {
            Ok(stream) => stream,
            Err(error) if lease.reused && is_broken(&error) => {
                lease.discard();
                lease = self.lease(Use::Stream).await?;
                lease.owes_reply = true;
                let started = start_upload(lease.connection(), text.clone(), offset).await;
                lease.owes_reply = owes_after_start(&started);
                started.map_err(|error| crate::i18n::cannot("write", &text, describe(&error)))?
            }
            Err(error) => return Err(crate::i18n::cannot("write", &text, describe(&error))),
        };
        Ok(Box::pin(FtpWriter {
            stream: Some(stream),
            lease: Some(lease),
            finishing: None,
        }))
    }

    pub(super) async fn rename(&self, from: &RemotePath, to: &RemotePath) -> Result<(), String> {
        let (from, to) = (path_text(from), path_text(to));
        let what = crate::tr!(
            "error-cannot-rename-bare",
            from = from.to_string(),
            to = to.to_string()
        );
        self.run(&what, &move |connection| {
            let (from, to) = (from.clone(), to.clone());
            Box::pin(async move { connection.rename(from, to).await })
        })
        .await
    }

    pub(super) async fn create_dir(&self, path: &RemotePath) -> Result<(), String> {
        let text = path_text(path);
        let what = crate::i18n::cannot_bare("create-folder", &text);
        self.run(&what, &move |connection| {
            let path = text.clone();
            Box::pin(async move { connection.mkdir(path).await })
        })
        .await
    }

    pub(super) async fn remove_file(&self, path: &RemotePath) -> Result<(), String> {
        let text = path_text(path);
        let what = crate::i18n::cannot_bare("delete", &text);
        self.run(&what, &move |connection| {
            let path = text.clone();
            Box::pin(async move { connection.rm(path).await })
        })
        .await
    }

    pub(super) async fn remove_dir(&self, path: &RemotePath) -> Result<(), String> {
        let text = path_text(path);
        let what = crate::i18n::cannot_bare("delete-folder", &text);
        self.run(&what, &move |connection| {
            let path = text.clone();
            Box::pin(async move { connection.rmdir(path).await })
        })
        .await
    }

    /// Set the modification time with MFMT, a widespread extension (not every server
    /// has it).
    pub(super) async fn set_modified(
        &self,
        path: &RemotePath,
        time: SystemTime,
    ) -> Result<(), String> {
        let text = path_text(path);
        let what = crate::i18n::cannot_bare("set-time", &text);
        // A Timestamp formats in UTC, as MFMT wants.
        let stamp = Timestamp::try_from(time)
            .map_err(|error| format!("{what}: {error}"))?
            .strftime("%Y%m%d%H%M%S")
            .to_string();
        self.run(&what, &move |connection| {
            let command = format!("MFMT {stamp} {text}");
            Box::pin(async move {
                connection
                    .custom_command(command, &[Status::File])
                    .await
                    .map(|_| ())
            })
        })
        .await
    }

    /// Change permission bits with `SITE CHMOD`, which most Unix servers accept (it is
    /// not part of the FTP standard, so some refuse it).
    pub(super) async fn set_mode(&self, path: &RemotePath, mode: u32) -> Result<(), String> {
        let text = path_text(path);
        let what = crate::i18n::cannot_bare("set-permissions", &text);
        self.run(&what, &move |connection| {
            let command = format!("SITE CHMOD {:o} {text}", mode & 0o7777);
            Box::pin(async move {
                connection
                    .custom_command(command, &[Status::CommandOk])
                    .await
                    .map(|_| ())
            })
        })
        .await
    }

    /// The SHA-256 of a file, computed by the server: with HASH after choosing SHA-256
    /// (FileZilla Server, ProFTPD), else XSHA256 (older servers). Many servers have
    /// neither (vsftpd); once one says so, later files do not ask again.
    ///
    /// # Errors
    ///
    /// Returns why there is none: the server cannot compute checksums, or the file
    /// cannot be read
    pub(super) async fn sha256(&self, path: &RemotePath) -> Result<Checksum, String> {
        if self.settings.no_hash.load(Ordering::Relaxed) {
            return Err(crate::tr!("checksum-unsupported"));
        }
        let text = path_text(path);
        let what = crate::i18n::cannot_bare("read", &text);
        // The server reads the whole file for it: as long as a transfer, so leased as one.
        let answer = self
            .run_as(Use::Stream, &what, &move |connection| {
                let path = text.clone();
                Box::pin(async move {
                    let chosen = connection
                        .custom_command("OPTS HASH SHA-256", &[Status::CommandOk])
                        .await;
                    if unless_option_refused(chosen)?.is_some() {
                        let hash = connection
                            .custom_command(format!("HASH {path}"), &[Status::File])
                            .await;
                        if let Some(answer) = unless_unsupported(hash)? {
                            return Ok(Some(answer));
                        }
                    }
                    let older = connection
                        .custom_command(
                            format!("XSHA256 {path}"),
                            &[Status::File, Status::RequestedFileActionOk],
                        )
                        .await;
                    unless_unsupported(older)
                })
            })
            .await?;
        let Some(answer) = answer else {
            self.settings.no_hash.store(true, Ordering::Relaxed);
            return Err(crate::tr!("checksum-unsupported"));
        };
        answer
            .as_string()
            .ok()
            .and_then(|text| first_checksum_in(&text))
            .ok_or_else(|| crate::tr!("checksum-no-answer"))
    }
}

/// [`RemoteMeta`] from a listing entry, with the Unix details read from its raw line.
fn meta(file: &File, unix: UnixDetails) -> RemoteMeta {
    RemoteMeta {
        is_dir: file.is_directory(),
        is_symlink: file.is_symlink(),
        // `usize` always fits in a `u64` on the platforms ShuttleSCP runs on.
        size: file.size() as u64,
        modified: Some(file.modified()),
        mode: unix.mode,
        owner: unix.owner,
        group: unix.group,
    }
}

/// Permissions and owner as a listing line states them; each is `None` when the line
/// does not say. (suppaftp's own parsing can't be used for this: it makes up 777 or 000
/// when the mode is missing, and drops owner names and the special bits.)
#[derive(Debug, Default, PartialEq, Eq)]
struct UnixDetails {
    mode: Option<u32>,
    owner: Option<String>,
    group: Option<String>,
}

/// Unix details from an MLSD or MLST line: "fact=value;fact=value; name". Servers name
/// these facts differently (ProFTPD: `UNIX.ownername`, others: `UNIX.owner` or
/// `UNIX.uid`), so a name is preferred over a number.
fn unix_from_facts(line: &str) -> UnixDetails {
    // The facts end at the first space; the name follows and may contain anything.
    let facts = line
        .trim_start()
        .split_once(' ')
        .map_or("", |(facts, _)| facts);
    let (mut owner_name, mut owner_id, mut group_name, mut group_id) = (None, None, None, None);
    let mut mode = None;
    for fact in facts.split(';') {
        let Some((key, value)) = fact.split_once('=') else {
            continue;
        };
        let value = Some(value.to_owned());
        match key.to_ascii_lowercase().as_str() {
            "unix.mode" => mode = value.and_then(|text| u32::from_str_radix(&text, 8).ok()),
            "unix.ownername" => owner_name = value,
            "unix.owner" | "unix.uid" => owner_id = owner_id.or(value),
            "unix.groupname" => group_name = value,
            "unix.group" | "unix.gid" => group_id = group_id.or(value),
            _ => {}
        }
    }
    UnixDetails {
        mode,
        owner: owner_name.or(owner_id),
        group: group_name.or(group_id),
    }
}

/// Unix details from an `ls -l` style LIST line:
/// "-rwxr-x--- 1 alex staff 1234 Jan 01 12:00 name". Lines in other shapes (Windows
/// servers' DOS style) give nothing.
fn unix_from_ls(line: &str) -> UnixDetails {
    let mut words = line.split_whitespace();
    let (Some(rights), Some(_links), Some(owner), Some(group)) =
        (words.next(), words.next(), words.next(), words.next())
    else {
        return UnixDetails::default();
    };
    UnixDetails {
        mode: mode_from_rights(rights),
        owner: Some(owner.to_owned()),
        group: Some(group.to_owned()),
    }
    .only_with_mode()
}

impl UnixDetails {
    /// Nothing at all unless the mode was understood: then the line was not in `ls -l`
    /// shape, and its third and fourth words are not an owner and group either.
    fn only_with_mode(self) -> Self {
        if self.mode.is_some() {
            self
        } else {
            Self::default()
        }
    }
}

/// Permission bits from `ls -l` letters such as "drwxr-sr-t": the first letter is the
/// type, then three of r/w/x for owner, group and others. In the x places, `s` (owner,
/// group) and `t` (others) mean execute plus setuid / setgid / sticky; capital `S` / `T`
/// mean the special bit without execute. A trailing `+` or `@` (ACLs) is ignored.
fn mode_from_rights(rights: &str) -> Option<u32> {
    let letters: Vec<char> = rights.chars().collect();
    if letters.len() < 10 || !"-dlbcps".contains(letters[0]) {
        return None;
    }
    let mut mode = 0;
    // (letter position, plain bit, special bit set by s/S or t/T)
    for (who, special) in [(1, 0o4000), (4, 0o2000), (7, 0o1000)] {
        let shift = 3 * (2 - (who - 1) / 3);
        match letters[who] {
            'r' => mode |= 0o4 << shift,
            '-' => {}
            _ => return None,
        }
        match letters[who + 1] {
            'w' => mode |= 0o2 << shift,
            '-' => {}
            _ => return None,
        }
        match letters[who + 2] {
            'x' => mode |= 0o1 << shift,
            's' | 't' => mode |= (0o1 << shift) | special,
            'S' | 'T' => mode |= special,
            '-' => {}
            _ => return None,
        }
    }
    Some(mode)
}

/// A command's result, with "the server does not know this command" (500, 502, 504)
/// as `None` rather than an error.
fn unless_unsupported<T>(result: Result<T, FtpError>) -> Result<Option<T>, FtpError> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error) if unsupported(&error) => Ok(None),
        Err(error) => Err(error),
    }
}

/// An option command's result (OPTS), with any refusal (a 5xx reply) as `None`: the
/// option is not offered. Servers say so in different ways; some answer 501
/// ("Option not understood") rather than 500, 502 or 504.
fn unless_option_refused<T>(result: Result<T, FtpError>) -> Result<Option<T>, FtpError> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(FtpError::UnexpectedResponse(response))
            if (500..600).contains(&response.status.code()) =>
        {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

/// Whether the server refused a command because it does not implement it.
fn unsupported(error: &FtpError) -> bool {
    matches!(
        error,
        FtpError::UnexpectedResponse(response)
            if matches!(
                response.status,
                Status::BadCommand | Status::NotImplemented | Status::NotImplementedParameter
            )
    )
}

/// Whether an error means the connection itself is gone (so a fresh one may work).
/// Whether a connection owes a reply after starting a transfer (the lease owes one from
/// the moment the start's commands go out): a started transfer's reply comes when the
/// transfer ends. Only a refusal from the server, which answered, leaves the connection
/// fit for another command.
fn owes_after_start<T>(started: &Result<T, FtpError>) -> bool {
    started.is_ok() || !in_step(started)
}

/// Whether a connection is in step with the server after a command: it finished, or
/// the server refused it with a reply. After anything else (the connection failed, or
/// a reply could not be read) a reply may still be on its way.
fn in_step<T>(result: &Result<T, FtpError>) -> bool {
    match result {
        Ok(_) => true,
        Err(FtpError::UnexpectedResponse(response)) => response.status != Status::NotAvailable,
        Err(_) => false,
    }
}

fn is_broken(error: &FtpError) -> bool {
    match error {
        FtpError::ConnectionError(_) | FtpError::BadResponse => true,
        // 421: the server is closing the connection (e.g. idle timeout).
        FtpError::UnexpectedResponse(response) => response.status == Status::NotAvailable,
        _ => false,
    }
}

/// An FTP error as a readable message: the server's reply text when there is one.
fn describe(error: &FtpError) -> String {
    match error {
        FtpError::UnexpectedResponse(response) => {
            String::from_utf8_lossy(&response.body).trim().to_owned()
        }
        other => other.to_string(),
    }
}

/// A file offset as the `usize` the FTP library takes.
fn to_usize(offset: u64) -> Result<usize, FtpError> {
    usize::try_from(offset).map_err(|_| {
        FtpError::ConnectionError(io::Error::new(
            io::ErrorKind::InvalidInput,
            "offset too large",
        ))
    })
}

/// End a transfer whose data connection is done: wait for the server's reply, for at
/// most [`TRANSFER_REPLY_TIMEOUT`]. Only once the reply came does the connection go back
/// to the pool; otherwise it is closed.
///
/// # Errors
///
/// Returns the server's refusal, a lost connection, or that the reply did not come
async fn finish_transfer(
    stream: TransferStream<AsyncRustlsStream>,
    lease: Option<Lease>,
) -> io::Result<()> {
    let mut lease = lease;
    let result = tokio::time::timeout(TRANSFER_REPLY_TIMEOUT, stream.finish()).await;
    let replied = match &result {
        Ok(Ok(())) => true,
        // A refusal (e.g. 426, the transfer failed) is a reply too.
        Ok(Err(error)) => !is_broken(error),
        Err(_) => false,
    };
    if let Some(lease) = lease.as_mut() {
        lease.owes_reply = !replied;
    }
    match result {
        Ok(Ok(())) => Ok(()),
        Ok(Err(error)) => Err(io::Error::other(describe(&error))),
        Err(_) => {
            let seconds = TRANSFER_REPLY_TIMEOUT.as_secs().to_string();
            Err(io::Error::new(
                io::ErrorKind::TimedOut,
                crate::tr!("ftp-no-transfer-reply", seconds = seconds),
            ))
        }
    }
}

/// A file being downloaded. At the end of the file it reads the server's "transfer
/// complete" reply before the connection goes back to the pool. (If it is dropped
/// earlier, the connection is closed: see [`Lease::owes_reply`].)
struct FtpReader {
    stream: Option<TransferStream<AsyncRustlsStream>>,
    /// Keeps the connection out of the pool until the transfer ends.
    lease: Option<Lease>,
    /// The server's reply, once the end of the file was reached.
    finishing: Option<Pin<Box<dyn Future<Output = io::Result<()>> + Send>>>,
}

impl AsyncRead for FtpReader {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if let Some(finishing) = self.finishing.as_mut() {
            return finishing.as_mut().poll(cx);
        }
        let Some(stream) = self.stream.as_mut() else {
            return Poll::Ready(Ok(()));
        };
        let before = buf.filled().len();
        let read = Pin::new(stream).poll_read(cx, buf);
        if !matches!(read, Poll::Ready(Ok(()))) || buf.filled().len() > before {
            return read;
        }
        // End of the file: finish the transfer, then report the end.
        let (Some(stream), lease) = (self.stream.take(), self.lease.take()) else {
            return Poll::Ready(Ok(()));
        };
        let mut finishing: Pin<Box<dyn Future<Output = io::Result<()>> + Send>> =
            Box::pin(finish_transfer(stream, lease));
        let poll = finishing.as_mut().poll(cx);
        self.finishing = Some(finishing);
        poll
    }
}

/// A file being uploaded. Shutting it down waits for the server to confirm the file
/// was stored, so a finished upload is really complete.
struct FtpWriter {
    stream: Option<TransferStream<AsyncRustlsStream>>,
    lease: Option<Lease>,
    /// The server's confirmation, once shutting down started.
    finishing: Option<Pin<Box<dyn Future<Output = io::Result<()>> + Send>>>,
}

impl FtpWriter {
    fn stream(&mut self) -> io::Result<&mut TransferStream<AsyncRustlsStream>> {
        self.stream
            .as_mut()
            .ok_or_else(|| io::Error::other("the upload is already finished"))
    }
}

impl AsyncWrite for FtpWriter {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        match self.stream() {
            Ok(stream) => Pin::new(stream).poll_write(cx, buf),
            Err(error) => Poll::Ready(Err(error)),
        }
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.stream() {
            Ok(stream) => Pin::new(stream).poll_flush(cx),
            Err(_) => Poll::Ready(Ok(())),
        }
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        if self.finishing.is_none() {
            let (Some(stream), lease) = (self.stream.take(), self.lease.take()) else {
                return Poll::Ready(Ok(()));
            };
            self.finishing = Some(Box::pin(finish_transfer(stream, lease)));
        }
        match self.finishing.as_mut() {
            Some(finishing) => finishing.as_mut().poll(cx),
            None => Poll::Ready(Ok(())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sites::{FtpOptions, SiteVerify, SshAuth};
    use suppaftp::types::Response;
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    use tokio::net::TcpListener;

    /// The file the fake server sends.
    const FILE: &[u8] = b"all of the file's bytes";

    /// How long the fake server takes to answer for a path with "/slow" in it.
    const SLOW_REPLY: Duration = Duration::from_millis(500);

    /// A plain FTP server on this computer that serves [`FILE`] for any RETR. On its
    /// first connection it sends the file but never the "226 Transfer complete" after
    /// it, as when the control connection was lost while the file moved; its other
    /// connections behave. A CWD or RETR of a path with "/slow" in it is answered only
    /// after [`SLOW_REPLY`]; other CWDs are refused. Returns its port and a count of
    /// connections made to it.
    async fn server_losing_first_reply() -> (u16, Arc<AtomicUsize>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let port = listener.local_addr().expect("address").port();
        let connections = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&connections);
        tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                let number = counted.fetch_add(1, Ordering::SeqCst) + 1;
                tokio::spawn(serve(socket, number > 1));
            }
        });
        (port, connections)
    }

    /// One control connection of [`server_losing_first_reply`].
    async fn serve(socket: tokio::net::TcpStream, replies: bool) {
        let (read, mut write) = socket.into_split();
        let mut lines = BufReader::new(read).lines();
        let _ = write.write_all(b"220 ready\r\n").await;
        let mut data: Option<TcpListener> = None;
        while let Ok(Some(line)) = lines.next_line().await {
            let command = line.split(' ').next().unwrap_or("").to_ascii_uppercase();
            let slow = line.contains("/slow");
            if slow {
                tokio::time::sleep(SLOW_REPLY).await;
            }
            let reply = match command.as_str() {
                "USER" => "331 password please".to_owned(),
                "PASS" => "230 logged in".to_owned(),
                "PWD" => "257 \"/\" is the current folder".to_owned(),
                "TYPE" | "OPTS" | "NOOP" => "200 ok".to_owned(),
                "REST" => "350 restarting".to_owned(),
                "CWD" if slow => "250 folder changed".to_owned(),
                "CWD" => "550 no such folder".to_owned(),
                "PASV" => {
                    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
                    let port = listener.local_addr().expect("address").port();
                    data = Some(listener);
                    format!("227 passive (127,0,0,1,{},{})", port / 256, port % 256)
                }
                "RETR" => {
                    let _ = write.write_all(b"150 sending\r\n").await;
                    if let Some(listener) = data.take()
                        && let Ok((mut socket, _)) = listener.accept().await
                    {
                        let _ = socket.write_all(FILE).await;
                        let _ = socket.shutdown().await;
                    }
                    if !replies {
                        // Lost: nothing more ever comes on this connection.
                        continue;
                    }
                    "226 transfer complete".to_owned()
                }
                "QUIT" => return,
                _ => "502 not implemented".to_owned(),
            };
            let _ = write.write_all(format!("{reply}\r\n").as_bytes()).await;
        }
    }

    /// Log in to the fake server on `port`.
    async fn connect_to(port: u16) -> Ftp {
        let site = Site {
            id: "fake".to_owned(),
            protocol: crate::sites::Protocol::Ftp,
            host: "127.0.0.1".to_owned(),
            port,
            user: "alex".to_owned(),
            password_saved: false,
            ftp: FtpOptions {
                encryption: FtpEncryption::None,
                passive: true,
            },
            ssh: SshAuth {
                key_file: None,
                use_agent: false,
                passphrase_saved: false,
            },
            files_at_once: 1,
            parts_per_file: crate::sites::DEFAULT_PARTS_PER_FILE,
            alias: String::new(),
            description: String::new(),
            folder: String::new(),
            verify: SiteVerify::default(),
        };
        let (ftp, _) = connect(&site, Some(SecretString::from("secret")))
            .await
            .expect("connect");
        ftp
    }

    #[tokio::test]
    async fn a_download_whose_end_is_never_confirmed_fails_and_its_connection_is_closed() {
        let (port, connections) = server_losing_first_reply().await;
        let ftp = connect_to(port).await;
        let path = RemotePath::new("/file");
        let mut reader = ftp.open_at(&path, 0).await.expect("open");
        let mut read = Vec::new();
        let ended = tokio::time::timeout(Duration::from_secs(10), reader.read_to_end(&mut read))
            .await
            .expect("waited for the lost reply without end");
        let error = ended.expect_err("an unconfirmed download is not complete");
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert_eq!(read, FILE, "the bytes themselves all arrived");
        drop(reader);

        // The next download does not inherit the lost reply: a new connection serves it.
        let mut reader = ftp.open_at(&path, 0).await.expect("open again");
        let mut read = Vec::new();
        tokio::time::timeout(Duration::from_secs(10), reader.read_to_end(&mut read))
            .await
            .expect("the second download hung")
            .expect("the second download");
        assert_eq!(read, FILE);
        assert_eq!(connections.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn transfers_leave_the_browsing_connections() {
        assert_eq!(stream_limit(10), 10 - BROWSING_CONNECTIONS);
        // However few the server allows, a transfer can still run.
        assert_eq!(stream_limit(2), 1);
        assert_eq!(stream_limit(1), 1);
    }

    #[tokio::test]
    async fn a_listing_is_not_held_up_by_transfers_using_their_share() {
        let (port, _) = server_losing_first_reply().await;
        let ftp = connect_to(port).await;
        let path = RemotePath::new("/file");
        let share = ftp.pool.stream_limit.load(Ordering::Relaxed);
        // Downloads under way on every connection transfers may have.
        let mut readers = Vec::new();
        for _ in 0..share {
            readers.push(ftp.open_at(&path, 0).await.expect("open"));
        }
        // One more waits for one of them to end...
        let more = tokio::time::timeout(Duration::from_millis(300), ftp.open_at(&path, 0)).await;
        assert!(more.is_err(), "a transfer went past the transfers' share");
        // ...while a command (here a change of folder) is answered at once.
        let command = tokio::time::timeout(
            Duration::from_secs(10),
            ftp.leads_to_folder(&RemotePath::new("/folder")),
        )
        .await;
        assert!(command.is_ok(), "the command waited for a transfer to end");
        drop(readers);
    }

    #[tokio::test]
    async fn a_download_given_up_partway_does_not_hold_up_the_next_command() {
        let (port, connections) = server_losing_first_reply().await;
        let ftp = connect_to(port).await;
        let path = RemotePath::new("/file");
        let mut reader = ftp.open_at(&path, 0).await.expect("open");
        let mut first = [0; 3];
        reader.read_exact(&mut first).await.expect("read");
        // Paused or cancelled: the reply to this download is still due, and never comes.
        drop(reader);
        let next = tokio::time::timeout(Duration::from_secs(10), ftp.open_at(&path, 0)).await;
        assert!(
            next.expect("the next download waited for the lost reply")
                .is_ok()
        );
        assert_eq!(connections.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn a_download_given_up_before_it_starts_leaves_no_reply_for_the_next() {
        let (port, connections) = server_losing_first_reply().await;
        let ftp = connect_to(port).await;
        // Given up (a copy stopped) after RETR went out, before the server's "150".
        let given_up =
            tokio::time::timeout(SLOW_REPLY / 5, ftp.open_at(&RemotePath::new("/slow"), 0)).await;
        assert!(given_up.is_err(), "the slow download started at once");
        // Its "150" must not be read as the answer to the next download's commands.
        let mut reader = ftp
            .open_at(&RemotePath::new("/file"), 0)
            .await
            .expect("the next download");
        let mut read = Vec::new();
        tokio::time::timeout(Duration::from_secs(10), reader.read_to_end(&mut read))
            .await
            .expect("the next download hung")
            .expect("the next download");
        assert_eq!(read, FILE);
        assert_eq!(connections.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn a_command_given_up_before_its_reply_does_not_answer_the_next() {
        let (port, connections) = server_losing_first_reply().await;
        let ftp = connect_to(port).await;
        let given_up = tokio::time::timeout(
            SLOW_REPLY / 5,
            ftp.leads_to_folder(&RemotePath::new("/slow")),
        )
        .await;
        assert!(given_up.is_err(), "the slow command was answered at once");
        // The server refuses this one; the late "250" to the first must not count.
        assert!(!ftp.leads_to_folder(&RemotePath::new("/folder")).await);
        assert_eq!(connections.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn reads_rights_letters_including_special_bits() {
        assert_eq!(mode_from_rights("-rw-r--r--"), Some(0o644));
        assert_eq!(mode_from_rights("drwxr-xr-x"), Some(0o755));
        assert_eq!(mode_from_rights("-rwsr-xr-x"), Some(0o4755));
        assert_eq!(mode_from_rights("drwxrwsr-x+"), Some(0o2775));
        assert_eq!(mode_from_rights("drwxrwxrwt"), Some(0o1777));
        assert_eq!(mode_from_rights("-rwSr--r-T"), Some(0o5644));
        assert_eq!(mode_from_rights("total"), None);
        assert_eq!(mode_from_rights("-rwqr--r--"), None);
    }

    #[test]
    fn reads_owner_and_group_from_ls_lines_only() {
        let unix = unix_from_ls("-rw-r----- 1 alex staff 1234 Jan 01 12:00 my file.txt");
        assert_eq!(unix.mode, Some(0o640));
        assert_eq!(unix.owner.as_deref(), Some("alex"));
        assert_eq!(unix.group.as_deref(), Some("staff"));
        // A Windows server's line has no Unix details.
        let dos = unix_from_ls("01-16-26  11:08AM       <DIR>          photos");
        assert_eq!(dos, UnixDetails::default());
    }

    #[test]
    fn reads_facts_preferring_names_over_numbers() {
        let unix = unix_from_facts(
            "type=file;size=5;UNIX.mode=0644;UNIX.owner=1000;UNIX.ownername=alex;\
             UNIX.group=50;UNIX.groupname=staff; a name; with spaces",
        );
        assert_eq!(unix.mode, Some(0o644));
        assert_eq!(unix.owner.as_deref(), Some("alex"));
        assert_eq!(unix.group.as_deref(), Some("staff"));
        let numbers = unix_from_facts(" type=dir;UNIX.mode=0755;UNIX.uid=0;UNIX.gid=0; /etc");
        assert_eq!(numbers.owner.as_deref(), Some("0"));
        assert_eq!(numbers.mode, Some(0o755));
        // No facts about it at all: unknown, not 777.
        assert_eq!(
            unix_from_facts("type=file;size=5; x"),
            UnixDetails::default()
        );
    }

    /// The error a server's reply with this status gives.
    fn reply(status: Status) -> Result<(), FtpError> {
        Err(FtpError::UnexpectedResponse(Response::new(
            status,
            Vec::new(),
        )))
    }

    #[test]
    fn a_refused_option_means_not_offered() {
        // The seedbox's answer to OPTS HASH SHA-256: 501 Option not understood.
        assert!(matches!(
            unless_option_refused(reply(Status::BadArguments)),
            Ok(None)
        ));
        assert!(matches!(
            unless_option_refused(reply(Status::NotImplemented)),
            Ok(None)
        ));
        assert!(matches!(unless_option_refused(Ok(())), Ok(Some(()))));
    }

    #[test]
    fn a_failed_checksum_command_stays_an_error() {
        // 550: the file cannot be read; that is no reason to stop asking for checksums.
        assert!(unless_unsupported(reply(Status::FileUnavailable)).is_err());
        assert!(matches!(
            unless_unsupported(reply(Status::NotImplemented)),
            Ok(None)
        ));
    }
}
