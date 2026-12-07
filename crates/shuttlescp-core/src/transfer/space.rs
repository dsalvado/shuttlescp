//! Checking, before a copy starts, that the disk on this computer it goes to has room
//! for it. Without this a large download fails partway through, or, copied in parts,
//! at the first file whose full size cannot be reserved (Windows reserves it at once).

use std::path::{Path, PathBuf};

use super::{ItemKind, Job, JobKind, PlanItem, copy, endpoint};
use crate::format::format_size;
use crate::path::SidePath;

/// Make sure the disk a job copies to has room for what it will write.
///
/// Only copies to this computer are checked: a server cannot always say how much room
/// it has. A move within one side renames, needing no room, so it is not checked
/// either. If the free space cannot be read, the job goes ahead.
///
/// # Arguments
///
/// * `job` - The job about to start
/// * `items` - Its plan
///
/// # Errors
///
/// Returns a message giving the room needed and the room free
pub(super) async fn check_room(job: &Job, items: &[PlanItem]) -> Result<(), String> {
    if job.kind.in_place() || (job.same_side && job.kind == JobKind::Move) {
        return Ok(());
    }
    let SidePath::Local(dest_dir) = &job.dest_dir else {
        return Ok(());
    };
    let needed = bytes_needed(job, items, |copy, size| {
        // A copy in parts gets its full size before any data, so finding it at that
        // size means its room is already taken.
        let SidePath::Local(copy) = copy else {
            return false;
        };
        std::fs::metadata(copy).is_ok_and(|metadata| metadata.len() == size)
    });
    if needed == 0 {
        return Ok(());
    }
    let dir = dest_dir.clone();
    // Reading the free space can be slow on a network drive.
    let free =
        tokio::task::spawn_blocking(move || available_space(&dir).map_err(|e| e.to_string()))
            .await
            .map_err(|error| error.to_string())
            .flatten();
    let free = match free {
        Ok(free) => free,
        Err(error) => {
            tracing::debug!(
                "cannot read the free space at {}: {error}",
                dest_dir.display()
            );
            return Ok(());
        }
    };
    tracing::debug!(
        "{} needed at {}, {} free",
        format_size(needed),
        dest_dir.display(),
        format_size(free)
    );
    if needed > free {
        return Err(crate::tr!(
            "error-not-enough-space",
            folder = dest_dir.display().to_string(),
            needed = format_size(needed),
            free = format_size(free)
        ));
    }
    Ok(())
}

/// Bytes a job will still write: each file's size, less what an interrupted copy of it
/// already wrote. A file already copied (when resuming) needs nothing, and so does one
/// whose copy in parts already has its full size.
///
/// A file with one already at its destination is counted even though the user may
/// choose to skip it: replacing it needs its full size too, as the new copy is written
/// beside the old one before taking its name.
///
/// # Arguments
///
/// * `job` - The job
/// * `items` - Its plan
/// * `has_parts` - Whether a copy in parts is at this path with this size
fn bytes_needed(job: &Job, items: &[PlanItem], has_parts: impl Fn(&SidePath, u64) -> bool) -> u64 {
    items
        .iter()
        .filter(|item| item.kind == ItemKind::File)
        .filter(|item| {
            let copied = item
                .existing
                .as_ref()
                .is_some_and(|existing| existing.same_as(&item.info()));
            !(job.resume && copied)
        })
        .map(|item| {
            // As in the copy: only a file with no whole-file partial copy goes in parts.
            let in_parts = job.split && item.partial == 0 && item.size >= copy::SPLIT_FROM;
            if in_parts && has_parts(&endpoint::parts_path(&item.dest), item.size) {
                0
            } else {
                item.size.saturating_sub(item.partial)
            }
        })
        .sum()
}

/// The room free to this user on the disk `dir` is on. The folder may not exist yet
/// (the copy creates it), so the nearest folder above it that does is asked instead.
fn available_space(dir: &Path) -> std::io::Result<u64> {
    let existing: PathBuf = dir
        .ancestors()
        .find(|folder| folder.is_dir())
        .unwrap_or(dir)
        .to_path_buf();
    fs4::available_space(existing)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::path::RemotePath;
    use crate::transfer::{Side, Verify};

    const GIB: u64 = 1 << 30;

    /// A download job of the given items to `/dest`.
    fn job(resume: bool, split: bool) -> Job {
        Job {
            kind: JobKind::Copy,
            side: Side::Remote,
            sources: vec![SidePath::Remote(RemotePath::new("/src"))],
            dest_dir: SidePath::Local(PathBuf::from("/dest")),
            same_side: false,
            between_servers: false,
            left_server: false,
            resume,
            verify: Verify::default(),
            permissions: None,
            split,
        }
    }

    fn file(id: usize, size: u64) -> PlanItem {
        PlanItem::demo_file(
            id,
            size,
            SidePath::Remote(RemotePath::new(format!("/src/f{id}"))),
            SidePath::Local(PathBuf::from(format!("/dest/f{id}"))),
        )
    }

    #[test]
    fn counts_every_file() {
        let items = [file(0, 100), file(1, 250)];
        assert_eq!(bytes_needed(&job(false, false), &items, |_, _| false), 350);
    }

    #[test]
    fn leaves_out_what_a_partial_copy_wrote() {
        let mut item = file(0, 100);
        item.partial = 40;
        assert_eq!(bytes_needed(&job(true, false), &[item], |_, _| false), 60);
    }

    #[test]
    fn a_reserved_copy_in_parts_needs_nothing() {
        let items = [file(0, 50 * GIB), file(1, 2 * GIB)];
        let reserved = |path: &SidePath, _| path.to_string().ends_with("f0.fileparts");
        assert_eq!(bytes_needed(&job(true, true), &items, reserved), 2 * GIB);
    }

    #[test]
    fn without_splitting_a_copy_in_parts_is_not_looked_for() {
        let items = [file(0, 50 * GIB)];
        assert_eq!(
            bytes_needed(&job(false, false), &items, |_, _| true),
            50 * GIB
        );
    }

    #[test]
    fn a_missing_folder_is_measured_from_the_one_above() {
        let temp = tempfile::tempdir().expect("temp dir");
        let missing = temp.path().join("not").join("yet");
        assert!(available_space(&missing).is_ok());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_copy_too_big_for_the_disk_does_not_start() {
        let temp = tempfile::tempdir().expect("temp dir");
        let mut job = job(false, false);
        job.dest_dir = SidePath::Local(temp.path().to_path_buf());
        // No disk has an exabyte free.
        let error = check_room(&job, &[file(0, 1 << 60)]).await.unwrap_err();
        assert!(error.contains("not enough space"), "{error}");
        // A small one fits.
        assert!(check_room(&job, &[file(0, 1024)]).await.is_ok());
    }
}
