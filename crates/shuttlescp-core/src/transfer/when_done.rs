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
use crate::permissions::{PermissionEdit, Scope};
use crate::transfer::Job;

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
    }
}
