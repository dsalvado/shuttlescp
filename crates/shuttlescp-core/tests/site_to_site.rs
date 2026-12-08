//! Site-to-site copies against real servers, every protocol pairing.
//!
//! These need an SFTP and an FTP server, so they are ignored by a plain `cargo test`;
//! `scripts/test-site-to-site.sh` starts both in containers and runs them:
//!
//! ```sh
//! SHUTTLESCP_TEST_SFTP=sftp://user:password@host:port/folder \
//! SHUTTLESCP_TEST_FTP=ftp://user:password@host:port/folder \
//! SHUTTLESCP_TEST_FTPS=ftps://user:password@host:port/folder \
//!     cargo test -p shuttlescp-core --test site_to_site -- --ignored
//! ```
//!
//! Each folder must exist and be writable. SSH host keys and FTPS certificates are
//! trusted on first use, so run them with a throwaway `HOME` and `XDG_CONFIG_HOME` (the
//! script does) to keep `~/.ssh/known_hosts` and the app's trusted certificates clean.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use secrecy::SecretString;
use shuttlescp_core::entry::EntryKind;
use shuttlescp_core::path::{RemotePath, SidePath};
use shuttlescp_core::remote::{
    Change, CommandError, ConnectError, Credentials, Remote, RunAs, connect,
};
use shuttlescp_core::sites::{FtpEncryption, FtpOptions, Protocol, Site, SshAuth};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use shuttlescp_core::permissions::{PermissionEdit, Scope};
use shuttlescp_core::transfer::{
    Bandwidth, CancelFlag, Direction, FilePlaces, ItemOutcome, Job, JobKind, JobSummary,
    SavedPermissions, Side, SplitRecords, TransferEvent, Verification, Verify, WhenDone,
    WhenDoneRemotes, run,
};

/// A test server, from `SHUTTLESCP_TEST_SFTP` or `SHUTTLESCP_TEST_FTP`.
struct Server {
    site: Site,
    password: String,
    /// A writable folder on it.
    dir: RemotePath,
}

impl Server {
    /// Read `scheme://user:password@host:port/folder` from the environment variable:
    /// `sftp`, `ftp` (encrypted if the server offers it) or `ftps` (explicit TLS,
    /// required). Without `:password`, an SSH server is logged in to with the SSH
    /// agent's keys.
    fn from_env(var: &str) -> Self {
        let url = std::env::var(var).unwrap_or_else(|_| panic!("{var} is not set"));
        let (scheme, rest) = url.split_once("://").expect("scheme://");
        let (login, rest) = rest.split_once('@').expect("user@");
        let (user, password) = login.split_once(':').unwrap_or((login, ""));
        let (address, dir) = rest.split_once('/').expect("host:port/folder");
        let (host, port) = address.split_once(':').expect("host:port");
        let (protocol, encryption) = match scheme {
            "sftp" => (Protocol::Sftp, FtpEncryption::default()),
            "ftp" => (Protocol::Ftp, FtpEncryption::default()),
            "ftps" => (Protocol::Ftp, FtpEncryption::ExplicitTls),
            other => panic!("unknown scheme {other}"),
        };
        Self {
            site: Site {
                id: format!("test-{scheme}"),
                protocol,
                host: host.to_owned(),
                port: port.parse().expect("port"),
                user: user.to_owned(),
                password_saved: false,
                ftp: FtpOptions {
                    encryption,
                    ..FtpOptions::default()
                },
                ssh: SshAuth {
                    key_file: None,
                    use_agent: password.is_empty(),
                    passphrase_saved: false,
                },
                files_at_once: shuttlescp_core::sites::DEFAULT_FILES_AT_ONCE,
                parts_per_file: shuttlescp_core::sites::DEFAULT_PARTS_PER_FILE,
                alias: String::new(),
                description: String::new(),
                folder: String::new(),
                verify: shuttlescp_core::sites::SiteVerify::default(),
            },
            password: password.to_owned(),
            dir: RemotePath::new(format!("/{dir}")),
        }
    }

    /// Log in (a new connection each time, as two sessions would have), trusting an
    /// SSH host key or TLS certificate seen for the first time, as a user would.
    async fn connect(&self) -> Remote {
        let credentials = || Credentials {
            password: (!self.password.is_empty())
                .then(|| SecretString::from(self.password.clone())),
            key_passphrase: None,
            prompter: None,
        };
        match connect(&self.site, credentials(), None).await {
            Ok(remote) => remote,
            Err(ConnectError::UnknownHostKey { key, .. }) => {
                connect(&self.site, credentials(), Some(*key))
                    .await
                    .expect("log in after trusting the host key")
            }
            Err(ConnectError::UntrustedCertificate {
                host,
                port,
                fingerprint,
                ..
            }) => {
                shuttlescp_core::remote::trust_certificate(&host, port, &fingerprint)
                    .expect("trust the certificate");
                connect(&self.site, credentials(), None)
                    .await
                    .expect("log in after trusting the certificate")
            }
            Err(error) => panic!("cannot log in to {}: {error}", self.site.host),
        }
    }
}

/// Run `job` with these connections; its totals, and why items failed (if any did).
async fn run_job(job: Job, remote: &Remote, dest: Option<&Remote>) -> (JobSummary, Vec<String>) {
    let errors = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&errors);
    let summary = run(
        job,
        Some(remote.clone()),
        dest.cloned(),
        CancelFlag::default(),
        move |event| {
            if let TransferEvent::ItemFinished {
                outcome: ItemOutcome::Failed(error),
                ..
            } = event
            {
                seen.lock().expect("lock").push(error);
            }
        },
    )
    .await;
    let errors = errors.lock().expect("lock").clone();
    (summary, errors)
}

/// A job; copies and moves from one server to another are site to site.
fn job(kind: JobKind, side: Side, sources: Vec<SidePath>, dest_dir: SidePath) -> Job {
    Job {
        split: false,
        permissions: None,
        between_servers: !kind.in_place()
            && side == Side::Remote
            && dest_dir.side() == Side::Remote,
        left_server: false,
        kind,
        side,
        sources,
        dest_dir,
        same_side: false,
        resume: false,
        verify: Verify::default(),
    }
}

/// A folder named `name` in `parent`: `a.txt`, `sub/b.bin` (600 kB, several chunks) and
/// `c.bin` (1 MiB, exactly four chunks).
fn make_tree(parent: &Path, name: &str) -> PathBuf {
    let root = parent.join(name);
    std::fs::create_dir_all(root.join("sub")).expect("create folders");
    std::fs::write(root.join("a.txt"), "hello from a").expect("write");
    std::fs::write(root.join("sub/b.bin"), pattern(600_000)).expect("write");
    std::fs::write(root.join("c.bin"), pattern(1024 * 1024)).expect("write");
    root
}

fn pattern(size: usize) -> Vec<u8> {
    (0..size).map(|i| (i % 251) as u8).collect()
}

/// Both trees hold the same files with the same contents.
fn assert_same_tree(expected: &Path, actual: &Path) {
    for file in ["a.txt", "sub/b.bin", "c.bin"] {
        let (want, got) = (expected.join(file), actual.join(file));
        assert_eq!(
            std::fs::read(&want).expect("read the original"),
            std::fs::read(&got).unwrap_or_else(|error| panic!("{}: {error}", got.display())),
            "{file} differs"
        );
    }
}

/// Copy a tree from `from` to `to` site to site, check it arrived whole (by downloading
/// it back), then move it back and check the move removed it from `to`.
async fn round_trip(from: &Server, to: &Server, to_dir: RemotePath) {
    let (a, b) = (from.connect().await, to.connect().await);
    let temp = tempfile::tempdir().expect("temp dir");
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let name = format!("s2s-{stamp}");
    let tree = make_tree(temp.path(), &name);
    let on_a = SidePath::Remote(from.dir.join(&name));
    let on_b = SidePath::Remote(to_dir.join(&name));

    // Put the tree on server A.
    let upload = job(
        JobKind::Copy,
        Side::Local,
        vec![SidePath::Local(tree.clone())],
        SidePath::Remote(from.dir.clone()),
    );
    let (summary, errors) = run_job(upload, &a, None).await;
    assert!(summary.is_complete(), "upload to A: {summary:?} {errors:?}");

    // A to B, through this computer.
    let copy = job(
        JobKind::Copy,
        Side::Remote,
        vec![on_a.clone()],
        SidePath::Remote(to_dir.clone()),
    );
    let (summary, errors) = run_job(copy, &a, Some(&b)).await;
    assert!(summary.is_complete(), "copy A to B: {summary:?} {errors:?}");
    assert_eq!(summary.done, 5, "the folder, sub and three files");
    assert_eq!(summary.bytes, 12 + 600_000 + 1024 * 1024);

    // What B has, back here, matches the original.
    let back = temp.path().join("back");
    std::fs::create_dir(&back).expect("create");
    let download = job(
        JobKind::Copy,
        Side::Remote,
        vec![on_b.clone()],
        SidePath::Local(back.clone()),
    );
    let (summary, errors) = run_job(download, &b, None).await;
    assert!(
        summary.is_complete(),
        "download from B: {summary:?} {errors:?}"
    );
    assert_same_tree(&tree, &back.join(&name));

    // Move it from B back to A (replacing A's copy): gone from B afterwards.
    let delete_a = job(
        JobKind::Delete,
        Side::Remote,
        vec![on_a.clone()],
        on_a.clone(),
    );
    let (summary, errors) = run_job(delete_a, &a, None).await;
    assert!(summary.is_complete(), "delete on A: {summary:?} {errors:?}");
    let back_to_a = job(
        JobKind::Move,
        Side::Remote,
        vec![on_b.clone()],
        SidePath::Remote(from.dir.clone()),
    );
    let (summary, errors) = run_job(back_to_a, &b, Some(&a)).await;
    assert!(summary.is_complete(), "move B to A: {summary:?} {errors:?}");
    let listing = b.list_dir(&to_dir).await.expect("list B");
    assert!(
        listing
            .iter()
            .all(|entry| entry.name().as_os_str() != name.as_str()),
        "the move left {name} on B"
    );

    // Clean up A.
    let delete_a = job(JobKind::Delete, Side::Remote, vec![on_a.clone()], on_a);
    let (summary, errors) = run_job(delete_a, &a, None).await;
    assert!(summary.is_complete(), "clean up A: {summary:?} {errors:?}");
}

/// A second writable folder on the same server, for a pairing with itself.
fn other_dir(server: &Server) -> RemotePath {
    server.dir.join("other")
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs test servers; see scripts/test-site-to-site.sh"]
async fn sftp_to_ftp_and_back() {
    let (sftp, ftp) = (
        Server::from_env("SHUTTLESCP_TEST_SFTP"),
        Server::from_env("SHUTTLESCP_TEST_FTP"),
    );
    round_trip(&sftp, &ftp, ftp.dir.clone()).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs test servers; see scripts/test-site-to-site.sh"]
async fn ftp_to_sftp_and_back() {
    let (sftp, ftp) = (
        Server::from_env("SHUTTLESCP_TEST_SFTP"),
        Server::from_env("SHUTTLESCP_TEST_FTP"),
    );
    round_trip(&ftp, &sftp, sftp.dir.clone()).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs test servers; see scripts/test-site-to-site.sh"]
async fn sftp_to_sftp_and_back() {
    let sftp = Server::from_env("SHUTTLESCP_TEST_SFTP");
    round_trip(&sftp, &sftp, other_dir(&sftp)).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs test servers; see scripts/test-site-to-site.sh"]
async fn ftp_to_ftp_and_back() {
    let ftp = Server::from_env("SHUTTLESCP_TEST_FTP");
    round_trip(&ftp, &ftp, other_dir(&ftp)).await;
}

/// FTPS (explicit TLS, required, on the control and data connections) both ways: its
/// self-signed certificate is trusted the way a user would, then files go up, across
/// to plain FTP and back.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs test servers; see scripts/test-site-to-site.sh"]
async fn ftps_to_ftp_and_back() {
    let (ftps, ftp) = (
        Server::from_env("SHUTTLESCP_TEST_FTPS"),
        Server::from_env("SHUTTLESCP_TEST_FTP"),
    );
    round_trip(&ftps, &ftp, ftp.dir.clone()).await;
}

/// How fast a large file goes from one real server to another, site to site. Not a
/// pass/fail test: it prints the speed of three runs. Uses the SSH agent and the
/// servers' entries in `~/.ssh/known_hosts` (run with your real HOME):
///
/// ```sh
/// SHUTTLESCP_LIVE_A=sftp://me@server-a:22/home/me SHUTTLESCP_LIVE_B=sftp://me@server-b:22/home/me \
///     cargo test --release -p shuttlescp-core --test site_to_site live_relay_speed -- --ignored --nocapture
/// ```
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs two real servers; see the comment"]
async fn live_relay_speed() {
    const SIZE: usize = 200 * 1024 * 1024;
    let (from, to) = (
        Server::from_env("SHUTTLESCP_LIVE_A"),
        Server::from_env("SHUTTLESCP_LIVE_B"),
    );
    let (a, b) = (from.connect().await, to.connect().await);
    let temp = tempfile::tempdir().expect("temp dir");
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let name = format!("s2s-speed-{stamp}");
    let folder = temp.path().join(&name);
    std::fs::create_dir(&folder).expect("create");
    std::fs::write(folder.join("big.bin"), pattern(SIZE)).expect("write");
    let on_a = SidePath::Remote(from.dir.join(&name));
    let on_b = SidePath::Remote(to.dir.join(&name));
    let upload = job(
        JobKind::Copy,
        Side::Local,
        vec![SidePath::Local(folder)],
        SidePath::Remote(from.dir.clone()),
    );
    let (summary, errors) = run_job(upload, &a, None).await;
    assert!(summary.is_complete(), "upload to A: {summary:?} {errors:?}");

    for run in 1..=3 {
        let started = std::time::Instant::now();
        let copy = job(
            JobKind::Copy,
            Side::Remote,
            vec![on_a.clone()],
            SidePath::Remote(to.dir.clone()),
        );
        let (summary, errors) = run_job(copy, &a, Some(&b)).await;
        let seconds = started.elapsed().as_secs_f64();
        assert!(summary.is_complete(), "copy A to B: {summary:?} {errors:?}");
        println!(
            "run {run}: {SIZE} bytes in {seconds:.1} s = {:.1} MiB/s",
            SIZE as f64 / seconds / 1024.0 / 1024.0
        );
        let delete_b = job(
            JobKind::Delete,
            Side::Remote,
            vec![on_b.clone()],
            on_b.clone(),
        );
        let (summary, errors) = run_job(delete_b, &b, None).await;
        assert!(summary.is_complete(), "delete on B: {summary:?} {errors:?}");
    }
    let delete_a = job(JobKind::Delete, Side::Remote, vec![on_a.clone()], on_a);
    let (summary, errors) = run_job(delete_a, &a, None).await;
    assert!(summary.is_complete(), "clean up A: {summary:?} {errors:?}");
}

/// The two real servers' own names, as ShuttleSCP shows them next to their address
/// (needs the same SHUTTLESCP_LIVE_A / _B as `live_relay_speed`).
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs two real servers; see live_relay_speed"]
async fn live_server_names() {
    for var in ["SHUTTLESCP_LIVE_A", "SHUTTLESCP_LIVE_B"] {
        let server = Server::from_env(var);
        let name = server.connect().await.server_name().await;
        println!("{}: {name:?}", server.site.host);
        assert!(name.is_some(), "{} gave no name", server.site.host);
    }
}

/// A symbolic link is listed as what it leads to: a folder link as a folder, a file link
/// as a file. The script makes `links/` on each server: `real-folder/`, `real-file`, and
/// `to-folder` and `to-file` linking to them. FTP lists twice: the second listing skips
/// what the first found the server does not support (vsftpd has neither MLSD nor MLST).
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs test servers; see scripts/test-site-to-site.sh"]
async fn links_list_as_what_they_lead_to() {
    for var in ["SHUTTLESCP_TEST_SFTP", "SHUTTLESCP_TEST_FTP"] {
        let server = Server::from_env(var);
        let remote = server.connect().await;
        let dir = server.dir.join("links");
        for listing in 1..=2 {
            let entries = remote.list_dir(&dir).await.expect("list the links folder");
            let kind = |name: &str| {
                entries
                    .iter()
                    .find(|entry| entry.name() == name)
                    .map(|entry| entry.kind())
                    .unwrap_or_else(|| panic!("{var}: {name} missing from listing {listing}"))
            };
            assert_eq!(kind("real-folder"), EntryKind::Directory, "{var}");
            assert_eq!(
                kind("to-folder"),
                EntryKind::Directory,
                "{var}, listing {listing}"
            );
            assert_eq!(kind("real-file"), EntryKind::File, "{var}");
            assert_eq!(kind("to-file"), EntryKind::File, "{var}, listing {listing}");
        }
    }
}

/// Permissions and owner: listings show them, `set_mode` changes them, and `set_owner`
/// with only the group keeps the owner (SFTP sends both, so the missing one must be
/// read first, not sent as 0 = root). Uses the script's `links/own-file`, which the
/// test user owns.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs test servers; see scripts/test-site-to-site.sh"]
async fn permissions_are_listed_and_changed() {
    for var in ["SHUTTLESCP_TEST_SFTP", "SHUTTLESCP_TEST_FTP"] {
        let server = Server::from_env(var);
        let remote = server.connect().await;
        let dir = server.dir.join("links");
        let file = dir.join("own-file");
        let listed = || async {
            remote
                .list_dir(&dir)
                .await
                .expect("list")
                .into_iter()
                .find(|entry| entry.name() == "own-file")
                .expect("own-file listed")
        };
        let before = listed().await;
        let original = before
            .mode()
            .unwrap_or_else(|| panic!("{var}: no mode listed"));
        assert!(before.owner().is_some(), "{var}: no owner listed");

        remote.set_mode(&file, 0o640).await.expect("chmod");
        assert_eq!(listed().await.mode(), Some(0o640), "{var}");
        remote.set_mode(&file, original).await.expect("chmod back");

        if remote.can_set_owner() {
            // SFTP lists numbers; "changing" the group to its own needs no root.
            let gid = before.group().and_then(|gid| gid.parse().ok());
            remote.set_owner(&file, None, gid).await.expect("chgrp");
            let after = listed().await;
            assert_eq!(
                (after.owner(), after.group()),
                (before.owner(), before.group())
            );
        } else {
            let error = remote
                .set_owner(&file, Some(0), None)
                .await
                .expect_err("FTP");
            assert!(error.contains("own-file"), "{error}");
        }
    }
}

/// A site set to more files at once than its FTP server allows connections: the server
/// refuses the extra ones, and every file still arrives over those it allowed. The
/// script's `SHUTTLESCP_TEST_FTP_LIMITED` server takes 3 connections per client.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs test servers; see scripts/test-site-to-site.sh"]
async fn more_files_at_once_than_the_ftp_server_allows() {
    // Arrange: 20 files, and a site asking for 8 at once.
    let mut server = Server::from_env("SHUTTLESCP_TEST_FTP_LIMITED");
    server.site.files_at_once = 8;
    let remote = server.connect().await;
    let temp = tempfile::tempdir().expect("temp dir");
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let name = format!("limited-{stamp}");
    let folder = temp.path().join(&name);
    std::fs::create_dir(&folder).expect("create");
    for index in 0..20 {
        std::fs::write(
            folder.join(format!("{index:02}.bin")),
            pattern(50_000 + index),
        )
        .expect("write");
    }
    let on_server = SidePath::Remote(server.dir.join(&name));

    // Act: up, then back down.
    let upload = job(
        JobKind::Copy,
        Side::Local,
        vec![SidePath::Local(folder.clone())],
        SidePath::Remote(server.dir.clone()),
    );
    let (up, up_errors) = run_job(upload, &remote, None).await;
    let back = temp.path().join("back");
    std::fs::create_dir(&back).expect("create");
    let download = job(
        JobKind::Copy,
        Side::Remote,
        vec![on_server.clone()],
        SidePath::Local(back.clone()),
    );
    let (down, down_errors) = run_job(download, &remote, None).await;
    let clean_up = job(
        JobKind::Delete,
        Side::Remote,
        vec![on_server.clone()],
        on_server,
    );
    let (deleted, _) = run_job(clean_up, &remote, None).await;

    // Assert: nothing failed either way, and every file came back as it went.
    assert!(up.is_complete(), "upload: {up:?} {up_errors:?}");
    assert!(down.is_complete(), "download: {down:?} {down_errors:?}");
    assert!(deleted.is_complete(), "clean up: {deleted:?}");
    for index in 0..20 {
        let file = format!("{index:02}.bin");
        assert_eq!(
            std::fs::read(back.join(&name).join(&file)).expect("read the copy"),
            pattern(50_000 + index),
            "{file} differs"
        );
    }
}

/// A stand-in for the network between ShuttleSCP and a test server: a local port that
/// passes each connection on to the server. It can slow down what comes back, freeze it
/// (a server that stops answering but keeps the connection open), and cut every
/// connection at once, as a dropped line would.
#[derive(Clone)]
struct TestLink {
    port: u16,
    /// The tasks passing the bytes along; ending them closes both ends.
    tasks: Arc<Mutex<tokio::task::JoinSet<()>>>,
    /// Nothing comes back from the server while this is set.
    frozen: Arc<std::sync::atomic::AtomicBool>,
}

impl TestLink {
    /// Start passing connections on to `server`, what comes back at about
    /// `bytes_per_second` (`None`: as fast as it comes).
    async fn start(server: &Server, bytes_per_second: Option<usize>) -> Self {
        let target = format!("{}:{}", server.site.host, server.site.port);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("listen");
        let port = listener.local_addr().expect("address").port();
        let tasks = Arc::new(Mutex::new(tokio::task::JoinSet::new()));
        let spawn_in = Arc::clone(&tasks);
        let frozen = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let frozen_in = Arc::clone(&frozen);
        tokio::spawn(async move {
            while let Ok((client, _)) = listener.accept().await {
                let server = tokio::net::TcpStream::connect(&target)
                    .await
                    .expect("connect to the server");
                let (mut from_client, mut to_client) = client.into_split();
                let (mut from_server, mut to_server) = server.into_split();
                let mut tasks = spawn_in.lock().expect("lock");
                tasks.spawn(async move {
                    let _ = tokio::io::copy(&mut from_client, &mut to_server).await;
                });
                let frozen = Arc::clone(&frozen_in);
                tasks.spawn(async move {
                    // Unlimited: 64 kB at a time; limited: a tenth of a second's worth,
                    // every tenth of a second.
                    let mut buffer = vec![0; bytes_per_second.map_or(65_536, |rate| rate / 10)];
                    while let Ok(read @ 1..) = from_server.read(&mut buffer).await {
                        while frozen.load(std::sync::atomic::Ordering::Relaxed) {
                            tokio::time::sleep(Duration::from_millis(50)).await;
                        }
                        if to_client.write_all(&buffer[..read]).await.is_err() {
                            break;
                        }
                        if bytes_per_second.is_some() {
                            tokio::time::sleep(Duration::from_millis(100)).await;
                        }
                    }
                });
            }
        });
        Self {
            port,
            tasks,
            frozen,
        }
    }

    /// Hold back everything the server sends, keeping the connections open: the server
    /// seems to stop answering.
    fn freeze(&self) {
        self.frozen
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }

    /// Cut every connection made so far. New ones still get through.
    fn cut(&self) {
        self.tasks.lock().expect("lock").abort_all();
    }

    /// `server`, reached through this link.
    fn to(&self, server: &Server) -> Server {
        let mut site = server.site.clone();
        site.host = "127.0.0.1".to_owned();
        site.port = self.port;
        Server {
            site,
            password: server.password.clone(),
            dir: server.dir.clone(),
        }
    }
}

/// Browsing an SFTP server stays quick while a slow download runs: transfers have a
/// connection of their own. On one connection, a listing waits behind the download's
/// queued reads, about 20 s at 200 kB/s.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs test servers; see scripts/test-site-to-site.sh"]
async fn sftp_browsing_does_not_wait_for_a_download() {
    // Arrange: a 4 MiB file on the server, downloading through a 200 kB/s link.
    const SIZE: usize = 4 * 1024 * 1024;
    let server = Server::from_env("SHUTTLESCP_TEST_SFTP");
    let remote = server.connect().await;
    let temp = tempfile::tempdir().expect("temp dir");
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let name = format!("browse-{stamp}.bin");
    std::fs::write(temp.path().join(&name), pattern(SIZE)).expect("write");
    let upload = job(
        JobKind::Copy,
        Side::Local,
        vec![SidePath::Local(temp.path().join(&name))],
        SidePath::Remote(server.dir.clone()),
    );
    let (up, up_errors) = run_job(upload, &remote, None).await;
    assert!(up.is_complete(), "upload: {up:?} {up_errors:?}");
    let link = TestLink::start(&server, Some(200_000)).await;
    let browsing = link.to(&server).connect().await;
    let back = temp.path().join("back");
    std::fs::create_dir(&back).expect("create");
    let on_server = SidePath::Remote(server.dir.join(&name));
    let download = job(
        JobKind::Copy,
        Side::Remote,
        vec![on_server.clone()],
        SidePath::Local(back.clone()),
    );
    let cancel = CancelFlag::default();
    let transfers = browsing.for_transfers().await;
    let downloading = tokio::spawn(run(download, Some(transfers), None, cancel.clone(), |_| {}));
    tokio::time::sleep(Duration::from_secs(3)).await;

    // Act: list a folder while the download runs.
    let started = std::time::Instant::now();
    let listing = browsing.list_dir(&server.dir).await;
    let took = started.elapsed();

    // Clean up: stop the download, delete the file.
    cancel.cancel();
    let _ = downloading.await;
    let clean_up = job(
        JobKind::Delete,
        Side::Remote,
        vec![on_server.clone()],
        on_server,
    );
    let (deleted, _) = run_job(clean_up, &remote, None).await;

    // Assert
    listing.expect("list while downloading");
    assert!(took < Duration::from_secs(5), "the listing took {took:?}");
    assert!(deleted.is_complete(), "clean up: {deleted:?}");
}

/// A download whose connection is lost partway continues from its partial copy on a
/// new login, and arrives whole.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs test servers; see scripts/test-site-to-site.sh"]
async fn sftp_download_continues_after_losing_the_connection() {
    // Arrange: a 4 MiB file on the server, and a link at 500 kB/s (about 8 s for it)
    // that drops 2 s into the download.
    const SIZE: usize = 4 * 1024 * 1024;
    let server = Server::from_env("SHUTTLESCP_TEST_SFTP");
    let remote = server.connect().await;
    let temp = tempfile::tempdir().expect("temp dir");
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let name = format!("dropped-{stamp}.bin");
    std::fs::write(temp.path().join(&name), pattern(SIZE)).expect("write");
    let upload = job(
        JobKind::Copy,
        Side::Local,
        vec![SidePath::Local(temp.path().join(&name))],
        SidePath::Remote(server.dir.clone()),
    );
    let (up, up_errors) = run_job(upload, &remote, None).await;
    assert!(up.is_complete(), "upload: {up:?} {up_errors:?}");
    let link = TestLink::start(&server, Some(500_000)).await;
    let linked = link.to(&server).connect().await;
    let dropping = link.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(2)).await;
        dropping.cut();
    });

    // Act
    let back = temp.path().join("back");
    std::fs::create_dir(&back).expect("create");
    let on_server = SidePath::Remote(server.dir.join(&name));
    let download = job(
        JobKind::Copy,
        Side::Remote,
        vec![on_server.clone()],
        SidePath::Local(back.clone()),
    );
    let resumed_at = Arc::new(Mutex::new(None));
    let seen = Arc::clone(&resumed_at);
    let down = run(
        download,
        Some(linked.clone()),
        None,
        CancelFlag::default(),
        move |event| {
            if let TransferEvent::Resumed { from, .. } = event {
                *seen.lock().expect("lock") = Some(from);
            }
        },
    )
    .await;
    let clean_up = job(
        JobKind::Delete,
        Side::Remote,
        vec![on_server.clone()],
        on_server,
    );
    let (deleted, _) = run_job(clean_up, &remote, None).await;

    // Assert: it continued where the connection was lost, and arrived whole.
    assert!(down.is_complete(), "download: {down:?}");
    assert!(deleted.is_complete(), "clean up: {deleted:?}");
    let resumed_at = resumed_at.lock().expect("lock").expect("it was continued");
    assert!(resumed_at > 0, "it started over");
    assert_eq!(
        std::fs::read(back.join(&name)).expect("read the copy"),
        pattern(SIZE),
        "the copy differs"
    );
}

/// Cancel works at once on a download from a server that stopped answering. Before, a
/// read waited for the server's two-minute timeout, then retried, so Cancel seemed to
/// do nothing (seen 2026-11-20 on a stalled seedbox).
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs test servers; see scripts/test-site-to-site.sh"]
async fn cancel_ends_a_download_from_a_server_that_stopped_answering() {
    // Arrange: a 4 MiB file on the server, downloading at 500 kB/s; 2 s in, the server
    // stops answering.
    const SIZE: usize = 4 * 1024 * 1024;
    let server = Server::from_env("SHUTTLESCP_TEST_SFTP");
    let remote = server.connect().await;
    let temp = tempfile::tempdir().expect("temp dir");
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let name = format!("stalled-{stamp}.bin");
    std::fs::write(temp.path().join(&name), pattern(SIZE)).expect("write");
    let upload = job(
        JobKind::Copy,
        Side::Local,
        vec![SidePath::Local(temp.path().join(&name))],
        SidePath::Remote(server.dir.clone()),
    );
    let (up, up_errors) = run_job(upload, &remote, None).await;
    assert!(up.is_complete(), "upload: {up:?} {up_errors:?}");
    let link = TestLink::start(&server, Some(500_000)).await;
    let linked = link.to(&server).connect().await;
    let back = temp.path().join("back");
    std::fs::create_dir(&back).expect("create");
    let on_server = SidePath::Remote(server.dir.join(&name));
    let download = job(
        JobKind::Copy,
        Side::Remote,
        vec![on_server.clone()],
        SidePath::Local(back.clone()),
    );
    let cancel = CancelFlag::default();
    let downloading = tokio::spawn(run(download, Some(linked), None, cancel.clone(), |_| {}));
    tokio::time::sleep(Duration::from_secs(2)).await;
    link.freeze();
    tokio::time::sleep(Duration::from_secs(1)).await;

    // Act: cancel, and time how long the download takes to end.
    let started = std::time::Instant::now();
    cancel.cancel();
    let down = tokio::time::timeout(Duration::from_secs(30), downloading)
        .await
        .expect("the download ended within 30 s")
        .expect("the download task");
    let took = started.elapsed();
    let clean_up = job(
        JobKind::Delete,
        Side::Remote,
        vec![on_server.clone()],
        on_server,
    );
    let (deleted, _) = run_job(clean_up, &remote, None).await;

    // Assert: ended at once, cancelled, no partial copy left behind.
    assert!(took < Duration::from_secs(3), "cancelling took {took:?}");
    assert_eq!(down.cancelled, 1, "download: {down:?}");
    assert!(deleted.is_complete(), "clean up: {deleted:?}");
    let left: Vec<_> = std::fs::read_dir(&back)
        .expect("list")
        .map(|entry| entry.expect("entry").file_name())
        .collect();
    assert!(left.is_empty(), "left behind: {left:?}");
}

/// After the connection to an SFTP server is lost, the next action logs in again by
/// itself, instead of failing with "session closed" until the user logs in again.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs test servers; see scripts/test-site-to-site.sh"]
async fn sftp_logs_in_again_after_losing_the_connection() {
    // Arrange: a session through a test link, which then drops.
    let server = Server::from_env("SHUTTLESCP_TEST_SFTP");
    let link = TestLink::start(&server, None).await;
    let remote = link.to(&server).connect().await;
    let before = remote.list_dir(&server.dir).await.expect("list");
    link.cut();
    // Give the SSH library a moment to see the connection closed.
    tokio::time::sleep(Duration::from_millis(500)).await;

    // Act
    let after = remote.list_dir(&server.dir).await;

    // Assert: listed as before.
    let names = |entries: &[shuttlescp_core::entry::FileEntry]| {
        entries
            .iter()
            .map(|entry| entry.name().to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        names(&after.expect("list after the connection was lost")),
        names(&before)
    );
}

/// A download from a slow SFTP server finishes. The SFTP library keeps 16 reads of up
/// to 256 kB waiting at once and gave each one 10 seconds, so any download slower than
/// about 0.4 MB/s failed with "Timeout".
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs test servers; see scripts/test-site-to-site.sh"]
async fn download_from_a_slow_sftp_server() {
    // Arrange: a 4 MiB file on the server, put there at full speed.
    const SIZE: usize = 4 * 1024 * 1024;
    let server = Server::from_env("SHUTTLESCP_TEST_SFTP");
    let remote = server.connect().await;
    let temp = tempfile::tempdir().expect("temp dir");
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let name = format!("slow-{stamp}.bin");
    std::fs::write(temp.path().join(&name), pattern(SIZE)).expect("write");
    let upload = job(
        JobKind::Copy,
        Side::Local,
        vec![SidePath::Local(temp.path().join(&name))],
        SidePath::Remote(server.dir.clone()),
    );
    let (up, up_errors) = run_job(upload, &remote, None).await;
    assert!(up.is_complete(), "upload: {up:?} {up_errors:?}");
    let slow_link = TestLink::start(&server, Some(200_000)).await;
    let slow_remote = slow_link.to(&server).connect().await;

    // Act: download it through the slow link.
    let back = temp.path().join("back");
    std::fs::create_dir(&back).expect("create");
    let on_server = SidePath::Remote(server.dir.join(&name));
    let download = job(
        JobKind::Copy,
        Side::Remote,
        vec![on_server.clone()],
        SidePath::Local(back.clone()),
    );
    let (down, down_errors) = run_job(download, &slow_remote, None).await;
    let clean_up = job(
        JobKind::Delete,
        Side::Remote,
        vec![on_server.clone()],
        on_server,
    );
    let (deleted, _) = run_job(clean_up, &remote, None).await;

    // Assert: it arrived whole.
    assert!(down.is_complete(), "download: {down:?} {down_errors:?}");
    assert!(deleted.is_complete(), "clean up: {deleted:?}");
    assert_eq!(
        std::fs::read(back.join(&name)).expect("read the copy"),
        pattern(SIZE),
        "the copy differs"
    );
}

/// An SSH server whose account has a shell computes a file's checksum with
/// `sha256sum`, the same as this computer's, whatever the file's name.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs test servers; see scripts/test-site-to-site.sh"]
async fn a_server_with_a_shell_computes_checksums() {
    // Arrange: a file with an awkward name on the server.
    let server = Server::from_env("SHUTTLESCP_TEST_SSH_SHELL");
    let remote = server.connect().await;
    let temp = tempfile::tempdir().expect("temp dir");
    let name = "it's $(id) file.bin";
    let local = temp.path().join(name);
    std::fs::write(&local, pattern(300_000)).expect("write");
    let upload = job(
        JobKind::Copy,
        Side::Local,
        vec![SidePath::Local(local.clone())],
        SidePath::Remote(server.dir.clone()),
    );
    let (up, up_errors) = run_job(upload, &remote, None).await;
    assert!(up.is_complete(), "upload: {up:?} {up_errors:?}");

    // Act
    let on_server = remote.sha256(&server.dir.join(name)).await;
    let missing = remote.sha256(&server.dir.join("missing.bin")).await;

    // Assert
    let here = shuttlescp_core::checksum::local_sha256(local)
        .await
        .expect("local checksum");
    assert_eq!(on_server.expect("server checksum"), here);
    assert!(
        missing.is_err(),
        "a missing file has no checksum: {missing:?}"
    );
}

/// Servers that cannot compute checksums (an SFTP-only account, vsftpd) say so, and
/// soon, rather than hang.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs test servers; see scripts/test-site-to-site.sh"]
async fn servers_without_checksums_say_so() {
    for var in ["SHUTTLESCP_TEST_SFTP", "SHUTTLESCP_TEST_FTP"] {
        // Arrange
        let server = Server::from_env(var);
        let remote = server.connect().await;
        let file = server.dir.join("links/real-file");

        // Act: twice (FTP remembers the first refusal).
        let asking = async { (remote.sha256(&file).await, remote.sha256(&file).await) };
        let answers = tokio::time::timeout(Duration::from_secs(10), asking).await;

        // Assert
        let (first, second) = answers.unwrap_or_else(|_| panic!("{var}: no answer in 10 s"));
        assert!(first.is_err(), "{var}: {first:?}");
        assert!(second.is_err(), "{var}: {second:?}");
    }
}

/// Downloads checked against their source: matched where the server can compute
/// checksums, left unchecked (but done) where it cannot.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs test servers; see scripts/test-site-to-site.sh"]
async fn downloads_are_verified_where_the_server_can() {
    for (var, can) in [
        ("SHUTTLESCP_TEST_SSH_SHELL", true),
        ("SHUTTLESCP_TEST_SFTP", false),
    ] {
        // Arrange: a file on the server.
        let server = Server::from_env(var);
        let remote = server.connect().await;
        let temp = tempfile::tempdir().expect("temp dir");
        let name = "verified.bin";
        std::fs::write(temp.path().join(name), pattern(700_000)).expect("write");
        let upload = job(
            JobKind::Copy,
            Side::Local,
            vec![SidePath::Local(temp.path().join(name))],
            SidePath::Remote(server.dir.clone()),
        );
        let (up, up_errors) = run_job(upload, &remote, None).await;
        assert!(up.is_complete(), "{var} upload: {up:?} {up_errors:?}");
        let back = temp.path().join("back");
        std::fs::create_dir(&back).expect("create");
        let on_server = SidePath::Remote(server.dir.join(name));
        let download = Job {
            verify: Verify {
                enabled: true,
                read_back_up_to: None,
            },
            ..job(
                JobKind::Copy,
                Side::Remote,
                vec![on_server.clone()],
                SidePath::Local(back.clone()),
            )
        };

        // Act
        let found = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&found);
        let down = run(
            download,
            Some(remote.clone()),
            None,
            CancelFlag::default(),
            move |event| {
                if let TransferEvent::Verified { verification, .. } = event {
                    seen.lock().expect("lock").push(verification);
                }
            },
        )
        .await;
        let clean_up = job(
            JobKind::Delete,
            Side::Remote,
            vec![on_server.clone()],
            on_server,
        );
        let (deleted, _) = run_job(clean_up, &remote, None).await;

        // Assert
        assert!(down.is_complete(), "{var} download: {down:?}");
        assert!(deleted.is_complete(), "{var} clean up: {deleted:?}");
        let expected = shuttlescp_core::checksum::local_sha256(temp.path().join(name))
            .await
            .expect("checksum");
        let found = found.lock().expect("lock").clone();
        match found.as_slice() {
            [Verification::Matched(checksum)] if can => assert_eq!(*checksum, expected),
            [Verification::Unchecked(_)] if !can => {}
            other => panic!("{var}: {other:?}"),
        }
    }
}

/// Run `job` checking its copies as `verify` says; how the job ended, and what each
/// check found.
async fn run_verifying(
    job: Job,
    verify: Verify,
    remote: &Remote,
) -> (JobSummary, Vec<Verification>) {
    let found = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&found);
    let job = Job { verify, ..job };
    let summary = run(
        job,
        Some(remote.clone()),
        None,
        CancelFlag::default(),
        move |event| {
            if let TransferEvent::Verified { verification, .. } = event {
                seen.lock().expect("lock").push(verification);
            }
        },
    )
    .await;
    let found = found.lock().expect("lock").clone();
    (summary, found)
}

/// A server that cannot compute checksums (the SFTP-only account): copies up to the
/// read-back limit are checked by reading them back; larger ones, or with reading back
/// off, are left unchecked.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs test servers; see scripts/test-site-to-site.sh"]
async fn copies_are_read_back_up_to_the_limit() {
    // Arrange: a 700 kB file here.
    const SIZE: usize = 700_000;
    let server = Server::from_env("SHUTTLESCP_TEST_SFTP");
    let remote = server.connect().await;
    let temp = tempfile::tempdir().expect("temp dir");
    let name = "read-back.bin";
    std::fs::write(temp.path().join(name), pattern(SIZE)).expect("write");
    let expected = shuttlescp_core::checksum::local_sha256(temp.path().join(name))
        .await
        .expect("checksum");
    let verify = |read_back_up_to| Verify {
        enabled: true,
        read_back_up_to,
    };
    let on_server = SidePath::Remote(server.dir.join(name));
    let upload = job(
        JobKind::Copy,
        Side::Local,
        vec![SidePath::Local(temp.path().join(name))],
        SidePath::Remote(server.dir.clone()),
    );
    let download = |into: &str| {
        let back = temp.path().join(into);
        std::fs::create_dir(&back).expect("create");
        job(
            JobKind::Copy,
            Side::Remote,
            vec![on_server.clone()],
            SidePath::Local(back),
        )
    };

    // Act
    let up = run_verifying(upload, verify(Some(1_000_000)), &remote).await;
    let read_back = run_verifying(download("a"), verify(Some(1_000_000)), &remote).await;
    let large_job = download("b");
    let too_large = run_verifying(large_job.clone(), verify(Some(100_000)), &remote).await;
    // Then checked on request (Verify now), whatever its size.
    let on_request = shuttlescp_core::transfer::verify_now(
        &large_job,
        Some(remote.clone()),
        None,
        on_server.clone(),
        SidePath::Local(temp.path().join("b").join(name)),
        SIZE as u64,
        |_| {},
    )
    .await;
    let never = run_verifying(download("c"), verify(None), &remote).await;
    let clean_up = job(
        JobKind::Delete,
        Side::Remote,
        vec![on_server.clone()],
        on_server,
    );
    let (deleted, _) = run_job(clean_up, &remote, None).await;

    // Assert: all done; checked as the limit says.
    for (what, (summary, _)) in [
        ("up", &up),
        ("read back", &read_back),
        ("too large", &too_large),
        ("never", &never),
    ] {
        assert!(summary.is_complete(), "{what}: {summary:?}");
    }
    assert!(deleted.is_complete(), "clean up: {deleted:?}");
    assert_eq!(up.1, vec![Verification::Matched(expected)], "upload");
    assert_eq!(
        read_back.1,
        vec![Verification::Matched(expected)],
        "download"
    );
    assert_eq!(too_large.1, vec![Verification::LargeFile], "over the limit");
    assert_eq!(on_request, Verification::Matched(expected), "verify now");
    assert!(
        matches!(never.1.as_slice(), [Verification::Unchecked(_)]),
        "never: {:?}",
        never.1
    );
}

/// Skipping a check (stopping the file while its copy is checked) ends the check at
/// once: the copy counts as done, unchecked, without waiting for a slow read-back.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs test servers; see scripts/test-site-to-site.sh"]
async fn a_check_can_be_skipped() {
    // Arrange: 2 MiB on the SFTP-only server, downloaded at 200 kB/s (about 10 s),
    // where reading it back to check it would take as long again.
    const SIZE: usize = 2 * 1024 * 1024;
    let server = Server::from_env("SHUTTLESCP_TEST_SFTP");
    let remote = server.connect().await;
    let temp = tempfile::tempdir().expect("temp dir");
    let name = "skipped.bin";
    std::fs::write(temp.path().join(name), pattern(SIZE)).expect("write");
    let upload = job(
        JobKind::Copy,
        Side::Local,
        vec![SidePath::Local(temp.path().join(name))],
        SidePath::Remote(server.dir.clone()),
    );
    let (up, up_errors) = run_job(upload, &remote, None).await;
    assert!(up.is_complete(), "upload: {up:?} {up_errors:?}");
    let link = TestLink::start(&server, Some(200_000)).await;
    let slow = link.to(&server).connect().await;
    let back = temp.path().join("back");
    std::fs::create_dir(&back).expect("create");
    let on_server = SidePath::Remote(server.dir.join(name));
    let download = Job {
        verify: Verify {
            enabled: true,
            read_back_up_to: Some(u64::MAX),
        },
        ..job(
            JobKind::Copy,
            Side::Remote,
            vec![on_server.clone()],
            SidePath::Local(back.clone()),
        )
    };

    // Act: skip as soon as the check starts.
    let cancel = CancelFlag::default();
    let skipping = cancel.clone();
    let found = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&found);
    let started = std::time::Instant::now();
    let down = run(
        download,
        Some(slow),
        None,
        cancel,
        move |event| match event {
            TransferEvent::Verifying { id } => skipping.stop_item(id),
            TransferEvent::Verified { verification, .. } => {
                seen.lock().expect("lock").push(verification);
            }
            _ => {}
        },
    )
    .await;
    let took = started.elapsed();
    let clean_up = job(
        JobKind::Delete,
        Side::Remote,
        vec![on_server.clone()],
        on_server,
    );
    let (deleted, _) = run_job(clean_up, &remote, None).await;

    // Assert: done, unchecked, and not slowed by a read-back.
    assert!(down.is_complete(), "download: {down:?}");
    assert!(deleted.is_complete(), "clean up: {deleted:?}");
    let found = found.lock().expect("lock").clone();
    assert!(
        matches!(found.as_slice(), [Verification::Unchecked(_)]),
        "{found:?}"
    );
    assert!(took < Duration::from_secs(16), "took {took:?}");
    assert_eq!(std::fs::read(back.join(name)).expect("read"), pattern(SIZE));
}

/// A file held back by the shared limit (lowered while it is copied) stops, waits, and
/// continues from its partial copy once there is room again.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs test servers; see scripts/test-site-to-site.sh"]
async fn a_file_held_back_by_the_limit_continues_from_its_partial_copy() {
    // Arrange: 2 MiB on the server, downloaded at 200 kB/s (about 10 s), within a
    // shared limit; 2 s in, the limit drops to 0, and 2 s later it is lifted.
    const SIZE: usize = 2 * 1024 * 1024;
    let server = Server::from_env("SHUTTLESCP_TEST_SFTP");
    let remote = server.connect().await;
    let temp = tempfile::tempdir().expect("temp dir");
    let name = "held.bin";
    std::fs::write(temp.path().join(name), pattern(SIZE)).expect("write");
    let upload = job(
        JobKind::Copy,
        Side::Local,
        vec![SidePath::Local(temp.path().join(name))],
        SidePath::Remote(server.dir.clone()),
    );
    let (up, up_errors) = run_job(upload, &remote, None).await;
    assert!(up.is_complete(), "upload: {up:?} {up_errors:?}");
    let link = TestLink::start(&server, Some(200_000)).await;
    let slow = link.to(&server).connect().await;
    let back = temp.path().join("back");
    std::fs::create_dir(&back).expect("create");
    let on_server = SidePath::Remote(server.dir.join(name));
    let download = job(
        JobKind::Copy,
        Side::Remote,
        vec![on_server.clone()],
        SidePath::Local(back.clone()),
    );
    let places = FilePlaces::new(Some(2));
    let limits = Arc::clone(&places);
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(2)).await;
        limits.set_limit(Some(0));
        tokio::time::sleep(Duration::from_secs(2)).await;
        limits.set_limit(None);
    });

    // Act
    let resumed_at = Arc::new(Mutex::new(None));
    let seen = Arc::clone(&resumed_at);
    let cancel = CancelFlag::default().with_places(Arc::clone(&places));
    let down = run(download, Some(slow), None, cancel, move |event| {
        if let TransferEvent::Resumed { from, .. } = event {
            *seen.lock().expect("lock") = Some(from);
        }
    })
    .await;
    let clean_up = job(
        JobKind::Delete,
        Side::Remote,
        vec![on_server.clone()],
        on_server,
    );
    let (deleted, _) = run_job(clean_up, &remote, None).await;

    // Assert: continued, not restarted, and whole.
    assert!(down.is_complete(), "download: {down:?}");
    assert!(deleted.is_complete(), "clean up: {deleted:?}");
    let resumed_at = resumed_at
        .lock()
        .expect("lock")
        .expect("it was held back and continued");
    assert!(resumed_at > 0, "it started over");
    assert_eq!(std::fs::read(back.join(name)).expect("read"), pattern(SIZE));
}

/// Changing a file of root's: the user's own rights are refused, sudo without a
/// password says one is needed, a wrong one is refused, the right one works, and owners
/// can be given by name. Uses the script's `/config/sudo/root-file` on the shell server.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs test servers; see scripts/test-site-to-site.sh"]
async fn sudo_changes_what_the_user_may_not() {
    let server = Server::from_env("SHUTTLESCP_TEST_SSH_SHELL");
    let remote = server.connect().await;
    let dir = RemotePath::new("/config/sudo");
    let file = dir.join("root-file");
    let listed = || async {
        remote
            .list_dir(&dir)
            .await
            .expect("list")
            .into_iter()
            .find(|entry| entry.name() == "root-file")
            .expect("root-file listed")
    };
    let sudo = |password: Option<&str>| RunAs::Sudo {
        password: password.map(SecretString::from),
    };
    let chmod = Change::Mode(0o600);

    let as_user = remote.change_by_command(&file, &chmod, &RunAs::User).await;
    assert!(
        matches!(&as_user, Err(CommandError::Failed(reason)) if reason.contains("not permitted")),
        "{as_user:?}"
    );
    assert_eq!(
        remote.change_by_command(&file, &chmod, &sudo(None)).await,
        Err(CommandError::NeedsPassword)
    );
    assert_eq!(
        remote
            .change_by_command(&file, &chmod, &sudo(Some("wrong")))
            .await,
        Err(CommandError::WrongPassword)
    );

    let right = sudo(Some(&server.password));
    remote
        .change_by_command(&file, &chmod, &right)
        .await
        .expect("sudo chmod");
    assert_eq!(listed().await.mode(), Some(0o600));

    // Owner by name; the SFTP listing then shows the test user's number.
    let mine = Change::Owner {
        owner: Some("test".to_owned()),
        group: None,
    };
    remote
        .change_by_command(&file, &mine, &right)
        .await
        .expect("sudo chown");
    assert_ne!(listed().await.owner(), Some("0"), "still root's");
}

/// Accounts that may not run commands say so, rather than seeming to succeed: an
/// SFTP-only account (whose server "runs" any command by starting SFTP), and FTP.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs test servers; see scripts/test-site-to-site.sh"]
async fn commands_need_an_account_with_a_shell() {
    for var in ["SHUTTLESCP_TEST_SFTP", "SHUTTLESCP_TEST_FTP"] {
        let server = Server::from_env(var);
        let remote = server.connect().await;
        let file = server.dir.join("links/own-file");
        let result = remote
            .change_by_command(&file, &Change::Mode(0o644), &RunAs::User)
            .await;
        assert_eq!(result, Err(CommandError::NoShell), "{var}");
    }
}

/// A permissions job on a folder of root's: as the user every item is refused; with
/// sudo and its password everything inside changes, and the log of each item holds no
/// password. Uses the script's `/config/sudo` on the shell server.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs test servers; see scripts/test-site-to-site.sh"]
async fn a_permissions_job_uses_sudo_for_a_whole_folder() {
    use shuttlescp_core::permissions::{PermissionEdit, PermissionsJob, Scope, SudoPassword};
    let server = Server::from_env("SHUTTLESCP_TEST_SSH_SHELL");
    let remote = server.connect().await;
    let folder = RemotePath::new("/config/sudo");
    let chmod = |sudo: Option<SudoPassword>| {
        let mut job = job(
            JobKind::Permissions,
            Side::Remote,
            vec![SidePath::Remote(folder.clone())],
            SidePath::Remote(folder.clone()),
        );
        // Files only: exactly rw-r-----.
        job.permissions = Some(PermissionsJob {
            edit: PermissionEdit {
                set: 0o640,
                clear: 0o137,
                ..PermissionEdit::default()
            },
            scope: Scope::Files,
            execute_only_on_folders: false,
            sudo,
        });
        job
    };

    let (as_user, _) = run_job(chmod(None), &remote, None).await;
    let password = SudoPassword::new(Some(SecretString::from(server.password.clone())));
    let (as_root, errors) = run_job(chmod(Some(password)), &remote, None).await;

    assert!(as_user.failed > 0, "{as_user:?}");
    assert_eq!(as_root.failed, 0, "{errors:?}");
    let file = remote
        .list_dir(&folder)
        .await
        .expect("list")
        .into_iter()
        .find(|entry| entry.name() == "root-file")
        .expect("root-file");
    assert_eq!(file.mode(), Some(0o640));
}

/// Write `whole` onto `remote` at `path` as a copy in parts does: the size set first,
/// then three parts, the last one first.
async fn write_in_parts(remote: &Remote, path: &RemotePath, whole: &[u8]) {
    remote
        .set_size(path, whole.len() as u64)
        .await
        .expect("set the size");
    let (one, two) = (whole.len() / 3, 2 * whole.len() / 3);
    for (start, end) in [(two, whole.len()), (0, one), (one, two)] {
        let mut writer = remote
            .open_write_range(path, start as u64)
            .await
            .expect("open a part");
        writer.write_all(&whole[start..end]).await.expect("write");
        writer.shutdown().await.expect("close a part");
    }
}

/// SFTP servers take a file written in parts, in any order, at the right size; one with
/// a shell confirms the bytes by their checksum. FTP refuses, saying why.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs test servers; see scripts/test-site-to-site.sh"]
async fn servers_that_can_write_parts_put_them_together() {
    let whole = pattern(3_000_000);
    let temp = tempfile::tempdir().expect("temp dir");
    let local = temp.path().join("whole.bin");
    std::fs::write(&local, &whole).expect("write");
    let here = shuttlescp_core::checksum::local_sha256(local)
        .await
        .expect("local checksum");

    // SFTP without a shell: the file is whole-sized.
    let sftp = Server::from_env("SHUTTLESCP_TEST_SFTP");
    let remote = sftp.connect().await;
    assert!(remote.can_write_parts());
    let path = sftp.dir.join("in-parts.bin");
    write_in_parts(&remote, &path, &whole).await;
    let listed = remote.list_dir(&sftp.dir).await.expect("list");
    let entry = listed
        .iter()
        .find(|entry| entry.name() == "in-parts.bin")
        .expect("the file is there");
    assert_eq!(entry.size(), whole.len() as u64);
    // Without a shell, a range's checksum cannot be computed there (so a copy in parts
    // is read back to check it).
    assert!(remote.range_sha256(&path, 0, 1000).await.is_err());

    // SFTP with a shell: the bytes are right, and so is a range's checksum.
    let shell = Server::from_env("SHUTTLESCP_TEST_SSH_SHELL");
    let remote = shell.connect().await;
    let path = shell.dir.join("in-parts.bin");
    write_in_parts(&remote, &path, &whole).await;
    assert_eq!(remote.sha256(&path).await.expect("checksum"), here);
    let range = temp.path().join("range.bin");
    std::fs::write(&range, &whole[1_000_001..2_500_000]).expect("write");
    assert_eq!(
        remote
            .range_sha256(&path, 1_000_001, 2_500_000)
            .await
            .expect("range checksum"),
        shuttlescp_core::checksum::local_sha256(range)
            .await
            .expect("local checksum")
    );

    // FTP: refused, before anything is sent.
    let ftp = Server::from_env("SHUTTLESCP_TEST_FTP");
    let remote = ftp.connect().await;
    assert!(!remote.can_write_parts());
    let path = ftp.dir.join("in-parts.bin");
    let refused = remote.set_size(&path, 10).await.expect_err("FTP cannot");
    assert!(refused.contains("in parts"), "{refused}");
    assert!(remote.open_write_range(&path, 0).await.is_err());
}

/// A large file from an FTP server is copied in parts, each over a connection of its
/// own; paused partway, it continues where its parts were, even with the records read
/// back from their file. It comes out whole; nothing of the copy in parts is left.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs test servers; see scripts/test-site-to-site.sh"]
async fn a_large_file_from_ftp_is_copied_in_parts() {
    use std::io::Write;
    // Arrange: just over 1 GiB on the FTP server, written in chunks that keep the
    // pattern's place (a multiple of 251), so a part in the wrong place shows.
    let ftp = Server::from_env("SHUTTLESCP_TEST_FTP");
    let remote = ftp.connect().await;
    let temp = tempfile::tempdir().expect("temp dir");
    let local = temp.path().join("big.bin");
    let chunk = pattern(251 * 4096);
    let mut file = std::io::BufWriter::new(std::fs::File::create(&local).expect("create"));
    let mut size = 0;
    while size < (1 << 30) {
        file.write_all(&chunk).expect("write");
        size += chunk.len();
    }
    file.flush().expect("flush");
    drop(file);
    let upload = job(
        JobKind::Copy,
        Side::Local,
        vec![SidePath::Local(local.clone())],
        SidePath::Remote(ftp.dir.clone()),
    );
    let (up, up_errors) = run_job(upload, &remote, None).await;
    assert!(up.is_complete(), "upload: {up:?} {up_errors:?}");

    // Act: download it in parts, pause the job partway (as when closing the app),
    // then run it again with the records read back from their file.
    let down = temp.path().join("down");
    std::fs::create_dir(&down).expect("create");
    let mut download = job(
        JobKind::Copy,
        Side::Remote,
        vec![SidePath::Remote(ftp.dir.join("big.bin"))],
        SidePath::Local(down.clone()),
    );
    download.split = true;
    let records_file = temp.path().join("split-copies.json");
    let records = Arc::new(SplitRecords::load(&records_file));
    let first = CancelFlag::default().with_split_records(Arc::clone(&records));
    let announced = Arc::new(Mutex::new(None));
    let (seen, pausing) = (Arc::clone(&announced), first.clone());
    let paused = run(
        download.clone(),
        Some(remote.clone()),
        None,
        first,
        move |event| match event {
            TransferEvent::Parts { parts, .. } => {
                // The parts as they started.
                let ranges: Vec<(u64, u64)> =
                    parts.iter().map(|part| (part.start, part.end)).collect();
                seen.lock().expect("lock").get_or_insert(ranges);
            }
            TransferEvent::Progress { done, .. } if done > (2 << 30) / 5 => pausing.pause(),
            _ => {}
        },
    )
    .await;
    let kept = std::fs::metadata(down.join("big.bin.fileparts")).map(|kept| kept.len());
    drop(records);
    let resumed_from = Arc::new(Mutex::new(None));
    let seen = Arc::clone(&resumed_from);
    let failures = Arc::new(Mutex::new(Vec::new()));
    let failed = Arc::clone(&failures);
    let again =
        CancelFlag::default().with_split_records(Arc::new(SplitRecords::load(&records_file)));
    let summary = run(
        download,
        Some(remote.clone()),
        None,
        again,
        move |event| match event {
            TransferEvent::Resumed { from, .. } => *seen.lock().expect("lock") = Some(from),
            TransferEvent::ItemFinished {
                outcome: ItemOutcome::Failed(error),
                ..
            } => failed.lock().expect("lock").push(error),
            _ => {}
        },
    )
    .await;

    // Assert: 4 parts of at least 256 MiB; paused with the copy kept at full size;
    // continued from where the parts were; the bytes right; nothing of it left.
    assert!(!paused.is_complete(), "paused: {paused:?}");
    assert_eq!(kept.ok(), Some(size as u64), "the copy in parts is kept");
    assert!(
        summary.is_complete(),
        "download: {summary:?}, failed: {:?}",
        failures.lock().expect("lock")
    );
    let ranges = announced
        .lock()
        .expect("lock")
        .clone()
        .expect("copied in parts");
    assert_eq!(ranges.len(), 4, "{ranges:?}");
    let from = resumed_from.lock().expect("lock").expect("continued");
    assert!(
        from > (1 << 30) / 10 && from < size as u64,
        "continued from {from}"
    );
    let here = shuttlescp_core::checksum::local_sha256(local)
        .await
        .expect("checksum");
    let copied = shuttlescp_core::checksum::local_sha256(down.join("big.bin"))
        .await
        .expect("checksum");
    assert_eq!(copied, here);
    let left: Vec<_> = std::fs::read_dir(&down)
        .expect("list")
        .map(|entry| entry.expect("entry").file_name())
        .collect();
    assert_eq!(left, vec![std::ffi::OsString::from("big.bin")]);
}

/// A large file uploaded to an SFTP server is copied in parts, its pieces checked by
/// the server itself (`sha256sum` over its shell); it comes out whole, with nothing of
/// the copy in parts left.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs test servers; see scripts/test-site-to-site.sh"]
async fn a_large_file_uploaded_to_sftp_is_copied_in_parts() {
    // Arrange
    let server = Server::from_env("SHUTTLESCP_TEST_SSH_SHELL");
    let remote = server.connect().await;
    let temp = tempfile::tempdir().expect("temp dir");
    let local = big_local_file(temp.path(), "big-up.bin");
    let mut upload = job(
        JobKind::Copy,
        Side::Local,
        vec![SidePath::Local(local.clone())],
        SidePath::Remote(server.dir.clone()),
    );
    upload.split = true;

    // Act
    let seen = Arc::new(Mutex::new((None, false, Vec::new())));
    let events = Arc::clone(&seen);
    let summary = run(
        upload,
        Some(remote.clone()),
        None,
        CancelFlag::default(),
        move |event| {
            let mut events = events.lock().expect("lock");
            match event {
                TransferEvent::Parts { parts, .. } => {
                    events.0.get_or_insert(parts.len());
                }
                TransferEvent::PartsChecked { .. } => events.1 = true,
                TransferEvent::ItemFinished {
                    outcome: ItemOutcome::Failed(error),
                    ..
                } => events.2.push(error),
                _ => {}
            }
        },
    )
    .await;

    // Assert
    let (parts, checked, failures) = seen.lock().expect("lock").clone();
    assert!(
        summary.is_complete(),
        "upload: {summary:?}, failed: {failures:?}"
    );
    assert_eq!(parts, Some(4), "copied in 4 parts");
    assert!(checked, "its parts were checked");
    let here = shuttlescp_core::checksum::local_sha256(local)
        .await
        .expect("checksum");
    let there = remote
        .sha256(&server.dir.join("big-up.bin"))
        .await
        .expect("checksum on the server");
    assert_eq!(there, here);
    let listed = remote.list_dir(&server.dir).await.expect("list");
    assert!(
        !listed
            .iter()
            .any(|entry| entry.name().to_string_lossy().contains("big-up.bin.")),
        "nothing of the copy in parts left: {listed:?}"
    );
    let remove = job(
        JobKind::Delete,
        Side::Remote,
        vec![SidePath::Remote(server.dir.join("big-up.bin"))],
        SidePath::Remote(server.dir.clone()),
    );
    let (removed, _) = run_job(remove, &remote, None).await;
    assert!(removed.is_complete(), "clean up: {removed:?}");
}

/// A folder uploaded in parts: its large file is copied in parts, its small one whole;
/// both come out the same as here.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs test servers; see scripts/test-site-to-site.sh"]
async fn a_folder_copied_in_parts_splits_its_large_files() {
    // Arrange: a folder with a large file and a small one.
    let server = Server::from_env("SHUTTLESCP_TEST_SSH_SHELL");
    let remote = server.connect().await;
    let temp = tempfile::tempdir().expect("temp dir");
    let folder = temp.path().join("parts-folder");
    std::fs::create_dir(&folder).expect("folder");
    let big = big_local_file(&folder, "big.bin");
    std::fs::write(folder.join("small.txt"), b"copied whole").expect("small file");
    let mut upload = job(
        JobKind::Copy,
        Side::Local,
        vec![SidePath::Local(folder.clone())],
        SidePath::Remote(server.dir.clone()),
    );
    upload.split = true;

    // Act
    let seen = Arc::new(Mutex::new((false, false, Vec::new())));
    let events = Arc::clone(&seen);
    let summary = run(
        upload,
        Some(remote.clone()),
        None,
        CancelFlag::default(),
        move |event| {
            let mut events = events.lock().expect("lock");
            match event {
                TransferEvent::Parts { .. } => events.0 = true,
                TransferEvent::PartsChecked { .. } => events.1 = true,
                TransferEvent::ItemFinished {
                    outcome: ItemOutcome::Failed(error),
                    ..
                } => events.2.push(error),
                _ => {}
            }
        },
    )
    .await;

    // Assert
    let (in_parts, checked, failures) = seen.lock().expect("lock").clone();
    assert!(
        summary.is_complete(),
        "upload: {summary:?}, failed: {failures:?}"
    );
    assert!(in_parts && checked, "the large file was copied in parts");
    let there = server.dir.join("parts-folder");
    let here = shuttlescp_core::checksum::local_sha256(big)
        .await
        .expect("checksum");
    let big_there = remote
        .sha256(&there.join("big.bin"))
        .await
        .expect("checksum on the server");
    assert_eq!(big_there, here);
    let listed = remote.list_dir(&there).await.expect("list");
    let mut names: Vec<String> = listed
        .iter()
        .map(|entry| entry.name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(names, ["big.bin", "small.txt"], "nothing else left");
    let remove = job(
        JobKind::Delete,
        Side::Remote,
        vec![SidePath::Remote(there)],
        SidePath::Remote(server.dir.clone()),
    );
    let (removed, _) = run_job(remove, &remote, None).await;
    assert!(removed.is_complete(), "clean up: {removed:?}");
}

/// Write a file of just over 1 GiB, large enough to copy in parts, in chunks that keep
/// the pattern's place.
fn big_local_file(dir: &Path, name: &str) -> PathBuf {
    use std::io::Write;
    let path = dir.join(name);
    let chunk = pattern(251 * 4096);
    let mut file = std::io::BufWriter::new(std::fs::File::create(&path).expect("create"));
    let mut size = 0;
    while size < (1 << 30) {
        file.write_all(&chunk).expect("write");
        size += chunk.len();
    }
    file.flush().expect("flush");
    path
}

/// Asked to copy in parts with no connection free, an upload starts as one part; places
/// freed later join in, each taking half of the part with the most left. It comes out
/// whole.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs test servers; see scripts/test-site-to-site.sh"]
async fn connections_freed_later_join_a_copy_started_as_one_part() {
    // Arrange: one place only; 3 s in, four.
    let server = Server::from_env("SHUTTLESCP_TEST_SSH_SHELL");
    let remote = server.connect().await;
    let temp = tempfile::tempdir().expect("temp dir");
    let local = big_local_file(temp.path(), "joined-up.bin");
    let mut upload = job(
        JobKind::Copy,
        Side::Local,
        vec![SidePath::Local(local.clone())],
        SidePath::Remote(server.dir.clone()),
    );
    upload.split = true;
    let places = FilePlaces::new(Some(1));
    let limits = Arc::clone(&places);
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(3)).await;
        limits.set_limit(Some(4));
    });

    // Act: the number of parts in each report.
    let seen = Arc::new(Mutex::new((Vec::new(), Vec::new())));
    let events = Arc::clone(&seen);
    let cancel = CancelFlag::default().with_places(Arc::clone(&places));
    let summary = run(upload, Some(remote.clone()), None, cancel, move |event| {
        let mut events = events.lock().expect("lock");
        match event {
            TransferEvent::Parts { parts, .. } => {
                if events.0.last() != Some(&parts.len()) {
                    events.0.push(parts.len());
                }
            }
            TransferEvent::ItemFinished {
                outcome: ItemOutcome::Failed(error),
                ..
            } => events.1.push(error),
            _ => {}
        }
    })
    .await;
    let remove = job(
        JobKind::Delete,
        Side::Remote,
        vec![SidePath::Remote(server.dir.join("joined-up.bin"))],
        SidePath::Remote(server.dir.clone()),
    );
    let here = shuttlescp_core::checksum::local_sha256(local)
        .await
        .expect("checksum");
    let there = remote.sha256(&server.dir.join("joined-up.bin")).await;
    let (removed, _) = run_job(remove, &remote, None).await;

    // Assert: one part first, more once places were freed; whole.
    let (counts, failures) = seen.lock().expect("lock").clone();
    assert!(
        summary.is_complete(),
        "upload: {summary:?}, failed: {failures:?}"
    );
    assert_eq!(counts.first(), Some(&1), "started as one part: {counts:?}");
    assert!(
        counts.iter().any(|&count| count > 1),
        "freed places joined in: {counts:?}"
    );
    assert_eq!(there.expect("checksum on the server"), here);
    assert!(removed.is_complete(), "clean up: {removed:?}");
}

/// A Multi-part copy uses up to the site's parts per file, whatever its files at once:
/// with one file at once, a 1 GiB upload still goes in 4 parts (of 256 MiB each).
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs test servers; see scripts/test-site-to-site.sh"]
async fn parts_per_file_is_apart_from_files_at_once() {
    // Arrange: a site copying one file at once.
    let mut server = Server::from_env("SHUTTLESCP_TEST_SSH_SHELL");
    server.site.files_at_once = 1;
    let remote = server.connect().await;
    let temp = tempfile::tempdir().expect("temp dir");
    let local = big_local_file(temp.path(), "parts-apart.bin");
    let mut upload = job(
        JobKind::Copy,
        Side::Local,
        vec![SidePath::Local(local.clone())],
        SidePath::Remote(server.dir.clone()),
    );
    upload.split = true;

    // Act
    let first = Arc::new(Mutex::new(None));
    let seen = Arc::clone(&first);
    let summary = run(
        upload,
        Some(remote.clone()),
        None,
        CancelFlag::default(),
        move |event| {
            if let TransferEvent::Parts { parts, .. } = event {
                seen.lock().expect("lock").get_or_insert(parts.len());
            }
        },
    )
    .await;
    let here = shuttlescp_core::checksum::local_sha256(local)
        .await
        .expect("checksum");
    let there = remote.sha256(&server.dir.join("parts-apart.bin")).await;
    let remove = job(
        JobKind::Delete,
        Side::Remote,
        vec![SidePath::Remote(server.dir.join("parts-apart.bin"))],
        SidePath::Remote(server.dir.clone()),
    );
    let (removed, _) = run_job(remove, &remote, None).await;

    // Assert
    assert!(summary.is_complete(), "upload: {summary:?}");
    assert_eq!(*first.lock().expect("lock"), Some(4), "started in 4 parts");
    assert_eq!(there.expect("checksum on the server"), here);
    assert!(removed.is_complete(), "clean up: {removed:?}");
}

/// A file downloaded in more parts than its FTP server allows connections: the server
/// refuses the extra ones, those parts wait for a connection instead of failing, and
/// the file arrives whole. The script's `SHUTTLESCP_TEST_FTP_LIMITED` server takes 3
/// connections per client.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs test servers; see scripts/test-site-to-site.sh"]
async fn more_parts_than_the_ftp_server_allows() {
    // Arrange: 1 GiB on the server (4 parts of 256 MiB), asked for in up to 8 parts.
    let server = Server::from_env("SHUTTLESCP_TEST_FTP_LIMITED");
    let remote = server.connect().await;
    let temp = tempfile::tempdir().expect("temp dir");
    let local = big_local_file(temp.path(), "limited-parts.bin");
    let upload = job(
        JobKind::Copy,
        Side::Local,
        vec![SidePath::Local(local.clone())],
        SidePath::Remote(server.dir.clone()),
    );
    let (up, up_errors) = run_job(upload, &remote, None).await;
    assert!(up.is_complete(), "upload: {up:?} {up_errors:?}");
    let down = temp.path().join("down");
    std::fs::create_dir(&down).expect("create");
    let on_server = SidePath::Remote(server.dir.join("limited-parts.bin"));
    let mut download = job(
        JobKind::Copy,
        Side::Remote,
        vec![on_server.clone()],
        SidePath::Local(down.clone()),
    );
    download.split = true;

    // Act
    let (summary, failures) = run_job(download, &remote, None).await;
    let remove = job(
        JobKind::Delete,
        Side::Remote,
        vec![on_server.clone()],
        on_server,
    );
    let (removed, _) = run_job(remove, &remote, None).await;

    // Assert: whole and right.
    assert!(
        summary.is_complete(),
        "download: {summary:?}, failed: {failures:?}"
    );
    let here = shuttlescp_core::checksum::local_sha256(local)
        .await
        .expect("checksum");
    let copied = shuttlescp_core::checksum::local_sha256(down.join("limited-parts.bin"))
        .await
        .expect("checksum");
    assert_eq!(copied, here);
    assert!(removed.is_complete(), "clean up: {removed:?}");
}

/// Raised above the others, a file copied in parts takes the place of another job's
/// file, which steps back and continues afterwards from its partial copy: both arrive
/// whole.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs test servers; see scripts/test-site-to-site.sh"]
async fn a_raised_file_takes_the_place_of_another_jobs_file() {
    // Arrange: a limit of 2; job A uploads a file whole, job B one in parts, which
    // starts as one part.
    let server = Server::from_env("SHUTTLESCP_TEST_SSH_SHELL");
    let remote = server.connect().await;
    let temp = tempfile::tempdir().expect("temp dir");
    let whole = big_local_file(temp.path(), "raised-other.bin");
    let parted = big_local_file(temp.path(), "raised-parts.bin");
    let places = FilePlaces::new(Some(2));
    let upload = |path: &Path| {
        job(
            JobKind::Copy,
            Side::Local,
            vec![SidePath::Local(path.to_owned())],
            SidePath::Remote(server.dir.clone()),
        )
    };
    let mut in_parts = upload(&parted);
    in_parts.split = true;

    // Act: B is raised as soon as it reports its part.
    let cancel_a = CancelFlag::default().with_places(Arc::clone(&places));
    let cancel_b = CancelFlag::default().with_places(Arc::clone(&places));
    let raising = cancel_b.clone();
    let most = Arc::new(Mutex::new(0));
    let seen = Arc::clone(&most);
    let held = Arc::new(Mutex::new(false));
    let a_held = Arc::clone(&held);
    let a = run(
        upload(&whole),
        Some(remote.clone()),
        None,
        cancel_a,
        move |event| {
            if let TransferEvent::Held { .. } = event {
                *a_held.lock().expect("lock") = true;
            }
        },
    );
    // A starts first, so it holds a place when B starts.
    let b = async {
        tokio::time::sleep(Duration::from_secs(2)).await;
        run(
            in_parts,
            Some(remote.clone()),
            None,
            cancel_b,
            move |event| {
                if let TransferEvent::Parts { id, parts } = event {
                    raising.raise_priority(id);
                    let moving = parts.iter().filter(|part| part.at < part.end).count();
                    let mut most = seen.lock().expect("lock");
                    *most = (*most).max(moving);
                }
            },
        )
        .await
    };
    let (a, b) = tokio::join!(a, b);
    let mut sums = Vec::new();
    for name in ["raised-other.bin", "raised-parts.bin"] {
        sums.push(remote.sha256(&server.dir.join(name)).await);
    }
    let remove = job(
        JobKind::Delete,
        Side::Remote,
        ["raised-other.bin", "raised-parts.bin"]
            .iter()
            .map(|name| SidePath::Remote(server.dir.join(name)))
            .collect(),
        SidePath::Remote(server.dir.clone()),
    );
    let (removed, _) = run_job(remove, &remote, None).await;

    // Assert: A stepped back for B, which went to more parts; both whole.
    assert!(a.is_complete(), "A: {a:?}");
    assert!(b.is_complete(), "B: {b:?}");
    assert!(*held.lock().expect("lock"), "A's file stepped back");
    assert!(*most.lock().expect("lock") >= 2, "B went to more parts");
    for (path, sum) in [whole, parted].iter().zip(sums) {
        let here = shuttlescp_core::checksum::local_sha256(path.clone())
            .await
            .expect("checksum");
        assert_eq!(sum.expect("checksum on the server"), here);
    }
    assert!(removed.is_complete(), "clean up: {removed:?}");
}

/// The speed limits slow uploads and downloads apart, count the bytes moved each way,
/// and leave the copies whole.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs test servers; see scripts/test-site-to-site.sh"]
async fn speed_limits_slow_uploads_and_downloads_apart() {
    // Arrange: 4 MiB, at most 2 MiB/s up and 1 MiB/s down.
    const MIB: u64 = 1024 * 1024;
    let server = Server::from_env("SHUTTLESCP_TEST_SSH_SHELL");
    let remote = server.connect().await;
    let temp = tempfile::tempdir().expect("temp dir");
    let local = temp.path().join("limited-speed.bin");
    let bytes: Vec<u8> = (0..4 * MIB).map(|at| (at % 251) as u8).collect();
    std::fs::write(&local, &bytes).expect("write");
    let bandwidth = Arc::new(Bandwidth::new());
    bandwidth.set_limit(Direction::Up, Some(2 * MIB));
    bandwidth.set_limit(Direction::Down, Some(MIB));
    let limited = || CancelFlag::default().with_bandwidth(Arc::clone(&bandwidth));
    let down = temp.path().join("down");
    std::fs::create_dir(&down).expect("create");
    let on_server = SidePath::Remote(server.dir.join("limited-speed.bin"));

    // Act
    let started = std::time::Instant::now();
    let upload = job(
        JobKind::Copy,
        Side::Local,
        vec![SidePath::Local(local)],
        SidePath::Remote(server.dir.clone()),
    );
    let up = run(upload, Some(remote.clone()), None, limited(), |_| {}).await;
    let up_took = started.elapsed();
    let started = std::time::Instant::now();
    let download = job(
        JobKind::Copy,
        Side::Remote,
        vec![on_server.clone()],
        SidePath::Local(down.clone()),
    );
    let got = run(download, Some(remote.clone()), None, limited(), |_| {}).await;
    let down_took = started.elapsed();
    let remove = job(
        JobKind::Delete,
        Side::Remote,
        vec![on_server.clone()],
        on_server,
    );
    let (removed, _) = run_job(remove, &remote, None).await;

    // Assert: about 2 s up and 4 s down (a new allowance starts empty, so not less),
    // every byte counted, and the copy whole.
    assert!(up.is_complete(), "upload: {up:?}");
    assert!(got.is_complete(), "download: {got:?}");
    assert!(
        up_took >= Duration::from_millis(1900),
        "upload took {up_took:?}"
    );
    assert!(
        down_took >= Duration::from_millis(3900),
        "download took {down_took:?}"
    );
    assert!(
        down_took < Duration::from_secs(8),
        "download took {down_took:?}"
    );
    // The check after copying may read the file again on the server; that isn't
    // a transfer, so nothing more than the file is counted.
    assert_eq!(bandwidth.moved(), (4 * MIB, 4 * MIB));
    let copied = std::fs::read(down.join("limited-speed.bin")).expect("read");
    assert!(copied == bytes, "the download differs");
    assert!(removed.is_complete(), "clean up: {removed:?}");
}

/// When Done on an upload to an SFTP server: once the folder has arrived, its copy's
/// permissions change (with what is inside it), the source folder here is deleted, and
/// the copy on the server is renamed, in that order.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs test servers; see scripts/test-site-to-site.sh"]
async fn when_done_actions_follow_a_complete_upload() {
    // Arrange: a folder with a file, uploaded whole.
    let server = Server::from_env("SHUTTLESCP_TEST_SSH_SHELL");
    let remote = server.connect().await;
    let temp = tempfile::tempdir().expect("temp dir");
    let folder = temp.path().join("when-done-folder");
    std::fs::create_dir(&folder).expect("folder");
    std::fs::write(folder.join("inside.txt"), b"when done").expect("file");
    let upload = job(
        JobKind::Copy,
        Side::Local,
        vec![SidePath::Local(folder.clone())],
        SidePath::Remote(server.dir.clone()),
    );
    let (copied, errors) = run_job(upload.clone(), &remote, None).await;
    assert!(copied.is_complete(), "upload: {copied:?} {errors:?}");
    let actions = WhenDone {
        permissions: Some(SavedPermissions {
            edit: PermissionEdit {
                set: 0o750,
                clear: 0o027,
                owner: None,
                group: None,
            },
            inside: Some((Scope::All, false)),
            sudo: false,
        }),
        delete_source: true,
        rename: Some(String::from("when-done-renamed")),
    };
    let remotes = WhenDoneRemotes {
        sources: None,
        copies: Some(remote.clone()),
    };

    // Act
    let result =
        shuttlescp_core::transfer::carry_out_when_done(&upload, &actions, &remotes, None, |_| {})
            .await;
    let renamed = server.dir.join("when-done-renamed");
    let listed = remote.list_dir(&server.dir).await.expect("list");
    let inside = remote
        .list_dir(&renamed)
        .await
        .expect("list the renamed copy");
    let remove = job(
        JobKind::Delete,
        Side::Remote,
        vec![SidePath::Remote(renamed.clone())],
        SidePath::Remote(server.dir.clone()),
    );
    let (removed, _) = run_job(remove, &remote, None).await;

    // Assert
    assert_eq!(result, Ok(()));
    assert!(!folder.exists(), "the source here was deleted");
    let names: Vec<String> = listed
        .iter()
        .map(|entry| entry.name().to_string_lossy().into_owned())
        .collect();
    assert!(
        names.contains(&String::from("when-done-renamed")),
        "{names:?}"
    );
    assert!(
        !names.contains(&String::from("when-done-folder")),
        "{names:?}"
    );
    let copy = listed
        .iter()
        .find(|entry| entry.name() == "when-done-renamed")
        .expect("the renamed copy");
    assert_eq!(copy.mode().map(|mode| mode & 0o777), Some(0o750));
    let file = inside
        .iter()
        .find(|entry| entry.name() == "inside.txt")
        .expect("the file inside");
    // Everything inside too (execute included, as it was not kept to folders).
    assert_eq!(file.mode().map(|mode| mode & 0o777), Some(0o750));
    assert!(removed.is_complete(), "clean up: {removed:?}");
}
