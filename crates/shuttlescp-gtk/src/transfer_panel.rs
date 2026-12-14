//! The transfer lists: Queue (jobs running), Completed and Failed. Each job shows its
//! folders and files as a tree with a progress bar per item, speeds, and a time-left
//! estimate for long transfers. A finished job flashes green (or red), fades, and moves
//! from the Queue to Completed (or Failed, where it can be retried).
//!
//! Every job runs as its own background task (see [`shuttlescp_core::transfer`]), so jobs
//! proceed side by side; their progress arrives here as command messages.
//!
//! Each list is a [`gtk::ListView`] of the rows currently expanded: only the rows on
//! screen have widgets, so a job with hundreds of thousands of files stays fast.
//! Progress updates go straight to the widgets of visible rows.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use relm4::gtk::prelude::*;
use relm4::gtk::{gio, glib};
use relm4::prelude::*;

use shuttlescp_core::format::{format_duration, format_size};
use shuttlescp_core::path::SidePath;
use shuttlescp_core::pending::{PendingJob, PendingTransfers};
use shuttlescp_core::remote::Remote;
use shuttlescp_core::sites::{SiteVerify, new_site_id};
use shuttlescp_core::transfer::{
    self, Bandwidth, CancelFlag, FilePlaces, ItemKind, ItemOutcome, Job, JobKind, JobSummary,
    PartProgress, PlanItem, RateMeter, SavedPermissions, Side, TransferEvent, Verification, Verify,
    WhenDone, WhenDoneRemotes, WhenDoneStep,
};

use crate::confirm_dialog::{self, Confirmation};
use crate::conflict_dialog;
use crate::name_dialog::{self, NamePrompt};
use crate::permissions_dialog;
use crate::tooltip::TooltipExt;
use shuttlescp_core::tr;

/// Jobs with more items than this start with their folders collapsed.
const EXPAND_LIMIT: usize = 200;
/// Width of the progress bars, in pixels.
const BAR_WIDTH: i32 = 160;
/// Gap between the bars of a file copied in parts, in pixels.
const PART_GAP: i32 = 2;
/// Indent of each tree level, in pixels.
const INDENT: i32 = 18;
/// Width of the slot at the end of each line for the result icon (or its buttons: at
/// most Raise Priority, Pause and Cancel), so bars and texts stay lined up whatever it
/// shows.
const END_SLOT_WIDTH: i32 = 72;
/// A finished job flashes (green, or red if it failed) in the Queue this long...
const FLASH_FOR: Duration = Duration::from_millis(900);
/// ...or this long when it ended with an error, so the message can be read.
const ERROR_FLASH_FOR: Duration = Duration::from_secs(4);
/// ...then fades out this long (matching style.css) before moving to Completed or Failed.
const FADE_FOR: Duration = Duration::from_millis(450);
/// The Completed list keeps this many jobs; older ones are dropped.
const MAX_COMPLETED: usize = 500;
/// Width of the slot for the expander arrow; files get an empty one, so their names
/// line up with folder names.
const EXPANDER_SLOT_WIDTH: i32 = 20;
/// Shortest time between two requests to refresh the pane a job writes to, so a job of
/// many small files does not keep re-reading the folder.
const TARGET_REFRESH_INTERVAL: Duration = Duration::from_secs(1);
/// Icon of a finished item.
const DONE_ICON: &str = "object-select-symbolic";
/// Icon of a failed item.
const FAILED_ICON: &str = "dialog-error-symbolic";
/// Icon of a cancelled or skipped item.
const STOPPED_ICON: &str = "process-stop-symbolic";
/// Status icon of a file waiting in a paused job.
const PAUSED_ICON: &str = "media-playback-pause-symbolic";
/// How long giving up all jobs waits for the cancelled copies to stop before deleting
/// what they left.
const DISCARD_SETTLE: Duration = Duration::from_millis(800);
/// Name of the panel's action group, used by the row buttons.
const ACTION_GROUP: &str = "transfers";

/// The three transfer lists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListKind {
    /// Jobs running (and just finished, on their way out).
    Queue,
    /// Jobs that finished without problems.
    Completed,
    /// Jobs that failed or were cancelled; they can be retried.
    Failed,
}

impl ListKind {
    /// Position in arrays indexed by list.
    fn index(self) -> usize {
        match self {
            Self::Queue => 0,
            Self::Completed => 1,
            Self::Failed => 2,
        }
    }
}

/// The unfinished-transfers file, shared by the transfer panels of every session so
/// they never overwrite each other's records.
///
/// A record is *claimed* while a job using it is in some panel's lists, so another
/// session connected to the same site does not offer to resume it as well.
#[derive(Debug)]
pub struct PendingStore {
    path: PathBuf,
    transfers: RefCell<PendingTransfers>,
    claimed: RefCell<HashSet<String>>,
}

impl PendingStore {
    /// Read the file at `path` (see [`PendingTransfers::load`]).
    pub fn load(path: PathBuf) -> Rc<Self> {
        Rc::new(Self {
            transfers: RefCell::new(PendingTransfers::load(&path)),
            path,
            claimed: RefCell::default(),
        })
    }

    /// Record a job, claimed by the panel showing it.
    fn add(&self, pending: PendingJob) {
        self.claimed.borrow_mut().insert(pending.key.clone());
        self.transfers.borrow_mut().add(pending);
    }

    /// Change a recorded job's When Done actions.
    fn set_when_done(&self, key: &str, when_done: WhenDone) {
        self.transfers.borrow_mut().set_when_done(key, when_done);
    }

    /// Forget a job's record.
    fn remove(&self, key: &str) {
        self.claimed.borrow_mut().remove(key);
        self.transfers.borrow_mut().remove(key);
    }

    /// Let other sessions offer a record again (its panel is gone).
    fn release(&self, key: &str) {
        self.claimed.borrow_mut().remove(key);
    }

    /// Whether some panel shows a job using this record.
    fn is_claimed(&self, key: &str) -> bool {
        self.claimed.borrow().contains(key)
    }

    /// A site's records that no panel shows: its interrupted jobs. With
    /// `left_site_id`, those of that site-to-site pair instead.
    fn unclaimed_for_site(&self, left_site_id: Option<&str>, site_id: &str) -> Vec<PendingJob> {
        let claimed = self.claimed.borrow();
        self.transfers
            .borrow()
            .for_sites(left_site_id, site_id)
            .filter(|pending| !claimed.contains(&pending.key))
            .cloned()
            .collect()
    }

    /// Forget the unclaimed records of these sites that `job` replaces: earlier
    /// interrupted runs over the same files (`job` continues their partial files).
    ///
    /// # Returns
    ///
    /// The keys forgotten
    fn supersede(&self, left_site_id: Option<&str>, site_id: &str, job: &Job) -> Vec<String> {
        let replaced: Vec<String> = {
            let claimed = self.claimed.borrow();
            self.transfers
                .borrow()
                .for_sites(left_site_id, site_id)
                .filter(|pending| !claimed.contains(&pending.key))
                .filter(|pending| pending.job.conflicts_with(job))
                .map(|pending| pending.key.clone())
                .collect()
        };
        for key in &replaced {
            tracing::info!("an unfinished transfer is replaced by a new one over the same files");
            self.transfers.borrow_mut().remove(key);
        }
        replaced
    }

    /// Every record no panel shows, oldest first: the interrupted jobs of all sites, for
    /// the Login dialog's Unfinished tab.
    pub fn unclaimed(&self) -> Vec<PendingJob> {
        let claimed = self.claimed.borrow();
        self.transfers
            .borrow()
            .all()
            .filter(|pending| !claimed.contains(&pending.key))
            .cloned()
            .collect()
    }

    /// Whether the record is still kept (the Login dialog may have discarded it).
    fn contains(&self, key: &str) -> bool {
        self.transfers
            .borrow()
            .all()
            .any(|pending| pending.key == key)
    }

    /// Forget records given up from the Login dialog, and write the file.
    pub fn forget(&self, keys: &[String]) {
        for key in keys {
            self.remove(key);
        }
        self.save();
    }

    /// Write the file, logging (not failing) on error.
    fn save(&self) {
        if let Err(error) = self.transfers.borrow().save(&self.path) {
            tracing::warn!("cannot record unfinished transfers: {error}");
        }
    }
}

/// The server connection jobs use.
#[derive(Debug, Clone)]
pub struct PanelConnection {
    /// Id of the connected site, to record unfinished jobs against.
    pub site_id: String,
    /// The open session.
    pub remote: Remote,
    /// The server's name, for the titles of site-to-site jobs.
    pub name: String,
    /// The site's choice for checking copies.
    pub verify: SiteVerify,
    /// In a site-to-site session, the left pane's server (the fields above are the right
    /// pane's).
    pub left: Option<LeftConnection>,
}

/// The left pane's server of a site-to-site session.
#[derive(Debug, Clone)]
pub struct LeftConnection {
    /// Id of its site, recorded with unfinished jobs next to the right one's.
    pub site_id: String,
    /// The open session.
    pub remote: Remote,
    /// The server's name, for the titles of site-to-site jobs.
    pub name: String,
    /// The site's choice for checking copies.
    pub verify: SiteVerify,
}

/// Messages handled by the transfers panel.
#[derive(Debug)]
pub enum TransferPanelMsg {
    /// Run a job.
    Start(Job),
    /// Stop the job with this id (or forget it, if it is paused).
    Cancel(u64),
    /// Pause the job with this id: it stops, keeping its partial copies, and waits in
    /// the Queue to be resumed.
    Pause(u64),
    /// Pause one file (or every file in a folder) of a running job; the rest goes on.
    PauseItem {
        /// The job.
        job: u64,
        /// The file or folder.
        item: usize,
    },
    /// Let a paused file (or folder) continue.
    ResumeItem {
        /// The job.
        job: u64,
        /// The file or folder.
        item: usize,
    },
    /// Leave one file (or a folder, with everything in it) out of a running job; the
    /// rest goes on.
    StopItem {
        /// The job.
        job: u64,
        /// The file or folder.
        item: usize,
    },
    /// Run an unfinished job again, continuing where it stopped.
    /// Start this waiting, held-back or paused job now, ahead of the others: at the
    /// transfer limit, the job started last steps back ("Start now").
    StartNow(u64),
    /// Raise a file copied in parts above the others: other files step back, as many
    /// as it can use more connections, and their places go to its parts.
    RaisePriority {
        /// The job.
        job: u64,
        /// The file.
        item: usize,
    },
    Retry(u64),
    /// Show or hide the contents of a job (`item` is `None`) or folder.
    Toggle {
        /// The job.
        job: u64,
        /// The folder, or `None` for the whole job.
        item: Option<usize>,
    },
    /// Remove every job from the Completed or Failed list.
    Clear(ListKind),
    /// Remove one finished job from its list.
    Dismiss(u64),
    /// Start fading out a finished job in the Queue.
    Fade(u64),
    /// Move a finished job from the Queue to Completed or Failed.
    Shelve(u64),
    /// A server was connected, or (`None`) disconnected: jobs using the old one stop.
    Connection(Option<PanelConnection>),
    /// Resume the jobs interrupted in an earlier session.
    ResumeInterrupted,
    /// Resume these of them (by record key), picked in the Login dialog; the banner
    /// keeps offering the rest.
    ResumeChosen(Vec<String>),
    /// Forget the jobs interrupted in an earlier session.
    DiscardInterrupted,
    /// Leave finished files out of the Queue (`true`), or show them again. Sent by the
    /// main window's "Hide finished files" box, which sits in the bottom tab row.
    HideFinished(bool),
    /// Give up every unfinished job (running or paused) before the app quits: stop
    /// them, forget their records and delete their partial files; then report
    /// [`TransferPanelOutput::Discarded`].
    DiscardAll,
    /// Development aid for the UI gallery: show a made-up download of files copied in
    /// parts (nothing is copied).
    #[cfg(debug_assertions)]
    GalleryParts,
    /// Development aid for the UI gallery: open the made-up download's right-click menu.
    #[cfg(debug_assertions)]
    GalleryMenu,
    /// The user picked a When Done action for a job (right-click its line): ask for its
    /// details.
    AskWhenDone {
        /// The job.
        job: u64,
        /// Which action.
        action: WhenDoneChoice,
    },
    /// Add (or replace) one of a job's When Done actions, as the user chose it.
    SetWhenDone {
        /// The job.
        job: u64,
        /// The action.
        change: WhenDoneChange,
    },
    /// Undo one of a job's When Done actions before it runs (the copy is left as it is).
    RemoveWhenDone {
        /// The job.
        job: u64,
        /// Which action.
        action: WhenDoneChoice,
    },
    /// Sudo wants a password for a job's When Done permissions: ask for it (`again`
    /// after a wrong one).
    WhenDoneSudoPassword {
        /// The job.
        job: u64,
        /// The last password was wrong.
        again: bool,
    },
    /// Sudo's password was given: carry out a job's When Done actions with it.
    RunWhenDone {
        /// The job.
        job: u64,
        /// The password.
        password: secrecy::SecretString,
    },
    /// A step of a job's When Done actions started.
    WhenDoneStepStarted {
        /// The job.
        job: u64,
        /// The step.
        step: WhenDoneStep,
    },
    /// A job's When Done actions ended: all done, or why one failed.
    WhenDoneEnded {
        /// The job.
        job: u64,
        /// What happened.
        result: Result<(), String>,
    },
}

/// A When Done action picked from a job's right-click menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WhenDoneChoice {
    /// Rename the copy.
    Rename,
    /// Change the copies' permissions.
    Permissions,
    /// Delete the sources.
    DeleteSource,
}

/// A When Done action as the user set it up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WhenDoneChange {
    /// Rename the copy to this.
    Rename(String),
    /// Change the copies' permissions so.
    Permissions(SavedPermissions),
    /// Delete the sources.
    DeleteSource,
}

/// How a job's When Done actions are going.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
enum WhenDoneStatus {
    /// Waiting for every file to arrive (or none chosen).
    #[default]
    Waiting,
    /// Waiting for sudo's password.
    AskingSudo,
    /// Under way.
    Running(WhenDoneStep),
    /// All done.
    Done,
    /// One failed, for this reason.
    Failed(String),
}

impl WhenDoneStatus {
    /// Whether they are being carried out (asking for sudo's password included).
    fn under_way(&self) -> bool {
        matches!(self, Self::AskingSudo | Self::Running(_))
    }
}

/// Which When Done entries a job's right-click menu offers.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct WhenDoneMenu {
    rename: bool,
    /// The one item a rename would rename is a folder (else a file).
    rename_folder: bool,
    permissions: bool,
    delete_source: bool,
    /// The actions waiting can be undone, one by one.
    undo: bool,
}

/// Notifications sent to the main window.
#[derive(Debug)]
pub enum TransferPanelOutput {
    /// A job finished; the file panes may need refreshing.
    JobFinished,
    /// A job wrote something new on this side (its first data, or a whole item): the
    /// pane there should refresh to show it.
    TargetChanged(Side),
    /// The files and folders running jobs use changed: the panes show them as busy.
    InUse {
        /// In the left pane: on this computer (site to site, on the left server).
        local: Vec<SidePath>,
        /// In the right pane: on the server.
        remote: Vec<SidePath>,
    },
    /// Which ways running site-to-site jobs copy: left to right, right to left.
    Relaying {
        /// From the left pane's server to the right pane's.
        to_right: bool,
        /// From the right pane's server to the left pane's.
        to_left: bool,
    },
    /// [`TransferPanelMsg::DiscardAll`] is done.
    Discarded,
    /// The number of jobs in the lists changed.
    Counts {
        /// Jobs still running.
        running: usize,
        /// Jobs paused, waiting in the Queue to be resumed.
        paused: usize,
        /// Jobs in the Completed list.
        completed: usize,
        /// Jobs in the Failed list.
        failed: usize,
    },
}

/// Identifies a row: a job's header line, or one of its items.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct RowKey {
    job: u64,
    item: Option<usize>,
}

/// One file or folder of a job.
struct ItemState {
    name: String,
    source: SidePath,
    /// Where it is copied to (for checking it on request).
    dest: SidePath,
    kind: ItemKind,
    parent: Option<usize>,
    depth: i32,
    /// Bytes in all (a folder: the files inside it) and done.
    size: u64,
    done: u64,
    /// Speed, from the first progress report on (for folders: from the start).
    meter: Option<RateMeter>,
    outcome: Option<ItemOutcome>,
    expanded: bool,
    /// Waiting for the user to decide about an existing file.
    asking: bool,
    /// Paused by the user, waiting to be resumed.
    paused: bool,
    /// Held back by the transfer limit: it waits for a place, to continue from its
    /// partial copy.
    held: bool,
    /// Its copy is being checked against it.
    verifying: bool,
    /// While its copy is checked by reading it back: the bytes read back so far.
    verify_done: Option<u64>,
    /// What checking its copy found.
    verification: Option<Verification>,
    /// Copied in parts: where each part has got to (empty for a file copied whole). Its
    /// bar shows them, until they are checked.
    parts: Vec<PartProgress>,
}

/// One job in the list.
struct JobState {
    job: Job,
    /// Its entry in the unfinished-transfers file, if it uses the server.
    pending_key: Option<String>,
    cancel: CancelFlag,
    /// Cancelled by the user (not by a disconnect), so it is not offered for resuming.
    user_cancelled: bool,
    /// Paused by the user: once stopped it waits in the Queue to be resumed (and is
    /// offered for resuming after a restart).
    paused: bool,
    items: Vec<ItemState>,
    children: Vec<Vec<usize>>,
    roots: Vec<usize>,
    planned: bool,
    /// Bytes in all and done, over every file.
    total: u64,
    done: u64,
    /// Items finished, for deletes (which have no bytes to count).
    finished_items: usize,
    /// Files in all and finished, for the header line of a copy.
    files: usize,
    finished_files: usize,
    meter: RateMeter,
    summary: Option<JobSummary>,
    expanded: bool,
    /// Which list it is in.
    list: ListKind,
    /// Just finished: flashing before it leaves the Queue.
    flashing: bool,
    /// Fading out, about to leave the Queue.
    fading: bool,
    /// When it reached Completed or Failed (a counter), to drop the oldest first.
    shelved: u64,
    /// Its first bytes arrived (and the pane it writes to was asked to refresh).
    writing: bool,
    /// Site to site, the names of the servers it copies from and to, for its title.
    route: Option<(String, String)>,
    /// Actions to carry out on its copies once every file has arrived ("When Done").
    when_done: WhenDone,
    /// How they are going.
    when_done_status: WhenDoneStatus,
}

impl JobState {
    fn is_running(&self) -> bool {
        self.summary.is_none()
    }
}

/// The widgets of one row. Rows are recycled as the list scrolls; `key` says which
/// row they currently show.
#[derive(Clone)]
struct RowWidgets {
    key: Rc<Cell<Option<RowKey>>>,
    indent: gtk::Box,
    expander: gtk::Button,
    icon: gtk::Image,
    name: gtk::Label,
    bar: gtk::ProgressBar,
    /// A file copied in parts: a bar per part, in place of `bar`.
    part_bars: gtk::Box,
    info: gtk::Label,
    /// "When complete: 2 actions", on a job with When Done actions waiting.
    badge: gtk::Label,
    status: gtk::Image,
    /// Raise Priority, on a file moving in parts or waiting for a place.
    raise: gtk::Button,
    pause: gtk::Button,
    cancel: gtk::Button,
    retry: gtk::Button,
    /// The whole line, faded out with its job.
    line: gtk::Box,
    /// Removes a finished job from the list.
    remove: gtk::Button,
    /// The row shows a job that can be paused (its right-click menu offers it too).
    can_pause: Rc<Cell<bool>>,
    /// The row shows a job that can start now (see [`RowView::can_start_now`]).
    can_start_now: Rc<Cell<bool>>,
    /// The row shows a file that can be raised above the others (see
    /// [`RowView::can_raise`]).
    can_raise: Rc<Cell<bool>>,
    /// The When Done entries the row's right-click menu offers.
    when_done_menu: Rc<Cell<WhenDoneMenu>>,
    /// The job's When Done actions waiting, for the menu's undo entries.
    when_done_actions: Rc<RefCell<WhenDone>>,
}

/// How wide a list's status text (the dim text after the bar) is, in pixels. It is the
/// same on every row, so that the bars line up, and follows the list's width: a narrow
/// panel leaves room for the names, a wide one shows more of the status.
struct InfoWidth {
    pixels: Cell<i32>,
    /// The status labels of the list's rows, by the address of their list item.
    labels: RefCell<HashMap<usize, gtk::Label>>,
}

/// The status width before the list's width is known (and the narrowest and widest).
const INFO_WIDTH: i32 = 300;
const INFO_WIDTH_MIN: i32 = 180;
const INFO_WIDTH_MAX: i32 = 700;
/// The share of the list's width the status text gets.
const INFO_SHARE: i32 = 30;

impl Default for InfoWidth {
    fn default() -> Self {
        Self {
            pixels: Cell::new(INFO_WIDTH),
            labels: RefCell::default(),
        }
    }
}

impl InfoWidth {
    /// Give `label` the list's status width. Its text asks for no width of its own (it
    /// is cut short instead), so every row's label is exactly as wide.
    fn apply(&self, label: &gtk::Label) {
        label.set_max_width_chars(1);
        label.set_width_request(self.pixels.get());
    }

    /// Set the status width from the list's width, `width` pixels.
    fn fit(&self, width: i32) {
        let pixels = (width * INFO_SHARE / 100).clamp(INFO_WIDTH_MIN, INFO_WIDTH_MAX);
        if pixels != self.pixels.replace(pixels) {
            for label in self.labels.borrow().values() {
                self.apply(label);
            }
        }
    }
}

/// Have `list`'s status width follow its width: an empty drawing area laid over it is
/// told each new size.
fn follow_width(list: &gtk::ListView, info: &Rc<InfoWidth>) {
    // The list sits in a scrolled window, in an overlay.
    let Some(overlay) = list
        .parent()
        .and_then(|scrolled| scrolled.parent())
        .and_downcast::<gtk::Overlay>()
    else {
        return;
    };
    let area = gtk::DrawingArea::new();
    area.set_can_target(false);
    let info = Rc::clone(info);
    area.connect_resize(move |_, width, _| info.fit(width));
    overlay.add_overlay(&area);
}

/// State shared by the panel and its list rows.
#[derive(Default)]
struct Shared {
    jobs: BTreeMap<u64, JobState>,
    /// The widgets of the rows on screen.
    bound: HashMap<RowKey, RowWidgets>,
    /// The Queue leaves out files and folders copied without problems, so the ones being
    /// copied stay near the top of their job (see [`finished_out_of_view`]).
    hide_finished: bool,
}

impl Shared {
    /// Whether a job's finished items are left out of its rows: only in the Queue;
    /// Completed and Failed show everything.
    fn hides_finished(&self, job: &JobState) -> bool {
        self.hide_finished && job.list == ListKind::Queue
    }
}

/// A file of a running transfer that uses places in the transfer limit, or was held back
/// from one (for the status bar's tooltip, see [`TransferPanel::place_uses`]).
pub struct PlaceUse {
    /// The file's name.
    pub name: String,
    /// Connections it copies over now (one per part moving); 0 while held back.
    pub connections: usize,
}

/// The transfers panel component. Its root is the Queue page; the Completed and Failed
/// pages are added to the window separately (see [`TransferPanel::history_pages`]).
pub struct TransferPanel {
    shared: Rc<RefCell<Shared>>,
    /// The visible rows of each list, in order (each a `BoxedAnyObject` holding a
    /// [`RowKey`]), indexed by [`ListKind::index`].
    rows: [gio::ListStore; 3],
    next_id: u64,
    connection: Option<PanelConnection>,
    pending: Rc<PendingStore>,
    /// Jobs of this site interrupted in an earlier session, offered for resuming.
    interrupted: Vec<PendingJob>,
    /// "Queue empty" and the like, shown over each list while it is empty.
    placeholders: [gtk::Label; 3],
    /// The Completed and Failed pages.
    completed_page: gtk::Box,
    failed_page: gtk::Box,
    /// The Clear buttons of the Completed and Failed pages.
    clear_buttons: [gtk::Button; 2],
    banner: gtk::Box,
    banner_text: gtk::Label,
    /// Counts last reported to the main window: running, paused, completed, failed.
    counts: (usize, usize, usize, usize),
    /// Paths in use last reported to the main window: local, remote.
    in_use: (Vec<SidePath>, Vec<SidePath>),
    /// Directions of running site-to-site jobs last reported: to the right, to the left.
    relaying: (bool, bool),
    /// When the panes were last asked to refresh for a job's progress.
    last_target_refresh: Option<Instant>,
    /// Counter giving each shelved job its place in time.
    next_shelf: u64,
    /// The limit on files copied at once, shared by every session.
    places: Arc<FilePlaces>,
    /// The speed limits for downloads and uploads, shared by every session.
    bandwidth: Arc<Bandwidth>,
    /// How the Preferences say copies are checked, shared by every session.
    verify: Rc<Cell<Verify>>,
}

/// What a transfer panel starts with.
pub struct TransferPanelInit {
    /// The limit on files copied at once, shared by every session.
    pub places: Arc<FilePlaces>,
    /// The speed limits for downloads and uploads, shared by every session.
    pub bandwidth: Arc<Bandwidth>,
    /// How the Preferences say copies are checked, shared by every session.
    pub verify: Rc<Cell<Verify>>,
    /// Where unfinished transfers are recorded (shared by all sessions).
    pub pending: Rc<PendingStore>,
    /// Whether "Hide finished files" starts ticked (the user's last choice).
    pub hide_finished: bool,
}

#[relm4::component(pub)]
impl Component for TransferPanel {
    type Init = TransferPanelInit;
    type Input = TransferPanelMsg;
    type Output = TransferPanelOutput;
    type CommandOutput = (u64, TransferEvent);

    view! {
        gtk::Box {
            set_orientation: gtk::Orientation::Vertical,
            add_css_class: "transfer-panel",

            #[local_ref]
            banner -> gtk::Box {
                set_orientation: gtk::Orientation::Horizontal,
                set_spacing: 6,
                add_css_class: "transfer-banner",
                set_visible: false,

                #[local_ref]
                banner_text -> gtk::Label {
                    set_hexpand: true,
                    set_xalign: 0.0,
                },
                gtk::Button {
                    set_label: &tr!("transfers-resume"),
                    connect_clicked => TransferPanelMsg::ResumeInterrupted,
                },
                gtk::Button {
                    set_label: &tr!("transfers-discard"),
                    set_tooltip_text: Some(&tr!("transfers-discard-tooltip")),
                    connect_clicked => TransferPanelMsg::DiscardInterrupted,
                },
            },
            gtk::Overlay {
                set_vexpand: true,
                add_overlay: placeholder,

                gtk::ScrolledWindow {
                    set_hscrollbar_policy: gtk::PolicyType::Never,

                    #[local_ref]
                    list -> gtk::ListView {},
                },
            },
        }
    }

    fn init(
        init: TransferPanelInit,
        root: Self::Root,
        sender: ComponentSender<Self>,
    ) -> ComponentParts<Self> {
        let TransferPanelInit {
            places,
            bandwidth,
            verify,
            pending,
            hide_finished,
        } = init;
        let shared = Rc::new(RefCell::new(Shared {
            hide_finished,
            ..Shared::default()
        }));
        let rows: [gio::ListStore; 3] =
            std::array::from_fn(|_| gio::ListStore::new::<glib::BoxedAnyObject>());
        let info_widths: [Rc<InfoWidth>; 3] = std::array::from_fn(|_| Rc::default());
        let lists: [gtk::ListView; 3] = std::array::from_fn(|index| {
            let list = gtk::ListView::new(
                Some(gtk::NoSelection::new(Some(rows[index].clone()))),
                Some(row_factory(&shared, &info_widths[index])),
            );
            list.add_css_class("transfer-list");
            list
        });
        let placeholders = [
            tr!("transfers-queue-empty"),
            tr!("transfers-completed-empty"),
            tr!("transfers-failed-empty"),
        ]
        .map(|text| {
            let placeholder = gtk::Label::new(Some(&text));
            placeholder.add_css_class("dim-label");
            // Clicks go through to the list underneath.
            placeholder.set_can_target(false);
            placeholder
        });
        let clear_buttons = [ListKind::Completed, ListKind::Failed].map(|kind| {
            let button = gtk::Button::builder()
                .label(tr!("transfers-clear"))
                .has_frame(false)
                .sensitive(false)
                .build();
            let sender = sender.clone();
            button.connect_clicked(move |_| sender.input(TransferPanelMsg::Clear(kind)));
            button
        });
        let [queue_list, completed_list, failed_list] = lists;
        let completed_page = history_page(&completed_list, &placeholders[1], &clear_buttons[0]);
        let failed_page = history_page(&failed_list, &placeholders[2], &clear_buttons[1]);
        // The row buttons of all three pages trigger the same actions.
        for page in [&root, &completed_page, &failed_page] {
            register_actions(page, &sender);
        }

        let model = Self {
            shared,
            rows,
            next_id: 0,
            connection: None,
            pending,
            interrupted: Vec::new(),
            placeholders,
            completed_page,
            failed_page,
            clear_buttons,
            banner: gtk::Box::default(),
            banner_text: gtk::Label::default(),
            counts: (0, 0, 0, 0),
            in_use: (Vec::new(), Vec::new()),
            relaying: (false, false),
            last_target_refresh: None,
            next_shelf: 0,
            places,
            bandwidth,
            verify,
        };
        let (placeholder, banner, banner_text, list) = (
            &model.placeholders[0],
            &model.banner,
            &model.banner_text,
            &queue_list,
        );
        let widgets = view_output!();
        for (list, info) in [&queue_list, &completed_list, &failed_list]
            .into_iter()
            .zip(&info_widths)
        {
            follow_width(list, info);
        }
        ComponentParts { model, widgets }
    }

    fn update(&mut self, message: Self::Input, sender: ComponentSender<Self>, _root: &Self::Root) {
        let _watch = crate::watchdog::handling("Transfers", &message);
        match message {
            TransferPanelMsg::Start(job) => self.start(job, None, WhenDone::default(), &sender),
            #[cfg(debug_assertions)]
            TransferPanelMsg::GalleryParts => self.gallery_parts(&sender),
            #[cfg(debug_assertions)]
            TransferPanelMsg::GalleryMenu => {
                let shared = self.shared.borrow();
                let opened = shared.jobs.keys().next_back().and_then(|&id| {
                    let key = RowKey {
                        job: id,
                        item: None,
                    };
                    let widgets = shared.bound.get(&key)?;
                    let menu = row_menu(
                        key,
                        widgets.can_pause.get(),
                        widgets.can_start_now.get(),
                        false,
                        widgets.when_done_menu.get(),
                        &widgets.when_done_actions.borrow(),
                    );
                    Some(open_row_menu(&widgets.line, &menu, 120.0, 12.0))
                });
                if opened.is_none() {
                    tracing::warn!("UI gallery: no transfer line to open a menu on");
                }
            }
            TransferPanelMsg::AskWhenDone { job, action } => {
                self.ask_when_done(job, action, &sender);
            }
            TransferPanelMsg::SetWhenDone { job, change } => {
                self.set_when_done(job, change, &sender);
            }
            TransferPanelMsg::RemoveWhenDone { job: id, action } => {
                let taken = {
                    let mut shared = self.shared.borrow_mut();
                    let Some(job) = shared.jobs.get_mut(&id) else {
                        return;
                    };
                    if job.when_done_status.under_way() {
                        return;
                    }
                    match action {
                        WhenDoneChoice::Rename => job.when_done.rename = None,
                        WhenDoneChoice::Permissions => job.when_done.permissions = None,
                        WhenDoneChoice::DeleteSource => job.when_done.delete_source = false,
                    }
                    tracing::info!(
                        "When Done {action:?} undone for {}; left: {:?}",
                        job.job.title(),
                        job.when_done
                    );
                    job.when_done_status = WhenDoneStatus::Waiting;
                    let taken = (job.pending_key.clone(), job.when_done.clone());
                    refresh_job(&shared, id);
                    taken
                };
                if let (Some(key), when_done) = taken {
                    self.pending.set_when_done(&key, when_done);
                    self.save_pending();
                }
            }
            TransferPanelMsg::RunWhenDone { job, password } => {
                self.run_when_done(job, Some(password), &sender);
            }
            TransferPanelMsg::WhenDoneSudoPassword { job, again } => {
                self.ask_when_done_password(job, again, &sender);
            }
            TransferPanelMsg::WhenDoneStepStarted { job: id, step } => {
                let shared = &mut *self.shared.borrow_mut();
                if let Some(job) = shared.jobs.get_mut(&id) {
                    tracing::debug!("When Done: {step:?} for {}", job.job.title());
                    job.when_done_status = WhenDoneStatus::Running(step);
                    refresh_job(shared, id);
                }
            }
            TransferPanelMsg::WhenDoneEnded { job: id, result } => {
                self.when_done_ended(id, result, &sender);
            }
            TransferPanelMsg::Cancel(id) => {
                let forget = {
                    let mut shared = self.shared.borrow_mut();
                    let Some(job) = shared.jobs.get_mut(&id) else {
                        return;
                    };
                    tracing::info!("cancelling transfer {id}");
                    job.user_cancelled = true;
                    job.cancel.cancel();
                    // A paused job has already stopped: it goes to Failed, where it can
                    // still be retried, and is no longer offered for resuming.
                    let paused = !job.is_running() && std::mem::take(&mut job.paused);
                    paused.then(|| job.pending_key.clone())
                };
                if let Some(key) = forget {
                    if let Some(key) = key {
                        self.pending.remove(&key);
                        self.save_pending();
                    }
                    self.shelve(id);
                }
            }
            TransferPanelMsg::Pause(id) => {
                let mut shared = self.shared.borrow_mut();
                if let Some(job) = shared.jobs.get_mut(&id)
                    && job.is_running()
                {
                    tracing::info!("pausing transfer {id}");
                    job.paused = true;
                    job.cancel.pause();
                }
                refresh_job(&shared, id);
            }
            TransferPanelMsg::StopItem { job: id, item } => {
                if let Some(job) = self.shared.borrow().jobs.get(&id) {
                    // The item and everything inside it that has not finished yet.
                    let mut stopping = vec![item];
                    while let Some(current) = stopping.pop() {
                        if job
                            .items
                            .get(current)
                            .is_some_and(|state| state.outcome.is_none())
                        {
                            job.cancel.stop_item(current);
                        }
                        stopping.extend(job.children.get(current).into_iter().flatten());
                    }
                    if let Some(state) = job.items.get(item) {
                        tracing::info!("stopping {} in transfer {id}", state.source);
                    }
                }
            }
            TransferPanelMsg::PauseItem { job: id, item } => {
                self.pause_item(id, item, true);
            }
            TransferPanelMsg::ResumeItem { job: id, item } => {
                // The same button checks a copy left unchecked for its size.
                let large = self.shared.borrow().jobs.get(&id).is_some_and(|job| {
                    job.items.get(item).is_some_and(|state| {
                        state.verification == Some(Verification::LargeFile) && !state.verifying
                    })
                });
                if large {
                    self.verify_now(id, item, &sender);
                } else {
                    self.pause_item(id, item, false);
                }
            }
            TransferPanelMsg::DiscardAll => self.discard_all(&sender),
            TransferPanelMsg::Retry(id) => self.retry(id, &sender),
            TransferPanelMsg::StartNow(id) => self.start_now(id, &sender),
            TransferPanelMsg::RaisePriority { job: id, item } => {
                if let Some(job) = self.shared.borrow().jobs.get(&id)
                    && job.items.get(item).is_some()
                {
                    tracing::info!("raising file {item} of transfer {id} above the others");
                    job.cancel.raise_priority(item);
                }
            }
            TransferPanelMsg::Toggle { job, item } => self.toggle(RowKey { job, item }),
            TransferPanelMsg::Clear(kind) => self.clear(kind),
            TransferPanelMsg::Dismiss(id) => {
                let finished = self
                    .shared
                    .borrow()
                    .jobs
                    .get(&id)
                    .is_some_and(|job| !job.is_running());
                if finished {
                    self.remove_job(id);
                    self.save_pending();
                }
            }
            TransferPanelMsg::Fade(id) => {
                let mut shared = self.shared.borrow_mut();
                if let Some(job) = shared.jobs.get_mut(&id) {
                    job.fading = true;
                }
                refresh_job(&shared, id);
            }
            TransferPanelMsg::Shelve(id) => self.shelve(id),
            TransferPanelMsg::Connection(connection) => self.set_connection(connection),
            TransferPanelMsg::ResumeInterrupted => {
                for pending in std::mem::take(&mut self.interrupted) {
                    self.resume_interrupted(pending, &sender);
                }
                self.banner.set_visible(false);
            }
            TransferPanelMsg::ResumeChosen(keys) => {
                let (chosen, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut self.interrupted)
                    .into_iter()
                    .partition(|pending| keys.contains(&pending.key));
                self.interrupted = rest;
                for pending in chosen {
                    self.resume_interrupted(pending, &sender);
                }
                self.show_interrupted();
            }
            TransferPanelMsg::DiscardInterrupted => {
                for pending in std::mem::take(&mut self.interrupted) {
                    tracing::info!("discarding interrupted transfer: {}", pending.job.title());
                    self.pending.remove(&pending.key);
                }
                self.save_pending();
                self.banner.set_visible(false);
            }
            TransferPanelMsg::HideFinished(hide) => {
                self.shared.borrow_mut().hide_finished = hide;
                let queued: Vec<u64> = self
                    .shared
                    .borrow()
                    .jobs
                    .iter()
                    .filter(|(_, job)| job.list == ListKind::Queue)
                    .map(|(&id, _)| id)
                    .collect();
                for id in queued {
                    self.rebuild_rows(id);
                }
            }
        }
        self.update_chrome(&sender);
    }

    fn update_cmd(
        &mut self,
        (id, event): Self::CommandOutput,
        sender: ComponentSender<Self>,
        root: &Self::Root,
    ) {
        let _watch = crate::watchdog::handling("Transfers", &event);
        let now = Instant::now();
        self.announce_target(id, &event, now, &sender);
        match event {
            TransferEvent::Planned(items) => self.show_plan(id, &items, now),
            TransferEvent::Verifying { id: item } => {
                self.set_verification(id, item, true, None, now);
            }
            TransferEvent::VerifyProgress { id: item, done } => {
                self.set_verify_progress(id, item, done, now);
            }
            TransferEvent::Verified {
                id: item,
                verification,
            } => self.set_verification(id, item, false, Some(verification), now),
            // The parts are checked: the bar is the file's again, for a check against
            // its source that may follow.
            TransferEvent::PartsChecked { id: item } => {
                self.set_parts(id, item, Vec::new(), now);
                self.set_verification(id, item, false, None, now);
            }
            TransferEvent::Held { id: item } => {
                let mut shared = self.shared.borrow_mut();
                if let Some(state) = shared
                    .jobs
                    .get_mut(&id)
                    .and_then(|job| job.items.get_mut(item))
                {
                    state.held = true;
                }
                refresh(
                    &shared,
                    &[RowKey {
                        job: id,
                        item: Some(item),
                    }],
                    now,
                );
            }
            TransferEvent::Parts { id: item, parts } => self.set_parts(id, item, parts, now),
            TransferEvent::Resumed { id: item, from } => {
                let mut shared = self.shared.borrow_mut();
                // Continuing after being held back by the limit.
                if let Some(state) = shared
                    .jobs
                    .get_mut(&id)
                    .and_then(|job| job.items.get_mut(item))
                {
                    state.held = false;
                }
                let changed = resumed(&mut shared, id, item, from, now);
                refresh(&shared, &changed, now);
            }
            TransferEvent::Progress { id: item, done } => {
                let mut shared = self.shared.borrow_mut();
                let changed = progress(&mut shared, id, item, done, now);
                refresh(&shared, &changed, now);
            }
            TransferEvent::ItemFinished { id: item, outcome } => {
                let hide = {
                    let mut shared = self.shared.borrow_mut();
                    let changed = item_finished(&mut shared, id, item, outcome, now);
                    refresh(&shared, &changed, now);
                    shared.jobs.get(&id).is_some_and(|job| {
                        shared.hides_finished(job) && finished_out_of_view(job, item)
                    })
                };
                // The borrow is released first: removing a row makes GTK rebind others.
                if hide {
                    let key = RowKey {
                        job: id,
                        item: Some(item),
                    };
                    if let Some((list, position)) = self.position_of(key) {
                        self.store(list).remove(position);
                    }
                }
            }
            TransferEvent::Conflict {
                id: item,
                existing,
                incoming,
                reply,
            } => self.ask_conflict(root, id, item, existing, incoming, reply, now),
            TransferEvent::JobFinished(summary) => {
                self.job_finished(id, summary, &sender);
                self.update_chrome(&sender);
                let _ = sender.output(TransferPanelOutput::JobFinished);
            }
        }
    }
}

impl Drop for TransferPanel {
    /// The session closed: its unfinished jobs can be offered again by others (or the
    /// next time the site is connected).
    fn drop(&mut self) {
        for job in self.shared.borrow().jobs.values() {
            if let Some(key) = &job.pending_key {
                self.pending.release(key);
            }
        }
    }
}

impl TransferPanel {
    /// The files of its running transfers that use places in the transfer limit (and
    /// how many connections each), then those held back from one; and how many more
    /// wait to start.
    pub fn place_uses(&self) -> (Vec<PlaceUse>, usize) {
        let shared = self.shared.borrow();
        let (mut using, mut held, mut not_started) = (Vec::new(), Vec::new(), 0);
        let files = shared
            .jobs
            .values()
            .filter(|job| job.is_running() && !job.paused)
            .flat_map(|job| &job.items)
            .filter(|item| item.kind == ItemKind::File && item.outcome.is_none() && !item.paused);
        for item in files {
            match &item.meter {
                _ if item.held => held.push(PlaceUse {
                    name: item.name.clone(),
                    connections: 0,
                }),
                Some(_) => using.push(PlaceUse {
                    name: item.name.clone(),
                    connections: item
                        .parts
                        .iter()
                        .filter(|part| part.at < part.end)
                        .count()
                        .max(1),
                }),
                None => not_started += 1,
            }
        }
        using.extend(held);
        (using, not_started)
    }

    /// Add a job to the list and start it in the background.
    ///
    /// # Arguments
    ///
    /// * `job` - What to do
    /// * `pending_key` - Its entry in the unfinished-transfers file, when resuming
    /// * `when_done` - Actions to carry out on its copies once every file has arrived
    /// * `sender` - Runs the job and receives its events
    fn start(
        &mut self,
        job: Job,
        pending_key: Option<String>,
        when_done: WhenDone,
        sender: &ComponentSender<Self>,
    ) {
        let id = self.next_id;
        self.next_id += 1;
        // Two jobs must never write the same files (their partial files would mix): one
        // over files another unfinished job changes, running or paused, does not start.
        let blocked_by = self
            .shared
            .borrow()
            .jobs
            .values()
            .filter(|other| other.is_running() || other.paused)
            .find(|other| other.job.conflicts_with(&job))
            .map(|other| other.job.title());
        let (remote, dest_remote, route) = self.connections_for(&job);
        // Record jobs that use the server, so they can be resumed if interrupted (site to
        // site, with both sites). A new job replaces earlier interrupted records over the
        // same files.
        let pending_key = match (&self.connection, job.uses_server() && job.resumable()) {
            (_, _) if blocked_by.is_some() => pending_key,
            (Some(connection), true) => {
                if pending_key.is_none() {
                    let replaced = self.pending.supersede(
                        connection.left.as_ref().map(|left| left.site_id.as_str()),
                        &connection.site_id,
                        &job,
                    );
                    if !replaced.is_empty() {
                        self.interrupted
                            .retain(|pending| !replaced.contains(&pending.key));
                        self.show_interrupted();
                    }
                }
                let key = pending_key.unwrap_or_else(new_site_id);
                self.pending.add(PendingJob {
                    key: key.clone(),
                    site_id: connection.site_id.clone(),
                    left_site_id: connection.left.as_ref().map(|left| left.site_id.clone()),
                    job: job.clone(),
                    saved_at: PendingJob::now(),
                    when_done: when_done.clone(),
                });
                self.save_pending();
                Some(key)
            }
            _ => None,
        };
        // Its files wait for places within the limit shared by every job, and copy
        // within the shared speed limits; its copies in parts record how far they got,
        // to continue after the app was closed.
        let cancel = CancelFlag::default()
            .with_places(Arc::clone(&self.places))
            .with_bandwidth(Arc::clone(&self.bandwidth))
            .with_split_records(transfer::SplitRecords::shared());
        self.add_job(id, &job, pending_key, &cancel, route, when_done);

        if let Some(other) = blocked_by {
            tracing::warn!(
                "not starting {}: {other} is using the same files",
                job.title()
            );
            self.job_finished(
                id,
                JobSummary {
                    error: Some(tr!("transfers-blocked", other = other)),
                    ..JobSummary::default()
                },
                sender,
            );
            return;
        }

        self.launch(id, job, remote, dest_remote, cancel, sender);
    }

    /// Add a job to the Queue, not started (it has no plan yet).
    fn add_job(
        &mut self,
        id: u64,
        job: &Job,
        pending_key: Option<String>,
        cancel: &CancelFlag,
        route: Option<(String, String)>,
        when_done: WhenDone,
    ) {
        self.shared.borrow_mut().jobs.insert(
            id,
            JobState {
                job: job.clone(),
                pending_key,
                cancel: cancel.clone(),
                user_cancelled: false,
                paused: false,
                items: Vec::new(),
                children: Vec::new(),
                roots: Vec::new(),
                planned: false,
                total: 0,
                done: 0,
                finished_items: 0,
                files: 0,
                finished_files: 0,
                meter: RateMeter::new(Instant::now()),
                summary: None,
                expanded: true,
                list: ListKind::Queue,
                flashing: false,
                fading: false,
                shelved: 0,
                writing: false,
                route,
                when_done,
                when_done_status: WhenDoneStatus::Waiting,
            },
        );
        self.store(ListKind::Queue).append(&row_object(RowKey {
            job: id,
            item: None,
        }));
    }

    /// Show a made-up download of three files copied in parts, in the stages it shows:
    /// one with a part halved for a connection that joined late, one in ten parts (how
    /// narrow they get), and one whose parts are being checked. Its events go through
    /// the same handling as a real job's; nothing is copied.
    #[cfg(debug_assertions)]
    fn gallery_parts(&mut self, sender: &ComponentSender<Self>) {
        const GIB: u64 = 1 << 30;
        let remote = |name: &str| {
            SidePath::Remote(shuttlescp_core::path::RemotePath::new(format!(
                "/srv/media/{name}"
            )))
        };
        let local = |name: &str| SidePath::Local(PathBuf::from(format!("/home/me/{name}")));
        let files = [
            ("Holiday 2026.mkv", 6 * GIB),
            ("Concert, full set.mkv", 12 * GIB),
            ("photos-backup.tar", 2 * GIB),
        ];
        let job = Job {
            kind: JobKind::Copy,
            side: Side::Remote,
            sources: files.iter().map(|(name, _)| remote(name)).collect(),
            dest_dir: local(""),
            same_side: false,
            between_servers: false,
            left_server: false,
            resume: false,
            verify: Verify::default(),
            permissions: None,
            split: true,
        };
        let id = self.next_id;
        self.next_id += 1;
        // Actions waiting, to show its line highlighted and its menu's Undo entries.
        let when_done = WhenDone {
            permissions: Some(SavedPermissions::default()),
            delete_source: true,
            rename: None,
        };
        self.add_job(id, &job, None, &CancelFlag::default(), None, when_done);
        let plan = files
            .iter()
            .enumerate()
            .map(|(item, (name, size))| PlanItem::demo_file(item, *size, remote(name), local(name)))
            .collect();
        // In quarters of a GiB.
        let part = |start: u64, at: u64, end: u64| PartProgress {
            start: start * GIB / 4,
            at: at * GIB / 4,
            end: end * GIB / 4,
        };
        // Four parts; the last finished first, and its connection took the second half
        // of the first part, which had the most left.
        let halved = vec![
            part(0, 3, 4),
            part(6, 10, 12),
            part(12, 15, 18),
            part(18, 24, 24),
            part(4, 5, 6),
        ];
        let ten: Vec<PartProgress> = (0..10u64)
            .map(|n| {
                let (start, end) = (n * 48 / 10, (n + 1) * 48 / 10);
                part(start, start + (end - start) * (n % 4) / 3, end)
            })
            .collect();
        let checked: Vec<PartProgress> =
            (0..4).map(|n| part(2 * n, 2 * n + 2, 2 * n + 2)).collect();
        let done = |parts: &[PartProgress]| parts.iter().map(|part| part.at - part.start).sum();
        let events = [
            TransferEvent::Planned(plan),
            TransferEvent::Progress {
                id: 0,
                done: done(&halved),
            },
            TransferEvent::Parts {
                id: 0,
                parts: halved,
            },
            TransferEvent::Progress {
                id: 1,
                done: done(&ten),
            },
            TransferEvent::Parts { id: 1, parts: ten },
            TransferEvent::Progress {
                id: 2,
                done: 2 * GIB,
            },
            TransferEvent::Parts {
                id: 2,
                parts: checked,
            },
            TransferEvent::Verifying { id: 2 },
            TransferEvent::VerifyProgress {
                id: 2,
                done: 2 * GIB * 2 / 5,
            },
        ];
        for event in events {
            sender.command_sender().emit((id, event));
        }
    }

    /// Run a job: as its own task on the async runtime's worker threads, whose events
    /// come back to `update_cmd` on the UI thread.
    fn launch(
        &mut self,
        id: u64,
        job: Job,
        remote: Option<Remote>,
        dest_remote: Option<Remote>,
        cancel: CancelFlag,
        sender: &ComponentSender<Self>,
    ) {
        // Checked as the Preferences say now (also for a resumed job), each of the
        // session's sites making it stricter.
        let sites: Vec<SiteVerify> = self
            .connection
            .iter()
            .flat_map(|connection| {
                std::iter::once(connection.verify)
                    .chain(connection.left.as_ref().map(|left| left.verify))
            })
            .collect();
        let job = Job {
            verify: self.verify.get().for_sites(&sites),
            ..job
        };
        sender.command(move |out, shutdown| {
            shutdown
                .register(async move {
                    // Transfers get their own connection, so browsing does not wait.
                    let remote = match remote {
                        Some(remote) => Some(remote.for_transfers().await),
                        None => None,
                    };
                    let dest_remote = match dest_remote {
                        Some(remote) => Some(remote.for_transfers().await),
                        None => None,
                    };
                    transfer::run(job, remote, dest_remote, cancel, move |event| {
                        // Fails only once the panel is gone, when nobody needs the event.
                        let _ = out.send((id, event));
                    })
                    .await;
                })
                .drop_on_shutdown()
        });
    }

    /// Record that a file's copy is being checked (`verifying`), or what checking it
    /// found, and redraw its row.
    fn set_verification(
        &self,
        id: u64,
        item: usize,
        verifying: bool,
        verification: Option<Verification>,
        now: Instant,
    ) {
        let mut shared = self.shared.borrow_mut();
        let Some(state) = shared
            .jobs
            .get_mut(&id)
            .and_then(|job| job.items.get_mut(item))
        else {
            return;
        };
        state.verifying = verifying;
        // A check starting or ending: no read-back progress (yet, or any more).
        state.verify_done = None;
        if verification.is_some() {
            state.verification = verification;
        }
        refresh(
            &shared,
            &[RowKey {
                job: id,
                item: Some(item),
            }],
            now,
        );
    }

    /// Record where the parts of a file copied in parts have got to.
    fn set_parts(&self, id: u64, item: usize, parts: Vec<PartProgress>, now: Instant) {
        let mut shared = self.shared.borrow_mut();
        let Some(state) = shared
            .jobs
            .get_mut(&id)
            .and_then(|job| job.items.get_mut(item))
        else {
            return;
        };
        state.parts = parts;
        refresh(
            &shared,
            &[RowKey {
                job: id,
                item: Some(item),
            }],
            now,
        );
    }

    /// Record how far reading a file back to check it has got (`done` bytes).
    fn set_verify_progress(&self, id: u64, item: usize, done: u64, now: Instant) {
        let mut shared = self.shared.borrow_mut();
        let Some(state) = shared
            .jobs
            .get_mut(&id)
            .and_then(|job| job.items.get_mut(item))
        else {
            return;
        };
        state.verify_done = Some(done);
        refresh(
            &shared,
            &[RowKey {
                job: id,
                item: Some(item),
            }],
            now,
        );
    }

    /// Check a copied file against its source now, whatever its size (Verify now): the
    /// result comes back as the job's events.
    fn verify_now(&self, id: u64, item: usize, sender: &ComponentSender<Self>) {
        let Some((job, source, dest, size)) = self.shared.borrow().jobs.get(&id).and_then(|job| {
            let state = job.items.get(item)?;
            Some((
                job.job.clone(),
                state.source.clone(),
                state.dest.clone(),
                state.size,
            ))
        }) else {
            return;
        };
        let (remote, dest_remote, _) = self.connections_for(&job);
        sender.command(move |out, shutdown| {
            shutdown
                .register(async move {
                    let _ = out.send((id, TransferEvent::Verifying { id: item }));
                    let progress_out = out.clone();
                    let progress = move |done| {
                        let _ = progress_out
                            .send((id, TransferEvent::VerifyProgress { id: item, done }));
                    };
                    let verification = transfer::verify_now(
                        &job,
                        remote,
                        dest_remote,
                        source,
                        dest,
                        size,
                        progress,
                    )
                    .await;
                    let _ = out.send((
                        id,
                        TransferEvent::Verified {
                            id: item,
                            verification,
                        },
                    ));
                })
                .drop_on_shutdown()
        });
    }

    /// Ask for the pane a job writes to to refresh when something new appears there:
    /// once its first bytes arrive (its folders and first partial files exist by then),
    /// and as each of its sources finishes. At most once per
    /// [`TARGET_REFRESH_INTERVAL`]; the refresh when the job ends catches the rest.
    fn announce_target(
        &mut self,
        id: u64,
        event: &TransferEvent,
        now: Instant,
        sender: &ComponentSender<Self>,
    ) {
        let side = {
            let mut shared = self.shared.borrow_mut();
            let Some(job) = shared.jobs.get_mut(&id) else {
                return;
            };
            if job.job.kind.in_place() {
                return;
            }
            let new = match event {
                TransferEvent::Progress { .. } => !std::mem::replace(&mut job.writing, true),
                TransferEvent::ItemFinished { id: item, .. } => job
                    .items
                    .get(*item)
                    .is_some_and(|item| item.parent.is_none()),
                _ => false,
            };
            if !new {
                return;
            }
            job.job.dest_pane()
        };
        if self
            .last_target_refresh
            .is_some_and(|last| now.duration_since(last) < TARGET_REFRESH_INTERVAL)
        {
            return;
        }
        self.last_target_refresh = Some(now);
        let _ = sender.output(TransferPanelOutput::TargetChanged(side));
    }

    /// Pause (or resume) a file of a running job, or every unfinished file in a folder.
    fn pause_item(&mut self, id: u64, item: usize, pause: bool) {
        let mut shared = self.shared.borrow_mut();
        let Some(job) = shared.jobs.get_mut(&id) else {
            return;
        };
        if let Some(state) = job.items.get(item) {
            let verb = if pause { "pausing" } else { "resuming" };
            tracing::info!("{verb} {} in transfer {id}", state.source);
        }
        let mut changing = vec![item];
        while let Some(current) = changing.pop() {
            let Some(state) = job.items.get_mut(current) else {
                continue;
            };
            if state.outcome.is_some() {
                continue;
            }
            state.paused = pause;
            if state.kind == ItemKind::File {
                if pause {
                    job.cancel.pause_item(current);
                } else {
                    job.cancel.resume_item(current);
                }
            }
            changing.extend(job.children.get(current).into_iter().flatten());
        }
        refresh_job(&shared, id);
    }

    /// Run a finished, incomplete job again (back in the Queue), continuing where it
    /// stopped.
    fn retry(&mut self, id: u64, sender: &ComponentSender<Self>) {
        // A paused job continued in the Queue keeps its line there, so running jobs are
        // not split up by paused ones.
        let place = self
            .position_of(RowKey {
                job: id,
                item: None,
            })
            .filter(|(list, _)| *list == ListKind::Queue)
            .map(|(_, position)| position);
        let Some(old) = self.shared.borrow_mut().jobs.remove(&id) else {
            return;
        };
        self.remove_rows(id, old.list);
        if old.paused {
            tracing::info!("resuming: {}", old.job.title());
        } else {
            tracing::info!("retrying: {}", old.job.title());
        }
        let mut job = old.job;
        job.resume = true;
        // Actions already carried out (or failed) are not waiting any more.
        let when_done = match old.when_done_status {
            WhenDoneStatus::Waiting => old.when_done,
            _ => WhenDone::default(),
        };
        self.start(job, old.pending_key, when_done, sender);
        // `start` added it at the end of the Queue, under the id it just took.
        if let Some(place) = place {
            let store = self.store(ListKind::Queue);
            let key = RowKey {
                job: self.next_id - 1,
                item: None,
            };
            if let Some(added) = position_in(store, Some(key))
                && added != place
                && let Some(row) = store.item(added)
            {
                store.remove(added);
                store.insert(place, &row);
            }
        }
    }

    /// Start a file of a job now, ahead of the others (see [`TransferPanelMsg::StartNow`]):
    /// a running job's next waiting file, or a paused job's, which is resumed first.
    fn start_now(&mut self, id: u64, sender: &ComponentSender<Self>) {
        let (cancel, paused) = match self.shared.borrow().jobs.get(&id) {
            Some(job) if job.is_running() && !job.paused => (job.cancel.clone(), false),
            Some(job) if job.paused && !job.is_running() => (job.cancel.clone(), true),
            _ => return,
        };
        if paused {
            tracing::info!("starting paused transfer {id} now, ahead of the others");
            // It continues as a new job, under the id `retry` gives it.
            self.retry(id, sender);
            let continued = self.next_id - 1;
            if let Some(job) = self.shared.borrow().jobs.get(&continued) {
                job.cancel.start_now();
            }
        } else {
            tracing::info!("starting a file of transfer {id} now, ahead of the others");
            cancel.start_now();
        }
    }

    /// Remove a job from the list, and its entry in the unfinished-transfers file (the
    /// user has seen how it ended). Call [`TransferPanel::save_pending`] afterwards.
    fn remove_job(&mut self, id: u64) {
        let Some(removed) = self.shared.borrow_mut().jobs.remove(&id) else {
            return;
        };
        if let Some(key) = &removed.pending_key {
            self.pending.remove(key);
        }
        self.remove_rows(id, removed.list);
    }

    /// Empty the Completed or Failed list (and forget its jobs' entries in the
    /// unfinished-transfers file: the user has seen how they ended).
    fn clear(&mut self, kind: ListKind) {
        let cleared: Vec<u64> = self
            .shared
            .borrow()
            .jobs
            .iter()
            .filter(|(_, job)| job.list == kind && !job.is_running())
            .map(|(&id, _)| id)
            .collect();
        for id in cleared {
            self.remove_job(id);
        }
        self.save_pending();
    }

    /// Move a finished job from the Queue to the top of Completed (or Failed), folded
    /// to its header line.
    fn shelve(&mut self, id: u64) {
        let target = {
            let shared = self.shared.borrow();
            match shared.jobs.get(&id) {
                Some(job) if job.list == ListKind::Queue && !job.is_running() => {
                    if job.summary.as_ref().is_some_and(JobSummary::is_complete) {
                        ListKind::Completed
                    } else {
                        ListKind::Failed
                    }
                }
                _ => return,
            }
        };
        self.remove_rows(id, ListKind::Queue);
        self.next_shelf += 1;
        if let Some(job) = self.shared.borrow_mut().jobs.get_mut(&id) {
            job.list = target;
            job.expanded = false;
            job.flashing = false;
            job.fading = false;
            job.shelved = self.next_shelf;
        }
        self.store(target).insert(
            0,
            &row_object(RowKey {
                job: id,
                item: None,
            }),
        );
        // Keep the Completed list from growing without end.
        let oldest: Vec<u64> = {
            let shared = self.shared.borrow();
            let mut completed: Vec<(u64, u64)> = shared
                .jobs
                .iter()
                .filter(|(_, job)| job.list == ListKind::Completed)
                .map(|(&id, job)| (job.shelved, id))
                .collect();
            completed.sort_unstable();
            let excess = completed.len().saturating_sub(MAX_COMPLETED);
            completed
                .into_iter()
                .take(excess)
                .map(|(_, id)| id)
                .collect()
        };
        for id in oldest {
            self.remove_job(id);
        }
    }

    /// Switch to a new connection (or none): stop jobs using the old one, and offer to
    /// resume the new site's interrupted jobs.
    fn set_connection(&mut self, connection: Option<PanelConnection>) {
        for (id, job) in &self.shared.borrow().jobs {
            if job.is_running() && job.job.uses_server() {
                tracing::info!("stopping transfer {id}: disconnected");
                job.cancel.cancel();
            }
        }
        self.interrupted.clear();
        if let Some(connection) = &connection {
            self.interrupted = self.pending.unclaimed_for_site(
                connection.left.as_ref().map(|left| left.site_id.as_str()),
                &connection.site_id,
            );
        }
        if !self.interrupted.is_empty() {
            tracing::info!(
                "{} interrupted transfers can be resumed",
                self.interrupted.len()
            );
        }
        self.show_interrupted();
        self.connection = connection;
    }

    /// The connections a job uses: the server its sources are on and, site to site, the
    /// one copies go to, with their names (for the job's title).
    fn connections_for(
        &self,
        job: &Job,
    ) -> (Option<Remote>, Option<Remote>, Option<(String, String)>) {
        match &self.connection {
            Some(connection) => {
                let right = (connection.remote.clone(), connection.name.clone());
                let left = connection
                    .left
                    .as_ref()
                    .map(|left| (left.remote.clone(), left.name.clone()));
                let (from, to) = job.connections(left.as_ref(), &right);
                let route = from
                    .as_ref()
                    .zip(to.as_ref())
                    .map(|(from, to)| (from.1.clone(), to.1.clone()));
                (from.map(|from| from.0), to.map(|to| to.0), route)
            }
            None => (None, None, None),
        }
    }

    /// Give up every unfinished job (see [`TransferPanelMsg::DiscardAll`]).
    fn discard_all(&mut self, sender: &ComponentSender<Self>) {
        let unfinished: Vec<Job> = {
            let mut shared = self.shared.borrow_mut();
            let mut unfinished = Vec::new();
            for job in shared.jobs.values_mut() {
                if !job.is_running() && !job.paused {
                    continue;
                }
                // A cancelled file deletes its own partial copy; the rest go below.
                job.user_cancelled = true;
                job.paused = false;
                job.cancel.cancel();
                if let Some(key) = job.pending_key.take() {
                    self.pending.remove(&key);
                }
                unfinished.push(job.job.clone());
            }
            unfinished
        };
        self.save_pending();
        let work: Vec<_> = unfinished
            .into_iter()
            .map(|job| {
                let (remote, dest_remote, _) = self.connections_for(&job);
                (job, remote, dest_remote)
            })
            .collect();
        tracing::info!("giving up {} unfinished transfers", work.len());
        let done = sender.output_sender().clone();
        relm4::spawn(async move {
            if !work.is_empty() {
                // Let the cancelled copies stop (each at its next chunk) first.
                relm4::tokio::time::sleep(DISCARD_SETTLE).await;
            }
            for (job, remote, dest_remote) in work {
                let title = job.title();
                match transfer::discard_partials(job, remote, dest_remote).await {
                    Ok(removed) => tracing::info!("{title}: {removed} partial files deleted"),
                    Err(error) => tracing::warn!("{title}: partial files not deleted: {error}"),
                }
            }
            // Fails only if the panel is gone, when nobody waits for this.
            let _ = done.send(TransferPanelOutput::Discarded);
        });
    }

    /// Continue an interrupted job from an earlier session, unless another session has
    /// resumed it meanwhile or the Login dialog discarded it.
    fn resume_interrupted(&mut self, pending: PendingJob, sender: &ComponentSender<Self>) {
        if self.pending.is_claimed(&pending.key) || !self.pending.contains(&pending.key) {
            return;
        }
        tracing::info!("resuming interrupted transfer: {}", pending.job.title());
        let mut job = pending.job;
        job.resume = true;
        if !pending.when_done.is_empty() {
            tracing::info!("with its When Done actions: {:?}", pending.when_done);
        }
        self.start(job, Some(pending.key), pending.when_done, sender);
    }

    /// Show (or hide) the banner offering the interrupted transfers.
    fn show_interrupted(&self) {
        let count = self.interrupted.len();
        self.banner.set_visible(count > 0);
        self.banner_text
            .set_label(&tr!("transfers-interrupted", count = count));
    }

    /// Ask the user what to do about a file already at the destination.
    #[allow(clippy::too_many_arguments)]
    fn ask_conflict(
        &self,
        root: &gtk::Box,
        id: u64,
        item: usize,
        existing: transfer::FileInfo,
        incoming: transfer::FileInfo,
        reply: transfer::ConflictReply,
        now: Instant,
    ) {
        let (name, dest) = {
            let mut shared = self.shared.borrow_mut();
            let Some(job) = shared.jobs.get_mut(&id) else {
                return;
            };
            let dest = job.job.dest_dir.to_string();
            let Some(state) = job.items.get_mut(item) else {
                return;
            };
            state.asking = true;
            let name = state.name.clone();
            refresh(
                &shared,
                &[RowKey {
                    job: id,
                    item: Some(item),
                }],
                now,
            );
            (name, dest)
        };
        let Some(window) = root.root().and_downcast::<gtk::Window>() else {
            return;
        };
        let shared = Rc::clone(&self.shared);
        conflict_dialog::ask(&window, &name, &dest, existing, incoming, move |answer| {
            if let Some(state) = shared
                .borrow_mut()
                .jobs
                .get_mut(&id)
                .and_then(|job| job.items.get_mut(item))
            {
                state.asking = false;
            }
            reply.answer(answer);
        });
    }

    /// Show a job's items once its plan arrives.
    fn show_plan(&mut self, id: u64, plan: &[PlanItem], now: Instant) {
        let new_rows = {
            let mut shared = self.shared.borrow_mut();
            let Some(job) = shared.jobs.get_mut(&id) else {
                return;
            };
            let expanded = plan.len() <= EXPAND_LIMIT;
            let mut depths: Vec<i32> = Vec::with_capacity(plan.len());
            job.items = plan
                .iter()
                .map(|item| {
                    let depth = item.parent.map_or(0, |parent| depths[parent] + 1);
                    depths.push(depth);
                    ItemState {
                        name: item.name.clone(),
                        source: item.source.clone(),
                        dest: item.dest.clone(),
                        kind: item.kind,
                        parent: item.parent,
                        depth,
                        size: item.size,
                        done: 0,
                        meter: (item.kind == ItemKind::Folder).then(|| RateMeter::new(now)),
                        outcome: None,
                        expanded,
                        asking: false,
                        paused: false,
                        held: false,
                        verifying: false,
                        verify_done: None,
                        verification: None,
                        parts: Vec::new(),
                    }
                })
                .collect();
            job.children = vec![Vec::new(); plan.len()];
            job.roots.clear();
            for item in plan {
                match item.parent {
                    Some(parent) => job.children[parent].push(item.id),
                    None => job.roots.push(item.id),
                }
            }
            let files = || plan.iter().filter(|item| item.kind == ItemKind::File);
            job.total = files().map(|item| item.size).sum();
            job.files = files().count();
            job.planned = true;
            job.meter = RateMeter::new(now);
            let header = RowKey {
                job: id,
                item: None,
            };
            // A new plan has nothing finished yet, so nothing to hide.
            let rows = visible_below(job, header, false);
            refresh(&shared, &[header], now);
            rows
        };
        // The borrow is released first: adding rows makes GTK fill them right away.
        if let Some((list, position)) = self.position_of(RowKey {
            job: id,
            item: None,
        }) {
            let objects: Vec<glib::Object> = new_rows.into_iter().map(row_object).collect();
            self.store(list).splice(position + 1, 0, &objects);
        }
    }

    /// The whole job finished: it flashes green (or red), fades, and moves to
    /// Completed (or Failed).
    fn job_finished(&mut self, id: u64, summary: JobSummary, sender: &ComponentSender<Self>) {
        let (forget, flash_for, actions) = {
            let mut shared = self.shared.borrow_mut();
            let Some(job) = shared.jobs.get_mut(&id) else {
                return;
            };
            // Paused: it stays in the Queue (and in the unfinished-transfers file) until
            // resumed. A job that finished before the pause took effect is just done,
            // and one cancelled while pausing is cancelled.
            job.paused &= !summary.is_complete() && !job.user_cancelled;
            if job.paused {
                job.summary = Some(summary);
                refresh_job(&shared, id);
                return;
            }
            // Nothing left to resume: done, or the user chose to stop it. A complete job
            // with When Done actions keeps its record until they are done, so they still
            // run if the app closes first (resuming it finds nothing left to copy).
            let complete = summary.is_complete();
            let actions = complete && !job.user_cancelled && !job.when_done.is_empty();
            let forget = ((complete && !actions) || job.user_cancelled)
                .then(|| job.pending_key.clone())
                .flatten();
            let flash_for = if summary.error.is_some() {
                ERROR_FLASH_FOR
            } else {
                FLASH_FOR
            };
            job.summary = Some(summary);
            job.flashing = true;
            refresh_job(&shared, id);
            (forget, flash_for, actions)
        };
        if let Some(key) = forget {
            self.pending.remove(&key);
            self.save_pending();
        }
        if actions {
            self.run_when_done(id, None, sender);
        }
        for (delay, message) in [
            (
                flash_for,
                TransferPanelMsg::Fade as fn(u64) -> TransferPanelMsg,
            ),
            (flash_for + FADE_FOR, TransferPanelMsg::Shelve),
        ] {
            let sender = sender.clone();
            glib::timeout_add_local_once(delay, move || sender.input(message(id)));
        }
    }

    /// Expand or collapse a job or folder.
    fn toggle(&mut self, key: RowKey) {
        let Some((list, position)) = self.position_of(key) else {
            return;
        };
        let (removed, added) = {
            let mut shared = self.shared.borrow_mut();
            let hide_finished = shared.hide_finished;
            let Some(job) = shared.jobs.get_mut(&key.job) else {
                return;
            };
            let hide = hide_finished && job.list == ListKind::Queue;
            let before = visible_below(job, key, hide).len();
            match key.item {
                None => job.expanded = !job.expanded,
                Some(item) => {
                    if let Some(state) = job.items.get_mut(item) {
                        state.expanded = !state.expanded;
                    }
                }
            }
            let after = visible_below(job, key, hide);
            refresh(&shared, &[key], Instant::now());
            (before, after)
        };
        let objects: Vec<glib::Object> = added.into_iter().map(row_object).collect();
        // `splice` counts in u32; a job never has anywhere near 4 billion rows.
        let removed = u32::try_from(removed).unwrap_or(u32::MAX);
        self.store(list).splice(position + 1, removed, &objects);
    }

    /// Show a job's rows again from scratch, e.g. after finished files were hidden or
    /// shown.
    fn rebuild_rows(&mut self, id: u64) {
        let header = RowKey {
            job: id,
            item: None,
        };
        let Some((list, position)) = self.position_of(header) else {
            return;
        };
        let rows = {
            let shared = self.shared.borrow();
            let Some(job) = shared.jobs.get(&id) else {
                return;
            };
            visible_below(job, header, shared.hides_finished(job))
        };
        let store = self.store(list);
        let mut end = position + 1;
        while store
            .item(end)
            .is_some_and(|object| row_key(&object).is_some_and(|key| key.job == id))
        {
            end += 1;
        }
        let objects: Vec<glib::Object> = rows.into_iter().map(row_object).collect();
        store.splice(position + 1, end - position - 1, &objects);
    }

    /// Remove a job's rows from a list.
    fn remove_rows(&mut self, id: u64, list: ListKind) {
        let store = self.store(list);
        let header = row_object(RowKey {
            job: id,
            item: None,
        });
        let Some(start) = position_in(store, row_key(&header)) else {
            return;
        };
        let mut end = start + 1;
        while store
            .item(end)
            .is_some_and(|object| row_key(&object).is_some_and(|key| key.job == id))
        {
            end += 1;
        }
        store.splice(start, end - start, &[] as &[glib::Object]);
    }

    /// The list a row is in, and its position there.
    fn position_of(&self, key: RowKey) -> Option<(ListKind, u32)> {
        let list = self.shared.borrow().jobs.get(&key.job)?.list;
        position_in(self.store(list), Some(key)).map(|position| (list, position))
    }

    /// The rows of a list.
    fn store(&self, list: ListKind) -> &gio::ListStore {
        &self.rows[list.index()]
    }

    /// The Completed and Failed pages, for the main window to show as tabs.
    pub fn history_pages(&self) -> (gtk::Widget, gtk::Widget) {
        (
            self.completed_page.clone().upcast(),
            self.failed_page.clone().upcast(),
        )
    }

    /// Show each list's placeholder while it is empty, enable the Clear buttons while
    /// there is something to clear, and tell the main window the counts and the paths
    /// in use.
    fn update_chrome(&mut self, sender: &ComponentSender<Self>) {
        let counts = {
            let shared = self.shared.borrow();
            let count =
                |list: ListKind| shared.jobs.values().filter(|job| job.list == list).count();
            (
                shared.jobs.values().filter(|job| job.is_running()).count(),
                shared
                    .jobs
                    .values()
                    .filter(|job| job.paused && !job.is_running())
                    .count(),
                count(ListKind::Completed),
                count(ListKind::Failed),
            )
        };
        let queued = self
            .shared
            .borrow()
            .jobs
            .values()
            .any(|job| job.list == ListKind::Queue);
        // Counts are (running, paused, completed, failed).
        let (_, _, completed, failed) = counts;
        self.placeholders[0].set_visible(!queued);
        self.placeholders[1].set_visible(completed == 0);
        self.placeholders[2].set_visible(failed == 0);
        self.clear_buttons[0].set_sensitive(completed > 0);
        self.clear_buttons[1].set_sensitive(failed > 0);
        let in_use = {
            let shared = self.shared.borrow();
            // By pane: site to site, both panes hold server paths.
            let mut in_use = (Vec::new(), Vec::new());
            for job in shared.jobs.values().filter(|job| job.is_running()) {
                let pane = if job.job.kind.in_place() {
                    job.job.source_pane()
                } else {
                    job.job.dest_pane()
                };
                let paths = job.job.paths_in_use();
                match pane {
                    Side::Local => in_use.0.extend(paths),
                    Side::Remote => in_use.1.extend(paths),
                }
            }
            in_use
        };
        if in_use != self.in_use {
            self.in_use = in_use.clone();
            let _ = sender.output(TransferPanelOutput::InUse {
                local: in_use.0,
                remote: in_use.1,
            });
        }
        let relaying = {
            let shared = self.shared.borrow();
            let ways: Vec<bool> = shared
                .jobs
                .values()
                .filter(|job| job.is_running() && job.job.between_servers)
                .map(|job| job.job.left_server)
                .collect();
            (ways.contains(&true), ways.contains(&false))
        };
        if relaying != self.relaying {
            self.relaying = relaying;
            let _ = sender.output(TransferPanelOutput::Relaying {
                to_right: relaying.0,
                to_left: relaying.1,
            });
        }
        if counts != self.counts {
            self.counts = counts;
            let _ = sender.output(TransferPanelOutput::Counts {
                running: counts.0,
                paused: counts.1,
                completed: counts.2,
                failed: counts.3,
            });
        }
    }

    /// The window the panel is in, for its dialogs.
    fn window(&self) -> Option<gtk::Window> {
        self.banner.root().and_downcast::<gtk::Window>()
    }

    /// The servers a job's When Done actions use: where its sources are and where its
    /// copies arrived.
    fn when_done_remotes(&self, job: &Job) -> WhenDoneRemotes {
        let (remote, dest_remote, _) = self.connections_for(job);
        WhenDoneRemotes {
            sources: (job.side == Side::Remote).then(|| remote.clone()).flatten(),
            copies: if job.between_servers {
                dest_remote
            } else {
                (job.dest_side() == Side::Remote)
                    .then_some(remote)
                    .flatten()
            },
        }
    }

    /// Ask for the details of a When Done action picked for a job: the new name, the
    /// permissions, or whether to really delete the source. The answer comes back as
    /// [`TransferPanelMsg::SetWhenDone`], even if the job has finished meanwhile.
    fn ask_when_done(&self, id: u64, action: WhenDoneChoice, sender: &ComponentSender<Self>) {
        let Some(window) = self.window() else {
            return;
        };
        let shared = self.shared.borrow();
        let Some(job) = shared.jobs.get(&id) else {
            return;
        };
        let set = {
            let sender = sender.clone();
            move |change| sender.input(TransferPanelMsg::SetWhenDone { job: id, change })
        };
        match action {
            WhenDoneChoice::Rename => {
                let name = job.job.subject();
                let initial = job.when_done.rename.clone().unwrap_or_else(|| name.clone());
                name_dialog::ask(
                    &window,
                    NamePrompt {
                        title: &tr!("when-done-rename-title"),
                        prompt: &tr!("when-done-rename-prompt", name = name),
                        initial: &initial,
                        confirm_label: &tr!("when-done-set"),
                        side: job.job.dest_side(),
                    },
                    move |name| set(WhenDoneChange::Rename(name)),
                );
            }
            WhenDoneChoice::Permissions => {
                let items: Vec<permissions_dialog::Item> = job
                    .roots
                    .iter()
                    .filter_map(|&root| job.items.get(root))
                    .map(|item| permissions_dialog::Item {
                        name: item.name.clone(),
                        mode: None,
                        owner: None,
                        group: None,
                        is_dir: item.kind == ItemKind::Folder,
                    })
                    .collect();
                // Owners and sudo as the Permissions dialog offers them where the copies
                // are: here, owners; on a server, both where it has a shell (SFTP).
                let copies = self.when_done_remotes(&job.job).copies;
                let offers = permissions_dialog::Offers {
                    owners: copies.as_ref().is_none_or(Remote::can_set_owner),
                    sudo: copies.as_ref().is_some_and(Remote::can_set_owner),
                };
                permissions_dialog::ask(&window, &items, offers, move |answer| {
                    if let Some(answer) = answer {
                        set(WhenDoneChange::Permissions(SavedPermissions {
                            edit: answer.edit,
                            inside: answer.inside,
                            sudo: answer.sudo,
                        }));
                    }
                });
            }
            WhenDoneChoice::DeleteSource => {
                let place = match (&job.route, &self.connection, job.job.side) {
                    (Some((from, _)), _, _) => from.clone(),
                    (None, Some(connection), Side::Remote) => connection.name.clone(),
                    _ => tr!("this-computer"),
                };
                let (title, question, detail, confirm_label) = (
                    tr!("when-done-delete-title"),
                    tr!(
                        "when-done-delete-question",
                        subject = job.job.subject(),
                        place = place
                    ),
                    tr!("when-done-delete-detail"),
                    tr!("when-done-set"),
                );
                confirm_dialog::ask(
                    &window,
                    Confirmation {
                        title: &title,
                        question: &question,
                        detail: &detail,
                        confirm_label: &confirm_label,
                    },
                    move |yes| {
                        if yes {
                            set(WhenDoneChange::DeleteSource);
                        }
                    },
                );
            }
        }
    }

    /// Add a When Done action to a job, record it with the job, and carry the actions
    /// out at once if every file has already arrived (the job finished while the user
    /// was choosing).
    fn set_when_done(&mut self, id: u64, change: WhenDoneChange, sender: &ComponentSender<Self>) {
        let (key, when_done, now) = {
            let mut shared = self.shared.borrow_mut();
            let Some(job) = shared.jobs.get_mut(&id) else {
                tracing::warn!("When Done chosen for a transfer no longer listed");
                return;
            };
            if job.when_done_status.under_way() {
                return;
            }
            match change {
                WhenDoneChange::Rename(name) => job.when_done.rename = Some(name),
                WhenDoneChange::Permissions(change) => job.when_done.permissions = Some(change),
                WhenDoneChange::DeleteSource => job.when_done.delete_source = true,
            }
            job.when_done_status = WhenDoneStatus::Waiting;
            tracing::info!("When Done for {}: {:?}", job.job.title(), job.when_done);
            let complete = !job.is_running()
                && !job.paused
                && job.summary.as_ref().is_some_and(JobSummary::is_complete);
            let taken = (job.pending_key.clone(), job.when_done.clone(), complete);
            refresh_job(&shared, id);
            taken
        };
        if let Some(key) = key {
            self.pending.set_when_done(&key, when_done);
            self.save_pending();
        }
        if now {
            self.run_when_done(id, None, sender);
        }
    }

    /// Carry out a complete job's When Done actions: with sudo, check it first (asking
    /// for its password if it wants one), then each action in turn on the async runtime.
    /// Each step and the end come back as messages.
    ///
    /// # Arguments
    ///
    /// * `id` - The job
    /// * `password` - Sudo's password, when the user gave one
    /// * `sender` - Receives the steps and the end
    fn run_when_done(
        &mut self,
        id: u64,
        password: Option<secrecy::SecretString>,
        sender: &ComponentSender<Self>,
    ) {
        let (job, actions) = {
            let mut shared = self.shared.borrow_mut();
            let Some(state) = shared.jobs.get_mut(&id) else {
                return;
            };
            if state.when_done.is_empty() {
                return;
            }
            state.when_done_status = WhenDoneStatus::Running(WhenDoneStep::Permissions);
            refresh_job(&shared, id);
            let state = &shared.jobs[&id];
            (state.job.clone(), state.when_done.clone())
        };
        tracing::info!("carrying out When Done for {}: {actions:?}", job.title());
        let remotes = self.when_done_remotes(&job);
        let input = sender.input_sender().clone();
        relm4::spawn(async move {
            let sudo = match (&actions.permissions, &remotes.copies) {
                (Some(change), Some(remote)) if change.sudo => {
                    let run_as = shuttlescp_core::remote::RunAs::Sudo {
                        password: password.clone(),
                    };
                    match remote.check_sudo(&run_as).await {
                        Ok(()) => Some(shuttlescp_core::permissions::SudoPassword::new(password)),
                        Err(
                            error @ (shuttlescp_core::remote::CommandError::NeedsPassword
                            | shuttlescp_core::remote::CommandError::WrongPassword),
                        ) => {
                            let again =
                                error == shuttlescp_core::remote::CommandError::WrongPassword;
                            let _ = input
                                .send(TransferPanelMsg::WhenDoneSudoPassword { job: id, again });
                            return;
                        }
                        Err(error) => {
                            let _ = input.send(TransferPanelMsg::WhenDoneEnded {
                                job: id,
                                result: Err(tr!("permissions-no-sudo", reason = error.to_string())),
                            });
                            return;
                        }
                    }
                }
                _ => None,
            };
            let steps = input.clone();
            let result = transfer::carry_out_when_done(&job, &actions, &remotes, sudo, |step| {
                let _ = steps.send(TransferPanelMsg::WhenDoneStepStarted { job: id, step });
            })
            .await;
            let _ = input.send(TransferPanelMsg::WhenDoneEnded { job: id, result });
        });
    }

    /// Ask for sudo's password for a job's When Done permissions; given, the actions go
    /// on, dismissed, they fail.
    fn ask_when_done_password(&self, id: u64, again: bool, sender: &ComponentSender<Self>) {
        {
            let mut shared = self.shared.borrow_mut();
            let Some(job) = shared.jobs.get_mut(&id) else {
                return;
            };
            job.when_done_status = WhenDoneStatus::AskingSudo;
            refresh_job(&shared, id);
        }
        let Some(window) = self.window() else {
            return;
        };
        let server = self
            .when_done_remotes(&self.shared.borrow().jobs[&id].job)
            .copies
            .map(|remote| remote.host().to_owned())
            .unwrap_or_default();
        let sender = sender.clone();
        permissions_dialog::ask_sudo_password(&window, &server, again, move |password| {
            match password {
                Some(password) => sender.input(TransferPanelMsg::RunWhenDone { job: id, password }),
                None => sender.input(TransferPanelMsg::WhenDoneEnded {
                    job: id,
                    result: Err(tr!("when-done-no-password")),
                }),
            }
        });
    }

    /// A job's When Done actions ended: forget its record, show how it went, and let the
    /// panes show the result.
    fn when_done_ended(
        &mut self,
        id: u64,
        result: Result<(), String>,
        sender: &ComponentSender<Self>,
    ) {
        let key = {
            let mut shared = self.shared.borrow_mut();
            let Some(job) = shared.jobs.get_mut(&id) else {
                return;
            };
            match &result {
                Ok(()) => tracing::info!("When Done carried out for {}", job.job.title()),
                Err(reason) => {
                    tracing::warn!("When Done failed for {}: {reason}", job.job.title());
                }
            }
            job.when_done_status = match result {
                Ok(()) => WhenDoneStatus::Done,
                Err(reason) => WhenDoneStatus::Failed(reason),
            };
            job.when_done = WhenDone::default();
            let key = job.pending_key.take();
            refresh_job(&shared, id);
            key
        };
        if let Some(key) = key {
            self.pending.remove(&key);
            self.save_pending();
        }
        let _ = sender.output(TransferPanelOutput::JobFinished);
    }

    /// Write the unfinished-transfers file, logging (not failing) on error.
    fn save_pending(&self) {
        self.pending.save();
    }
}

/// Position of a row in a list.
fn position_in(store: &gio::ListStore, key: Option<RowKey>) -> Option<u32> {
    let key = key?;
    (0..store.n_items())
        .find(|&position| store.item(position).and_then(|object| row_key(&object)) == Some(key))
}

/// A Completed or Failed page: a Clear button over the list.
fn history_page(list: &gtk::ListView, placeholder: &gtk::Label, clear: &gtk::Button) -> gtk::Box {
    let toolbar = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    toolbar.add_css_class("compact-toolbar");
    toolbar.set_halign(gtk::Align::End);
    toolbar.append(clear);
    let scrolled = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .child(list)
        .build();
    let overlay = gtk::Overlay::builder()
        .vexpand(true)
        .child(&scrolled)
        .build();
    overlay.add_overlay(placeholder);
    let page = gtk::Box::new(gtk::Orientation::Vertical, 0);
    page.add_css_class("transfer-panel");
    page.append(&toolbar);
    page.append(&overlay);
    page
}

/// Redraw every visible row of a job.
fn refresh_job(shared: &Shared, id: u64) {
    let keys: Vec<RowKey> = shared
        .bound
        .keys()
        .filter(|key| key.job == id)
        .copied()
        .collect();
    refresh(shared, &keys, Instant::now());
}

/// A list item holding a row key.
fn row_object(key: RowKey) -> glib::Object {
    glib::BoxedAnyObject::new(key).upcast()
}

/// The row key held by a list item.
fn row_key(object: &glib::Object) -> Option<RowKey> {
    object
        .downcast_ref::<glib::BoxedAnyObject>()
        .and_then(|boxed| boxed.try_borrow::<RowKey>().ok().map(|key| *key))
}

/// Whether a finished item is left out when finished items are hidden: it was copied
/// without problems, and so was everything inside it (a folder keeps showing while a
/// file in it failed or was skipped).
fn finished_out_of_view(job: &JobState, item: usize) -> bool {
    job.items
        .get(item)
        .is_some_and(|state| state.outcome == Some(ItemOutcome::Done))
        && job.children.get(item).is_none_or(|children| {
            children
                .iter()
                .all(|&child| finished_out_of_view(job, child))
        })
}

/// The rows shown under `key` while it is expanded (none if it is collapsed), in tree
/// order; with `hide_finished`, without the items [`finished_out_of_view`].
fn visible_below(job: &JobState, key: RowKey, hide_finished: bool) -> Vec<RowKey> {
    let (expanded, start): (bool, &[usize]) = match key.item {
        None => (job.expanded, &job.roots),
        Some(item) => (
            job.items.get(item).is_some_and(|state| state.expanded),
            job.children.get(item).map_or(&[], Vec::as_slice),
        ),
    };
    let mut rows = Vec::new();
    if !expanded {
        return rows;
    }
    // Depth-first, keeping the plan's order among siblings.
    let mut stack: Vec<usize> = start.iter().rev().copied().collect();
    while let Some(item) = stack.pop() {
        if hide_finished && finished_out_of_view(job, item) {
            continue;
        }
        rows.push(RowKey {
            job: key.job,
            item: Some(item),
        });
        if job.items[item].expanded {
            stack.extend(job.children[item].iter().rev().copied());
        }
    }
    rows
}

/// Record a file's progress, and add it to the folders it is in and the job.
///
/// # Returns
///
/// The rows to redraw
fn progress(shared: &mut Shared, id: u64, item: usize, done: u64, now: Instant) -> Vec<RowKey> {
    let Some(job) = shared.jobs.get_mut(&id) else {
        return Vec::new();
    };
    let Some(state) = job.items.get_mut(item) else {
        return Vec::new();
    };
    let added = done.saturating_sub(state.done);
    state.done = done;
    state
        .meter
        .get_or_insert_with(|| RateMeter::starting_from(now, done))
        .record(done, now);
    let mut changed = vec![RowKey {
        job: id,
        item: Some(item),
    }];
    let mut parent = state.parent;
    while let Some(folder_id) = parent {
        let Some(folder) = job.items.get_mut(folder_id) else {
            break;
        };
        folder.done += added;
        if let Some(meter) = &mut folder.meter {
            meter.record(folder.done, now);
        }
        changed.push(RowKey {
            job: id,
            item: Some(folder_id),
        });
        parent = folder.parent;
    }
    job.done += added;
    job.meter.record(job.done, now);
    changed.push(RowKey {
        job: id,
        item: None,
    });
    changed
}

/// A file continues an earlier copy: count its first `from` bytes as done, for it, the
/// folders it is in and the job, without counting them towards their speeds.
///
/// # Returns
///
/// The rows to redraw
fn resumed(shared: &mut Shared, id: u64, item: usize, from: u64, now: Instant) -> Vec<RowKey> {
    let Some(job) = shared.jobs.get_mut(&id) else {
        return Vec::new();
    };
    let Some(state) = job.items.get_mut(item) else {
        return Vec::new();
    };
    // A file resumed after a pause has its bytes counted already: only the difference
    // changes the totals.
    let before = std::mem::replace(&mut state.done, from);
    state.meter = Some(RateMeter::starting_from(now, from));
    let (added, removed) = (from.saturating_sub(before), before.saturating_sub(from));
    let mut changed = vec![RowKey {
        job: id,
        item: Some(item),
    }];
    let mut parent = state.parent;
    while let Some(folder_id) = parent {
        let Some(folder) = job.items.get_mut(folder_id) else {
            break;
        };
        folder.done = (folder.done + added).saturating_sub(removed);
        if let Some(meter) = &mut folder.meter {
            meter.add_done_earlier(added);
        }
        changed.push(RowKey {
            job: id,
            item: Some(folder_id),
        });
        parent = folder.parent;
    }
    job.done = (job.done + added).saturating_sub(removed);
    job.meter.add_done_earlier(added);
    changed.push(RowKey {
        job: id,
        item: None,
    });
    changed
}

/// Record how an item ended.
///
/// # Returns
///
/// The rows to redraw
fn item_finished(
    shared: &mut Shared,
    id: u64,
    item: usize,
    outcome: ItemOutcome,
    now: Instant,
) -> Vec<RowKey> {
    // A finished file counts in full, even if its last progress report was skipped.
    let full = shared
        .jobs
        .get(&id)
        .and_then(|job| job.items.get(item))
        .filter(|state| outcome == ItemOutcome::Done && state.kind == ItemKind::File)
        .map(|state| state.size);
    let mut changed = match full {
        Some(size) => progress(shared, id, item, size, now),
        None => vec![RowKey {
            job: id,
            item: None,
        }],
    };
    if let Some(job) = shared.jobs.get_mut(&id) {
        job.finished_items += 1;
        if job
            .items
            .get(item)
            .is_some_and(|state| state.kind == ItemKind::File)
        {
            job.finished_files += 1;
        }
        if let Some(state) = job.items.get_mut(item) {
            state.outcome = Some(outcome);
            state.asking = false;
            state.paused = false;
        }
    }
    changed.push(RowKey {
        job: id,
        item: Some(item),
    });
    changed
}

/// Redraw the given rows, if they are on screen.
fn refresh(shared: &Shared, keys: &[RowKey], now: Instant) {
    for key in keys {
        if let Some(widgets) = shared.bound.get(key) {
            fill(widgets, shared, *key, now);
        }
    }
}

/// What a row shows.
struct RowView {
    indent: i32,
    expandable: bool,
    expanded: bool,
    icon: &'static str,
    name: String,
    tooltip: String,
    heading: bool,
    fraction: Option<f64>,
    /// A file copied in parts: its parts, shown in place of the one bar.
    parts: Vec<PartBar>,
    info: String,
    error: bool,
    /// A job's When Done actions waiting: the badge's text and tooltip.
    badge: Option<(String, String)>,
    status: Option<&'static str>,
    can_cancel: bool,
    /// What the Cancel button does, as its tooltip.
    cancel_tooltip: String,
    can_pause: bool,
    /// What the Pause button does, as its tooltip.
    pause_tooltip: String,
    /// Data is moving now (not waiting, paused or finished): the bar's stripes slide.
    moving: bool,
    can_retry: bool,
    /// The Retry button's icon and tooltip (it resumes a paused job).
    retry_icon: &'static str,
    retry_tooltip: String,
    /// A finished job's header: it can be removed from the list.
    can_remove: bool,
    /// A job's header that can start now, ahead of the others (its right-click menu).
    can_start_now: bool,
    /// A file being copied in parts, which can be raised above the others (its
    /// right-click menu).
    can_raise: bool,
    /// A job with When Done actions waiting or under way: its line is highlighted.
    when_done: bool,
    /// The When Done entries of a job's right-click menu.
    when_done_menu: WhenDoneMenu,
    /// A job's When Done actions waiting, for the menu's undo entries.
    when_done_actions: WhenDone,
}

/// Show a row's current state in its widgets.
fn fill(widgets: &RowWidgets, shared: &Shared, key: RowKey, now: Instant) {
    let Some(job) = shared.jobs.get(&key.job) else {
        return;
    };
    let row = match key.item {
        None => job_row(job, now),
        Some(item) => match job.items.get(item) {
            Some(state) => item_row(job, state, now),
            None => return,
        },
    };
    widgets.key.set(Some(key));
    widgets.indent.set_size_request(row.indent, -1);
    widgets.expander.set_visible(row.expandable);
    widgets.expander.set_icon_name(if row.expanded {
        "pan-down-symbolic"
    } else {
        "pan-end-symbolic"
    });
    widgets.icon.set_icon_name(Some(row.icon));
    widgets.name.set_label(&row.name);
    widgets.name.set_tooltip_if_changed(Some(&row.tooltip));
    set_class(&widgets.name, "heading", row.heading);
    widgets
        .bar
        .set_visible(row.fraction.is_some() && row.parts.is_empty());
    widgets.bar.set_fraction(row.fraction.unwrap_or(0.0));
    // The bar fills from the pane the files come from, with an arrowhead at its leading
    // edge, and while data moves its stripes slide toward the other pane (style.css).
    // Deletes and copies within a pane go nowhere.
    let (from, to) = (job.job.source_pane(), job.job.dest_pane());
    let leftward = from == Side::Remote && to == Side::Local;
    let way = Way {
        leftward,
        across: from != to,
        moving: row.moving,
    };
    way.style(&widgets.bar, true);
    widgets.part_bars.set_visible(!row.parts.is_empty());
    show_part_bars(&widgets.part_bars, &row.parts, way);
    widgets.info.set_label(&row.info);
    // Its column is narrow: the whole text when it is cut short.
    widgets.info.set_tooltip_if_changed(Some(&row.info));
    set_class(&widgets.info, "error", row.error);
    widgets.badge.set_visible(row.badge.is_some());
    if let Some((text, tooltip)) = &row.badge {
        widgets.badge.set_label(text);
        widgets.badge.set_tooltip_if_changed(Some(tooltip));
    }
    widgets.status.set_icon_name(row.status);
    widgets.cancel.set_visible(row.can_cancel);
    widgets
        .cancel
        .set_tooltip_if_changed(Some(&row.cancel_tooltip));
    widgets.raise.set_visible(row.can_raise);
    widgets.pause.set_visible(row.can_pause);
    widgets
        .pause
        .set_tooltip_if_changed(Some(&row.pause_tooltip));
    widgets.retry.set_visible(row.can_retry);
    widgets.retry.set_icon_name(row.retry_icon);
    widgets
        .retry
        .set_tooltip_if_changed(Some(&row.retry_tooltip));
    widgets
        .status
        .set_visible(!row.can_cancel && !row.can_retry);
    widgets.remove.set_visible(row.can_remove);
    // The job's own line only: a file's Pause is its button alone.
    widgets.can_pause.set(row.can_pause && key.item.is_none());
    widgets.can_start_now.set(row.can_start_now);
    widgets.can_raise.set(row.can_raise);
    widgets.when_done_menu.set(row.when_done_menu);
    widgets.when_done_actions.replace(row.when_done_actions);
    set_class(&widgets.line, "when-done", row.when_done);
    let complete = job.summary.as_ref().is_some_and(JobSummary::is_complete);
    set_class(&widgets.line, "finished-ok", job.flashing && complete);
    set_class(&widgets.line, "finished-bad", job.flashing && !complete);
    set_class(&widgets.line, "fading", job.fading);
}

/// One part of a file copied in parts, as its bar shows it.
#[derive(Debug, Clone, Copy, PartialEq)]
struct PartBar {
    /// Its share of the file, 0 to 1: how wide its bar is.
    share: f64,
    /// How much of it is done, 0 to 1.
    fraction: f64,
}

/// The bars of a file copied in parts: one per part, in the order the parts lie in the
/// file, so together they draw the file as one bar.
fn part_bars(parts: &[PartProgress], size: u64) -> Vec<PartBar> {
    let mut parts = parts.to_vec();
    parts.sort_unstable_by_key(|part| part.start);
    parts
        .iter()
        .map(|part| PartBar {
            share: transfer::fraction(part.end - part.start, size),
            fraction: transfer::fraction(part.at - part.start, part.end - part.start),
        })
        .collect()
}

/// Widths for bars of these `shares` laid side by side, with `gap` between them, filling
/// `total` pixels. Each is at least a pixel; rounding never adds up past `total`.
fn bar_widths(shares: &[f64], total: i32, gap: i32) -> Vec<i32> {
    let gaps = gap * i32::try_from(shares.len().saturating_sub(1)).unwrap_or(0);
    let room = f64::from((total - gaps).max(0));
    let mut edge = 0.0;
    let mut drawn = 0;
    shares
        .iter()
        .map(|share| {
            edge += share;
            // Rounded where each bar ends, so the widths add up to the room exactly.
            let end = (room * edge.min(1.0)).round() as i32;
            let width = (end - drawn).max(1);
            drawn += width;
            width
        })
        .collect()
}

/// Which way a row's copy goes, for styling its bars.
#[derive(Clone, Copy)]
struct Way {
    /// From the right pane to the left: the bar fills from the right.
    leftward: bool,
    /// Between the panes (not a delete, nor within one pane).
    across: bool,
    /// Data is moving now.
    moving: bool,
}

impl Way {
    /// Style `bar` for this way; its stripes slide only while `moving` and its part of
    /// the data is still coming.
    fn style(self, bar: &gtk::ProgressBar, moving: bool) {
        bar.set_inverted(self.leftward);
        set_class(bar, "to-right", self.across && !self.leftward);
        set_class(bar, "to-left", self.leftward);
        set_class(bar, "flowing", self.moving && moving && self.across);
    }
}

/// Show `parts` in `row_bars`, a bar each, as wide as its share of the file. The bars
/// fill the way the file goes, so a download's start is at the right end.
fn show_part_bars(row_bars: &gtk::Box, parts: &[PartBar], way: Way) {
    let mut bars = Vec::new();
    let mut child = row_bars.first_child();
    while let Some(widget) = child {
        child = widget.next_sibling();
        if let Ok(bar) = widget.downcast::<gtk::ProgressBar>() {
            bars.push(bar);
        }
    }
    while bars.len() > parts.len() {
        if let Some(bar) = bars.pop() {
            row_bars.remove(&bar);
        }
    }
    while bars.len() < parts.len() {
        let bar = gtk::ProgressBar::builder()
            .valign(gtk::Align::Center)
            .css_classes(["part"])
            .build();
        row_bars.append(&bar);
        bars.push(bar);
    }
    let shares: Vec<f64> = parts.iter().map(|part| part.share).collect();
    let mut laid: Vec<(&PartBar, i32)> = parts
        .iter()
        .zip(bar_widths(&shares, BAR_WIDTH, PART_GAP))
        .collect();
    if way.leftward {
        laid.reverse();
    }
    for (bar, (part, width)) in bars.iter().zip(laid) {
        bar.set_size_request(width, -1);
        bar.set_fraction(part.fraction);
        way.style(bar, part.fraction < 1.0);
    }
}

/// Show a row's full status text (often cut short) when the pointer rests on `widget`.
/// The text is read when the tooltip opens: it changes several times a second, and
/// setting it as the tooltip each time restarts the tooltip's delay, so it never showed.
fn show_status_on_hover(widget: &impl IsA<gtk::Widget>, info: &gtk::Label) {
    let info = info.clone();
    widget.set_has_tooltip(true);
    widget.connect_query_tooltip(move |_, _, _, _, tooltip| {
        let text = info.label();
        tooltip.set_text(Some(&text));
        !text.is_empty()
    });
}

/// Add or remove a CSS class.
fn set_class(widget: &impl IsA<gtk::Widget>, class: &str, on: bool) {
    if on {
        widget.add_css_class(class);
    } else {
        widget.remove_css_class(class);
    }
}

/// A running copy of several files, most useful first, since a long line is cut short
/// at its end (hovering shows it all): "55% · 14:20 left · 2.6 MiB/s · 1204 of 2165
/// files · 2.6 GiB of 4.8 GiB". The file count is where hidden finished files show.
fn copy_progress(job: &JobState, now: Instant) -> String {
    let mut parts = vec![tr!(
        "progress-percent",
        percent = transfer::percent(job.done, job.total)
    )];
    if let Some(left) = job.meter.time_left(job.done, job.total, now) {
        parts.push(tr!("progress-left", time = format_duration(left)));
    }
    if let Some(rate) = job.meter.bytes_per_second() {
        // Rounded to whole bytes for display.
        parts.push(tr!("progress-speed", size = format_size(rate as u64)));
    }
    parts.push(tr!(
        "progress-files",
        done = job.finished_files,
        total = job.files
    ));
    parts.push(tr!(
        "progress-bytes",
        done = format_size(job.done),
        total = format_size(job.total)
    ));
    parts.join(" · ")
}

/// A job's header line.
fn job_row(job: &JobState, now: Instant) -> RowView {
    // Deletes and permissions jobs count items, not bytes.
    let deleting = job.job.kind.in_place();
    let icon = match (job.job.kind, job.job.side) {
        // Site to site: through this computer.
        _ if job.route.is_some() => "computer-symbolic",
        (JobKind::Delete, _) => "user-trash-symbolic",
        (JobKind::Permissions, _) => "document-properties-symbolic",
        _ if job.job.same_side => "go-next-symbolic",
        (_, Side::Local) => "go-up-symbolic",
        (_, Side::Remote) => "go-down-symbolic",
    };
    let fraction = if deleting {
        transfer::fraction(job.finished_items as u64, job.items.len() as u64)
    } else {
        transfer::fraction(job.done, job.total)
    };
    let (info, error, status) = match &job.summary {
        None if job.paused => (tr!("job-pausing"), false, None),
        Some(_) if job.paused && job.total == 0 => (tr!("job-paused"), false, None),
        Some(_) if job.paused => (
            tr!(
                "job-paused-copied",
                done = format_size(job.done),
                total = format_size(job.total)
            ),
            false,
            None,
        ),
        None if !job.planned => (tr!("job-preparing"), false, None),
        None if job.job.kind == JobKind::Permissions => (
            tr!(
                "job-changing",
                done = job.finished_items,
                total = job.items.len()
            ),
            false,
            None,
        ),
        None if deleting => (
            tr!(
                "job-deleting",
                done = job.finished_items,
                total = job.items.len()
            ),
            false,
            None,
        ),
        None if job.files > 1 => (copy_progress(job, now), false, None),
        None => (job.meter.describe(job.done, job.total, now), false, None),
        Some(summary) => summary_text(job, summary),
    };
    let title = match &job.route {
        // The left pane's server first, whichever way the files go, like the panes:
        // "Copy report.pdf: left-server → right-server" or "...: left-server ← right-server".
        Some((from, to)) => {
            let kind = if job.job.kind == JobKind::Move {
                "move"
            } else {
                "copy"
            };
            let (subject, from, to) = (job.job.subject(), from.clone(), to.clone());
            if job.job.source_pane() == Side::Local {
                tr!(
                    "job-relay-right",
                    kind = kind,
                    subject = subject,
                    from = from,
                    to = to
                )
            } else {
                tr!(
                    "job-relay-left",
                    kind = kind,
                    subject = subject,
                    from = from,
                    to = to
                )
            }
        }
        None => job.job.title(),
    };
    let title = if job.job.resume {
        tr!("job-resumed", title = title)
    } else {
        title
    };
    // Actions waiting get a badge of their own (the whole list in its tooltip), so the
    // progress text is not cut short; their other states are short, and stay in it.
    let badge = when_done_badge(job);
    let (info, error) = match when_done_text(job) {
        _ if badge.is_some() => (info, error),
        Some((text, failed)) if info.is_empty() => (text, error || failed),
        Some((text, failed)) => (format!("{info} \u{b7} {text}"), error || failed),
        None => (info, error),
    };
    RowView {
        indent: 0,
        expandable: job.planned && !job.roots.is_empty(),
        expanded: job.expanded,
        icon,
        tooltip: title.clone(),
        name: title,
        heading: true,
        fraction: match &job.summary {
            _ if job.paused => Some(fraction),
            // A job that could not start has nothing to show progress of.
            Some(summary) if summary.error.is_some() => None,
            Some(summary) if summary.is_complete() => Some(1.0),
            _ => Some(fraction),
        },
        parts: Vec::new(),
        info,
        error,
        badge,
        status,
        can_cancel: job.is_running() || job.paused,
        cancel_tooltip: if job.paused {
            tr!("job-cancel-paused")
        } else {
            tr!("job-cancel")
        },
        // Deletes are quick, and have nothing to continue.
        can_pause: job.is_running() && !job.paused && !deleting,
        pause_tooltip: tr!("job-pause"),
        moving: job.is_running() && !job.paused && job.planned && !deleting,
        can_retry: !job.is_running()
            && job
                .summary
                .as_ref()
                .is_some_and(|summary| !summary.is_complete()),
        retry_icon: if job.paused {
            "media-playback-start-symbolic"
        } else {
            "view-refresh-symbolic"
        },
        retry_tooltip: if job.paused {
            tr!("job-resume")
        } else {
            tr!("job-retry")
        },
        // Finished jobs in the Queue are on their way out on their own.
        can_remove: !job.is_running() && job.list != ListKind::Queue,
        // Held up by the limit shared with other transfers: a file of it held back for
        // another's, or none of its files moving while some wait. (Files waiting only
        // for its own "Files at once" would gain nothing.) Or a paused job.
        can_start_now: (job.is_running() && !job.paused && held_up(job))
            || (!job.is_running() && job.paused),
        can_raise: false,
        when_done: !job.when_done.is_empty()
            && matches!(
                job.when_done_status,
                WhenDoneStatus::Waiting | WhenDoneStatus::AskingSudo | WhenDoneStatus::Running(_)
            ),
        when_done_menu: when_done_menu(job),
        when_done_actions: job.when_done.clone(),
    }
}

/// Whether a running job is held up by the transfer limit shared with other jobs: a
/// file of it held back for another job's, or none of its files moving while some
/// wait for a place.
fn held_up(job: &JobState) -> bool {
    let waiting =
        |item: &&ItemState| item.kind == ItemKind::File && item.outcome.is_none() && !item.paused;
    let files: Vec<&ItemState> = job.items.iter().filter(waiting).collect();
    files.iter().any(|item| item.held)
        || (!files.is_empty() && files.iter().all(|item| item.meter.is_none()))
}

/// The When Done entries a job's right-click menu offers: while its files are still to
/// arrive (running, paused, or some failed), once its plan is known, and not while
/// its actions are under way.
fn when_done_menu(job: &JobState) -> WhenDoneMenu {
    let unfinished = job.is_running()
        || job.paused
        || job
            .summary
            .as_ref()
            .is_some_and(|summary| summary.error.is_none() && !summary.is_complete());
    let open =
        unfinished && job.planned && !job.user_cancelled && !job.when_done_status.under_way();
    let (rename, permissions, delete_source) = transfer::when_done_offered(&job.job);
    WhenDoneMenu {
        rename: open && rename,
        rename_folder: job
            .roots
            .first()
            .and_then(|&root| job.items.get(root))
            .is_some_and(|item| item.kind == ItemKind::Folder),
        permissions: open && permissions,
        delete_source: open && delete_source && !job.when_done.delete_source,
        undo: open && !job.when_done.is_empty(),
    }
}

/// What a job's line says about its When Done actions, and whether that is an error;
/// `None` when it has none.
fn when_done_text(job: &JobState) -> Option<(String, bool)> {
    match &job.when_done_status {
        WhenDoneStatus::AskingSudo => Some((tr!("when-done-asking-sudo"), false)),
        WhenDoneStatus::Running(WhenDoneStep::Permissions) => {
            Some((tr!("when-done-step-permissions"), false))
        }
        WhenDoneStatus::Running(WhenDoneStep::DeleteSource) => {
            Some((tr!("when-done-step-delete"), false))
        }
        WhenDoneStatus::Running(WhenDoneStep::Rename) => {
            Some((tr!("when-done-step-rename"), false))
        }
        WhenDoneStatus::Done => Some((tr!("when-done-finished"), false)),
        WhenDoneStatus::Failed(reason) => {
            Some((tr!("when-done-failed", reason = reason.clone()), true))
        }
        WhenDoneStatus::Waiting if job.when_done.is_empty() => None,
        WhenDoneStatus::Waiting => {
            let mut text = tr!("when-done-line", actions = job.when_done.describe());
            // Finished, but not every file arrived: it waits for a retry.
            if job.summary.is_some() && !job.paused {
                text.push_str(" \u{2014} ");
                text.push_str(&tr!("when-done-waiting"));
            }
            Some((text, false))
        }
    }
}

/// A job's badge for its When Done actions while they wait: the short text, "When
/// complete: 2 actions", and the whole of [`when_done_text`] as its tooltip. `None`
/// when none wait (and while they run, are done or failed: the line's text says so).
fn when_done_badge(job: &JobState) -> Option<(String, String)> {
    if !matches!(job.when_done_status, WhenDoneStatus::Waiting) || job.when_done.is_empty() {
        return None;
    }
    let (tooltip, _) = when_done_text(job)?;
    let count = i64::try_from(job.when_done.count()).unwrap_or(i64::MAX);
    Some((tr!("when-done-badge", count = count), tooltip))
}

/// The text, error flag and icon of a finished job.
fn summary_text(job: &JobState, summary: &JobSummary) -> (String, bool, Option<&'static str>) {
    // The counts after the main part, each only if any: ", 2 cancelled, 1 skipped".
    let extra = |count: usize, text: String| {
        if count > 0 {
            format!("{}{text}", tr!("summary-separator"))
        } else {
            String::new()
        }
    };
    // Stopped and skipped items alike were left out on purpose.
    let left_out = extra(
        summary.skipped,
        tr!("summary-skipped", count = summary.skipped),
    ) + &extra(
        summary.stopped,
        tr!("summary-stopped", count = summary.stopped),
    );
    let all_extras = extra(
        summary.cancelled,
        tr!("summary-cancelled", count = summary.cancelled),
    ) + &left_out;
    if let Some(error) = &summary.error {
        (error.clone(), true, Some(FAILED_ICON))
    } else if summary.failed > 0 {
        (
            format!(
                "{}{all_extras}",
                tr!(
                    "summary-failed",
                    done = summary.done,
                    failed = summary.failed
                )
            ),
            true,
            Some(FAILED_ICON),
        )
    } else if summary.cancelled > 0 {
        (
            format!(
                "{}{all_extras}",
                tr!("summary-cancelled-job", done = summary.done)
            ),
            false,
            Some(STOPPED_ICON),
        )
    } else if job.job.kind == JobKind::Delete {
        (
            format!("{}{left_out}", tr!("summary-deleted", count = summary.done)),
            false,
            Some(DONE_ICON),
        )
    } else {
        (
            format!(
                "{}{left_out}",
                tr!(
                    "summary-copied",
                    count = summary.done + summary.skipped,
                    size = format_size(job.total)
                )
            ),
            false,
            Some(DONE_ICON),
        )
    }
}

/// A file or folder line.
fn item_row(job: &JobState, item: &ItemState, now: Instant) -> RowView {
    let changing = job.job.kind == JobKind::Permissions;
    // Deletes and permissions jobs: no bytes to show.
    let deleting = job.job.kind.in_place();
    // Copied, but not checked for its size: it can be checked now.
    let verify_now = item.outcome == Some(ItemOutcome::Done)
        && item.verification == Some(Verification::LargeFile);
    let (info, error, status) = match &item.outcome {
        _ if item.verifying => {
            // "Verifying… 35%" while it is read back; checks done by the server have no
            // progress to show. A copy in parts first has its parts checked.
            let checking = if item.parts.is_empty() {
                tr!("item-verifying")
            } else {
                tr!("item-checking-parts")
            };
            let info = match item.verify_done {
                Some(done) => format!(
                    "{checking} {}",
                    tr!(
                        "progress-percent",
                        percent = transfer::percent(done, item.size)
                    )
                ),
                None => checking,
            };
            (info, false, None)
        }
        Some(ItemOutcome::Done) if changing => (tr!("item-changed"), false, Some(DONE_ICON)),
        Some(ItemOutcome::Done) if deleting => (tr!("item-deleted"), false, Some(DONE_ICON)),
        // A symbolic link, or outside the job's scope.
        Some(ItemOutcome::Skipped) if changing => {
            (tr!("item-not-changed"), false, Some(STOPPED_ICON))
        }
        Some(ItemOutcome::Done) => {
            let size = format_size(item.size);
            let info = match &item.verification {
                None => size,
                Some(Verification::Matched(_)) => tr!("item-verified", size = size),
                Some(Verification::LargeFile) => tr!("item-not-verified-large", size = size),
                Some(_) => tr!("item-not-verified", size = size),
            };
            (info, false, Some(DONE_ICON))
        }
        Some(ItemOutcome::Skipped) => (tr!("item-skipped"), false, Some(STOPPED_ICON)),
        Some(ItemOutcome::Failed(error)) => (error.clone(), true, Some(FAILED_ICON)),
        // Pausing stops the job's unfinished files the way cancelling does; they wait to
        // be continued.
        Some(ItemOutcome::Cancelled) if job.paused => {
            (tr!("item-paused"), false, Some(PAUSED_ICON))
        }
        Some(ItemOutcome::Cancelled) => (tr!("item-cancelled"), false, Some(STOPPED_ICON)),
        Some(ItemOutcome::Stopped) if deleting && !changing => {
            (tr!("item-stopped-delete"), false, Some(STOPPED_ICON))
        }
        Some(ItemOutcome::Stopped) => (tr!("item-stopped"), false, Some(STOPPED_ICON)),
        None if item.asking => (tr!("item-asking"), false, None),
        None if item.held => (tr!("item-paused-slot"), false, Some(PAUSED_ICON)),
        None if deleting => (String::new(), false, None),
        None if item.paused && item.kind == ItemKind::File && item.done > 0 => (
            tr!(
                "item-paused-part",
                done = format_size(item.done),
                total = format_size(item.size)
            ),
            false,
            None,
        ),
        None if item.paused => (tr!("item-paused"), false, None),
        None if item.kind == ItemKind::File && item.meter.is_none() => {
            (tr!("item-waiting"), false, None)
        }
        None => (
            item.meter.as_ref().map_or_else(
                || {
                    tr!(
                        "progress-percent",
                        percent = transfer::percent(item.done, item.size)
                    )
                },
                |meter| meter.describe(item.done, item.size, now),
            ),
            false,
            None,
        ),
    };
    RowView {
        indent: (item.depth + 1) * INDENT,
        expandable: item.kind == ItemKind::Folder,
        expanded: item.expanded,
        icon: match item.kind {
            ItemKind::Folder => "folder",
            ItemKind::File => "text-x-generic",
        },
        name: item.name.clone(),
        // The check's details: the checksum, or why there was none.
        tooltip: match &item.verification {
            Some(Verification::Matched(checksum)) => format!("{}\nSHA-256 {checksum}", item.source),
            Some(Verification::Unchecked(reason)) => format!("{}\n{reason}", item.source),
            _ => item.source.to_string(),
        },
        heading: false,
        // While it is read back to check it, the bar fills again with the check.
        fraction: (!deleting).then(|| match (item.verify_done, &item.outcome) {
            (Some(checked), _) if item.verifying => transfer::fraction(checked, item.size),
            (_, Some(ItemOutcome::Done)) => 1.0,
            _ => transfer::fraction(item.done, item.size),
        }),
        // Copying (or paused): a bar per part. Being checked, the one bar fills with the
        // check instead.
        parts: if item.verifying || item.outcome.is_some() {
            Vec::new()
        } else {
            part_bars(&item.parts, item.size)
        },
        info,
        error,
        badge: None,
        status,
        // A file or folder not done yet can be left out while the rest goes on; a file
        // being checked, its check (Verify now cannot be stopped: it is short or asked
        // for).
        can_cancel: job.is_running() && item.outcome.is_none() && !item.asking,
        cancel_tooltip: match item.kind {
            _ if item.verifying => tr!("item-skip-check"),
            ItemKind::File => tr!("item-stop-file"),
            ItemKind::Folder => tr!("item-stop-folder"),
        },
        // Files (and folders) being copied can wait while the rest goes on.
        can_pause: job.is_running()
            && !job.paused
            && !deleting
            && item.outcome.is_none()
            && !item.asking
            && !item.paused
            && !item.verifying,
        pause_tooltip: match item.kind {
            ItemKind::File => tr!("item-pause-file"),
            ItemKind::Folder => tr!("item-pause-folder"),
        },
        // Started (it has a speed) and not done, paused or waiting for an answer.
        moving: job.is_running()
            && !job.paused
            && !deleting
            && item.outcome.is_none()
            && !item.asking
            && !item.paused
            && !item.verifying
            && item.meter.is_some(),
        // Resumes a paused file, or checks a copy left unchecked for its size.
        can_retry: (job.is_running() && !job.paused && item.outcome.is_none() && item.paused)
            || (verify_now && !item.verifying),
        retry_icon: if verify_now {
            "view-refresh-symbolic"
        } else {
            "media-playback-start-symbolic"
        },
        retry_tooltip: match item.kind {
            _ if verify_now => tr!("item-verify-now"),
            ItemKind::File => tr!("item-resume-file"),
            ItemKind::Folder => tr!("item-resume-folder"),
        },
        can_remove: false,
        can_start_now: false,
        // Moving in parts (not checking them yet), or waiting for a place: not started,
        // or held back (for another file raised above it, say).
        can_raise: job.is_running()
            && !job.paused
            && item.kind == ItemKind::File
            && item.outcome.is_none()
            && !item.paused
            && !item.verifying
            && ((item.meter.is_some() && !item.held && !item.parts.is_empty())
                || item.meter.is_none()
                || item.held),
        when_done: false,
        when_done_menu: WhenDoneMenu::default(),
        when_done_actions: WhenDone::default(),
    }
}

/// The factory that builds, fills and recycles the list's rows.
fn row_factory(
    shared: &Rc<RefCell<Shared>>,
    info_width: &Rc<InfoWidth>,
) -> gtk::SignalListItemFactory {
    let factory = gtk::SignalListItemFactory::new();
    // The widgets of each row, by the address of its list item (stable while it lives).
    let rows: Rc<RefCell<HashMap<usize, RowWidgets>>> = Rc::default();
    let address = |object: &glib::Object| object.as_ptr() as usize;
    // Since GTK 4.12 a factory can also build section headers, so it is handed any
    // object; this list has none, so each is a list item.
    let as_list_item = |object: &glib::Object| object.downcast_ref::<gtk::ListItem>().cloned();
    {
        let (rows, info_width) = (Rc::clone(&rows), Rc::clone(info_width));
        factory.connect_setup(move |_, object| {
            let Some(list_item) = as_list_item(object) else {
                return;
            };
            let (root, widgets) = build_row();
            info_width.apply(&widgets.info);
            info_width
                .labels
                .borrow_mut()
                .insert(address(object), widgets.info.clone());
            list_item.set_child(Some(&root));
            list_item.set_activatable(false);
            rows.borrow_mut().insert(address(object), widgets);
        });
    }
    {
        let (rows, shared) = (Rc::clone(&rows), Rc::clone(shared));
        factory.connect_bind(move |_, object| {
            let Some(list_item) = as_list_item(object) else {
                return;
            };
            let (Some(key), Some(widgets)) = (
                list_item.item().as_ref().and_then(row_key),
                rows.borrow().get(&address(object)).cloned(),
            ) else {
                return;
            };
            let mut shared = shared.borrow_mut();
            shared.bound.insert(key, widgets.clone());
            fill(&widgets, &shared, key, Instant::now());
        });
    }
    {
        let (rows, shared) = (Rc::clone(&rows), Rc::clone(shared));
        factory.connect_unbind(move |_, object| {
            let Some(widgets) = rows.borrow().get(&address(object)).cloned() else {
                return;
            };
            if let Some(key) = widgets.key.take() {
                let mut shared = shared.borrow_mut();
                // Only if the row has not been bound to other widgets since.
                if shared
                    .bound
                    .get(&key)
                    .is_some_and(|bound| Rc::ptr_eq(&bound.key, &widgets.key))
                {
                    shared.bound.remove(&key);
                }
            }
        });
    }
    let info_width = Rc::clone(info_width);
    factory.connect_teardown(move |_, object| {
        info_width.labels.borrow_mut().remove(&address(object));
        rows.borrow_mut().remove(&address(object));
    });
    factory
}

/// Build one (empty) row: indent, expander, icon, name, bar, text, end slot.
fn build_row() -> (gtk::Box, RowWidgets) {
    let key: Rc<Cell<Option<RowKey>>> = Rc::default();
    let line = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    line.add_css_class("transfer-row");
    let indent = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    let expander = small_button("pan-down-symbolic", None);
    let expander_slot = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    expander_slot.set_size_request(EXPANDER_SLOT_WIDTH, -1);
    expander_slot.append(&expander);
    let icon = gtk::Image::new();
    let name = gtk::Label::builder()
        .xalign(0.0)
        .hexpand(true)
        .ellipsize(gtk::pango::EllipsizeMode::Middle)
        .width_chars(12)
        .build();
    let bar = gtk::ProgressBar::builder()
        .width_request(BAR_WIDTH)
        .valign(gtk::Align::Center)
        .build();
    let part_bars = gtk::Box::builder()
        .spacing(PART_GAP)
        .width_request(BAR_WIDTH)
        .valign(gtk::Align::Center)
        .visible(false)
        .build();
    let info = gtk::Label::builder()
        .xalign(0.0)
        // Its width is set by the list (see `InfoWidth`).
        .ellipsize(gtk::pango::EllipsizeMode::End)
        .css_classes(["dim-label", "transfer-info"])
        .build();
    show_status_on_hover(&info, &info);
    show_status_on_hover(&bar, &info);
    show_status_on_hover(&part_bars, &info);
    let badge = gtk::Label::builder()
        .css_classes(["when-done-badge"])
        .visible(false)
        .build();
    let status = gtk::Image::new();
    let raise = small_button("go-up-symbolic", Some(&tr!("item-raise-priority")));
    let pause = small_button("media-playback-pause-symbolic", Some(&tr!("job-pause")));
    let cancel = small_button("window-close-symbolic", Some(&tr!("dialog-cancel")));
    let retry = small_button("view-refresh-symbolic", Some(&tr!("job-retry")));
    let end_slot = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    end_slot.set_size_request(END_SLOT_WIDTH, -1);
    end_slot.append(&status);
    end_slot.append(&raise);
    end_slot.append(&pause);
    end_slot.append(&cancel);
    end_slot.append(&retry);
    // Only finished jobs show it; running ones show Cancel, which looks the same.
    let remove = small_button("window-close-symbolic", Some(&tr!("job-remove")));
    end_slot.append(&remove);
    line.append(&indent);
    line.append(&expander_slot);
    line.append(&icon);
    line.append(&name);
    line.append(&bar);
    line.append(&part_bars);
    line.append(&info);
    line.append(&badge);
    line.append(&end_slot);

    // The buttons trigger the panel's actions with the row they currently show.
    let send = |button: &gtk::Button, action: &'static str| {
        let key = Rc::clone(&key);
        button.connect_clicked(move |button| {
            let Some(RowKey { job, item }) = key.get() else {
                return;
            };
            // -1 stands for "the job itself" in the action's parameter.
            let item = item.map_or(-1, |item| i64::try_from(item).unwrap_or(-1));
            let _ = button.activate_action(
                &format!("{ACTION_GROUP}.{action}"),
                Some(&(job, item).to_variant()),
            );
        });
    };
    send(&expander, "toggle");
    send(&raise, "raise-priority");
    send(&pause, "pause");
    send(&cancel, "cancel");
    send(&retry, "retry");
    send(&remove, "dismiss");

    // Right-click: a menu built for the line as it is now (see `row_menu`), in a popover
    // made for it. Made afresh each time from the finished menu, GTK sizes it right at
    // once; one kept and refilled just before opening first showed at its old size.
    let can_pause: Rc<Cell<bool>> = Rc::default();
    let can_start_now: Rc<Cell<bool>> = Rc::default();
    let can_raise: Rc<Cell<bool>> = Rc::default();
    let when_done_menu: Rc<Cell<WhenDoneMenu>> = Rc::default();
    let when_done_actions: Rc<RefCell<WhenDone>> = Rc::default();
    let right_click = gtk::GestureClick::builder()
        .button(gtk::gdk::BUTTON_SECONDARY)
        .build();
    {
        let (key, can_pause, can_start_now, can_raise, when_done_menu, when_done_actions, line) = (
            Rc::clone(&key),
            Rc::clone(&can_pause),
            Rc::clone(&can_start_now),
            Rc::clone(&can_raise),
            Rc::clone(&when_done_menu),
            Rc::clone(&when_done_actions),
            line.clone(),
        );
        right_click.connect_pressed(move |_, _, x, y| {
            let Some(key) = key.get() else {
                return;
            };
            let menu = row_menu(
                key,
                can_pause.get(),
                can_start_now.get(),
                can_raise.get(),
                when_done_menu.get(),
                &when_done_actions.borrow(),
            );
            if menu.n_items() > 0 {
                open_row_menu(&line, &menu, x, y);
            }
        });
    }
    line.add_controller(right_click);
    (
        line.clone(),
        RowWidgets {
            key,
            indent,
            expander,
            icon,
            name,
            bar,
            part_bars,
            info,
            badge,
            status,
            raise,
            pause,
            cancel,
            retry,
            line,
            remove,
            can_pause,
            can_start_now,
            can_raise,
            when_done_menu,
            when_done_actions,
        },
    )
}

/// Open `menu` on a transfer line, pointing at (`x`, `y`) in it, in a popover made for
/// it and taken off the line again once closed.
fn open_row_menu(line: &gtk::Box, menu: &gio::Menu, x: f64, y: f64) -> gtk::PopoverMenu {
    let popover = gtk::PopoverMenu::from_model(Some(menu));
    popover.add_css_class("transfer-menu");
    // The sections' headings: labels of our own (see `heading_item`).
    for (id, text) in [
        (WHEN_DONE_HEADING, tr!("when-done-menu")),
        (WAITING_HEADING, tr!("when-done-waiting-title")),
    ] {
        let heading = gtk::Label::builder()
            .label(text)
            .xalign(0.0)
            .css_classes(["menu-heading"])
            .build();
        // False when the menu has no such section; nothing to do then.
        let _ = popover.add_child(&heading, id);
    }
    popover.set_has_arrow(false);
    popover.set_parent(line);
    // Rounded to the pixel the menu points at.
    popover.set_pointing_to(Some(&gtk::gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
    // Taken off the line once closed, after the entry clicked has done its part.
    popover.connect_closed(|popover| {
        let popover = popover.clone();
        glib::idle_add_local_once(move || popover.unparent());
    });
    popover.popup();
    popover
}

/// Id of the "Actions when complete" heading in a transfer line's menu.
const WHEN_DONE_HEADING: &str = "when-done-heading";
/// Id of the "Waiting to run" heading in a transfer line's menu.
const WAITING_HEADING: &str = "waiting-heading";

/// A menu item standing for a section heading: [`open_row_menu`] puts a label of ours
/// there. GTK's own section titles are centred, and cannot be moved to the left.
///
/// # Arguments
///
/// * `id` - Which heading, as [`open_row_menu`] knows it
fn heading_item(id: &str) -> gio::MenuItem {
    let item = gio::MenuItem::new(None, None);
    item.set_attribute_value("custom", Some(&id.to_variant()));
    item
}

/// A transfer line's right-click menu. On a job's line: Pause Transfer (running) and
/// Start Now (held up by the shared limit, or paused), then a section "Actions when complete" with those it can
/// take, then a section with an Undo entry for each action waiting. On a file's line:
/// Raise Priority, for a file moving in parts or waiting for a place.
fn row_menu(
    key: RowKey,
    can_pause: bool,
    can_start_now: bool,
    can_raise: bool,
    offers: WhenDoneMenu,
    waiting: &WhenDone,
) -> gio::Menu {
    let entry = |label: &str, action: &str, item: i64| {
        let entry = gio::MenuItem::new(Some(label), None);
        entry.set_action_and_target_value(
            Some(&format!("{ACTION_GROUP}.{action}")),
            Some(&(key.job, item).to_variant()),
        );
        entry
    };
    let menu = gio::Menu::new();
    match key.item {
        None => {
            let top = gio::Menu::new();
            if can_pause {
                top.append_item(&entry(&tr!("job-pause-menu"), "pause", -1));
            }
            if can_start_now {
                top.append_item(&entry(&tr!("job-start-now"), "start-now", -1));
            }
            if top.n_items() > 0 {
                menu.append_section(None, &top);
            }
            let rename = if offers.rename_folder {
                tr!("when-done-rename-folder")
            } else {
                tr!("when-done-rename-file")
            };
            let actions = gio::Menu::new();
            for (offered, label, action) in [
                (offers.rename, rename, "when-done-rename"),
                (
                    offers.permissions,
                    tr!("when-done-permissions"),
                    "when-done-permissions",
                ),
                (
                    offers.delete_source,
                    tr!("when-done-delete-source"),
                    "when-done-delete-source",
                ),
            ] {
                if offered {
                    actions.append_item(&entry(&label, action, -1));
                }
            }
            if actions.n_items() > 0 {
                actions.prepend_item(&heading_item(WHEN_DONE_HEADING));
                menu.append_section(None, &actions);
            }
            if offers.undo {
                let undo = gio::Menu::new();
                if let Some(name) = &waiting.rename {
                    let label = if offers.rename_folder {
                        tr!("when-done-undo-rename-folder", name = name.clone())
                    } else {
                        tr!("when-done-undo-rename-file", name = name.clone())
                    };
                    undo.append_item(&entry(&label, "when-done-undo-rename", -1));
                }
                if waiting.permissions.is_some() {
                    undo.append_item(&entry(
                        &tr!("when-done-undo-permissions"),
                        "when-done-undo-permissions",
                        -1,
                    ));
                }
                if waiting.delete_source {
                    undo.append_item(&entry(
                        &tr!("when-done-undo-delete"),
                        "when-done-undo-delete",
                        -1,
                    ));
                }
                if undo.n_items() > 0 {
                    undo.prepend_item(&heading_item(WAITING_HEADING));
                    menu.append_section(None, &undo);
                }
            }
        }
        Some(item) if can_raise => {
            let item = i64::try_from(item).unwrap_or(-1);
            menu.append_item(&entry(&tr!("item-raise-priority"), "raise-priority", item));
        }
        Some(_) => {}
    }
    menu
}

/// A small flat icon button.
fn small_button(icon: &str, tooltip: Option<&str>) -> gtk::Button {
    let button = gtk::Button::builder()
        .icon_name(icon)
        .has_frame(false)
        .css_classes(["tab-close"])
        .build();
    button.set_tooltip_text(tooltip);
    button
}

/// The panel's actions, triggered by the row buttons with a (job, item) parameter.
fn register_actions(page: &gtk::Box, sender: &ComponentSender<TransferPanel>) {
    let group = gio::SimpleActionGroup::new();
    let add = |name: &str, message: fn(u64, Option<usize>) -> TransferPanelMsg| {
        let action = gio::SimpleAction::new(name, Some(&<(u64, i64)>::static_variant_type()));
        let sender = sender.clone();
        action.connect_activate(move |_, parameter| {
            if let Some((job, item)) = parameter.and_then(|value| value.get::<(u64, i64)>()) {
                sender.input(message(job, usize::try_from(item).ok()));
            }
        });
        group.add_action(&action);
    };
    add("toggle", |job, item| TransferPanelMsg::Toggle { job, item });
    add("cancel", |job, item| match item {
        None => TransferPanelMsg::Cancel(job),
        Some(item) => TransferPanelMsg::StopItem { job, item },
    });
    add("pause", |job, item| match item {
        None => TransferPanelMsg::Pause(job),
        Some(item) => TransferPanelMsg::PauseItem { job, item },
    });
    add("dismiss", |job, _| TransferPanelMsg::Dismiss(job));
    add("start-now", |job, _| TransferPanelMsg::StartNow(job));
    add("when-done-rename", |job, _| TransferPanelMsg::AskWhenDone {
        job,
        action: WhenDoneChoice::Rename,
    });
    add("when-done-permissions", |job, _| {
        TransferPanelMsg::AskWhenDone {
            job,
            action: WhenDoneChoice::Permissions,
        }
    });
    add("when-done-delete-source", |job, _| {
        TransferPanelMsg::AskWhenDone {
            job,
            action: WhenDoneChoice::DeleteSource,
        }
    });
    add("when-done-undo-rename", |job, _| {
        TransferPanelMsg::RemoveWhenDone {
            job,
            action: WhenDoneChoice::Rename,
        }
    });
    add("when-done-undo-permissions", |job, _| {
        TransferPanelMsg::RemoveWhenDone {
            job,
            action: WhenDoneChoice::Permissions,
        }
    });
    add("when-done-undo-delete", |job, _| {
        TransferPanelMsg::RemoveWhenDone {
            job,
            action: WhenDoneChoice::DeleteSource,
        }
    });
    // Only ever sent for a file; a job's own line names no file, which nothing matches.
    add("raise-priority", |job, item| {
        TransferPanelMsg::RaisePriority {
            job,
            item: item.unwrap_or(usize::MAX),
        }
    });
    add("retry", |job, item| match item {
        None => TransferPanelMsg::Retry(job),
        Some(item) => TransferPanelMsg::ResumeItem { job, item },
    });
    page.insert_action_group(ACTION_GROUP, Some(&group));
}

#[cfg(test)]
mod tests {
    use super::*;
    use shuttlescp_core::path::RemotePath;
    use shuttlescp_core::transfer::Verify;

    fn pending(key: &str) -> PendingJob {
        PendingJob {
            key: key.to_owned(),
            site_id: String::from("site"),
            left_site_id: None,
            job: Job {
                split: false,
                permissions: None,
                kind: JobKind::Copy,
                side: Side::Local,
                sources: vec![SidePath::Local(PathBuf::from("/data/a"))],
                dest_dir: SidePath::Remote(RemotePath::new("/srv")),
                same_side: false,
                between_servers: false,
                left_server: false,
                resume: false,
                verify: Verify::default(),
            },
            saved_at: None,
            when_done: WhenDone::default(),
        }
    }

    #[test]
    fn a_new_job_replaces_interrupted_records_over_the_same_files() {
        // Arrange: two interrupted runs over /data/a, one over another file, and one over
        // /data/a that a session shows (claimed).
        let temp = tempfile::tempdir().expect("temp dir");
        let store = PendingStore::load(temp.path().join("pending.json"));
        store.transfers.borrow_mut().add(pending("old-1"));
        store.transfers.borrow_mut().add(pending("old-2"));
        let mut other = pending("other");
        other.job.sources = vec![SidePath::Local(PathBuf::from("/data/z"))];
        store.transfers.borrow_mut().add(other);
        store.add(pending("shown"));

        // Act: a new upload of /data/a to /srv.
        let mut replaced = store.supersede(None, "site", &pending("new").job);

        // Assert: the two unclaimed runs over /data/a go; the rest stay.
        replaced.sort();
        assert_eq!(replaced, ["old-1", "old-2"]);
        let left: Vec<String> = store
            .transfers
            .borrow()
            .for_site("site")
            .map(|pending| pending.key.clone())
            .collect();
        assert_eq!(left, ["other", "shown"]);
    }

    #[test]
    fn claimed_records_are_not_offered_to_other_sessions() {
        // Arrange: one record from an earlier run, one started by a session now.
        let temp = tempfile::tempdir().expect("temp dir");
        let path = temp.path().join("pending.json");
        let mut earlier = PendingTransfers::default();
        earlier.add(pending("old"));
        earlier.save(&path).expect("save");
        let store = PendingStore::load(path.clone());
        store.add(pending("running"));

        // Act + Assert: only the earlier one is offered for resuming.
        let offered: Vec<String> = store
            .unclaimed_for_site(None, "site")
            .into_iter()
            .map(|pending| pending.key)
            .collect();
        assert_eq!(offered, ["old"]);

        // Its session closes: the running one can be offered again.
        store.release("running");
        assert_eq!(store.unclaimed_for_site(None, "site").len(), 2);

        // Both records reach the file, which every session shares.
        store.save();
        assert_eq!(PendingTransfers::load(&path).for_site("site").count(), 2);
        store.remove("old");
        store.save();
        assert_eq!(PendingTransfers::load(&path).for_site("site").count(), 1);
    }

    /// A running job in the Queue, expanded, whose items are given as (parent, kind,
    /// outcome) in plan order.
    fn job_with(items: &[(Option<usize>, ItemKind, Option<ItemOutcome>)]) -> JobState {
        let mut children = vec![Vec::new(); items.len()];
        let mut roots = Vec::new();
        for (id, (parent, _, _)) in items.iter().enumerate() {
            match parent {
                Some(parent) => children[*parent].push(id),
                None => roots.push(id),
            }
        }
        JobState {
            job: pending("job").job,
            pending_key: None,
            cancel: CancelFlag::default(),
            user_cancelled: false,
            paused: false,
            items: items
                .iter()
                .enumerate()
                .map(|(id, (parent, kind, outcome))| ItemState {
                    name: format!("item{id}"),
                    source: SidePath::Local(PathBuf::from(format!("/data/item{id}"))),
                    dest: SidePath::Remote(RemotePath::new(format!("/srv/item{id}"))),
                    kind: *kind,
                    parent: *parent,
                    depth: 0,
                    size: 1,
                    done: 0,
                    meter: None,
                    outcome: outcome.clone(),
                    expanded: true,
                    asking: false,
                    paused: false,
                    held: false,
                    verifying: false,
                    verify_done: None,
                    verification: None,
                    parts: Vec::new(),
                })
                .collect(),
            children,
            roots,
            planned: true,
            total: 0,
            done: 0,
            finished_items: 0,
            files: 0,
            finished_files: 0,
            meter: RateMeter::new(Instant::now()),
            summary: None,
            expanded: true,
            list: ListKind::Queue,
            flashing: false,
            fading: false,
            shelved: 0,
            writing: false,
            route: None,
            when_done: WhenDone::default(),
            when_done_status: WhenDoneStatus::Waiting,
        }
    }

    /// The items `visible_below` shows under the job's header line.
    fn shown(job: &JobState, hide_finished: bool) -> Vec<usize> {
        let header = RowKey { job: 0, item: None };
        visible_below(job, header, hide_finished)
            .into_iter()
            .filter_map(|key| key.item)
            .collect()
    }

    #[test]
    fn part_bars_lie_in_file_order_each_as_wide_as_its_share() {
        let part = |start, at, end| PartProgress { start, at, end };
        // A connection joining late took the second half of the first part: it came last.
        let parts = [part(0, 100, 250), part(500, 750, 1000), part(250, 250, 500)];

        let bars = part_bars(&parts, 1000);

        let bar = |share, fraction| PartBar { share, fraction };
        assert_eq!(bars, [bar(0.25, 0.4), bar(0.25, 0.0), bar(0.5, 0.5)]);
    }

    #[test]
    fn bar_widths_fill_the_room_left_by_the_gaps() {
        assert_eq!(bar_widths(&[0.5, 0.5], 102, 2), [50, 50]);
        let thirds = bar_widths(&[1.0 / 3.0; 3], 160, 2);
        assert_eq!(thirds.iter().sum::<i32>(), 156, "{thirds:?}");
        // However small its share, a bar shows.
        assert_eq!(bar_widths(&[0.999, 0.001], 100, 0), [100, 1]);
        assert_eq!(bar_widths(&[], 160, 2), Vec::<i32>::new());
    }

    #[test]
    fn finished_files_are_hidden_and_the_rest_stay_in_order() {
        // Arrange: 0 and 1 copied, 2 being copied, 3 waiting.
        let done = Some(ItemOutcome::Done);
        let job = job_with(&[
            (None, ItemKind::File, done.clone()),
            (None, ItemKind::File, done),
            (None, ItemKind::File, None),
            (None, ItemKind::File, None),
        ]);

        // Act / Assert: the file being copied is first; switched off, all show.
        assert_eq!(shown(&job, true), vec![2, 3]);
        assert_eq!(shown(&job, false), vec![0, 1, 2, 3]);
    }

    #[test]
    fn a_finished_folder_stays_while_something_inside_it_needs_attention() {
        // Arrange: folder 0 (done) holds a copied file and a skipped one; folder 3
        // (done) holds only a copied file.
        let done = Some(ItemOutcome::Done);
        let job = job_with(&[
            (None, ItemKind::Folder, done.clone()),
            (Some(0), ItemKind::File, done.clone()),
            (Some(0), ItemKind::File, Some(ItemOutcome::Skipped)),
            (None, ItemKind::Folder, done.clone()),
            (Some(3), ItemKind::File, done),
        ]);

        // Act / Assert: folder 0 shows with only its skipped file; folder 3 is gone.
        assert_eq!(shown(&job, true), vec![0, 2]);
        assert!(!finished_out_of_view(&job, 0));
        assert!(finished_out_of_view(&job, 3));
    }

    #[test]
    fn a_running_copy_shows_its_percent_and_speed_before_the_counts() {
        // Arrange: half of 2 KiB copied over 2 s, 2 of 4 files done.
        let start = Instant::now();
        let mut job = job_with(&[]);
        (job.done, job.total, job.files, job.finished_files) = (1024, 2048, 4, 2);
        job.meter = RateMeter::new(start);
        job.meter.record(1024, start + Duration::from_secs(2));

        // Act
        let text = copy_progress(&job, start + Duration::from_secs(2));

        // Assert: what matters most comes first, as a long line is cut at its end.
        assert_eq!(text, "50% · 512 B/s · 2 of 4 files · 1.0 KiB of 2.0 KiB");
    }

    #[test]
    fn failed_and_stopped_files_stay_in_view() {
        let job = job_with(&[
            (
                None,
                ItemKind::File,
                Some(ItemOutcome::Failed(String::from("no"))),
            ),
            (None, ItemKind::File, Some(ItemOutcome::Stopped)),
            (None, ItemKind::File, Some(ItemOutcome::Cancelled)),
        ]);

        assert_eq!(shown(&job, true), vec![0, 1, 2]);
    }

    #[test]
    fn when_done_is_offered_until_every_file_has_arrived() {
        // Arrange: a copy of one folder, planned and running.
        let mut job = job_with(&[(None, ItemKind::Folder, None)]);
        job.planned = true;
        let all = WhenDoneMenu {
            rename: true,
            rename_folder: true,
            permissions: true,
            delete_source: true,
            undo: false,
        };

        // Act and Assert: running, everything is offered.
        assert_eq!(when_done_menu(&job), all);
        // With delete chosen it can be removed, and isn't offered twice.
        job.when_done.delete_source = true;
        let chosen = when_done_menu(&job);
        assert!(chosen.undo && !chosen.delete_source);
        // Under way, nothing can change.
        job.when_done_status = WhenDoneStatus::Running(WhenDoneStep::DeleteSource);
        assert_eq!(
            when_done_menu(&job),
            WhenDoneMenu {
                rename_folder: true,
                ..WhenDoneMenu::default()
            }
        );
        // Finished with failures it still waits, so it can still change.
        job.when_done_status = WhenDoneStatus::Waiting;
        job.summary = Some(JobSummary {
            failed: 1,
            ..JobSummary::default()
        });
        assert!(when_done_menu(&job).undo);
        // Complete, there is nothing left to wait for.
        job.summary = Some(JobSummary::default());
        assert_eq!(
            when_done_menu(&job),
            WhenDoneMenu {
                rename_folder: true,
                ..WhenDoneMenu::default()
            }
        );
    }

    #[test]
    fn the_line_says_what_waits_and_why() {
        let mut job = job_with(&[(None, ItemKind::Folder, None)]);
        assert_eq!(when_done_text(&job), None);
        job.when_done = WhenDone {
            permissions: None,
            delete_source: true,
            rename: Some(String::from("Movies 2026")),
        };
        let (text, error) = when_done_text(&job).expect("text");
        assert!(
            text.contains("delete the source") && text.contains("Movies 2026"),
            "{text}"
        );
        assert!(!error);
        // Some files failed: it says it waits for them.
        job.summary = Some(JobSummary {
            failed: 2,
            ..JobSummary::default()
        });
        let (text, _) = when_done_text(&job).expect("text");
        assert!(
            text.contains("waits until every file has arrived"),
            "{text}"
        );
        // A failure is shown as an error.
        job.when_done_status = WhenDoneStatus::Failed(String::from("name taken"));
        let (text, error) = when_done_text(&job).expect("text");
        assert!(text.contains("name taken") && error, "{text}");
    }

    #[test]
    fn waiting_actions_get_a_badge_and_leave_the_line_text_alone() {
        // Arrange: a running job with two actions waiting.
        let mut job = job_with(&[(None, ItemKind::Folder, None)]);
        assert_eq!(when_done_badge(&job), None);
        job.when_done = WhenDone {
            permissions: None,
            delete_source: true,
            rename: Some(String::from("Movies 2026")),
        };

        // Act
        let (text, tooltip) = when_done_badge(&job).expect("badge");
        let row = job_row(&job, Instant::now());

        // Assert: a short count, the whole list in the tooltip, none of it in the line.
        assert_eq!(text, "When complete: 2 actions");
        assert!(tooltip.contains("Movies 2026"), "{tooltip}");
        assert!(!row.info.contains("When complete"), "{}", row.info);
        // Under way, the line's text says so instead.
        job.when_done_status = WhenDoneStatus::Running(WhenDoneStep::Rename);
        assert_eq!(when_done_badge(&job), None);
        assert!(job_row(&job, Instant::now()).info.contains("renaming"));
    }

    #[test]
    fn start_now_is_for_a_transfer_held_up_by_the_shared_limit() {
        // Arrange: two files, neither started.
        let mut job = job_with(&[(None, ItemKind::File, None), (None, ItemKind::File, None)]);

        // Act and Assert: none moving while some wait: held up.
        assert!(held_up(&job));
        // One moving, the other waiting for the job's own Files at once: not held up.
        job.items[0].meter = Some(RateMeter::new(Instant::now()));
        assert!(!held_up(&job));
        // One held back for another job's file: held up.
        job.items[0].held = true;
        assert!(held_up(&job));
        // All done: nothing to start.
        let done = job_with(&[(None, ItemKind::File, Some(ItemOutcome::Done))]);
        assert!(!held_up(&done));
    }
}
