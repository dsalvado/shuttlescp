//! "When Done": actions carried out on a transfer's copies once every file has arrived,
//! chosen while it runs (right-click its line in Transfers). Renaming a folder while
//! files are still copied into it would break the copies not made yet; waiting for the
//! end makes it safe.
//!
//! The actions are saved with the transfer's unfinished-transfer record, so they come
//! back when it is resumed after the app was closed. A sudo password never is: if the
//! permissions are changed through sudo, its password is asked for when they run.
//!
//! They run in a fixed order: permissions, then deleting the sources, then the rename
//! last, as it changes the path the others act on.

use serde::{Deserialize, Serialize};

use crate::path::SidePath;
use crate::permissions::{self, PermissionEdit, PermissionsJob, Scope, SudoPassword};
use crate::remote::{Remote, RunAs};
use crate::transfer::endpoint::Endpoint;
use crate::transfer::{CancelFlag, Job, JobKind, JobSummary};

/// The actions waiting for a transfer to complete; [`WhenDone::is_empty`] when none.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WhenDone {
    /// Change the copies' permissions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permissions: Option<SavedPermissions>,
    /// Delete the sources (a copy only; a move deletes them anyway).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub delete_source: bool,
    /// Give the copy this name (a transfer of one file or folder only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rename: Option<String>,
}

/// A change of permissions as the Permissions dialog chose it, without any password.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedPermissions {
    /// What to change.
    pub edit: PermissionEdit,
    /// Change everything inside the folders too: which items, and whether execute goes
    /// only on folders (and files that have it already); `None` for the copies only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inside: Option<(Scope, bool)>,
    /// Make the change as root, through sudo (its password is asked for then).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub sudo: bool,
}

impl WhenDone {
    /// Whether no action is waiting.
    pub fn is_empty(&self) -> bool {
        self.permissions.is_none() && !self.delete_source && self.rename.is_none()
    }

    /// How many actions are waiting.
    pub fn count(&self) -> usize {
        usize::from(self.permissions.is_some())
            + usize::from(self.delete_source)
            + usize::from(self.rename.is_some())
    }

    /// The actions in their order, in the interface language: "set permissions, delete
    /// the source, rename to “Movies 2026”"; empty when none.
    pub fn describe(&self) -> String {
        let mut parts = Vec::new();
        if self.permissions.is_some() {
            parts.push(crate::tr!("when-done-part-permissions"));
        }
        if self.delete_source {
            parts.push(crate::tr!("when-done-part-delete"));
        }
        if let Some(name) = &self.rename {
            parts.push(crate::tr!("when-done-part-rename", name = name.clone()));
        }
        parts.join(", ")
    }
}

/// Which When Done actions a transfer can take: (rename, permissions, delete the
/// source). Only copies and moves have copies to act on; a rename needs a transfer of
/// one file or folder, and deleting the sources a copy (a move deletes them already).
pub fn offered(job: &Job) -> (bool, bool, bool) {
    use crate::transfer::JobKind;
    let copies = matches!(job.kind, JobKind::Copy | JobKind::Move);
    (
        copies && job.sources.len() == 1,
        copies,
        job.kind == JobKind::Copy,
    )
}

/// Where a transfer's top-level items arrive: the destination folder and each one's
/// name there (made safe for the destination, as the copy does).
pub fn copies(job: &Job) -> Vec<SidePath> {
    job.sources
        .iter()
        .filter_map(|source| {
            let name = source.file_name()?;
            let dest_name = super::ops::dest_name(name, source.side(), &job.dest_dir);
            Some(job.dest_dir.join(&dest_name))
        })
        .collect()
}

/// The step of a transfer's When Done actions under way.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WhenDoneStep {
    /// Changing the copies' permissions.
    Permissions,
    /// Deleting the sources.
    DeleteSource,
    /// Renaming the copy.
    Rename,
}

/// The servers a transfer's When Done actions use: where its sources are and where its
/// copies are (`None` for this computer).
#[derive(Debug, Clone, Default)]
pub struct WhenDoneRemotes {
    /// The sources' server.
    pub sources: Option<Remote>,
    /// The copies' server.
    pub copies: Option<Remote>,
}

/// Carry out a complete transfer's When Done actions, in their order: permissions, then
/// deleting the sources, then the rename. Stops at the first that fails.
///
/// # Arguments
///
/// * `job` - The transfer, complete
/// * `actions` - What to do
/// * `remotes` - The servers its sources and copies are on
/// * `sudo` - Sudo's password if the permissions are changed through it (checked first)
/// * `step` - Told each step as it starts
///
/// # Errors
///
/// Why an action failed; those before it were done
pub async fn carry_out(
    job: &Job,
    actions: &WhenDone,
    remotes: &WhenDoneRemotes,
    sudo: Option<SudoPassword>,
    step: impl Fn(WhenDoneStep),
) -> Result<(), String> {
    let copies = copies(job);
    if let Some(change) = &actions.permissions {
        step(WhenDoneStep::Permissions);
        set_permissions(job, &copies, change, remotes.copies.as_ref(), sudo).await?;
    }
    if actions.delete_source {
        step(WhenDoneStep::DeleteSource);
        let delete = Job {
            kind: JobKind::Delete,
            dest_dir: job
                .sources
                .first()
                .cloned()
                .unwrap_or_else(|| job.dest_dir.clone()),
            same_side: false,
            between_servers: false,
            resume: false,
            permissions: None,
            split: false,
            ..job.clone()
        };
        let summary = super::run(
            delete,
            remotes.sources.clone(),
            None,
            CancelFlag::default(),
            |_| {},
        )
        .await;
        complete(&summary)?;
    }
    if let Some(name) = &actions.rename {
        step(WhenDoneStep::Rename);
        let copy = copies
            .first()
            .ok_or_else(|| String::from("a rename needs one file or folder"))?;
        super::ops::rename(remotes.copies.as_ref(), copy, name).await?;
    }
    Ok(())
}

/// Change the copies' permissions as `change` says: with everything inside them as a
/// permissions job, otherwise each copy itself.
async fn set_permissions(
    job: &Job,
    copies: &[SidePath],
    change: &SavedPermissions,
    remote: Option<&Remote>,
    sudo: Option<SudoPassword>,
) -> Result<(), String> {
    let sudo = change.sudo.then(|| sudo.unwrap_or_default());
    match change.inside {
        Some((scope, execute_only_on_folders)) => {
            let side = job.dest_side();
            let permissions = Job {
                kind: JobKind::Permissions,
                side,
                sources: copies.to_vec(),
                dest_dir: job.dest_dir.clone(),
                same_side: false,
                between_servers: false,
                resume: false,
                permissions: Some(PermissionsJob {
                    edit: change.edit.clone(),
                    scope,
                    execute_only_on_folders,
                    sudo,
                }),
                split: false,
                ..job.clone()
            };
            let summary = super::run(
                permissions,
                remote.cloned(),
                None,
                CancelFlag::default(),
                |_| {},
            )
            .await;
            complete(&summary)
        }
        None => {
            let run_as = sudo.as_ref().map_or(RunAs::User, SudoPassword::run_as);
            let endpoint = Endpoint::of(remote);
            for copy in copies {
                let mode = endpoint.stat(copy, false).await?.mode;
                permissions::apply(remote, copy, mode, &change.edit, &run_as)
                    .await
                    .map_err(|error| error.message)?;
            }
            Ok(())
        }
    }
}

/// `Ok` for a job that did everything, otherwise why not.
fn complete(summary: &JobSummary) -> Result<(), String> {
    if summary.is_complete() {
        return Ok(());
    }
    Err(summary.error.clone().unwrap_or_else(|| {
        crate::tr!(
            "when-done-not-all",
            count = summary.failed + summary.cancelled
        )
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::path::RemotePath;
    use crate::transfer::{JobKind, Side, Verify};
    use std::path::PathBuf;

    fn job(kind: JobKind, sources: &[&str]) -> Job {
        Job {
            kind,
            side: Side::Remote,
            sources: sources
                .iter()
                .map(|source| SidePath::Remote(RemotePath::new(*source)))
                .collect(),
            dest_dir: SidePath::Local(PathBuf::from("/home/me/Downloads")),
            same_side: false,
            between_servers: false,
            left_server: false,
            resume: false,
            verify: Verify::default(),
            permissions: None,
            split: false,
        }
    }

    #[test]
    fn a_rename_needs_one_item_and_deleting_the_source_a_copy() {
        assert_eq!(
            offered(&job(JobKind::Copy, &["/srv/Movies"])),
            (true, true, true)
        );
        assert_eq!(
            offered(&job(JobKind::Copy, &["/srv/a", "/srv/b"])),
            (false, true, true)
        );
        assert_eq!(
            offered(&job(JobKind::Move, &["/srv/Movies"])),
            (true, true, false)
        );
        assert_eq!(
            offered(&job(JobKind::Delete, &["/srv/Movies"])),
            (false, false, false)
        );
    }

    #[test]
    fn the_copies_are_in_the_destination_folder() {
        let copies = copies(&job(JobKind::Copy, &["/srv/Movies", "/srv/notes.txt"]));
        assert_eq!(
            copies,
            vec![
                SidePath::Local(PathBuf::from("/home/me/Downloads/Movies")),
                SidePath::Local(PathBuf::from("/home/me/Downloads/notes.txt")),
            ]
        );
    }

    /// A finished copy on this computer: `source` (a folder with a file in it) copied
    /// into `dest`.
    fn copied_here(root: &std::path::Path) -> Job {
        let source = root.join("incoming/Movies");
        let dest = root.join("library");
        for folder in [&source, &dest.join("Movies")] {
            std::fs::create_dir_all(folder).expect("folder");
            std::fs::write(folder.join("film.mkv"), b"frames").expect("file");
        }
        Job {
            kind: JobKind::Copy,
            side: Side::Local,
            sources: vec![SidePath::Local(source)],
            dest_dir: SidePath::Local(dest),
            same_side: true,
            ..job(JobKind::Copy, &[])
        }
    }

    #[tokio::test]
    async fn the_actions_run_in_order_and_the_rename_comes_last() {
        // Arrange
        let temp = tempfile::tempdir().expect("temp dir");
        let job = copied_here(temp.path());
        let actions = WhenDone {
            permissions: None,
            delete_source: true,
            rename: Some(String::from("Movies 2026")),
        };
        let steps = std::sync::Mutex::new(Vec::new());

        // Act
        let result = carry_out(&job, &actions, &WhenDoneRemotes::default(), None, |step| {
            steps.lock().expect("lock").push(step);
        })
        .await;

        // Assert
        assert_eq!(result, Ok(()));
        assert_eq!(
            *steps.lock().expect("lock"),
            vec![WhenDoneStep::DeleteSource, WhenDoneStep::Rename]
        );
        assert!(
            !temp.path().join("incoming/Movies").exists(),
            "source deleted"
        );
        assert!(!temp.path().join("library/Movies").exists());
        assert!(temp.path().join("library/Movies 2026/film.mkv").exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn permissions_change_the_copy_with_what_is_inside_it() {
        use std::os::unix::fs::PermissionsExt;
        // Arrange: others may not read anything inside the copy.
        let temp = tempfile::tempdir().expect("temp dir");
        let job = copied_here(temp.path());
        let actions = WhenDone {
            permissions: Some(SavedPermissions {
                edit: PermissionEdit {
                    set: 0,
                    clear: 0o007,
                    owner: None,
                    group: None,
                },
                inside: Some((Scope::All, false)),
                sudo: false,
            }),
            ..WhenDone::default()
        };

        // Act
        let result = carry_out(&job, &actions, &WhenDoneRemotes::default(), None, |_| {}).await;

        // Assert: the copy and the file in it changed; the source did not.
        assert_eq!(result, Ok(()));
        let mode = |path: &str| {
            std::fs::metadata(temp.path().join(path))
                .expect("stat")
                .permissions()
                .mode()
                & 0o007
        };
        assert_eq!(mode("library/Movies"), 0);
        assert_eq!(mode("library/Movies/film.mkv"), 0);
        assert_ne!(mode("incoming/Movies/film.mkv"), 0);
    }

    #[tokio::test]
    async fn a_rename_that_cannot_be_done_says_why() {
        // Arrange: a folder of that name is already there.
        let temp = tempfile::tempdir().expect("temp dir");
        let job = copied_here(temp.path());
        std::fs::create_dir(temp.path().join("library/Taken")).expect("folder");
        let actions = WhenDone {
            rename: Some(String::from("Taken")),
            ..WhenDone::default()
        };

        // Act
        let result = carry_out(&job, &actions, &WhenDoneRemotes::default(), None, |_| {}).await;

        // Assert: refused, and the copy left as it was.
        assert!(result.is_err(), "{result:?}");
        assert!(temp.path().join("library/Movies/film.mkv").exists());
    }

    #[test]
    fn nothing_waiting_is_saved_as_nothing() {
        let none = WhenDone::default();
        assert!(none.is_empty());
        assert_eq!(serde_json::to_string(&none).expect("json"), "{}");
    }

    #[test]
    fn the_actions_are_saved_and_read_back_without_a_password() {
        let actions = WhenDone {
            permissions: Some(SavedPermissions {
                edit: PermissionEdit {
                    set: 0o755,
                    clear: 0o022,
                    owner: Some(String::from("media")),
                    group: None,
                },
                inside: Some((Scope::Folders, true)),
                sudo: true,
            }),
            delete_source: true,
            rename: Some(String::from("Movies 2026")),
        };
        let saved = serde_json::to_string(&actions).expect("json");
        assert!(!saved.contains("password"), "{saved}");
        let read: WhenDone = serde_json::from_str(&saved).expect("read");
        assert_eq!(read, actions);
        assert!(!read.is_empty());
        assert_eq!(
            read.describe(),
            "set permissions, delete the source, rename to “Movies 2026”"
        );
    }
}
