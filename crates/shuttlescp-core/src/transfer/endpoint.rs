//! File access on one side of a transfer: this computer or the server.

use std::ffi::OsString;
use std::io::SeekFrom;
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncSeekExt, AsyncWrite};

use crate::checksum::{Checksum, local_range_sha256, local_sha256, sha256_of};
use crate::path::{RemotePath, SidePath};
use crate::remote::{Remote, RemoteMeta};
use crate::transfer::Direction;

/// What a walk needs to know about a file or folder.
#[derive(Debug, Clone)]
pub(super) struct Node {
    pub(super) is_dir: bool,
    pub(super) size: u64,
    pub(super) modified: Option<SystemTime>,
    /// Unix permission bits, if known.
    pub(super) mode: Option<u32>,
    /// A symbolic link itself (only when not following links).
    pub(super) is_link: bool,
}

/// File access on one side of a transfer.
#[derive(Clone)]
pub(super) enum Endpoint {
    Local,
    Remote(Remote),
}

/// A path together with the access it needs (see [`Endpoint::target`]).
enum Target<'a> {
    Local(&'a Path),
    Remote(&'a Remote, &'a RemotePath),
}

/// A file being read, local or remote.
pub(super) type Reader = Pin<Box<dyn AsyncRead + Send>>;
/// A file being written, local or remote.
pub(super) type Writer = Pin<Box<dyn AsyncWrite + Send>>;

impl Endpoint {
    /// Which way a copy from `src` to `dst` moves bytes, for the speed limits: from a
    /// server is a download (to another server too), to one an upload. `None` for a
    /// copy on this computer.
    pub(super) fn direction(src: &Self, dst: &Self) -> Option<Direction> {
        match (src, dst) {
            (Self::Remote(_), _) => Some(Direction::Down),
            (Self::Local, Self::Remote(_)) => Some(Direction::Up),
            (Self::Local, Self::Local) => None,
        }
    }

    /// The endpoint for files on the server if `remote` is given, otherwise local.
    pub(super) fn of(remote: Option<&Remote>) -> Self {
        remote.map_or(Self::Local, |remote| Self::Remote(remote.clone()))
    }

    /// Pair `path` with this endpoint's access to its side.
    ///
    /// # Errors
    ///
    /// Returns a message if `path` is on the other side (a mistake in the caller)
    fn target<'a>(&'a self, path: &'a SidePath) -> Result<Target<'a>, String> {
        match (self, path) {
            (Self::Local, SidePath::Local(path)) => Ok(Target::Local(path)),
            (Self::Remote(remote), SidePath::Remote(path)) => Ok(Target::Remote(remote, path)),
            (Self::Local, SidePath::Remote(_)) => Err(format!("{path} is not on this computer")),
            (Self::Remote(_), SidePath::Local(_)) => Err(format!("{path} is not on the server")),
        }
    }

    /// How many files to copy at the same time to or from here: the server's setting,
    /// or `None` for this computer, which sets no limit of its own.
    pub(super) fn files_at_once(&self) -> Option<usize> {
        match self {
            Self::Local => None,
            Self::Remote(remote) => Some(remote.files_at_once()),
        }
    }

    /// Most connections one file copied in parts may use to or from here: the server's
    /// setting, or `None` for this computer.
    pub(super) fn parts_per_file(&self) -> Option<usize> {
        match self {
            Self::Local => None,
            Self::Remote(remote) => Some(remote.parts_per_file()),
        }
    }

    /// Details of `path`; `follow` describes what a symbolic link points to instead of
    /// the link itself.
    pub(super) async fn stat(&self, path: &SidePath, follow: bool) -> Result<Node, String> {
        match self.target(path)? {
            Target::Local(path) => {
                let metadata = if follow {
                    tokio::fs::metadata(path).await
                } else {
                    tokio::fs::symlink_metadata(path).await
                }
                .map_err(|error| crate::i18n::cannot("read", path.display(), &error))?;
                Ok(Node {
                    is_dir: metadata.is_dir(),
                    size: metadata.len(),
                    modified: metadata.modified().ok(),
                    mode: local_mode(&metadata),
                    is_link: metadata.file_type().is_symlink(),
                })
            }
            Target::Remote(remote, path) => {
                let metadata = if follow {
                    remote.stat(path).await?
                } else {
                    remote.lstat(path).await?
                };
                Ok(remote_node(&metadata))
            }
        }
    }

    /// The SHA-256 of a file: hashed here for this computer, by the server for a
    /// server's (the file is not sent).
    ///
    /// # Errors
    ///
    /// Returns why there is none (often: the server cannot compute checksums)
    pub(super) async fn sha256(&self, path: &SidePath) -> Result<Checksum, String> {
        match self.target(path)? {
            Target::Local(path) => local_sha256(path.to_owned())
                .await
                .map_err(|error| crate::i18n::cannot("read", path.display(), &error)),
            Target::Remote(remote, path) => remote.sha256(path).await,
        }
    }

    /// The SHA-256 of the bytes `start..end` of a file: hashed here for this computer;
    /// for a server's, computed by the server if it can, else read back. `read` is
    /// added the bytes read as they are (nothing, when the server computes it).
    ///
    /// # Errors
    ///
    /// Returns the error of reading the file
    pub(super) async fn range_sha256(
        &self,
        path: &SidePath,
        start: u64,
        end: u64,
        read: &Arc<AtomicU64>,
    ) -> Result<Checksum, String> {
        let (remote, at) = match self.target(path)? {
            Target::Local(local) => {
                return local_range_sha256(local.to_owned(), start, end, Arc::clone(read))
                    .await
                    .map_err(|error| crate::i18n::cannot("read", local.display(), &error));
            }
            Target::Remote(remote, at) => (remote, at),
        };
        match remote.range_sha256(at, start, end).await {
            Ok(checksum) => return Ok(checksum),
            Err(reason) => tracing::debug!("{path}: {reason}; reading {start}..{end} back"),
        }
        let reader = self.open_at(path, start).await?;
        let mut counted = 0;
        sha256_of(reader.take(end - start), |done| {
            read.fetch_add(done - counted, Ordering::Relaxed);
            counted = done;
        })
        .await
        .map_err(|error| crate::i18n::cannot("read", path, &error))
    }

    /// The SHA-256 of a file, by reading all of it here (from a server: a second
    /// transfer of it). `progress` gets the bytes read so far as it goes.
    ///
    /// # Errors
    ///
    /// Returns the error of opening or reading it
    pub(super) async fn read_back_sha256(
        &self,
        path: &SidePath,
        progress: impl FnMut(u64),
    ) -> Result<Checksum, String> {
        let reader = self.open_at(path, 0).await?;
        sha256_of(reader, progress)
            .await
            .map_err(|error| crate::i18n::cannot("read", path, &error))
    }

    /// Where this side's files are, for the log: "this computer" or the server.
    pub(super) fn place(&self) -> String {
        match self {
            Self::Local => "this computer".to_owned(),
            Self::Remote(remote) => remote.host().to_owned(),
        }
    }

    /// Whether anything (even a broken symbolic link) is at `path`.
    pub(super) async fn exists(&self, path: &SidePath) -> bool {
        self.stat(path, false).await.is_ok()
    }

    /// The entries of a folder; see [`Endpoint::stat`] for `follow`. A link that cannot
    /// be followed (e.g. broken) is listed as itself.
    pub(super) async fn children(
        &self,
        dir: &SidePath,
        follow: bool,
    ) -> Result<Vec<(OsString, Node)>, String> {
        let mut children = Vec::new();
        match self.target(dir)? {
            Target::Local(local_dir) => {
                let unreadable = |error| crate::i18n::cannot("open", local_dir.display(), &error);
                let mut entries = tokio::fs::read_dir(local_dir).await.map_err(unreadable)?;
                while let Some(entry) = entries.next_entry().await.map_err(unreadable)? {
                    let path = SidePath::Local(entry.path());
                    let mut node = self.stat(&path, false).await?;
                    if follow && entry.file_type().await.is_ok_and(|kind| kind.is_symlink()) {
                        node = self.stat(&path, true).await.unwrap_or(node);
                    }
                    children.push((entry.file_name(), node));
                }
            }
            Target::Remote(remote, remote_dir) => {
                for (name, metadata) in remote.read_dir_raw(remote_dir).await? {
                    let mut node = remote_node(&metadata);
                    if follow && metadata.is_symlink {
                        node = self.stat(&dir.join(&name), true).await.unwrap_or(node);
                    }
                    children.push((OsString::from(name), node));
                }
            }
        }
        Ok(children)
    }

    /// Open a file for reading, starting `offset` bytes in.
    pub(super) async fn open_at(&self, path: &SidePath, offset: u64) -> Result<Reader, String> {
        let seek_failed = |error| crate::i18n::cannot("read", path, &error);
        Ok(match self.target(path)? {
            Target::Local(path) => {
                let mut file = tokio::fs::File::open(path)
                    .await
                    .map_err(|error| crate::i18n::cannot("open", path.display(), &error))?;
                if offset > 0 {
                    file.seek(SeekFrom::Start(offset))
                        .await
                        .map_err(seek_failed)?;
                }
                Box::pin(file)
            }
            Target::Remote(remote, path) => remote.open_at(path, offset).await?,
        })
    }

    /// Open a file for writing from `offset` on: 0 creates it (or empties it); more
    /// keeps its first `offset` bytes and continues after them.
    pub(super) async fn open_write_at(
        &self,
        path: &SidePath,
        offset: u64,
    ) -> Result<Writer, String> {
        let failed = |error| crate::i18n::cannot("write", path, &error);
        Ok(match self.target(path)? {
            Target::Local(path) => {
                let mut file = tokio::fs::OpenOptions::new()
                    .write(true)
                    .create(true)
                    .truncate(offset == 0)
                    .open(path)
                    .await
                    .map_err(|error| crate::i18n::cannot("create", path.display(), &error))?;
                if offset > 0 {
                    // Drops anything past `offset`, in case the file is longer.
                    file.set_len(offset).await.map_err(failed)?;
                    file.seek(SeekFrom::Start(offset)).await.map_err(failed)?;
                }
                Box::pin(file)
            }
            Target::Remote(remote, path) => remote.open_write_at(path, offset).await?,
        })
    }

    /// What this end is, for deciding whether to copy in parts (see
    /// [`super::faster_in_parts`]).
    pub(super) fn parts_host(&self) -> super::PartsHost {
        match self {
            Self::Local => super::PartsHost::ThisComputer,
            Self::Remote(remote) => remote.parts_host(),
        }
    }

    /// Open a file to write one part of it, at `position`, keeping what the file holds
    /// before and after; it is created if missing. Unlike
    /// [`Endpoint::open_write_at`], which continues a copy written from the start and
    /// so cuts off anything past `offset`, this leaves the other parts alone.
    pub(super) async fn open_write_range(
        &self,
        path: &SidePath,
        position: u64,
    ) -> Result<Writer, String> {
        Ok(match self.target(path)? {
            Target::Local(path) => {
                let mut file = tokio::fs::OpenOptions::new()
                    .write(true)
                    .create(true)
                    .truncate(false)
                    .open(path)
                    .await
                    .map_err(|error| crate::i18n::cannot("create", path.display(), &error))?;
                file.seek(SeekFrom::Start(position))
                    .await
                    .map_err(|error| crate::i18n::cannot("write", path.display(), &error))?;
                Box::pin(file)
            }
            Target::Remote(remote, path) => remote.open_write_range(path, position).await?,
        })
    }

    /// Make a file exactly `size` bytes long, creating it if missing: the first step of
    /// a copy in parts, so every part writes inside the file. Meant for a new copy.
    pub(super) async fn set_size(&self, path: &SidePath, size: u64) -> Result<(), String> {
        match self.target(path)? {
            Target::Local(path) => {
                let failed = |error| crate::i18n::cannot("write", path.display(), &error);
                let file = tokio::fs::OpenOptions::new()
                    .write(true)
                    .create(true)
                    .truncate(false)
                    .open(path)
                    .await
                    .map_err(failed)?;
                file.set_len(size).await.map_err(failed)
            }
            Target::Remote(remote, path) => remote.set_size(path, size).await,
        }
    }

    /// Read `len` bytes starting at `offset`.
    pub(super) async fn read_range(
        &self,
        path: &SidePath,
        offset: u64,
        len: usize,
    ) -> Result<Vec<u8>, String> {
        let mut reader = self.open_at(path, offset).await?;
        let mut bytes = vec![0; len];
        reader
            .read_exact(&mut bytes)
            .await
            .map_err(|error| crate::i18n::cannot("read", path, &error))?;
        Ok(bytes)
    }

    /// Create a folder; an existing folder is fine.
    pub(super) async fn create_dir(&self, path: &SidePath) -> Result<(), String> {
        match self.target(path)? {
            Target::Local(path) => match tokio::fs::create_dir(path).await {
                Err(error)
                    if !tokio::fs::metadata(path)
                        .await
                        .is_ok_and(|meta| meta.is_dir()) =>
                {
                    Err(crate::i18n::cannot("create-folder", path.display(), &error))
                }
                _ => Ok(()),
            },
            Target::Remote(remote, path) => remote.create_dir(path).await,
        }
    }

    /// Delete a file (or a symbolic link itself).
    pub(super) async fn remove_file(&self, path: &SidePath) -> Result<(), String> {
        match self.target(path)? {
            Target::Local(path) => tokio::fs::remove_file(path)
                .await
                .map_err(|error| crate::i18n::cannot("delete", path.display(), &error)),
            Target::Remote(remote, path) => remote.remove_file(path).await,
        }
    }

    /// Delete an empty folder.
    pub(super) async fn remove_dir(&self, path: &SidePath) -> Result<(), String> {
        match self.target(path)? {
            Target::Local(path) => tokio::fs::remove_dir(path)
                .await
                .map_err(|error| crate::i18n::cannot("delete-folder", path.display(), &error)),
            Target::Remote(remote, path) => remote.remove_dir(path).await,
        }
    }

    /// Rename (or move within the same side) `from` to `to`. Callers make sure `to`
    /// does not exist: servers differ on whether renaming onto a file replaces it.
    pub(super) async fn rename(&self, from: &SidePath, to: &SidePath) -> Result<(), String> {
        match (self.target(from)?, self.target(to)?) {
            (Target::Local(from), Target::Local(to)) => {
                tokio::fs::rename(from, to).await.map_err(|error| {
                    crate::tr!(
                        "error-cannot-rename",
                        from = from.display().to_string(),
                        to = to.display().to_string(),
                        reason = error.to_string()
                    )
                })
            }
            (Target::Remote(remote, from), Target::Remote(_, to)) => remote.rename(from, to).await,
            // `target` gives both the same side, since both are on this endpoint's.
            _ => Err(format!(
                "cannot rename {from} to {to}: not on the same side"
            )),
        }
    }

    /// Set a file's modification time.
    pub(super) async fn set_modified(
        &self,
        path: &SidePath,
        time: SystemTime,
    ) -> Result<(), String> {
        match self.target(path)? {
            Target::Local(path) => {
                let path = path.to_path_buf();
                tokio::task::spawn_blocking(move || {
                    std::fs::File::options()
                        .write(true)
                        .open(&path)
                        .and_then(|file| file.set_modified(time))
                        .map_err(|error| crate::i18n::cannot("set-time", path.display(), &error))
                })
                .await
                .map_err(|error| error.to_string())?
            }
            Target::Remote(remote, path) => remote.set_modified(path, time).await,
        }
    }
}

/// Where a file is written while being copied: its name plus [`super::PARTIAL_SUFFIX`].
pub(super) fn partial_path(dest: &SidePath) -> SidePath {
    let mut name = dest.file_name().map(OsString::from).unwrap_or_default();
    name.push(super::PARTIAL_SUFFIX);
    dest.with_file_name(name)
}

/// Where a file is copied in parts before it gets its real name (see
/// [`super::PARTS_SUFFIX`]).
pub(super) fn parts_path(dest: &SidePath) -> SidePath {
    let mut name = dest.file_name().map(OsString::from).unwrap_or_default();
    name.push(super::PARTS_SUFFIX);
    dest.with_file_name(name)
}

/// A [`Node`] from what the server reports.
fn remote_node(metadata: &RemoteMeta) -> Node {
    Node {
        is_dir: metadata.is_dir,
        size: metadata.size,
        modified: metadata.modified,
        mode: metadata.mode,
        is_link: metadata.is_symlink,
    }
}

/// A local file's permission bits (Linux, macOS; Windows has none).
fn local_mode(metadata: &std::fs::Metadata) -> Option<u32> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Some(metadata.mode() & 0o7777)
    }
    #[cfg(not(unix))]
    {
        let _ = metadata;
        None
    }
}
