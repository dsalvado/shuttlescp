//! Carrying out a planned job: settling conflicts, copying (or moving) files and
//! folders, and deleting.

use crate::path::SidePath;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{Semaphore, oneshot};
use tokio::task::JoinSet;

use super::endpoint::{Endpoint, partial_path, parts_path};
use super::{
    CancelFlag, ConflictAnswer, ConflictChoice, ConflictReply, FILES_AT_ONCE, FilePlaces, ItemKind,
    ItemOutcome, Job, JobKind, Place, PlanItem, Sink, Ticket, TransferEvent, Verification, Verify,
};
use crate::checksum::Checksum;
use crate::format::format_size;

mod parts;
mod record;

pub use parts::{PartsHost, SPLIT_FROM, faster_in_parts};
pub use record::SplitRecords;

/// Bytes read and written per step of a file copy.
const CHUNK_BYTES: usize = 256 * 1024;
/// Shortest time between two progress reports for one file, so a fast copy does not
/// flood the user interface with updates.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);
/// Bytes compared at the end of a partial copy before continuing it, to make sure it
/// still matches the source.
const RESUME_CHECK_BYTES: u64 = 64 * 1024;
/// How often a job waiting for a conflict answer checks whether it was cancelled.
const ANSWER_POLL: Duration = Duration::from_millis(200);
/// How often a job with paused files checks whether they were resumed (or stopped).
const PAUSE_POLL: Duration = Duration::from_millis(200);

/// How a file's copy ended.
#[derive(Debug, Clone, PartialEq, Eq)]
enum FileEnd {
    /// The shared limit held it back with this many bytes in its partial copy: it waits
    /// for a place again, to continue from there.
    Held(u64),
    /// It ended for good.
    Outcome(ItemOutcome),
    /// The user paused it with this many bytes in its partial copy.
    Paused(u64),
}

impl From<ItemOutcome> for FileEnd {
    fn from(outcome: ItemOutcome) -> Self {
        Self::Outcome(outcome)
    }
}

/// Times a file to or from a server is continued from its partial copy after failing
/// partway (usually a lost connection, which the next request logs in again for).
const PARTWAY_TRIES: u32 = 3;
/// Wait before each of those, so a lost connection is noticed as lost.
const PARTWAY_PAUSE: Duration = Duration::from_secs(2);

/// Room a job has to spare for copying a file in parts: its free slots, and free places
/// in the limit shared by every job; and where copies in parts record how far they got.
struct Spare {
    /// The file this room is for (each file has its own).
    item: usize,
    slots: Arc<Semaphore>,
    /// Most connections one file in parts may use (the sites' parts per file).
    max_parts: usize,
    ticket: Option<Arc<Ticket>>,
    records: Arc<SplitRecords>,
    /// How many of the job's files wait for a slot: they go before parts joining late.
    files_waiting: Arc<AtomicUsize>,
}

/// One extra part's hold on a slot (and a place, under a shared limit); let go when
/// dropped.
struct ExtraPart {
    _slot: tokio::sync::OwnedSemaphorePermit,
    place: Option<Place>,
}

impl Spare {
    /// Whether no file of the job waits for a slot (one freed may then go to a part).
    fn nobody_waiting(&self) -> bool {
        self.files_waiting.load(Ordering::Relaxed) == 0
    }

    /// Up to `wanted` extra parts, only from what is free now: parts never make whole
    /// files wait.
    fn take(&self, wanted: usize) -> Vec<ExtraPart> {
        let mut taken = Vec::new();
        while taken.len() < wanted {
            let Ok(slot) = Arc::clone(&self.slots).try_acquire_owned() else {
                break;
            };
            let place = match &self.ticket {
                Some(ticket) => match ticket.try_take_extra(self.item) {
                    Some(place) => Some(place),
                    None => break,
                },
                None => None,
            };
            taken.push(ExtraPart { _slot: slot, place });
        }
        taken
    }
}

/// Why [`copy_contents`] stopped before the end.
enum Unfinished {
    /// How the file's copy ended (including failing to open it: opening already logs
    /// in again when the connection was lost).
    End(FileEnd),
    /// Reading or writing failed partway, with this message.
    Partway(String),
}

impl From<ItemOutcome> for Unfinished {
    fn from(outcome: ItemOutcome) -> Self {
        Self::End(outcome.into())
    }
}

/// Where one file copy's time went.
#[derive(Debug, Clone, Copy, Default)]
struct FileTimes {
    /// Opening the source and the partial copy (for FTP, setting up a data connection).
    open: Duration,
    /// Moving the bytes, until the partial copy is closed.
    data: Duration,
    /// Giving the copy its real name and date (and deleting the source if moving).
    finish: Duration,
}

/// The copied files' times added up, to tell in the log whether a job was slowed by
/// starting each file or by moving the bytes.
#[derive(Debug, Default)]
struct JobTimes {
    files: usize,
    total: FileTimes,
}

impl JobTimes {
    fn add(&mut self, times: FileTimes) {
        self.files += 1;
        self.total.open += times.open;
        self.total.data += times.data;
        self.total.finish += times.finish;
    }

    /// Record the totals in the log.
    ///
    /// # Arguments
    ///
    /// * `took` - How long copying the files took
    /// * `most_at_once` - The most files copied at the same time
    fn log(&self, took: Duration, most_at_once: usize) {
        if self.files == 0 {
            return;
        }
        let files = self.files as f64;
        let average = |total: Duration| total.as_secs_f64() / files;
        tracing::info!(
            "file timing: {} files in {:.1} s ({:.2} per second), up to {most_at_once} at \
             once; per file on average open {:.2} s, data {:.2} s, finish {:.2} s",
            self.files,
            took.as_secs_f64(),
            files / took.as_secs_f64().max(0.001),
            average(self.total.open),
            average(self.total.data),
            average(self.total.finish),
        );
    }
}

/// What to do with one file of a copy job, decided before copying starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FileAction {
    /// Copy it; nothing is in the way.
    Copy,
    /// Copy it, replacing the file there.
    Overwrite,
    /// An identical copy is already there (an interrupted run finished it): nothing to
    /// copy, but a move still deletes the source.
    AlreadyThere,
}

/// Copy (or move) every planned item.
///
/// # Returns
///
/// Each item's outcome, by id
pub(super) async fn copy_items(
    job: &Job,
    items: &[PlanItem],
    src: &Endpoint,
    dst: &Endpoint,
    cancel: &CancelFlag,
    sink: &Sink,
) -> Vec<ItemOutcome> {
    let delete_source = job.kind == JobKind::Move;
    let verify = job.verify;
    let mut outcomes: Vec<Option<ItemOutcome>> = vec![None; items.len()];
    let finish = |outcomes: &mut Vec<Option<ItemOutcome>>, id: usize, outcome: ItemOutcome| {
        sink(TransferEvent::ItemFinished {
            id,
            outcome: outcome.clone(),
        });
        outcomes[id] = Some(outcome);
    };

    // 0. Moving within one side: what has nothing in its way is renamed into place,
    //    with everything inside it, instead of being copied.
    let children = children_of(items);
    let mut renamed = vec![false; items.len()];
    if delete_source && job.same_side {
        for id in rename_into_place(items, &children, src, cancel).await {
            renamed[id] = true;
            finish(&mut outcomes, id, ItemOutcome::Done);
        }
    }

    // 1. Settle every file already at the destination, one question at a time, before
    //    anything is copied.
    let actions = settle_conflicts(job, items, &renamed, cancel, sink, &mut |id, outcome| {
        finish(&mut outcomes, id, outcome);
    })
    .await;

    // 2. Folders, parents before children, so every file has somewhere to go.
    let failed_parent = |outcomes: &[Option<ItemOutcome>], item: &PlanItem| {
        item.parent
            .is_some_and(|parent| matches!(outcomes[parent], Some(ItemOutcome::Failed(_))))
    };
    for item in items
        .iter()
        .filter(|item| item.kind == ItemKind::Folder && !renamed[item.id])
    {
        if failed_parent(&outcomes, item) {
            outcomes[item.id] = Some(ItemOutcome::Failed(crate::tr!("error-parent-not-created")));
        } else if let Err(error) = dst.create_dir(&item.dest).await {
            tracing::warn!("{error}");
            outcomes[item.id] = Some(ItemOutcome::Failed(error));
        }
    }

    // 3. Files, several at a time, in order; each runs as its own task. A file the
    //    user pauses gives up its place and waits, with its partial copy, until it is
    //    resumed (then it continues where it stopped), stopped, or the job ends.
    //    As many at once as the server is set to; site to site, the lower of the two.
    let at_once = [src.files_at_once(), dst.files_at_once()]
        .into_iter()
        .flatten()
        .min()
        .unwrap_or(FILES_AT_ONCE);
    // A file copied in parts may use more connections than whole files do: up to the
    // sites' parts per file (site to site, the lower of the two).
    let max_parts = [src.parts_per_file(), dst.parts_per_file()]
        .into_iter()
        .flatten()
        .min()
        .unwrap_or(at_once);
    let connections = if job.split {
        at_once.max(max_parts)
    } else {
        at_once
    };
    tracing::debug!("copying up to {at_once} files at once, over up to {connections} connections");
    // Whole files hold one of each; the extra parts of a file in parts only a slot.
    let files = Arc::new(Semaphore::new(at_once));
    let slots = Arc::new(Semaphore::new(connections));
    let times = Arc::new(Mutex::new(JobTimes::default()));
    let files_started = Instant::now();
    let mut most_at_once = 0;
    let mut running = JoinSet::new();
    let mut waiting: VecDeque<(PlanItem, FileAction)> = VecDeque::new();
    for item in items.iter().filter(|item| item.kind == ItemKind::File) {
        let Some(action) = actions[item.id] else {
            // Already settled (skipped, failed or cancelled) while handling conflicts.
            continue;
        };
        if failed_parent(&outcomes, item) {
            let outcome = ItemOutcome::Failed(crate::tr!("error-parent-not-created"));
            finish(&mut outcomes, item.id, outcome);
            continue;
        }
        waiting.push_back((item.clone(), action));
    }
    let mut paused: Vec<(PlanItem, FileAction)> = Vec::new();
    // The job's place in the shared limit's line, if there is one; dropped at the end,
    // which takes its waiting files out of the line.
    let ticket = cancel
        .places()
        .map(|places| Arc::new(FilePlaces::join(places)));
    // Files waiting for a slot, seen by copies in parts before they take one freed.
    let files_waiting = Arc::new(AtomicUsize::new(0));
    // Without the app's records, a paused copy in parts still continues in this run.
    let records = cancel
        .split_records()
        .cloned()
        .unwrap_or_else(|| Arc::new(SplitRecords::in_memory()));
    let forget = |item: &PlanItem| {
        if let Some(ticket) = &ticket {
            ticket.forget(item.id);
        }
    };
    loop {
        // Start now: the job goes first in the shared limit's line.
        if cancel.take_start_now()
            && let Some(ticket) = &ticket
        {
            tracing::info!("starting a file of this job now, ahead of the others");
            ticket.start_now();
        }
        // Raise Priority on a file waiting for a place (held back, or not started): it
        // goes first, in this job and in the shared limit, the newest file elsewhere
        // stepping back to make room. (A file copying in parts takes its own request.)
        if let Some(index) = waiting
            .iter()
            .position(|(item, _)| cancel.take_raised(item.id))
            && let Some(raised) = waiting.remove(index)
        {
            if let Some(ticket) = &ticket {
                let free = files.available_permits().min(slots.available_permits());
                let held = ticket.prioritize(raised.0.id, 1, free);
                tracing::info!(
                    "raised above the others: {}, {held} other files held back",
                    raised.0.dest
                );
            }
            waiting.push_front(raised);
        }
        // Paused files that were resumed queue up again; stopped or cancelled ones end.
        let mut still_paused = Vec::new();
        for (item, action) in paused.drain(..) {
            let end = if cancel.is_cancelled() {
                ItemOutcome::Cancelled
            } else if cancel.is_item_stopped(item.id) {
                ItemOutcome::Stopped
            } else if cancel.is_item_paused(item.id) {
                still_paused.push((item, action));
                continue;
            } else {
                tracing::info!("resuming {}", item.dest);
                waiting.push_back((item, action));
                continue;
            };
            // Pausing the whole job keeps the partial copy for resuming it.
            if !cancel.is_paused() {
                let _ = dst.remove_file(&partial_path(&item.dest)).await;
                if job.split && item.size >= parts::SPLIT_FROM {
                    let _ = dst.remove_file(&parts_path(&item.dest)).await;
                    records.forget(&record::key(&item));
                }
            }
            finish(&mut outcomes, item.id, end);
        }
        paused = still_paused;

        // Start the files waiting their turn, while there is room.
        while let Some((item, action)) = waiting.pop_front() {
            if cancel.is_cancelled() {
                forget(&item);
                finish(&mut outcomes, item.id, ItemOutcome::Cancelled);
                continue;
            }
            if cancel.is_item_stopped(item.id) {
                tracing::info!("stopped by the user before copying: {}", item.source);
                forget(&item);
                finish(&mut outcomes, item.id, ItemOutcome::Stopped);
                continue;
            }
            if cancel.is_item_paused(item.id) {
                forget(&item);
                paused.push((item, action));
                continue;
            }
            let Ok(file) = Arc::clone(&files).try_acquire_owned() else {
                waiting.push_front((item, action));
                break;
            };
            let Ok(slot) = Arc::clone(&slots).try_acquire_owned() else {
                drop(file);
                waiting.push_front((item, action));
                break;
            };
            // Also a place within the limit shared by every job: without one, the file
            // waits in line (it asks again on the next round).
            let place = match &ticket {
                Some(ticket) => match ticket.try_take(item.id) {
                    Some(place) => Some(place),
                    None => {
                        drop((file, slot));
                        waiting.push_front((item, action));
                        break;
                    }
                },
                None => None,
            };
            let (src, dst, cancel, sink, times) = (
                src.clone(),
                dst.clone(),
                cancel.clone(),
                Arc::clone(sink),
                Arc::clone(&times),
            );
            let spare = job.split.then(|| Spare {
                item: item.id,
                slots: Arc::clone(&slots),
                max_parts,
                ticket: ticket.clone(),
                records: Arc::clone(&records),
                files_waiting: Arc::clone(&files_waiting),
            });
            running.spawn(async move {
                // Holding the slot and the place until the copy ends lets the next file
                // start.
                let _slot = (file, slot);
                let end = match action {
                    FileAction::AlreadyThere => {
                        tracing::info!("already copied earlier: {}", item.dest);
                        finish_source(&item, &src, delete_source).await.into()
                    }
                    FileAction::Copy | FileAction::Overwrite => {
                        let replace = action == FileAction::Overwrite;
                        copy_file(
                            &item,
                            &src,
                            &dst,
                            delete_source,
                            replace,
                            verify,
                            place.as_ref(),
                            spare.as_ref(),
                            &cancel,
                            &sink,
                            &times,
                        )
                        .await
                    }
                };
                (item, action, end)
            });
            // Counted by slots held, not tasks: a finished task stays in `running`
            // until joined, after its slot went to the next file.
            most_at_once = most_at_once.max(at_once - files.available_permits());
        }

        files_waiting.store(waiting.len(), Ordering::Relaxed);
        if running.is_empty() && waiting.is_empty() && paused.is_empty() {
            break;
        }
        // Wait for a file to end, but look at the paused ones every so often.
        match tokio::time::timeout(PAUSE_POLL, running.join_next()).await {
            Ok(Some(Ok((mut item, action, FileEnd::Paused(at))))) => {
                // Resuming continues from what the partial copy holds now.
                item.partial = at;
                paused.push((item, action));
            }
            Ok(Some(Ok((mut item, action, FileEnd::Held(at))))) => {
                // First of the job's files to continue, from its partial copy.
                tracing::info!(
                    "held back by the transfer limit at {at} bytes: {}",
                    item.dest
                );
                sink(TransferEvent::Held { id: item.id });
                item.partial = at;
                waiting.push_front((item, action));
            }
            Ok(Some(Ok((item, _, FileEnd::Outcome(outcome))))) => {
                finish(&mut outcomes, item.id, outcome);
            }
            // A copy task panicked: its item stays without an outcome and counts as not
            // done.
            Ok(Some(Err(error))) => tracing::error!("file copy task failed: {error}"),
            // Only paused files are left: wait for the user.
            Ok(None) => tokio::time::sleep(PAUSE_POLL).await,
            Err(_) => {}
        }
    }
    if let Ok(times) = times.lock() {
        times.log(files_started.elapsed(), most_at_once);
    }

    // 4. Folders last, deepest first: each is done once everything inside it is.
    for item in items
        .iter()
        .rev()
        .filter(|item| item.kind == ItemKind::Folder && !renamed[item.id])
    {
        let outcome = match &outcomes[item.id] {
            Some(failed) => failed.clone(),
            None => folder_outcome(item, &children[item.id], &outcomes, src, delete_source).await,
        };
        finish(&mut outcomes, item.id, outcome);
    }
    outcomes
        .into_iter()
        .map(|outcome| outcome.unwrap_or(ItemOutcome::Cancelled))
        .collect()
}

/// Move the job's sources that have nothing in their way at the destination by
/// renaming them, which is instant however big they are. A rename that fails (e.g.
/// between two disks) leaves the item to be copied and deleted instead.
///
/// # Arguments
///
/// * `children` - The items directly inside each item, by id
///
/// # Returns
///
/// The ids of every item moved: the renamed sources and everything inside them
async fn rename_into_place(
    items: &[PlanItem],
    children: &[Vec<usize>],
    src: &Endpoint,
    cancel: &CancelFlag,
) -> Vec<usize> {
    let mut moved = Vec::new();
    for item in items.iter().filter(|item| item.parent.is_none()) {
        if cancel.is_cancelled() {
            break;
        }
        if item.existing.is_some() || item.existing_is_dir || item.partial > 0 {
            continue;
        }
        if let Err(error) = src.rename(&item.source, &item.dest).await {
            tracing::debug!("{error}; copying instead");
            continue;
        }
        tracing::info!("moved {} -> {}", item.source, item.dest);
        let mut inside = vec![item.id];
        while let Some(id) = inside.pop() {
            moved.push(id);
            inside.extend(&children[id]);
        }
    }
    moved
}

/// Decide what to do with each file, asking about files already at the destination.
///
/// # Arguments
///
/// * `skip` - Items already dealt with, by id: they get no action
/// * `settled` - Called for files that need nothing more (skipped, failed, cancelled)
///
/// # Returns
///
/// The action for each file still to process, by id (`None` for settled files and
/// folders)
async fn settle_conflicts(
    job: &Job,
    items: &[PlanItem],
    skip: &[bool],
    cancel: &CancelFlag,
    sink: &Sink,
    settled: &mut impl FnMut(usize, ItemOutcome),
) -> Vec<Option<FileAction>> {
    let mut actions = vec![None; items.len()];
    let mut for_all: Option<ConflictChoice> = None;
    for item in items
        .iter()
        .filter(|item| item.kind == ItemKind::File && !skip[item.id])
    {
        if cancel.is_cancelled() {
            settled(item.id, ItemOutcome::Cancelled);
            continue;
        }
        if cancel.is_item_stopped(item.id) {
            settled(item.id, ItemOutcome::Stopped);
            continue;
        }
        if item.existing_is_dir {
            settled(
                item.id,
                ItemOutcome::Failed(crate::tr!("error-folder-there", name = item.name.clone())),
            );
            continue;
        }
        let Some(existing) = item.existing else {
            actions[item.id] = Some(FileAction::Copy);
            continue;
        };
        if job.resume && existing.same_as(&item.info()) {
            actions[item.id] = Some(FileAction::AlreadyThere);
            continue;
        }
        let choice = match for_all {
            Some(choice) => choice,
            None => {
                let answer = ask(item, existing, cancel, sink).await;
                if answer.apply_to_all {
                    for_all = Some(answer.choice);
                }
                answer.choice
            }
        };
        match choice {
            ConflictChoice::Overwrite => actions[item.id] = Some(FileAction::Overwrite),
            ConflictChoice::Skip => {
                tracing::info!("not overwriting {}", item.dest);
                settled(item.id, ItemOutcome::Skipped);
            }
            ConflictChoice::CancelJob => {
                tracing::info!("cancelled at the conflict over {}", item.dest);
                cancel.cancel();
                settled(item.id, ItemOutcome::Cancelled);
            }
        }
    }
    actions
}

/// Ask the front end what to do about a file already at the destination, and wait for
/// the answer. Cancelling the job, or an answer that never comes, cancels.
async fn ask(
    item: &PlanItem,
    existing: super::FileInfo,
    cancel: &CancelFlag,
    sink: &Sink,
) -> ConflictAnswer {
    let cancelled = ConflictAnswer {
        choice: ConflictChoice::CancelJob,
        apply_to_all: false,
    };
    let (sender, mut answer) = oneshot::channel();
    sink(TransferEvent::Conflict {
        id: item.id,
        existing,
        incoming: item.info(),
        reply: ConflictReply::new(sender),
    });
    loop {
        match tokio::time::timeout(ANSWER_POLL, &mut answer).await {
            Ok(Ok(answer)) => return answer,
            // The question was dropped unanswered.
            Ok(Err(_)) => return cancelled,
            Err(_) if cancel.is_cancelled() => return cancelled,
            Err(_) => {}
        }
    }
}

/// How a folder of a copy job ended, from the items inside it. A moved folder is
/// deleted once everything in it was moved.
async fn folder_outcome(
    folder: &PlanItem,
    children: &[usize],
    outcomes: &[Option<ItemOutcome>],
    src: &Endpoint,
    delete_source: bool,
) -> ItemOutcome {
    let inside = || children.iter().map(|&child| outcomes[child].as_ref());
    if inside().all(|outcome| outcome == Some(&ItemOutcome::Done)) {
        if !delete_source {
            return ItemOutcome::Done;
        }
        // Only an empty folder can be removed, so anything added to it since the job
        // was planned is never lost.
        return src
            .remove_dir(&folder.source)
            .await
            .map_or_else(ItemOutcome::Failed, |()| ItemOutcome::Done);
    }
    if inside().any(|outcome| matches!(outcome, Some(ItemOutcome::Failed(_)))) {
        ItemOutcome::Failed(crate::tr!("error-items-inside-failed"))
    } else if inside().any(|outcome| matches!(outcome, Some(ItemOutcome::Cancelled) | None)) {
        ItemOutcome::Cancelled
    } else if inside().any(|outcome| outcome == Some(&ItemOutcome::Stopped)) {
        // Stopped files are not there (or, when moving, still here with this folder).
        ItemOutcome::Stopped
    } else if delete_source {
        // Some files were skipped, so their sources (and this folder) stay.
        ItemOutcome::Skipped
    } else {
        ItemOutcome::Done
    }
}

/// The items directly inside each item, by id.
pub(super) fn children_of(items: &[PlanItem]) -> Vec<Vec<usize>> {
    let mut children = vec![Vec::new(); items.len()];
    for item in items {
        if let Some(parent) = item.parent {
            children[parent].push(item.id);
        }
    }
    children
}

/// A file whose copy is complete: delete the source if moving.
async fn finish_source(item: &PlanItem, src: &Endpoint, delete_source: bool) -> ItemOutcome {
    if delete_source && let Err(error) = src.remove_file(&item.source).await {
        tracing::warn!("{error}");
        return ItemOutcome::Failed(crate::tr!("error-copied-but", reason = error));
    }
    ItemOutcome::Done
}

/// Copy one file through its partial file, continuing an earlier partial copy when
/// there is one, then give it its real name (replacing the existing file if `replace`)
/// and delete the source if moving, once the copy is checked against it if `verify`
/// says so. A completed copy's times are added to `times`.
///
/// With `spare` (the job copies in parts), a large file is copied in parts over the
/// job's free connections, where that is faster (see [`copy_file_in_parts`]).
#[allow(clippy::too_many_arguments)]
async fn copy_file(
    item: &PlanItem,
    src: &Endpoint,
    dst: &Endpoint,
    delete_source: bool,
    replace: bool,
    verify: Verify,
    place: Option<&Place>,
    spare: Option<&Spare>,
    cancel: &CancelFlag,
    sink: &Sink,
    times: &Mutex<JobTimes>,
) -> FileEnd {
    let started = Instant::now();
    let finish = Finish {
        delete_source,
        replace,
        verify,
        started,
    };
    // A whole-file partial copy from an earlier run is continued as it is.
    let splittable = item.partial == 0
        && item.size >= parts::SPLIT_FROM
        && parts::faster_in_parts(src.parts_host(), dst.parts_host());
    if let Some(spare) = spare
        && splittable
    {
        let resumed = resumable_parts(item, dst, &spare.records).await;
        let wanted = resumed.as_ref().map_or_else(
            || parts::parts_for(item.size, spare.max_parts),
            |parts| {
                let left = parts.iter().filter(|part| !part.is_done()).count();
                left.min(spare.max_parts)
            },
        );
        let extra = spare.take(wanted.saturating_sub(1));
        // With no connection free yet, it starts as one part over its own: connections
        // freed later join in, each taking half of the part with the most left.
        if extra.is_empty() && resumed.is_none() {
            tracing::debug!(
                "no connection free yet to copy {} in parts: starting with one part",
                item.source
            );
        }
        let parts = PartsCopy {
            place,
            extra,
            resumed,
            spare,
        };
        return copy_file_in_parts(item, src, dst, parts, &finish, cancel, sink, times).await;
    }
    let partial = partial_path(&item.dest);
    let with_server = matches!(src, Endpoint::Remote(_)) || matches!(dst, Endpoint::Remote(_));
    let (mut have, mut tries) = (item.partial, 0);
    let (took, offset) = loop {
        // Given up when the user asks to end: the copy below then ends at once.
        let offset = cancel
            .unless_ended(item.id, resume_offset(item, have, src, dst, &partial))
            .await
            .unwrap_or(have);
        if offset > 0 {
            tracing::info!("resuming {} at {offset} of {} bytes", item.dest, item.size);
        } else {
            tracing::debug!("copying {} to {}", item.source, item.dest);
        }
        match copy_contents(item, src, dst, &partial, offset, place, cancel, sink).await {
            Ok(took) => break (took, offset),
            Err(Unfinished::Partway(error)) if with_server && tries < PARTWAY_TRIES => {
                tries += 1;
                tracing::warn!(
                    "{error}; continuing from the partial copy ({tries} of {PARTWAY_TRIES})"
                );
                let pause = tokio::time::sleep(PARTWAY_PAUSE);
                if cancel.unless_ended(item.id, pause).await.is_some() {
                    have = cancel
                        .unless_ended(item.id, dst.stat(&partial, false))
                        .await
                        .map_or(have, |node| node.map_or(0, |node| node.size));
                }
            }
            Err(Unfinished::Partway(error)) => {
                tracing::warn!("{error}; the partial copy is kept for resuming");
                return ItemOutcome::Failed(error).into();
            }
            Err(Unfinished::End(FileEnd::Held(at))) => return FileEnd::Held(at),
            Err(Unfinished::End(FileEnd::Paused(at))) => {
                tracing::info!("paused {} at {at} of {} bytes", item.dest, item.size);
                return FileEnd::Paused(at);
            }
            Err(Unfinished::End(FileEnd::Outcome(ItemOutcome::Cancelled)))
                if cancel.is_paused() =>
            {
                // Paused: the partial copy is what resuming continues from.
                tracing::info!("paused {} at its partial copy", item.dest);
                return ItemOutcome::Cancelled.into();
            }
            Err(Unfinished::End(FileEnd::Outcome(
                outcome @ (ItemOutcome::Cancelled | ItemOutcome::Stopped),
            ))) => {
                // Cancelling (or stopping this file) means the user wants the copy gone,
                // not kept for later.
                let _ = dst.remove_file(&partial).await;
                if outcome == ItemOutcome::Stopped {
                    tracing::info!("stopped by the user: {}", item.source);
                }
                return outcome.into();
            }
            Err(Unfinished::End(FileEnd::Outcome(outcome))) => {
                if let ItemOutcome::Failed(error) = &outcome {
                    tracing::warn!("{error}; the partial copy is kept for resuming");
                }
                return outcome.into();
            }
        }
    };
    put_in_place(
        item, src, dst, &partial, offset, took, &finish, cancel, sink, times,
    )
    .await
}

/// How a copied file is finished, the same whether it was copied whole or in parts.
#[derive(Clone, Copy)]
struct Finish {
    delete_source: bool,
    replace: bool,
    verify: Verify,
    /// When the file's copy started.
    started: Instant,
}

/// Give the finished copy at `from` its real name (replacing the existing file if
/// asked), its date, check it if asked, and delete the source if moving.
///
/// # Arguments
///
/// * `offset` - Bytes copied by an earlier, interrupted run (for the log)
/// * `took` - Where this run's time went
#[allow(clippy::too_many_arguments)]
async fn put_in_place(
    item: &PlanItem,
    src: &Endpoint,
    dst: &Endpoint,
    from: &SidePath,
    offset: u64,
    mut took: FileTimes,
    finish: &Finish,
    cancel: &CancelFlag,
    sink: &Sink,
    times: &Mutex<JobTimes>,
) -> FileEnd {
    let Finish {
        delete_source,
        replace,
        verify,
        started,
    } = *finish;
    let finishing = Instant::now();
    if replace && let Err(error) = dst.remove_file(&item.dest).await {
        return ItemOutcome::Failed(error).into();
    }
    if let Err(error) = dst.rename(from, &item.dest).await {
        return ItemOutcome::Failed(error).into();
    }
    if let Some(modified) = item.modified
        && let Err(error) = dst.set_modified(&item.dest, modified).await
    {
        // The copy itself is fine; only its date differs.
        tracing::debug!("{error}");
    }
    if verify.enabled {
        sink(TransferEvent::Verifying { id: item.id });
        let progress = |done| sink(TransferEvent::VerifyProgress { id: item.id, done });
        let verification = verify_or_skip(item, src, dst, verify, cancel, &progress).await;
        let mismatched = matches!(verification, Verification::Mismatched { .. });
        sink(TransferEvent::Verified {
            id: item.id,
            verification,
        });
        if mismatched {
            // The original stays, even when moving; so does the copy, to look at.
            return ItemOutcome::Failed(crate::tr!("verify-mismatch")).into();
        }
    }
    let outcome = finish_source(item, src, delete_source).await;
    if outcome == ItemOutcome::Done {
        took.finish = finishing.elapsed();
        log_copied(item, offset, started.elapsed(), took, delete_source);
        if let Ok(mut times) = times.lock() {
            times.add(took);
        }
    }
    outcome.into()
}

/// What a file is copied in parts with: its own place, the extra connections, the
/// parts of a copy under way if it continues one, and the job's room to spare (for
/// connections freed later, and where the parts are recorded).
struct PartsCopy<'a> {
    place: Option<&'a Place>,
    extra: Vec<ExtraPart>,
    resumed: Option<Vec<parts::Part>>,
    spare: &'a Spare,
}

/// The parts of `item`'s copy in parts under way, if it can be continued: its record
/// is for the source as it is now, and the copy is there at full size. A record that
/// cannot be used is forgotten.
async fn resumable_parts(
    item: &PlanItem,
    dst: &Endpoint,
    records: &SplitRecords,
) -> Option<Vec<parts::Part>> {
    let key = record::key(item);
    let record = records.get(&key)?;
    let copy = parts_path(&item.dest);
    let there = dst.stat(&copy, false).await.ok();
    if record.fits(item) && there.is_some_and(|node| node.size == item.size) {
        return Some(record.parts);
    }
    tracing::info!("{copy} cannot be continued (gone, or its source changed); starting over");
    records.forget(&key);
    None
}

/// Copy a large file in parts, one over each of the extra connections and one over the
/// file's own (or continue such a copy, as many parts at a time as there are
/// connections; connections freed later join in), check it, then finish it as any
/// copy.
///
/// A copy in parts paused, held back or failing partway is kept with its record, to be
/// continued; stopped or cancelled, it is deleted.
#[allow(clippy::too_many_arguments)]
async fn copy_file_in_parts(
    item: &PlanItem,
    src: &Endpoint,
    dst: &Endpoint,
    parts: PartsCopy<'_>,
    finish: &Finish,
    cancel: &CancelFlag,
    sink: &Sink,
    times: &Mutex<JobTimes>,
) -> FileEnd {
    let PartsCopy {
        place,
        extra,
        resumed,
        spare,
    } = parts;
    let copy = parts_path(&item.dest);
    let run = parts::Copying {
        item,
        src,
        dst,
        copy: &copy,
        cancel,
        sink,
    };
    let connections = 1 + extra.len();
    let fresh = resumed.is_none();
    let parts = resumed.unwrap_or_else(|| {
        parts::ranges(item.size, connections)
            .into_iter()
            .map(parts::Part::new)
            .collect()
    });
    // Copied before a restart: left out of this run's speed in the log.
    let done_before = parts.iter().map(parts::Part::done).sum();
    let recorder = parts::Recorder::new(&spare.records, item, &parts);
    let connections = parts::Connections {
        own: place,
        extra,
        spare: Some(spare),
        max: spare.max_parts,
        min_part: parts::MIN_PART,
    };
    // The extra connections are let go at its end: free again for other files, while
    // this one finishes.
    let copied = parts::copy_in_parts(&run, parts, fresh, connections, Some(&recorder)).await;
    let (mut took, mut pieces) = match copied {
        Ok(copied) => copied,
        Err(unfinished) => return give_up_parts(&run, &recorder, unfinished).await,
    };
    if let Err(error) = parts::cover_the_file(&pieces, item.size) {
        // Cannot happen unless the parts are wrong: never put such a copy in place.
        tracing::error!("{}: {error}", item.dest);
        return discard_parts(&run, &recorder, error).await;
    }
    // Always checked, whatever the site's setting: splitting is what could misplace
    // bytes. A piece that differs is copied again, and checked again, once.
    let checked = parts::check_pieces(item, dst, &copy, &pieces, cancel, sink).await;
    let bad = match checked {
        Ok(bad) => bad,
        Err(unfinished) => return give_up_parts(&run, &recorder, unfinished).await,
    };
    if !bad.is_empty() {
        let again = Instant::now();
        if let Err(unfinished) = parts::copy_again(&run, &bad, &mut pieces, place).await {
            return give_up_parts(&run, &recorder, unfinished).await;
        }
        took.data += again.elapsed();
        match parts::check_pieces(item, dst, &copy, &pieces, cancel, sink).await {
            Ok(still) if still.is_empty() => {}
            Ok(_) => {
                return discard_parts(&run, &recorder, crate::tr!("verify-parts-mismatch")).await;
            }
            Err(unfinished) => return give_up_parts(&run, &recorder, unfinished).await,
        }
    }
    recorder.forget();
    put_in_place(
        item,
        src,
        dst,
        &copy,
        done_before,
        took,
        finish,
        cancel,
        sink,
        times,
    )
    .await
}

/// End a copy in parts that did not complete, for the reason `unfinished`. Paused,
/// held back, or failing partway, the copy and its record are kept, to continue it;
/// the file ends with nothing in a whole-file partial copy. Stopped or cancelled
/// (unless the whole job was paused), the copy is deleted.
async fn give_up_parts(
    run: &parts::Copying<'_>,
    recorder: &parts::Recorder<'_>,
    unfinished: Unfinished,
) -> FileEnd {
    let item = run.item;
    match unfinished {
        Unfinished::Partway(error) => {
            tracing::warn!("{error}; the copy in parts is kept for resuming");
            ItemOutcome::Failed(error).into()
        }
        Unfinished::End(FileEnd::Paused(_)) => {
            tracing::info!("paused {}, copied in parts", item.dest);
            FileEnd::Paused(0)
        }
        Unfinished::End(FileEnd::Held(_)) => FileEnd::Held(0),
        Unfinished::End(FileEnd::Outcome(ItemOutcome::Cancelled)) if run.cancel.is_paused() => {
            tracing::info!("paused {}, copied in parts", item.dest);
            ItemOutcome::Cancelled.into()
        }
        Unfinished::End(FileEnd::Outcome(
            outcome @ (ItemOutcome::Cancelled | ItemOutcome::Stopped),
        )) => {
            // Cancelling (or stopping this file) means the user wants the copy gone.
            let _ = run.dst.remove_file(run.copy).await;
            recorder.forget();
            if outcome == ItemOutcome::Stopped {
                tracing::info!("stopped by the user: {}", item.source);
            }
            outcome.into()
        }
        Unfinished::End(FileEnd::Outcome(outcome)) => {
            if let ItemOutcome::Failed(error) = &outcome {
                tracing::warn!("{error}; the copy in parts is kept for resuming");
            }
            outcome.into()
        }
    }
}

/// Fail a copy in parts that cannot be right (`error` says why): it is deleted with
/// its record, so the file starts over next time.
async fn discard_parts(
    run: &parts::Copying<'_>,
    recorder: &parts::Recorder<'_>,
    error: String,
) -> FileEnd {
    tracing::warn!("{error}; the copy in parts starts over next time");
    let _ = run.dst.remove_file(run.copy).await;
    recorder.forget();
    ItemOutcome::Failed(error).into()
}

/// Check the copy at `item.dest` against `item.source` by their SHA-256 checksums
/// (both sides at once), and write what was found in the log, with the values.
/// `progress` gets the bytes read back so far, when a side is read back; if both are,
/// the slower one's, as the check ends when both are done.
pub(super) async fn verify_copy(
    item: &PlanItem,
    src: &Endpoint,
    dst: &Endpoint,
    verify: Verify,
    progress: &(dyn Fn(u64) + Send + Sync),
) -> Verification {
    let started = Instant::now();
    let limit = verify.read_back_up_to;
    // Bytes read back on each side so far; u64::MAX while a side is not reading back.
    let read = [AtomicU64::new(u64::MAX), AtomicU64::new(u64::MAX)];
    // Reported at most every PROGRESS_INTERVAL, as copying is.
    let reported = Mutex::new(Instant::now());
    let report = |side: usize, done: u64| {
        read[side].store(done, Ordering::Relaxed);
        let Ok(mut reported) = reported.lock() else {
            return;
        };
        if reported.elapsed() >= PROGRESS_INTERVAL {
            *reported = Instant::now();
            let slower = read[0]
                .load(Ordering::Relaxed)
                .min(read[1].load(Ordering::Relaxed));
            progress(slower);
        }
    };
    let (source, copy) = tokio::join!(
        checksum_for_check(src, &item.source, item.size, limit, |done| report(0, done)),
        checksum_for_check(dst, &item.dest, item.size, limit, |done| report(1, done)),
    );
    let took = started.elapsed().as_secs_f64();
    let what = format!("{} -> {}", item.source, item.dest);
    let sides = format!(
        "{}; {}; {took:.1} s",
        describe_checksum("source", src, &source),
        describe_checksum("copy", dst, &copy)
    );
    match (source, copy) {
        (Ok((source, _)), Ok((copy, _))) if source == copy => {
            tracing::info!("verified {what}: {sides}");
            Verification::Matched(source)
        }
        (Ok((source, _)), Ok((copy, _))) => {
            tracing::warn!("copy differs from its source, {what}: {sides}");
            Verification::Mismatched { source, copy }
        }
        (Err(NoChecksum::Failed(reason)), _) | (_, Err(NoChecksum::Failed(reason))) => {
            tracing::info!("not verified {what}: {sides}");
            Verification::Unchecked(reason)
        }
        _ => {
            tracing::info!("not verified {what}: {sides}");
            Verification::LargeFile
        }
    }
}

/// [`verify_copy`], given up (as unchecked) once the user stops the item or the job:
/// reading a large file back can take long.
async fn verify_or_skip(
    item: &PlanItem,
    src: &Endpoint,
    dst: &Endpoint,
    verify: Verify,
    cancel: &CancelFlag,
    progress: &(dyn Fn(u64) + Send + Sync),
) -> Verification {
    let checking = verify_copy(item, src, dst, verify, progress);
    tokio::pin!(checking);
    loop {
        if cancel.is_item_stopped(item.id) || cancel.is_cancelled() {
            tracing::info!(
                "not verified {} -> {}: skipped by the user",
                item.source,
                item.dest
            );
            return Verification::Unchecked(crate::tr!("verify-skipped"));
        }
        if let Ok(verification) = tokio::time::timeout(ANSWER_POLL, &mut checking).await {
            return verification;
        }
    }
}

/// How a checksum for checking a copy was had.
enum How {
    /// Computed where the file is (by the server, or here for this computer's files).
    Computed,
    /// The server could not: the file was read back here and hashed.
    ReadBack,
}

/// Why a side of a copy has no checksum.
enum NoChecksum {
    /// It could not be had, for this reason.
    Failed(String),
    /// The server cannot compute it, and the file is larger than what is read back.
    Large,
}

/// The checksum of a file for checking a copy: computed where it is, or, for a server
/// that cannot, by reading it back if `read_back_up_to` allows its `size`; `progress`
/// then gets the bytes read back so far.
async fn checksum_for_check(
    endpoint: &Endpoint,
    path: &SidePath,
    size: u64,
    read_back_up_to: Option<u64>,
    progress: impl FnMut(u64),
) -> Result<(Checksum, How), NoChecksum> {
    let reason = match endpoint.sha256(path).await {
        Ok(checksum) => return Ok((checksum, How::Computed)),
        Err(reason) => reason,
    };
    // Reading back is for servers; here, the file was just read.
    if matches!(endpoint, Endpoint::Local) {
        return Err(NoChecksum::Failed(reason));
    }
    match read_back_up_to {
        None => Err(NoChecksum::Failed(reason)),
        Some(limit) if size > limit => Err(NoChecksum::Large),
        Some(_) => {
            tracing::debug!("{path}: {reason}; reading it back to check it");
            endpoint
                .read_back_sha256(path, progress)
                .await
                .map(|checksum| (checksum, How::ReadBack))
                .map_err(NoChecksum::Failed)
        }
    }
}

/// One side of a check, for the log, e.g. "copy SHA-256 9f86…, read back from
/// example.com".
fn describe_checksum(
    side: &str,
    endpoint: &Endpoint,
    found: &Result<(Checksum, How), NoChecksum>,
) -> String {
    let place = endpoint.place();
    match found {
        Ok((checksum, How::Computed)) => format!("{side} SHA-256 {checksum}, computed on {place}"),
        Ok((checksum, How::ReadBack)) => {
            format!("{side} SHA-256 {checksum}, read back from {place}")
        }
        Err(NoChecksum::Failed(reason)) => format!("{side} on {place}: {reason}"),
        Err(NoChecksum::Large) => {
            format!("{side} on {place}: no checksum there, and larger than what is read back")
        }
    }
}

/// Record a finished file copy in the log: what went where, how big, how fast, and
/// where the time went.
///
/// # Arguments
///
/// * `offset` - Bytes copied by an earlier, interrupted attempt
/// * `took` - How long this attempt took
/// * `parts` - That time split into opening, moving the bytes and finishing
/// * `moved` - The source was deleted afterwards
fn log_copied(item: &PlanItem, offset: u64, took: Duration, parts: FileTimes, moved: bool) {
    let sent = item.size.saturating_sub(offset);
    let seconds = took.as_secs_f64();
    // Nothing sent (a resumed copy that already had every byte): no speed to speak of.
    let speed = if seconds > 0.0 && sent > 0 {
        // Rounded to whole bytes for display.
        format!(", {}/s", format_size((sent as f64 / seconds) as u64))
    } else {
        String::new()
    };
    let resumed = if offset > 0 {
        format!(", resumed at {}", format_size(offset))
    } else {
        String::new()
    };
    tracing::info!(
        "{} {} -> {}: {} in {seconds:.1} s (open {:.2} s, data {:.2} s, finish {:.2} s){speed}{resumed}",
        if moved { "moved" } else { "copied" },
        item.source,
        item.dest,
        format_size(item.size),
        parts.open.as_secs_f64(),
        parts.data.as_secs_f64(),
        parts.finish.as_secs_f64(),
    );
}

/// Where to continue an earlier partial copy of `offset` bytes: there, if it is not
/// longer than the source and its last bytes match the source's; otherwise 0 (start
/// over).
async fn resume_offset(
    item: &PlanItem,
    offset: u64,
    src: &Endpoint,
    dst: &Endpoint,
    partial: &SidePath,
) -> u64 {
    if offset == 0 || offset > item.size {
        return 0;
    }
    let check = RESUME_CHECK_BYTES.min(offset);
    // Bounded by RESUME_CHECK_BYTES, so it always fits a `usize`.
    let len = usize::try_from(check).unwrap_or(0);
    let start = offset - check;
    match (
        src.read_range(&item.source, start, len).await,
        dst.read_range(partial, start, len).await,
    ) {
        (Ok(source), Ok(copy)) if source == copy => offset,
        _ => {
            tracing::info!("{} does not match its source; starting over", partial);
            0
        }
    }
}

/// How a copy ends when the user asked it to while it waited on a server.
///
/// # Arguments
///
/// * `cancel` - What the user asked
/// * `item` - The file
/// * `done` - Bytes in the partial copy that are known to be right
fn ended(cancel: &CancelFlag, item: &PlanItem, done: u64) -> Unfinished {
    if cancel.is_cancelled() {
        ItemOutcome::Cancelled.into()
    } else if cancel.is_item_stopped(item.id) {
        ItemOutcome::Stopped.into()
    } else {
        Unfinished::End(FileEnd::Paused(done))
    }
}

/// Stream a file's bytes from `src` to `partial` starting at `offset`, reporting
/// progress.
///
/// # Returns
///
/// How long opening and moving the bytes took (finishing is left at zero)
///
/// # Errors
///
/// Returns why the copy did not complete: how it ended (an outcome, or paused), or
/// that it failed partway
#[allow(clippy::too_many_arguments)]
async fn copy_contents(
    item: &PlanItem,
    src: &Endpoint,
    dst: &Endpoint,
    partial: &SidePath,
    offset: u64,
    place: Option<&Place>,
    cancel: &CancelFlag,
    sink: &Sink,
) -> Result<FileTimes, Unfinished> {
    if offset > 0 && offset == item.size {
        // An interrupted copy got every byte (it only missed the end): nothing is left
        // to move, and asking a server for none can fail.
        sink(TransferEvent::Resumed {
            id: item.id,
            from: offset,
        });
        sink(TransferEvent::Progress {
            id: item.id,
            done: offset,
        });
        return Ok(FileTimes::default());
    }
    let failed = ItemOutcome::Failed;
    let opening = Instant::now();
    // Each wait on a server gives way when the user cancels, pauses or stops: a stalled
    // server could otherwise keep the request waiting until its timeout (minutes).
    let mut reader = cancel
        .unless_ended(item.id, src.open_at(&item.source, offset))
        .await
        .ok_or_else(|| ended(cancel, item, offset))?
        .map_err(failed)?;
    let mut writer = cancel
        .unless_ended(item.id, dst.open_write_at(partial, offset))
        .await
        .ok_or_else(|| ended(cancel, item, offset))?
        .map_err(failed)?;
    let open = opening.elapsed();
    let moving = Instant::now();
    // No read-ahead queue of our own: the SFTP library already keeps several requests in
    // flight, and measured site to site (2026-10, 25 ms each way) a queue made copies
    // about 10% slower. See the live_relay_speed test.
    let mut buffer = vec![0; CHUNK_BYTES];
    let direction = Endpoint::direction(src, dst);
    let mut done = offset;
    if offset > 0 {
        sink(TransferEvent::Resumed {
            id: item.id,
            from: offset,
        });
    }
    let mut reported = Instant::now();
    loop {
        if cancel.is_cancelled() {
            if cancel.is_paused() {
                // Kept for resuming: make sure what was written is in the file.
                let _ = writer.shutdown().await;
            }
            return Err(ItemOutcome::Cancelled.into());
        }
        if cancel.is_item_stopped(item.id) {
            return Err(ItemOutcome::Stopped.into());
        }
        if cancel.is_item_paused(item.id) {
            writer.shutdown().await.map_err(|error| {
                ItemOutcome::Failed(crate::i18n::cannot("finish", partial, &error))
            })?;
            sink(TransferEvent::Progress { id: item.id, done });
            return Err(Unfinished::End(FileEnd::Paused(done)));
        }
        if place.is_some_and(Place::is_held) {
            writer.shutdown().await.map_err(|error| {
                ItemOutcome::Failed(crate::i18n::cannot("finish", partial, &error))
            })?;
            sink(TransferEvent::Progress { id: item.id, done });
            return Err(Unfinished::End(FileEnd::Held(done)));
        }
        // Less at a time under a low speed limit (it may change while copying).
        let wanted = cancel.chunk(direction, CHUNK_BYTES);
        let read = match cancel
            .unless_ended(item.id, reader.read(&mut buffer[..wanted]))
            .await
        {
            // Asked to end: the checks above end the copy the way that was asked.
            None => continue,
            Some(Ok(read)) => read,
            Some(Err(error)) => {
                // What was written stays in the partial copy, to continue from.
                let _ = writer.shutdown().await;
                let error = crate::i18n::cannot("read", &item.source, &error);
                return Err(Unfinished::Partway(error));
            }
        };
        if read == 0 {
            break;
        }
        match cancel
            .unless_ended(item.id, writer.write_all(&buffer[..read]))
            .await
        {
            // Asked to end: the chunk may be partly written; `done` stays before it.
            None => continue,
            Some(written) => written.map_err(|error| {
                Unfinished::Partway(crate::i18n::cannot("write", partial, &error))
            })?,
        }
        done += read as u64;
        if reported.elapsed() >= PROGRESS_INTERVAL {
            sink(TransferEvent::Progress { id: item.id, done });
            reported = Instant::now();
        }
        cancel.throttle(item.id, direction, read as u64).await;
    }
    // Waits for the last writes to be acknowledged and closes the file.
    writer
        .shutdown()
        .await
        .map_err(|error| Unfinished::Partway(crate::i18n::cannot("finish", partial, &error)))?;
    sink(TransferEvent::Progress { id: item.id, done });
    Ok(FileTimes {
        open,
        data: moving.elapsed(),
        finish: Duration::ZERO,
    })
}

/// Delete every planned item: contents before the folders holding them.
///
/// # Returns
///
/// Each item's outcome, by id
pub(super) async fn delete_items(
    items: &[PlanItem],
    src: &Endpoint,
    cancel: &CancelFlag,
    sink: &Sink,
) -> Vec<ItemOutcome> {
    let mut outcomes = vec![ItemOutcome::Cancelled; items.len()];
    let children = children_of(items);
    // Children always come after their parent, so going backwards empties each folder
    // before it is removed.
    for item in items.iter().rev() {
        let inside = || children[item.id].iter().map(|&child| &outcomes[child]);
        let outcome = if cancel.is_cancelled() {
            ItemOutcome::Cancelled
        } else if cancel.is_item_stopped(item.id)
            || (item.kind == ItemKind::Folder
                && inside().any(|outcome| *outcome == ItemOutcome::Stopped)
                && inside()
                    .all(|outcome| matches!(outcome, ItemOutcome::Done | ItemOutcome::Stopped)))
        {
            // Left as it is, with whatever the user stopped inside it.
            ItemOutcome::Stopped
        } else {
            match item.kind {
                ItemKind::File => src.remove_file(&item.source).await,
                ItemKind::Folder if inside().all(|outcome| *outcome == ItemOutcome::Done) => {
                    src.remove_dir(&item.source).await
                }
                ItemKind::Folder => Err(crate::tr!("error-items-inside-not-deleted")),
            }
            .map_or_else(ItemOutcome::Failed, |()| ItemOutcome::Done)
        };
        match &outcome {
            ItemOutcome::Done => tracing::info!(
                "deleted {}{}",
                if item.kind == ItemKind::Folder {
                    "folder "
                } else {
                    ""
                },
                item.source
            ),
            ItemOutcome::Failed(error) => tracing::warn!("{error}"),
            ItemOutcome::Stopped => tracing::info!("not deleted (stopped): {}", item.source),
            ItemOutcome::Skipped | ItemOutcome::Cancelled => {}
        }
        sink(TransferEvent::ItemFinished {
            id: item.id,
            outcome: outcome.clone(),
        });
        outcomes[item.id] = outcome;
    }
    outcomes
}
