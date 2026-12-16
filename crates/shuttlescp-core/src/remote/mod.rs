//! Remote file access: connecting and logging in, browsing, and the file operations
//! transfers use, over two families of protocols:
//!
//! * SFTP over SSH ([`sftp`]). "SCP" sites browse with SFTP too, as WinSCP does: the
//!   SCP protocol itself can copy files but cannot list folders.
//! * FTP, plain or with TLS (FTPS, explicit or implicit) ([`ftp`]); server certificates
//!   are checked by [`tls`].
//!
//! Front ends see one [`Remote`] type whichever protocol is in use.

mod command;
mod drives;
mod ftp;
mod sftp;
mod tls;

use std::collections::HashSet;
use std::ffi::OsString;
use std::fmt;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use secrecy::SecretString;
use thiserror::Error;
use tokio::io::{AsyncRead, AsyncWrite};

use crate::checksum::Checksum;
use crate::entry::{EntryKind, FileEntry};
use crate::path::RemotePath;
use crate::sites::{Protocol, Site};

/// A server's SSH host key. Re-exported so front ends can pass keys around (for
/// example after the user agrees to trust one) without depending on the SSH library.
pub use command::{Change, CommandError, RunAs};
pub use russh::keys::PublicKey as HostKey;
pub use sftp::fingerprint;
pub use tls::trust_certificate;

/// Give up connecting after this long.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

/// Why connecting failed.
#[derive(Debug, Error)]
pub enum ConnectError {
    /// The site's protocol cannot be used yet.
    Unsupported(&'static str),
    /// The server did not answer in time.
    Timeout(String),
    /// The server could not be reached, or the connection broke.
    Network {
        /// Server address.
        host: String,
        /// What went wrong.
        reason: String,
    },
    /// The server's SSH key is not in `known_hosts`; the user must decide whether to
    /// trust it.
    UnknownHostKey {
        /// Server (or jump host) whose key is unknown.
        host: String,
        /// SHA256 fingerprint to show the user.
        fingerprint: String,
        /// The key, to trust and remember if the user agrees.
        key: Box<HostKey>,
    },
    /// The server's SSH key differs from the one recorded: possibly an attack.
    HostKeyChanged {
        /// Server address.
        host: String,
        /// Line of `known_hosts` holding the old key.
        line: usize,
    },
    /// The server's TLS certificate is not signed by an authority this system trusts
    /// (often a self-signed certificate) and was not trusted before; the user must decide
    /// whether to trust it (see [`trust_certificate`]).
    UntrustedCertificate {
        /// Server address.
        host: String,
        /// Server port.
        port: u16,
        /// SHA-256 fingerprint of the certificate, to show the user.
        fingerprint: String,
        /// Why it is not trusted.
        reason: String,
    },
    /// No password was typed or saved (and no key was tried).
    PasswordRequired,
    /// The server accepted none of the keys tried, and there is no password to try.
    KeysRejected,
    /// The site's private key file is protected by a passphrase, and none was given
    /// (`wrong` false) or the one given does not open it (`wrong` true).
    KeyPassphraseRequired {
        /// The key file.
        path: PathBuf,
        /// A passphrase was tried and did not open the key.
        wrong: bool,
    },
    /// The site's private key file cannot be read, or is not a supported key.
    KeyUnreadable {
        /// The key file.
        path: PathBuf,
        /// What is wrong with it.
        reason: String,
    },
    /// The server rejected the user name, key or password.
    AuthenticationFailed,
    /// The user cancelled the server's login questions (see [`Challenge`]).
    Cancelled,
    /// The server does not offer SFTP, or it failed to start.
    Sftp(String),
    /// The FTP server refused something during login.
    Ftp(String),
}

// Written by hand, not with `#[error(...)]`: the messages are in the interface
// language, fetched when shown.
impl std::fmt::Display for ConnectError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let text = match self {
            Self::Unsupported(protocol) => crate::tr!("connect-unsupported", protocol = *protocol),
            Self::Timeout(host) => crate::tr!("connect-timeout", host = host.clone()),
            Self::Network { host, reason } => crate::tr!(
                "connect-network",
                host = host.clone(),
                reason = reason.clone()
            ),
            Self::UnknownHostKey { fingerprint, .. } => {
                crate::tr!(
                    "connect-unknown-host-key",
                    fingerprint = fingerprint.clone()
                )
            }
            Self::HostKeyChanged { host, line } => {
                crate::tr!(
                    "connect-host-key-changed",
                    host = host.clone(),
                    line = *line
                )
            }
            Self::UntrustedCertificate { reason, .. } => {
                crate::tr!("connect-untrusted-certificate", reason = reason.clone())
            }
            Self::PasswordRequired => crate::tr!("connect-password-required"),
            Self::KeysRejected => crate::tr!("connect-keys-rejected"),
            Self::KeyPassphraseRequired { path, .. } => crate::tr!(
                "connect-key-passphrase-required",
                path = path.display().to_string()
            ),
            Self::KeyUnreadable { path, reason } => crate::tr!(
                "connect-key-unreadable",
                path = path.display().to_string(),
                reason = reason.clone()
            ),
            Self::AuthenticationFailed => crate::tr!("connect-authentication-failed"),
            Self::Cancelled => crate::tr!("connect-cancelled"),
            Self::Sftp(reason) => crate::tr!("connect-sftp", reason = reason.clone()),
            Self::Ftp(reason) => crate::tr!("connect-ftp", reason = reason.clone()),
        };
        f.write_str(&text)
    }
}

/// What to log in with, besides the site's key file and the SSH agent.
#[derive(Default)]
pub struct Credentials {
    /// The password, typed or saved; tried after any keys.
    pub password: Option<SecretString>,
    /// The passphrase of the site's key file, typed or saved.
    pub key_passphrase: Option<SecretString>,
    /// Asks the user what an SSH server asks while logging in (a one-time code, ...);
    /// without it, such questions cannot be answered and the login fails.
    pub prompter: Option<Prompter>,
}

// Written by hand: a prompter cannot be printed. Secrets print as "[REDACTED]".
impl fmt::Debug for Credentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Credentials")
            .field("password", &self.password)
            .field("key_passphrase", &self.key_passphrase)
            .field("prompter", &self.prompter.is_some())
            .finish()
    }
}

/// Questions an SSH server asks while logging in, to put to the user: its
/// "keyboard-interactive" login, used for two-factor authentication (a one-time code
/// after the key or password) and by servers that ask for the password their own way.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Challenge {
    /// The server, as "user@host".
    pub server: String,
    /// The server's title for the questions; often empty.
    pub name: String,
    /// The server's explanation; often empty.
    pub instructions: String,
    /// The questions, as the server words them ("Verification code: "), each with
    /// whether its answer may show as it is typed (`false` for secrets).
    pub prompts: Vec<(String, bool)>,
}

/// Whether a server's question (one of [`Challenge::prompts`]) asks for the account's
/// password rather than a code: it is hidden and says "password", but not "one-time
/// password", which is a code (pam_oath asks "One-time password (OATH) for ...").
///
/// # Arguments
///
/// * `prompt` - The question, as the server words it
/// * `echo` - Whether its answer may show as it is typed
pub fn asks_for_password(prompt: &str, echo: bool) -> bool {
    let prompt = prompt.to_lowercase();
    !echo && prompt.contains("password") && !prompt.contains("one-time")
}

/// Puts a [`Challenge`] to the user: the answers, one per prompt in order, or `None`
/// if the user cancels. Called from background tasks, when logging in and when logging
/// in again after a lost connection.
pub type Prompter = Arc<
    dyn Fn(Challenge) -> Pin<Box<dyn Future<Output = Option<Vec<SecretString>>> + Send>>
        + Send
        + Sync,
>;

/// What a listing or a lookup says about a file or folder on the server.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct RemoteMeta {
    /// A folder (or, when following links, a link to one).
    pub(crate) is_dir: bool,
    /// A symbolic link (only when not following links).
    pub(crate) is_symlink: bool,
    /// Bytes.
    pub(crate) size: u64,
    /// Last modification, if known.
    pub(crate) modified: Option<SystemTime>,
    /// Unix permission bits, if the server gives them.
    pub(crate) mode: Option<u32>,
    /// Owner's name, or number as text, if the server gives it.
    pub(crate) owner: Option<String>,
    /// Group's name, or number as text, if the server gives it.
    pub(crate) group: Option<String>,
}

/// A server file being read.
pub(crate) type RemoteReader = Pin<Box<dyn AsyncRead + Send>>;
/// A server file being written. Shutting it down waits until the server has stored it.
pub(crate) type RemoteWriter = Pin<Box<dyn AsyncWrite + Send>>;

/// An open connection to a server. Cheap to clone and safe to use from background tasks.
#[derive(Clone)]
pub struct Remote(Arc<RemoteInner>);

struct RemoteInner {
    host: String,
    home: RemotePath,
    backend: Backend,
    /// The site's [`Site::files_at_once`].
    files_at_once: usize,
    /// The site's [`Site::parts_per_file`].
    parts_per_file: usize,
    /// The connection for transfers, once opened (see [`Remote::for_transfers`]).
    transfers: tokio::sync::OnceCell<Remote>,
}

/// The protocol-specific half of a [`Remote`].
enum Backend {
    /// Boxed: it keeps the whole site, to log in again with.
    Sftp(Box<sftp::Sftp>),
    Ftp(ftp::Ftp),
}

// Written by hand: the protocol types do not implement `Debug`.
impl fmt::Debug for Remote {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Remote")
            .field("host", &self.0.host)
            .field("home", &self.0.home)
            .finish_non_exhaustive()
    }
}

impl Remote {
    /// Server host name, as entered in the site.
    pub fn host(&self) -> &str {
        &self.0.host
    }

    /// The server's own name, if it will say (SSH accounts that may run commands; not
    /// FTP). For showing next to the address the user entered.
    pub async fn server_name(&self) -> Option<String> {
        match &self.0.backend {
            Backend::Sftp(sftp) => sftp.server_name().await,
            Backend::Ftp(_) => None,
        }
    }

    /// The user's home folder on the server, where browsing starts.
    pub fn home(&self) -> &RemotePath {
        &self.0.home
    }

    /// The connection to run transfers on. For SFTP (and SCP) a second one, opened the
    /// first time and kept: on one connection, browsing waits behind a transfer's queued
    /// reads (seconds per request on a slow line). For FTP, which already opens
    /// connections as needed, or if the second one cannot be opened, this one.
    pub async fn for_transfers(&self) -> Remote {
        let Backend::Sftp(sftp) = &self.0.backend else {
            return self.clone();
        };
        let opened = self
            .0
            .transfers
            .get_or_try_init(|| async {
                let twin = sftp.twin().await?;
                tracing::info!(
                    "opened a second connection to {} for transfers",
                    self.0.host
                );
                Ok::<_, ConnectError>(Remote(Arc::new(RemoteInner {
                    host: self.0.host.clone(),
                    home: self.0.home.clone(),
                    backend: Backend::Sftp(Box::new(twin)),
                    files_at_once: self.0.files_at_once,
                    parts_per_file: self.0.parts_per_file,
                    transfers: tokio::sync::OnceCell::new(),
                })))
            })
            .await;
        match opened {
            Ok(transfers) => transfers.clone(),
            Err(error) => {
                tracing::warn!(
                    "cannot open a second connection to {} for transfers ({error}); they \
                     share the one for browsing",
                    self.0.host
                );
                self.clone()
            }
        }
    }

    /// How many files to copy at the same time to or from this server (the site's
    /// setting).
    pub fn files_at_once(&self) -> usize {
        self.0.files_at_once
    }

    /// Most connections one file copied in parts may use to or from this server (the
    /// site's setting).
    pub fn parts_per_file(&self) -> usize {
        self.0.parts_per_file
    }

    /// List a folder on the server, sorted like local listings (folders first). A
    /// symbolic link to a folder is listed as a folder.
    ///
    /// # Arguments
    ///
    /// * `dir` - Absolute folder path on the server
    ///
    /// # Errors
    ///
    /// Returns a readable message if the folder cannot be read
    pub async fn list_dir(&self, dir: &RemotePath) -> Result<Vec<FileEntry>, String> {
        let raw = self.read_dir_raw(dir).await?;
        // Listings describe a link itself; ask where each leads to know whether it is a
        // folder. Over a slow line these questions are most of a listing's time.
        let links: Vec<String> = raw
            .iter()
            .filter(|(_, meta)| meta.is_symlink)
            .map(|(name, _)| name.clone())
            .collect();
        let folder_links = self.folder_links(dir, links).await;
        let mut entries = Vec::new();
        for (name, meta) in raw {
            let is_dir = if meta.is_symlink {
                folder_links.contains(&name)
            } else {
                meta.is_dir
            };
            entries.push(
                FileEntry::new(
                    OsString::from(name),
                    if is_dir {
                        EntryKind::Directory
                    } else {
                        EntryKind::File
                    },
                    meta.size,
                    meta.modified,
                )
                .with_unix(meta.mode, meta.owner, meta.group),
            );
        }
        entries.sort_unstable_by(FileEntry::listing_order);
        tracing::trace!("read {} remote entries from {}", entries.len(), dir);
        Ok(entries)
    }

    /// Which of these symbolic links in `dir` lead to folders. SFTP asks about them all
    /// at once (its requests overlap on one connection); FTP checks each with one CWD
    /// on one connection, since more connections would each need a slow login.
    async fn folder_links(&self, dir: &RemotePath, links: Vec<String>) -> HashSet<String> {
        let mut folders = HashSet::new();
        match &self.0.backend {
            Backend::Sftp(_) => {
                let mut checks = tokio::task::JoinSet::new();
                for name in links {
                    let (remote, path) = (self.clone(), dir.join(&name));
                    checks.spawn(async move {
                        let is_dir = remote.stat(&path).await.is_ok_and(|target| target.is_dir);
                        (name, is_dir)
                    });
                }
                while let Some(checked) = checks.join_next().await {
                    if let Ok((name, true)) = checked {
                        folders.insert(name);
                    }
                }
            }
            Backend::Ftp(ftp) => {
                for name in links {
                    if ftp.leads_to_folder(&dir.join(&name)).await {
                        folders.insert(name);
                    }
                }
            }
        }
        folders
    }

    /// The SHA-256 of a file, computed by the server (the file is not sent).
    ///
    /// # Errors
    ///
    /// Returns why there is none: the server cannot compute checksums (often), or the
    /// file cannot be read
    pub async fn sha256(&self, path: &RemotePath) -> Result<Checksum, String> {
        match &self.0.backend {
            Backend::Sftp(sftp) => sftp.sha256(path).await,
            Backend::Ftp(ftp) => ftp.sha256(path).await,
        }
    }

    /// The SHA-256 of the bytes `start..end` of a file, computed by the server (to check
    /// a copy made in parts, a part at a time).
    ///
    /// # Errors
    ///
    /// Returns why there is none: FTP servers cannot (HASH ranges are rarely offered),
    /// nor can SFTP accounts that may not run commands; or the file cannot be read
    pub async fn range_sha256(
        &self,
        path: &RemotePath,
        start: u64,
        end: u64,
    ) -> Result<Checksum, String> {
        match &self.0.backend {
            Backend::Sftp(sftp) => sftp.range_sha256(path, start, end).await,
            Backend::Ftp(_) => Err(crate::tr!("checksum-unsupported")),
        }
    }

    /// Details of `path`, following a symbolic link to what it points to.
    pub(crate) async fn stat(&self, path: &RemotePath) -> Result<RemoteMeta, String> {
        match &self.0.backend {
            Backend::Sftp(sftp) => sftp.stat(path).await,
            Backend::Ftp(ftp) => ftp.stat(path).await,
        }
    }

    /// Details of `path` itself: a symbolic link is described as a link (where the
    /// protocol can tell).
    pub(crate) async fn lstat(&self, path: &RemotePath) -> Result<RemoteMeta, String> {
        match &self.0.backend {
            Backend::Sftp(sftp) => sftp.lstat(path).await,
            // FTP has no separate "describe the link itself" lookup.
            Backend::Ftp(ftp) => ftp.stat(path).await,
        }
    }

    /// The entries of a folder (without "." and ".."), each described as itself:
    /// symbolic links are not followed.
    pub(crate) async fn read_dir_raw(
        &self,
        dir: &RemotePath,
    ) -> Result<Vec<(String, RemoteMeta)>, String> {
        match &self.0.backend {
            Backend::Sftp(sftp) => sftp.read_dir(dir).await,
            Backend::Ftp(ftp) => ftp.read_dir(dir).await,
        }
    }

    /// Open a file for reading, starting `offset` bytes in.
    pub(crate) async fn open_at(
        &self,
        path: &RemotePath,
        offset: u64,
    ) -> Result<RemoteReader, String> {
        match &self.0.backend {
            Backend::Sftp(sftp) => sftp.open_at(path, offset).await,
            Backend::Ftp(ftp) => ftp.open_at(path, offset).await,
        }
    }

    /// Open a file for writing from `offset` on: 0 creates it (or empties it); more
    /// keeps its first `offset` bytes (the file must be exactly that long) and continues
    /// after them.
    pub(crate) async fn open_write_at(
        &self,
        path: &RemotePath,
        offset: u64,
    ) -> Result<RemoteWriter, String> {
        match &self.0.backend {
            Backend::Sftp(sftp) => sftp.open_write_at(path, offset).await,
            Backend::Ftp(ftp) => ftp.open_write_at(path, offset).await,
        }
    }

    /// What this server is, for deciding whether a copy is faster in parts (see
    /// [`crate::transfer::faster_in_parts`]).
    pub fn parts_host(&self) -> crate::transfer::PartsHost {
        match self.0.backend {
            Backend::Sftp(_) => crate::transfer::PartsHost::Sftp,
            Backend::Ftp(_) => crate::transfer::PartsHost::Ftp,
        }
    }

    /// Whether files on this server can be written in parts: a part at any position,
    /// keeping the rest (SFTP yes; FTP no, it only writes from the start or appends).
    pub fn can_write_parts(&self) -> bool {
        matches!(self.0.backend, Backend::Sftp(_))
    }

    /// Open a file to write one part of it, at `position`: what the file holds before
    /// and after stays. The file is created if missing. For copying a file in parts,
    /// each over its own connection, into one copy.
    ///
    /// # Errors
    ///
    /// Returns a readable message if the server refuses, or cannot write in parts (FTP;
    /// see [`Remote::can_write_parts`])
    pub async fn open_write_range(
        &self,
        path: &RemotePath,
        position: u64,
    ) -> Result<RemoteWriter, String> {
        match &self.0.backend {
            Backend::Sftp(sftp) => sftp.open_write_range(path, position).await,
            Backend::Ftp(_) => Err(no_parts_on_ftp(path)),
        }
    }

    /// Make a file exactly `size` bytes long, creating it if missing: done first when
    /// copying a file in parts, so each part writes inside it. Meant for a new copy,
    /// whose contents do not matter yet. (A server that cannot set sizes gets a byte
    /// written at the end, which only makes the file longer.)
    ///
    /// # Errors
    ///
    /// Returns a readable message if the server refuses, or cannot write in parts (FTP)
    pub async fn set_size(&self, path: &RemotePath, size: u64) -> Result<(), String> {
        match &self.0.backend {
            Backend::Sftp(sftp) => sftp.set_size(path, size).await,
            Backend::Ftp(_) => Err(no_parts_on_ftp(path)),
        }
    }

    /// Rename `from` to `to`. Most servers refuse if `to` exists.
    pub(crate) async fn rename(&self, from: &RemotePath, to: &RemotePath) -> Result<(), String> {
        match &self.0.backend {
            Backend::Sftp(sftp) => sftp.rename(from, to).await,
            Backend::Ftp(ftp) => ftp.rename(from, to).await,
        }
    }

    /// Create a folder; an existing folder is fine.
    pub(crate) async fn create_dir(&self, path: &RemotePath) -> Result<(), String> {
        if self.stat(path).await.is_ok_and(|meta| meta.is_dir) {
            return Ok(());
        }
        match &self.0.backend {
            Backend::Sftp(sftp) => sftp.create_dir(path).await,
            Backend::Ftp(ftp) => ftp.create_dir(path).await,
        }
    }

    /// Delete a file (or a symbolic link itself).
    pub(crate) async fn remove_file(&self, path: &RemotePath) -> Result<(), String> {
        match &self.0.backend {
            Backend::Sftp(sftp) => sftp.remove_file(path).await,
            Backend::Ftp(ftp) => ftp.remove_file(path).await,
        }
    }

    /// Delete an empty folder.
    pub(crate) async fn remove_dir(&self, path: &RemotePath) -> Result<(), String> {
        match &self.0.backend {
            Backend::Sftp(sftp) => sftp.remove_dir(path).await,
            Backend::Ftp(ftp) => ftp.remove_dir(path).await,
        }
    }

    /// Set a file's modification time. FTP servers that do not offer it (the MFMT
    /// command) report an error, which callers treat as harmless.
    pub(crate) async fn set_modified(
        &self,
        path: &RemotePath,
        time: SystemTime,
    ) -> Result<(), String> {
        match &self.0.backend {
            Backend::Sftp(sftp) => sftp.set_modified(path, time).await,
            Backend::Ftp(ftp) => ftp.set_modified(path, time).await,
        }
    }

    /// Change a file's or folder's permission bits (only the lowest 12 are used).
    ///
    /// # Errors
    ///
    /// Returns a readable message if the server refuses (not the owner, or an FTP
    /// server without `SITE CHMOD`)
    pub async fn set_mode(&self, path: &RemotePath, mode: u32) -> Result<(), String> {
        tracing::info!("setting permissions of {path} to {:04o}", mode & 0o7777);
        match &self.0.backend {
            Backend::Sftp(sftp) => sftp.set_mode(path, mode).await,
            Backend::Ftp(ftp) => ftp.set_mode(path, mode).await,
        }
    }

    /// Change a file's or folder's owner and/or group, by number; `None` keeps that one.
    /// SFTP only (FTP has no command for it).
    ///
    /// # Errors
    ///
    /// Returns a readable message if the server refuses (usually: only root may give
    /// files away) or the site is FTP
    pub async fn set_owner(
        &self,
        path: &RemotePath,
        uid: Option<u32>,
        gid: Option<u32>,
    ) -> Result<(), String> {
        tracing::info!("setting owner of {path} to uid {uid:?}, gid {gid:?}");
        match &self.0.backend {
            Backend::Sftp(sftp) => sftp.set_owner(path, uid, gid).await,
            Backend::Ftp(_) => Err(crate::i18n::cannot(
                "set-owner",
                path,
                crate::tr!("error-ftp-no-owner"),
            )),
        }
    }

    /// Make `change` with a shell command (`chmod`, `chown`, `chgrp`), as the user or as
    /// root through sudo. Owners can be given by name here. Needs an SSH account that may
    /// run commands; FTP sites have none.
    ///
    /// # Errors
    ///
    /// Returns why the change was not made; with [`RunAs::Sudo`] and no password,
    /// [`CommandError::NeedsPassword`] says to ask for one and try again
    pub async fn change_by_command(
        &self,
        path: &RemotePath,
        change: &Change,
        run_as: &RunAs,
    ) -> Result<(), CommandError> {
        // The password is never logged: it is not part of the command.
        let who = if run_as.is_sudo() {
            "as root (sudo)"
        } else {
            "as the user"
        };
        tracing::info!("changing {path} {who}: {change:?}");
        let result = match &self.0.backend {
            Backend::Sftp(sftp) => sftp.run_change(path, change, run_as).await,
            Backend::Ftp(_) => Err(CommandError::NoShell),
        };
        if let Err(error) = &result {
            tracing::info!("not changed: {error:?}");
        }
        result
    }

    /// Check that sudo works on the server as `run_as` says (without a password, or
    /// with the one given), changing nothing.
    ///
    /// # Errors
    ///
    /// Returns what sudo answered: [`CommandError::NeedsPassword`] means ask for one
    pub async fn check_sudo(&self, run_as: &RunAs) -> Result<(), CommandError> {
        match &self.0.backend {
            Backend::Sftp(sftp) => sftp.check_sudo(run_as).await,
            Backend::Ftp(_) => Err(CommandError::NoShell),
        }
    }

    /// Whether this site can change owners at all (SFTP yes, FTP no).
    pub fn can_set_owner(&self) -> bool {
        matches!(self.0.backend, Backend::Sftp(_))
    }
}

/// Why a file on an FTP server cannot be written in parts.
fn no_parts_on_ftp(path: &RemotePath) -> String {
    crate::i18n::cannot("write", path, crate::tr!("error-ftp-no-parts"))
}

/// A server path as the text the protocols expect.
fn path_text(path: &RemotePath) -> String {
    path.as_str().to_owned()
}

/// Connect to `site`, check its identity (SSH host key, or TLS certificate for FTPS),
/// and log in.
///
/// # Arguments
///
/// * `site` - Server details
/// * `credentials` - Password (and, for SSH, the key file's passphrase) to log in with
/// * `approved_key` - An SSH host key the user has just agreed to trust (after an
///   [`ConnectError::UnknownHostKey`]); it is added to `known_hosts`
///
/// # Errors
///
/// Returns a [`ConnectError`] describing the step that failed
pub async fn connect(
    site: &Site,
    credentials: Credentials,
    approved_key: Option<HostKey>,
) -> Result<Remote, ConnectError> {
    let (backend, home) = match site.protocol {
        Protocol::Sftp | Protocol::Scp => {
            let (sftp, home) = sftp::connect(site, credentials, approved_key).await?;
            (Backend::Sftp(Box::new(sftp)), home)
        }
        Protocol::Ftp => {
            let (ftp, home) = ftp::connect(site, credentials.password).await?;
            (Backend::Ftp(ftp), home)
        }
    };
    tracing::info!(
        "connected to {} as {}; home is {}",
        site.host,
        site.user,
        home
    );
    Ok(Remote(Arc::new(RemoteInner {
        host: site.host.clone(),
        home,
        backend,
        files_at_once: site.files_at_once(),
        parts_per_file: site.parts_per_file(),
        transfers: tokio::sync::OnceCell::new(),
    })))
}

#[cfg(test)]
mod tests {
    use super::asks_for_password;

    #[test]
    fn tells_passwords_from_codes() {
        assert!(asks_for_password("Password: ", false));
        assert!(asks_for_password("dsalvado@vm's password:", false));
        assert!(!asks_for_password("Verification code: ", false));
        assert!(!asks_for_password(
            "One-time password (OATH) for `alex':",
            false
        ));
        // A question whose answer may show is never the password.
        assert!(!asks_for_password("Password hint: ", true));
    }
}
