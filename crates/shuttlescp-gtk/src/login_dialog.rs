//! The Login dialog: saved sites and `~/.ssh/config` hosts on the left (with Edit and
//! Delete for saved sites), the session details on the right (with Save and Cancel, or
//! Save as Site for read-only SSH config entries), and Import / Export / Login / Close
//! at the bottom.
//!
//! The session fields stay disabled until the user clicks "New Site", or picks a saved
//! site and clicks Edit. Passwords are kept in the desktop keyring; the form shows
//! whether one is saved. SFTP and SCP sites can also log in with a private key file
//! and the desktop's SSH agent; a protected key's passphrase is asked for when needed.
//! Entries read from `~/.ssh/config` are ready to connect directly (single-click to
//! inspect, double-click or Login to connect) without saving them to `sites.json`. The
//! work itself (keyring, login, export / import) is done by `shuttlescp_core::session`
//! and friends, run as background commands so the window never freezes, e.g. while the
//! desktop asks to unlock the keyring. This file only presents it.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::time::{Duration, UNIX_EPOCH};

use relm4::gtk::prelude::*;
use relm4::prelude::*;
use secrecy::{ExposeSecret, SecretString};

use shuttlescp_core::format::format_modified;
use shuttlescp_core::path::SidePath;
use shuttlescp_core::pending::PendingJob;
use shuttlescp_core::remote::{ConnectError, HostKey, Remote};
use shuttlescp_core::secrets;
use shuttlescp_core::session::{self, ExportReport, ImportReport, KeyringAction};
use shuttlescp_core::site_export::ExportFile;
use shuttlescp_core::sites::{
    DEFAULT_FILES_AT_ONCE, DEFAULT_PARTS_PER_FILE, FtpEncryption, FtpOptions, MAX_FILES_AT_ONCE,
    MAX_PARTS_PER_FILE, Protocol, Site, SiteBook, SiteVerify, SshAuth, address_label, folder_name,
    join_folder, new_site_id, parent_folder,
};
use shuttlescp_core::ssh_config::{self, SshConfig, SshConfigHost};
use shuttlescp_core::transfer::{self, JobKind, Side};

use crate::confirm_dialog::{self, Confirmation};
use crate::dialog;
use crate::key_passphrase_dialog::{self, KeyPassphrase};
use crate::name_dialog::{self, NamePrompt};
use crate::passphrase_dialog::{self, PassphraseAnswer, PassphrasePurpose};
use crate::transfer_panel::PendingStore;
use shuttlescp_core::tr;

/// Label of the first entry in the site list, which starts a new site.
fn new_site_label() -> String {
    tr!("login-new-site")
}
/// Icon of the "New Site" entry.
const NEW_SITE_ICON: &str = "list-add-symbolic";
/// Icon of a saved site.
const SITE_ICON: &str = "network-server-symbolic";
/// Icon of a site folder.
const FOLDER_ICON: &str = "folder-symbolic";
/// Icon of the read-only `~/.ssh/config` section.
const SSH_CONFIG_ICON: &str = "text-x-generic-symbolic";
/// Icon of the reload button on the `~/.ssh/config` section header.
const RELOAD_ICON: &str = "view-refresh-symbolic";
/// Arrows of an open and a closed folder.
const FOLDER_OPEN_ICON: &str = "pan-down-symbolic";
const FOLDER_CLOSED_ICON: &str = "pan-end-symbolic";
/// How far each folder level is indented in the site lists, in pixels.
const FOLDER_INDENT: i32 = 16;
/// Icons of the password field's show/hide toggle.
const SHOW_PASSWORD_ICON: &str = "view-reveal-symbolic";
const HIDE_PASSWORD_ICON: &str = "view-conceal-symbolic";
/// Icon next to the saved-password indicator.
const PASSWORD_ICON: &str = "dialog-password-symbolic";
/// File name suggested for exports.
const EXPORT_FILE_NAME: &str = "shuttlescp-sites.json";

/// Name of the Direct tab's page.
const DIRECT_TAB: &str = "direct";
/// Name of the Site to site tab's page.
const SITE_TO_SITE_TAB: &str = "site-to-site";
/// Name of the Unfinished tab's page.
const UNFINISHED_TAB: &str = "unfinished";

/// What the site list has picked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Selection {
    /// Nothing picked yet: the fields are empty and disabled.
    Nothing,
    /// "New Site" was clicked: the fields are empty and editable.
    NewSite,
    /// A folder of sites, by its path (to rename, delete, or make a folder in).
    Folder(String),
    /// A saved site, by index into the site book.
    Saved(usize),
    /// A host read from `~/.ssh/config`, by its `Host` alias.
    SshConfig(String),
}

/// What is dragged in the Direct tab's site list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Dragged {
    /// A site, by id.
    Site(String),
    /// A folder, by path.
    Folder(String),
}

impl Dragged {
    /// The text a drag carries: `site:<id>` or `folder:<path>`.
    fn to_text(&self) -> String {
        match self {
            Self::Site(id) => format!("site:{id}"),
            Self::Folder(path) => format!("folder:{path}"),
        }
    }

    /// Inverse of [`Dragged::to_text`]; `None` for text dragged in from elsewhere.
    fn from_text(text: &str) -> Option<Self> {
        if let Some(id) = text.strip_prefix("site:") {
            Some(Self::Site(id.to_owned()))
        } else {
            text.strip_prefix("folder:")
                .map(|path| Self::Folder(path.to_owned()))
        }
    }
}

/// Messages handled by the Login dialog.
#[derive(Debug)]
pub enum LoginMsg {
    /// Open the dialog.
    Show,
    /// Close (hide) the dialog.
    Close,
    /// An entry in the site list was clicked.
    SiteClicked(Selection),
    /// An entry in the site list was double-clicked: open a saved site straight away.
    SiteDoubleClicked(Selection),
    /// Start editing the selected saved site, or rename the selected folder.
    Edit,
    /// Ask to confirm deleting the selected saved site or folder.
    Delete,
    /// The user confirmed: delete the selected saved site or folder.
    DeleteConfirmed,
    /// Ask for the name of a new folder.
    NewFolder,
    /// Make a folder of this name, in the picked folder (or the picked site's).
    NewFolderNamed(String),
    /// Give the picked folder this name.
    FolderRenamed(String),
    /// A site or folder was dropped on a folder (`""` is the top of the list).
    Dropped {
        /// What was dragged.
        dragged: Dragged,
        /// The folder it goes in.
        folder: String,
    },
    /// Store the edited or new site.
    Save,
    /// Copy the selected `~/.ssh/config` entry into an editable new site form.
    SaveAsSite,
    /// Re-read hosts from `~/.ssh/config`.
    ReloadSshConfig,
    /// Discard the edits in progress.
    Cancel,
    /// The protocol drop-down changed to this position.
    ProtocolSelected(u32),
    /// The FTP encryption drop-down changed to this position.
    EncryptionSelected(u32),
    /// The "Passive mode" box was ticked or cleared.
    PassiveToggled(bool),
    /// The port field changed.
    PortChanged(i32),
    /// The "Files at once" field changed.
    FilesAtOnceChanged(i32),
    /// The "Parts per file" field changed.
    PartsPerFileChanged(i32),
    /// The "Verify checksums" choice, by its position in the list.
    VerifyChanged(u32),
    /// The Advanced section was opened or closed.
    AdvancedToggled(bool),
    /// The "Save password" box was ticked or cleared.
    SavePasswordToggled(bool),
    /// The "Browse..." button of the key file field was clicked.
    BrowseKeyFile,
    /// The user chose a private key file.
    KeyFileChosen(PathBuf),
    /// The "Use SSH agent" box was ticked or cleared.
    UseAgentToggled(bool),
    /// The user typed the passphrase of the site's key file: log in with it.
    KeyPassphraseGiven(KeyPassphrase),
    /// Text in a field changed (re-evaluates whether Save is allowed).
    FormEdited,
    /// The Export button was clicked.
    ExportClicked,
    /// The user chose where to export to.
    ExportTo(PathBuf),
    /// Write the export, protecting passwords with `passphrase` (`None` leaves them out).
    ExportConfirmed {
        /// File to write.
        path: PathBuf,
        /// Passphrase for the passwords, if they are included.
        passphrase: Option<SecretString>,
    },
    /// The Import button was clicked.
    ImportClicked,
    /// The user chose a file to import.
    ImportFrom(PathBuf),
    /// Import `file`, decrypting its passwords with `passphrase` if it has any.
    ImportConfirmed {
        /// The parsed export.
        file: ExportFile,
        /// Passphrase the export was made with.
        passphrase: Option<SecretString>,
    },
    /// A file chooser or passphrase prompt was cancelled.
    Abandoned,
    /// The "Show at startup" box was ticked or cleared.
    ShowAtStartupToggled(bool),
    /// Connect to the selected site (Direct), or to both picked sites (Site to site).
    Login,
    /// The Direct or Site to site tab was brought forward.
    TabShown(LoginTab),
    /// A site was picked in one of the site-to-site lists.
    PairSitePicked {
        /// 0 for the left pane's list, 1 for the right pane's.
        pane: usize,
        /// What was clicked.
        selection: Selection,
    },
    /// An unfinished transfer's box was ticked or cleared (by its record key).
    UnfinishedTicked {
        /// The record.
        key: String,
        /// Whether it is ticked now.
        ticked: bool,
    },
    /// An unfinished transfer's line was picked: show its details.
    UnfinishedPicked(Option<String>),
    /// Log in to the ticked transfers' site(s) and resume them there.
    ResumeUnfinished,
    /// Delete the ticked transfers' partial files (logging in for it) and forget them.
    DiscardUnfinished,
    /// The user trusts this new host key: remember it and connect.
    TrustHostKey(Box<HostKey>),
    /// The user trusts this server's TLS certificate: remember it and connect.
    TrustCertificate {
        /// Server address.
        host: String,
        /// Server port.
        port: u16,
        /// The certificate's fingerprint.
        fingerprint: String,
    },
}

/// What the Login dialog starts with.
#[derive(Debug)]
pub struct LoginInit {
    /// Path of the saved sites file.
    pub sites_path: PathBuf,
    /// Path of the OpenSSH client config file (`~/.ssh/config`), if known.
    pub ssh_config_path: Option<PathBuf>,
    /// Current "show the dialog at startup" preference.
    pub show_at_startup: bool,
    /// The unfinished transfers' records, shared with the transfer panels.
    pub pending: Rc<PendingStore>,
}

/// Transfers to resume in the session a login opens, picked on the Unfinished tab.
#[derive(Debug, Clone)]
pub struct Resume {
    /// Their records' keys.
    pub keys: Vec<String>,
    /// The folder to show in each pane (left is [`Side::Local`]): where the first of
    /// them was.
    pub folders: Vec<(Side, SidePath)>,
}

/// Notifications the Login dialog sends to the main window.
#[derive(Debug)]
pub enum LoginOutput {
    /// The user changed whether the dialog opens when the app starts.
    ShowAtStartupChanged(bool),
    /// Logged in: browse `remote`, the server of `site`.
    Connected {
        /// The site that was connected to.
        site: Site,
        /// The open SFTP session.
        remote: Remote,
        /// Unfinished transfers to resume in it.
        resume: Option<Resume>,
    },
    /// Logged in to two sites, for copying between them: `left` for the left pane and
    /// `right` for the right one. Boxed, so this variant (two sites) doesn't make
    /// every message as big as itself.
    ConnectedPair {
        /// The left pane's site and its connection.
        left: Box<(Site, Remote)>,
        /// The right pane's site and its connection.
        right: Box<(Site, Remote)>,
        /// Unfinished transfers to resume in it.
        resume: Option<Resume>,
    },
}

/// The Login dialog's two tabs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoginTab {
    /// This computer and one server: today's login.
    Direct,
    /// Two servers, for copying between them through this computer.
    SiteToSite,
    /// Transfers that did not finish, to resume or give up.
    Unfinished,
}

/// The lines of the details under a site-to-site list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PairDetail {
    Protocol,
    Address,
    User,
    Login,
}

/// The lines of the details under the Unfinished list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UnfinishedDetail {
    What,
    From,
    To,
    Saved,
    /// Its actions when complete, if any.
    Then,
}

/// A login from the Site to site or Unfinished tab, with saved passwords and keys only:
/// its sites are connected one after the other.
struct GroupLogin {
    /// One site, or site to site the left pane's then the right pane's.
    sites: Vec<Site>,
    /// The connections opened so far, in the same order.
    opened: Vec<Remote>,
    /// What to do once all are open.
    then: AfterLogin,
}

impl GroupLogin {
    /// The site being connected now.
    fn current(&self) -> &Site {
        &self.sites[self.opened.len().min(self.sites.len() - 1)]
    }

    /// Whether more sites follow the one being connected now.
    fn more_to_open(&self) -> bool {
        self.opened.len() + 1 < self.sites.len()
    }
}

/// What a [`GroupLogin`] does once its sites are open.
enum AfterLogin {
    /// Open a session on them.
    Open,
    /// Open a session on them and resume these transfers there.
    Resume(Resume),
    /// Delete these transfers' partial files, forget them, and disconnect.
    Discard(Vec<PendingJob>),
}

/// Results of background work, delivered back to the dialog.
#[derive(Debug)]
pub enum LoginCmd {
    /// A site's password was stored (`saved`) or removed in the keyring.
    PasswordChanged {
        /// The site.
        site_id: String,
        /// Whether the site now has a saved password.
        saved: bool,
        /// Error text if the keyring refused.
        result: Result<(), String>,
        /// The typed password, handed back when storing it failed: saving the site
        /// emptied the password field, and the password would otherwise be lost.
        unsaved: Option<SecretString>,
    },
    /// The keyring entry of a deleted site was removed.
    PasswordForgotten(Result<(), String>),
    /// A site's key passphrase was stored in the keyring (after it opened the key).
    PassphraseSaved {
        /// The site.
        site_id: String,
        /// Error text if the keyring refused.
        result: Result<(), String>,
    },
    /// An export finished, with a summary or an error.
    Exported(Result<ExportReport, String>),
    /// An import finished: the sites (with `password_saved` set where the keyring
    /// accepted the password) and how many passwords could not be stored.
    Imported(Result<ImportReport, String>),
    /// A login attempt finished.
    Connected(Result<(Site, Remote), ConnectError>),
    /// Unfinished transfers were given up: `keys` had their partial files deleted
    /// (`deleted` files in all); `failed` says which could not be, and why.
    Discarded {
        /// The records whose partial files are gone.
        keys: Vec<String>,
        /// How many partial files were deleted.
        deleted: usize,
        /// "title: reason" for each transfer that could not be cleaned up.
        failed: Vec<String>,
    },
}

/// State of the Login dialog.
pub struct LoginDialog {
    book: SiteBook,
    sites_path: PathBuf,
    /// Path of `~/.ssh/config` (or test override), if known.
    ssh_config_path: Option<PathBuf>,
    /// Concrete host entries loaded from `~/.ssh/config`.
    ssh_config_hosts: Vec<SshConfigHost>,
    selection: Selection,
    /// Whether the session fields can be changed.
    editing: bool,
    protocol: Protocol,
    port: u16,
    /// Files copied at the same time to or from the site.
    files_at_once: u8,
    /// Most connections one file copied in parts may use.
    parts_per_file: u8,
    /// The site's choice for checking copies.
    verify: SiteVerify,
    /// The Advanced section is open: by the user, or because the site changed a setting
    /// in it.
    advanced_open: bool,
    /// FTP settings (shown for FTP sites).
    ftp: FtpOptions,
    /// Whether Save stores the typed password in the keyring.
    save_password: bool,
    // Text buffers shared with the entries: the entries edit them directly, and the
    // dialog reads and fills them, so typing needs no message round trip.
    host: gtk::EntryBuffer,
    user: gtk::EntryBuffer,
    password: gtk::EntryBuffer,
    /// The site's alias (empty shows the address).
    alias: gtk::EntryBuffer,
    /// The site's description.
    description: gtk::TextBuffer,
    /// The private key file field (SFTP and SCP).
    key_file: gtk::EntryBuffer,
    /// Whether the site also tries the SSH agent's keys.
    use_agent: bool,
    /// A key passphrase typed for the login under way, and whether to save it once it
    /// has worked.
    pending_passphrase: Option<KeyPassphrase>,
    site_list: SiteList,
    /// Last result or progress note, shown at the bottom left.
    status: String,
    /// An export or import is running.
    busy: bool,
    /// Whether the dialog opens when the app starts (saved by the main window).
    show_at_startup: bool,
    /// The tab in front.
    tab: LoginTab,
    /// The site-to-site lists (left pane, right pane), and the site picked in each, by
    /// id: sites added or deleted on Direct move the others in the list.
    pair_lists: [SiteList; 2],
    pair_picks: [Option<String>; 2],
    /// A login from the Site to site or Unfinished tab under way.
    group_login: Option<GroupLogin>,
    /// The unfinished transfers' records (shared with the transfer panels), those the
    /// Unfinished tab lists, the ones ticked and the one whose details show (by key).
    pending: Rc<PendingStore>,
    unfinished: Vec<PendingJob>,
    unfinished_ticked: HashSet<String>,
    unfinished_picked: Option<String>,
    unfinished_list: gtk::ListBox,
    /// The tabs, to bring Direct forward each time the dialog opens.
    tabs: Option<gtk::Stack>,
}

impl LoginDialog {
    /// Reload concrete host entries from `~/.ssh/config`.
    ///
    /// When `notify` is true (manual reload), reports the result in the status line.
    fn reload_ssh_config(&mut self, notify: bool) {
        let Some(path) = &self.ssh_config_path else {
            self.ssh_config_hosts.clear();
            return;
        };
        match SshConfig::load(path) {
            Ok(config) => {
                for warning in config.warnings() {
                    tracing::warn!("ssh config: {warning}");
                }
                self.ssh_config_hosts = config.list_hosts();
                tracing::debug!(
                    "loaded {} SSH config hosts from {}",
                    self.ssh_config_hosts.len(),
                    path.display()
                );
                if notify {
                    self.status = tr!(
                        "login-ssh-config-reloaded",
                        count = self.ssh_config_hosts.len()
                    );
                }
            }
            Err(error) => {
                tracing::warn!("cannot read {}: {error}", path.display());
                self.ssh_config_hosts.clear();
                if notify {
                    self.status = tr!("login-ssh-config-load-failed", error = error.to_string());
                }
            }
        }
    }

    /// Whether `id` belongs to a saved site in `sites.json` (never a read-only
    /// `~/.ssh/config` entry).
    fn is_saved_site_id(&self, id: &str) -> bool {
        !ssh_config::is_ssh_config_site_id(id) && self.book.sites.iter().any(|site| site.id == id)
    }

    /// Find an `~/.ssh/config` entry matching a synthetic `ssh-config:<alias>` site id.
    fn find_ssh_host_by_site_id(&self, id: &str) -> Option<&SshConfigHost> {
        ssh_config::is_ssh_config_site_id(id)
            .then(|| {
                self.ssh_config_hosts
                    .iter()
                    .find(|host| host.site_id() == id)
            })
            .flatten()
    }

    /// Find a saved site or an `~/.ssh/config` host by its [`Site::id`].
    fn find_site_by_id(&self, id: &str) -> Option<Site> {
        if let Some(site) = self.book.sites.iter().find(|site| site.id == id) {
            return Some(site.clone());
        }
        self.find_ssh_host_by_site_id(id)
            .map(SshConfigHost::to_site)
    }

    /// The site a login under way is for: the current one of a pair, or the picked one
    /// (saved site or `~/.ssh/config` host).
    fn login_site(&self) -> Option<Site> {
        self.group_login.as_ref().map_or_else(
            || {
                self.selected_site()
                    .cloned()
                    .or_else(|| self.selected_ssh_host().map(SshConfigHost::to_site))
            },
            |pair| Some(pair.current().clone()),
        )
    }

    /// The two sites picked on the Site to site tab, if both are.
    fn pair_sites(&self) -> Option<[Site; 2]> {
        Some([self.pair_site(0)?, self.pair_site(1)?])
    }

    /// The selection of the site picked on a site-to-site list, if it still exists.
    fn pair_selection(&self, pane: usize) -> Selection {
        let Some(id) = self.pair_picks[pane].as_deref() else {
            return Selection::Nothing;
        };
        if let Some(index) = self.book.sites.iter().position(|site| site.id == id) {
            return Selection::Saved(index);
        }
        if let Some(host) = self.find_ssh_host_by_site_id(id) {
            return Selection::SshConfig(host.alias.clone());
        }
        Selection::Nothing
    }

    /// The site picked on a site-to-site list, if it still exists.
    fn pair_site(&self, pane: usize) -> Option<Site> {
        self.pair_picks[pane]
            .as_deref()
            .and_then(|id| self.find_site_by_id(id))
    }

    /// One line of the details under a site-to-site list, for the picked site: its
    /// protocol (and FTP encryption), address, user, and how it logs in. Blank until a
    /// site is picked.
    fn pair_detail(&self, pane: usize, detail: PairDetail) -> String {
        let Some(id) = self.pair_picks[pane].as_deref() else {
            return String::new();
        };
        if let Some(host) = self.find_ssh_host_by_site_id(id) {
            return match detail {
                PairDetail::Protocol => tr!("login-ssh-config-protocol"),
                PairDetail::Address => {
                    let address = format!("{}:{}", host.hostname, host.port);
                    match &host.proxy_jump {
                        Some(jump) => {
                            tr!(
                                "login-ssh-config-via",
                                address = address,
                                jump = jump.clone()
                            )
                        }
                        None => address,
                    }
                }
                PairDetail::User => host.effective_user().unwrap_or_default(),
                PairDetail::Login => ssh_config_login_ways(host),
            };
        }
        let Some(site) = self.book.sites.iter().find(|site| site.id == id) else {
            return String::new();
        };
        match detail {
            PairDetail::Protocol if site.protocol == Protocol::Ftp => {
                tr!(
                    "login-ftp-encryption",
                    encryption = site.ftp.encryption.label()
                )
            }
            PairDetail::Protocol => site.protocol.label().to_owned(),
            PairDetail::Address => format!("{}:{}", site.host, site.port),
            PairDetail::User => site.user.clone(),
            PairDetail::Login => {
                let key = site
                    .ssh
                    .key_file
                    .as_ref()
                    .filter(|_| site.protocol != Protocol::Ftp)
                    .map(|path| {
                        path.file_name().map_or_else(
                            || path.display().to_string(),
                            |name| name.to_string_lossy().into_owned(),
                        )
                    });
                let agent = site.protocol != Protocol::Ftp && site.ssh.use_agent;
                let mut ways = Vec::new();
                if let Some(key) = key {
                    ways.push(tr!("login-way-key", key = key));
                }
                if agent {
                    ways.push(tr!("login-way-agent"));
                }
                if site.password_saved {
                    ways.push(tr!("login-way-password"));
                }
                if ways.is_empty() {
                    tr!("login-way-none")
                } else {
                    ways.join(&tr!("login-way-then"))
                }
            }
        }
    }

    /// Reread the unfinished transfers (sessions may have finished or recorded some) and
    /// list them, keeping the ticks and the pick of those still there.
    fn refresh_unfinished(&mut self, sender: &ComponentSender<Self>) {
        let unfinished = self.pending.unclaimed();
        // Unchanged: keep the rows as they are (rebuilding them would lose a tick or
        // pick made just before, whose message is still on its way).
        if !self.unfinished.is_empty() && unfinished == self.unfinished {
            return;
        }
        self.unfinished = unfinished;
        let keys: HashSet<&String> = self.unfinished.iter().map(|pending| &pending.key).collect();
        self.unfinished_ticked.retain(|key| keys.contains(key));
        if self
            .unfinished_picked
            .as_ref()
            .is_some_and(|key| !keys.contains(key))
        {
            self.unfinished_picked = None;
        }
        // Row by row: relm4's `remove_all` takes the placeholder for a row and panics.
        while let Some(row) = self.unfinished_list.row_at_index(0) {
            self.unfinished_list.remove(&row);
        }
        for pending in &self.unfinished {
            let row = unfinished_row(
                pending,
                &self.unfinished_route(pending),
                self.unfinished_ticked.contains(&pending.key),
                sender,
            );
            self.unfinished_list.append(&row);
            if self.unfinished_picked.as_ref() == Some(&pending.key)
                && let Some(row) = self
                    .unfinished_list
                    .last_child()
                    .and_downcast::<gtk::ListBoxRow>()
            {
                self.unfinished_list.select_row(Some(&row));
            }
        }
        self.show_unfinished_count();
    }

    /// Title the Unfinished tab with how many there are, "Unfinished (2)", and highlight
    /// it while there are any.
    fn show_unfinished_count(&self) {
        let Some(page) = self
            .tabs
            .as_ref()
            .and_then(|tabs| Some(tabs.page(&tabs.child_by_name(UNFINISHED_TAB)?)))
        else {
            return;
        };
        page.set_title(&match self.unfinished.len() {
            0 => tr!("login-unfinished-tab"),
            count => tr!("login-unfinished-tab-count", count = count),
        });
        // The tab button gets the `needs-attention` class (see style.css).
        page.set_needs_attention(!self.unfinished.is_empty());
    }

    /// A site's name, or a note that it was deleted.
    fn site_name(&self, site_id: &str) -> String {
        self.find_site_by_id(site_id)
            .map_or_else(|| tr!("login-deleted-site"), |site| site.label())
    }

    /// Where an unfinished transfer runs: "site", or site to site "left ⇄ right".
    fn unfinished_route(&self, pending: &PendingJob) -> String {
        match &pending.left_site_id {
            Some(left) => format!(
                "{} \u{21c4} {}",
                self.site_name(left),
                self.site_name(&pending.site_id)
            ),
            None => self.site_name(&pending.site_id),
        }
    }

    /// The ticked transfers, oldest first.
    fn ticked_unfinished(&self) -> Vec<PendingJob> {
        self.unfinished
            .iter()
            .filter(|pending| self.unfinished_ticked.contains(&pending.key))
            .cloned()
            .collect()
    }

    /// The saved sites the ticked transfers need (site to site, the left pane's first),
    /// if they all need the same ones and those still exist.
    ///
    /// # Errors
    ///
    /// Why Resume and Discard cannot log in for them (empty when nothing is ticked)
    fn unfinished_sites(&self) -> Result<Vec<Site>, String> {
        let ticked = self.ticked_unfinished();
        let Some(first) = ticked.first() else {
            return Err(String::new());
        };
        if ticked.iter().any(|pending| {
            pending.site_id != first.site_id || pending.left_site_id != first.left_site_id
        }) {
            return Err(tr!("login-unfinished-one-site"));
        }
        first
            .left_site_id
            .iter()
            .chain([&first.site_id])
            .map(|id| {
                self.find_site_by_id(id)
                    .ok_or_else(|| tr!("login-unfinished-site-gone"))
            })
            .collect()
    }

    /// The details of the picked unfinished transfer: what it did, from where to where,
    /// and when it was saved. Blank until one is picked.
    fn unfinished_detail(&self, detail: UnfinishedDetail) -> String {
        let Some(pending) = self
            .unfinished_picked
            .as_ref()
            .and_then(|key| self.unfinished.iter().find(|pending| &pending.key == key))
        else {
            return String::new();
        };
        let job = &pending.job;
        // Which site each pane is: left is this computer or, site to site, a server.
        let pane_name = |pane: Side| match (pane, &pending.left_site_id) {
            (Side::Local, Some(left)) => self.site_name(left),
            (Side::Local, None) => tr!("this-computer"),
            (Side::Remote, _) => self.site_name(&pending.site_id),
        };
        let folders = job.pane_folders();
        let folder = |index: usize| {
            folders
                .get(index)
                .map(|(pane, dir)| {
                    tr!(
                        "login-unfinished-folder",
                        folder = dir.to_string(),
                        place = pane_name(*pane)
                    )
                })
                .unwrap_or_default()
        };
        match detail {
            UnfinishedDetail::What => {
                let kind = match job.kind {
                    JobKind::Copy => "copy",
                    JobKind::Move => "move",
                    JobKind::Delete => "delete",
                    // Never saved, so never listed here.
                    JobKind::Permissions => "permissions",
                };
                tr!(
                    "login-unfinished-what",
                    kind = kind,
                    subject = job.subject()
                )
            }
            UnfinishedDetail::From => folder(0),
            UnfinishedDetail::To => folder(1),
            UnfinishedDetail::Then if pending.when_done.is_empty() => {
                tr!("login-unfinished-then-none")
            }
            UnfinishedDetail::Then => pending.when_done.describe(),
            UnfinishedDetail::Saved => pending.saved_at.map_or_else(
                || tr!("login-unfinished-saved-unknown"),
                |seconds| format_modified(UNIX_EPOCH + Duration::from_secs(seconds)),
            ),
        }
    }

    /// Log in to the ticked transfers' site(s), then resume them there or delete their
    /// partial files. Ticked transfers whose site was deleted are just forgotten.
    fn act_on_unfinished(&mut self, resume: bool, sender: &ComponentSender<Self>) {
        if self.busy {
            return;
        }
        let ticked = self.ticked_unfinished();
        let sites = match self.unfinished_sites() {
            Ok(sites) => sites,
            Err(_) if !resume && !ticked.is_empty() && self.unfinished_orphaned(&ticked) => {
                let keys: Vec<String> = ticked.into_iter().map(|pending| pending.key).collect();
                tracing::info!("forgetting {} transfers of deleted sites", keys.len());
                self.pending.forget(&keys);
                self.status = tr!("login-forgotten");
                self.refresh_unfinished(sender);
                return;
            }
            Err(reason) => {
                self.status = reason;
                return;
            }
        };
        let then = if resume {
            AfterLogin::Resume(Resume {
                keys: ticked.iter().map(|pending| pending.key.clone()).collect(),
                folders: ticked
                    .first()
                    .map(|pending| pending.job.pane_folders())
                    .unwrap_or_default(),
            })
        } else {
            AfterLogin::Discard(ticked)
        };
        tracing::info!(
            "logging in to {} to {} unfinished transfers",
            sites
                .iter()
                .map(Site::display_name)
                .collect::<Vec<_>>()
                .join(" and "),
            if resume { "resume" } else { "discard" }
        );
        self.pending_passphrase = None;
        self.group_login = Some(GroupLogin {
            sites,
            opened: Vec::new(),
            then,
        });
        self.start_login(sender, None);
    }

    /// Whether every one of these transfers lost a site it needs (it was deleted).
    fn unfinished_orphaned(&self, jobs: &[PendingJob]) -> bool {
        let exists = |id: &String| self.find_site_by_id(id).is_some();
        jobs.iter().all(|pending| {
            !exists(&pending.site_id) || pending.left_site_id.as_ref().is_some_and(|id| !exists(id))
        })
    }

    /// Delete the partial files of given-up transfers in the background, over the
    /// connections just opened for it; they close once it is done.
    ///
    /// # Arguments
    ///
    /// * `jobs` - The transfers
    /// * `left`, `right` - Site to site the left pane's server, and the right pane's (or
    ///   the only) server
    /// * `sender` - Receives [`LoginCmd::Discarded`]
    fn discard_partials(
        &mut self,
        jobs: Vec<PendingJob>,
        left: Option<Remote>,
        right: Remote,
        sender: &ComponentSender<Self>,
    ) {
        self.busy = true;
        self.status = tr!("login-deleting-partials");
        sender.oneshot_command(async move {
            let (mut keys, mut deleted, mut failed) = (Vec::new(), 0, Vec::new());
            for pending in jobs {
                let title = pending.job.title();
                let (from, to) = pending.job.connections(left.as_ref(), &right);
                match transfer::discard_partials(pending.job, from, to).await {
                    Ok(count) => {
                        tracing::info!("{title}: {count} partial files deleted");
                        deleted += count;
                        keys.push(pending.key);
                    }
                    Err(error) => {
                        tracing::warn!("{title}: partial files not deleted: {error}");
                        failed.push(format!("{title}: {error}"));
                    }
                }
            }
            LoginCmd::Discarded {
                keys,
                deleted,
                failed,
            }
        });
    }

    /// Refill both site-to-site lists from the site book and `~/.ssh/config`, keeping
    /// their picks.
    fn fill_pair_lists(&self) {
        for (pane, list) in self.pair_lists.iter().enumerate() {
            list.fill(
                &self.book,
                &self.ssh_config_hosts,
                &self.pair_selection(pane),
            );
        }
    }

    /// The folder of what is picked: the picked folder, or the picked site's (`""` is
    /// the top level).
    fn picked_folder(&self) -> String {
        match &self.selection {
            Selection::Folder(path) => path.clone(),
            Selection::Saved(_) => self
                .selected_site()
                .map_or_else(String::new, |site| site.folder.clone()),
            Selection::Nothing | Selection::NewSite | Selection::SshConfig(_) => String::new(),
        }
    }

    /// The name a site is shown by when the Alias field is left blank: its address.
    fn default_site_name(&self) -> String {
        let host = self.host.text();
        if host.trim().is_empty() {
            return String::new();
        }
        address_label(
            self.user.text().trim(),
            host.trim(),
            self.port,
            self.default_port(),
        )
    }

    /// Grey hint text of the Alias field: the name used when it is left blank.
    fn alias_placeholder(&self) -> String {
        match self.default_site_name() {
            name if name.is_empty() => tr!("login-alias-optional"),
            name => name,
        }
    }
    /// The saved site currently picked, if any.
    fn selected_site(&self) -> Option<&Site> {
        match self.selection {
            Selection::Saved(index) => self.book.sites.get(index),
            Selection::Nothing
            | Selection::NewSite
            | Selection::Folder(_)
            | Selection::SshConfig(_) => None,
        }
    }

    /// The `~/.ssh/config` host currently picked, if any.
    fn selected_ssh_host(&self) -> Option<&SshConfigHost> {
        match &self.selection {
            Selection::SshConfig(alias) => self
                .ssh_config_hosts
                .iter()
                .find(|host| &host.alias == alias),
            Selection::Nothing
            | Selection::NewSite
            | Selection::Folder(_)
            | Selection::Saved(_) => None,
        }
    }

    /// Whether a read-only `~/.ssh/config` host is currently picked.
    fn is_ssh_config_selected(&self) -> bool {
        self.selected_ssh_host().is_some()
    }

    /// Whether either a saved site or an `~/.ssh/config` host is picked (Login and the
    /// one-time password field apply).
    fn selected_connectable(&self) -> bool {
        self.selected_site().is_some() || self.selected_ssh_host().is_some()
    }

    /// Source file path of the picked `~/.ssh/config` entry, shortened with `~/`.
    fn ssh_config_source(&self) -> String {
        self.selected_ssh_host()
            .and_then(|host| host.source.as_deref())
            .map_or_else(|| String::from("~/.ssh/config"), shorten_home_path)
    }

    /// Bottom-left read-only note when an `~/.ssh/config` entry is picked.
    fn ssh_config_readonly_status(&self) -> String {
        tr!(
            "login-ssh-config-readonly",
            source = self.ssh_config_source()
        )
    }

    /// Whether the picked `~/.ssh/config` entry uses `ProxyJump`.
    fn ssh_config_has_proxy_jump(&self) -> bool {
        self.selected_ssh_host()
            .is_some_and(|host| host.proxy_jump.is_some())
    }

    /// `ProxyJump` value of the picked `~/.ssh/config` entry.
    fn ssh_config_proxy_jump_text(&self) -> String {
        self.selected_ssh_host()
            .and_then(|host| host.proxy_jump.clone())
            .unwrap_or_default()
    }

    /// Whether the picked `~/.ssh/config` entry sets `HostKeyAlias`.
    fn ssh_config_has_host_key_alias(&self) -> bool {
        self.selected_ssh_host()
            .is_some_and(|host| host.host_key_alias.is_some())
    }

    /// `HostKeyAlias` value of the picked `~/.ssh/config` entry.
    fn ssh_config_host_key_alias_text(&self) -> String {
        self.selected_ssh_host()
            .and_then(|host| host.host_key_alias.clone())
            .unwrap_or_default()
    }

    /// Whether the picked `~/.ssh/config` entry has multiple `IdentityFile`s or
    /// `IdentitiesOnly yes`.
    fn ssh_config_has_extra_keys(&self) -> bool {
        self.selected_ssh_host()
            .is_some_and(|host| host.identities_only || host.identity_files.len() > 1)
    }

    /// Summary of extra `IdentityFile`s / `IdentitiesOnly` for the picked `~/.ssh/config`
    /// entry.
    fn ssh_config_extra_keys_text(&self) -> String {
        let Some(host) = self.selected_ssh_host() else {
            return String::new();
        };
        let keys = host
            .identity_files
            .iter()
            .map(|path| shorten_home_path(path))
            .collect::<Vec<_>>()
            .join(", ");
        match (host.identities_only, keys.is_empty()) {
            (true, true) => tr!("login-ssh-config-identities-only-none"),
            (true, false) => tr!("login-ssh-config-identities-only", keys = keys),
            (false, false) => keys,
            (false, true) => String::new(),
        }
    }

    /// Whether the picked `~/.ssh/config` entry uses unsupported `ProxyCommand`.
    fn ssh_config_has_proxy_command(&self) -> bool {
        self.selected_ssh_host()
            .is_some_and(|host| host.proxy_command.is_some())
    }

    /// Whether the picked site has a password in the keyring.
    fn password_saved(&self) -> bool {
        self.selected_site().is_some_and(|site| site.password_saved)
    }

    /// Show the picked site's or `~/.ssh/config` host's details (blank for nothing or
    /// "New Site"), always clearing the typed password. Editing starts only for "New
    /// Site".
    fn load_form(&mut self) {
        if let Some(host) = self.selected_ssh_host().cloned() {
            self.protocol = Protocol::Sftp;
            self.ftp = FtpOptions::default();
            self.port = host.port;
            self.files_at_once = DEFAULT_FILES_AT_ONCE;
            self.parts_per_file = DEFAULT_PARTS_PER_FILE;
            self.verify = SiteVerify::default();
            self.advanced_open = false;
            self.host.set_text(&host.hostname);
            self.user
                .set_text(host.effective_user().as_deref().unwrap_or(""));
            self.alias.set_text(&host.alias);
            self.description.set_text("");
            self.password.set_text("");
            self.key_file.set_text(
                host.identity_files
                    .first()
                    .map_or_else(String::new, |path| shorten_home_path(path)),
            );
            self.use_agent = true;
            self.pending_passphrase = None;
            self.save_password = false;
            self.editing = false;
            return;
        }
        let site = self.selected_site().cloned();
        self.protocol = site
            .as_ref()
            .map_or(Protocol::default(), |site| site.protocol);
        self.ftp = site
            .as_ref()
            .map_or_else(FtpOptions::default, |site| site.ftp);
        self.port = site
            .as_ref()
            .map_or_else(|| self.default_port(), |site| site.port);
        self.files_at_once = site
            .as_ref()
            .map_or(DEFAULT_FILES_AT_ONCE, |site| site.files_at_once);
        self.parts_per_file = site
            .as_ref()
            .map_or(DEFAULT_PARTS_PER_FILE, |site| site.parts_per_file);
        self.verify = site
            .as_ref()
            .map_or_else(SiteVerify::default, |site| site.verify);
        self.advanced_open = self.files_at_once != DEFAULT_FILES_AT_ONCE
            || self.parts_per_file != DEFAULT_PARTS_PER_FILE
            || self.verify != SiteVerify::default();
        self.host
            .set_text(site.as_ref().map_or("", |site| site.host.as_str()));
        self.user
            .set_text(site.as_ref().map_or("", |site| site.user.as_str()));
        self.alias
            .set_text(site.as_ref().map_or("", |site| site.alias.as_str()));
        self.description
            .set_text(site.as_ref().map_or("", |site| site.description.as_str()));
        self.password.set_text("");
        let ssh = site
            .as_ref()
            .map_or_else(SshAuth::default, |site| site.ssh.clone());
        self.key_file.set_text(
            ssh.key_file
                .as_deref()
                .map_or_else(String::new, |path| path.display().to_string()),
        );
        self.use_agent = ssh.use_agent;
        self.pending_passphrase = None;
        // New sites offer to save the password; saved ones keep their current choice.
        self.save_password = site.as_ref().is_none_or(|site| site.password_saved);
        self.editing = self.selection == Selection::NewSite;
    }

    /// The usual port for the protocol (and FTP encryption) in the form.
    fn default_port(&self) -> u16 {
        default_port(self.protocol, self.ftp.encryption)
    }

    /// Pick `selection`, refresh the list highlight and the fields.
    ///
    /// # Arguments
    ///
    /// * `selection` - What to pick
    fn select(&mut self, selection: Selection) {
        self.selection = selection;
        self.site_list
            .fill(&self.book, &self.ssh_config_hosts, &self.selection);
        self.load_form();
    }

    /// Whether the form holds enough to save a site (a host name is required).
    fn can_save(&self) -> bool {
        !self.host.text().trim().is_empty()
    }

    /// Whether Login applies: on the Direct tab, a saved site or `~/.ssh/config` host is
    /// picked and nothing else is going on; site to site, both sites are picked and
    /// nothing is going on.
    fn can_login(&self) -> bool {
        match self.tab {
            LoginTab::Direct => self.connectable_idle(),
            LoginTab::SiteToSite => !self.busy && self.pair_sites().is_some(),
            // Its own Resume and Discard buttons log in.
            LoginTab::Unfinished => false,
        }
    }

    /// Start connecting to the picked site in the background, with the typed password
    /// or else the one saved in the keyring.
    ///
    /// # Arguments
    ///
    /// * `sender` - Used to run the connection attempt
    /// * `approved_key` - A host key the user has just agreed to trust
    fn start_login(&mut self, sender: &ComponentSender<Self>, approved_key: Option<HostKey>) {
        if self.busy || (self.group_login.is_none() && !self.can_login()) {
            return;
        }
        let Some(site) = self.login_site() else {
            return;
        };
        // Site to site uses saved passwords and keys only (the password field belongs to
        // the Direct tab).
        let typed = (self.group_login.is_none() && !self.password.text().is_empty())
            .then(|| SecretString::from(self.password.text().as_str()));
        let passphrase = self
            .pending_passphrase
            .as_ref()
            .map(|pending| pending.passphrase.clone());
        self.busy = true;
        self.status = tr!("login-connecting", name = site.label());
        sender.oneshot_command(async move {
            // The server's own questions (a two-factor code) are asked in a dialog,
            // now and whenever the connection is lost and logged in to again.
            let prompter = Some(crate::challenge_dialog::prompter());
            let result = session::login(&site, typed, passphrase, approved_key, prompter).await;
            LoginCmd::Connected(result.map(|remote| (site, remote)))
        });
    }

    /// Whether a saved site or `~/.ssh/config` host is picked and nothing else is going
    /// on (Login applies).
    fn connectable_idle(&self) -> bool {
        self.selected_connectable() && !self.editing && !self.busy
    }

    /// Whether a saved site is picked and not being edited (Edit / Delete apply).
    fn saved_site_idle(&self) -> bool {
        matches!(self.selection, Selection::Saved(_)) && !self.editing && !self.busy
    }

    /// Whether a saved site or a folder is picked and nothing else is going on (Edit /
    /// Delete apply).
    fn picked_idle(&self) -> bool {
        matches!(self.selection, Selection::Saved(_) | Selection::Folder(_))
            && !self.editing
            && !self.busy
    }

    /// Grey hint text for the password field, reflecting whether one is saved.
    fn password_placeholder(&self) -> String {
        match (self.editing, self.password_saved()) {
            (true, true) => tr!("login-password-replace"),
            (true, false) => String::new(),
            (false, true) => tr!("login-password-dots"),
            (false, false) => tr!("login-password-not-saved"),
        }
    }

    /// Text of the indicator under the form.
    fn password_status(&self) -> String {
        if self.password_saved() {
            tr!("login-password-saved")
        } else {
            tr!("login-password-none")
        }
    }

    /// Store the form as a new or updated site, write all sites to disk, and update its
    /// keyring entry in the background.
    ///
    /// # Arguments
    ///
    /// * `sender` - Used to run the keyring update
    fn save(&mut self, sender: &ComponentSender<Self>) {
        if !self.editing || !self.can_save() {
            return;
        }
        let existing = self.selected_site().cloned();
        let key_file = key_file_path(&self.key_file.text());
        // A saved passphrase belongs to the key it opened: it goes when the key changes.
        let old_passphrase = existing
            .as_ref()
            .filter(|site| site.ssh.passphrase_saved && site.ssh.key_file != key_file)
            .map(|site| session::passphrase_entry(&site.id));
        let site = Site {
            id: existing
                .as_ref()
                .map_or_else(new_site_id, |site| site.id.clone()),
            protocol: self.protocol,
            host: self.host.text().trim().to_owned(),
            port: self.port,
            user: self.user.text().trim().to_owned(),
            password_saved: existing.as_ref().is_some_and(|site| site.password_saved),
            ftp: self.ftp,
            ssh: SshAuth {
                passphrase_saved: old_passphrase.is_none()
                    && existing
                        .as_ref()
                        .is_some_and(|site| site.ssh.passphrase_saved),
                key_file,
                use_agent: self.use_agent,
            },
            files_at_once: self.files_at_once,
            parts_per_file: self.parts_per_file,
            alias: self.alias.text().trim().to_owned(),
            description: {
                let (start, end) = self.description.bounds();
                self.description
                    .text(&start, &end, false)
                    .trim_end()
                    .to_owned()
            },
            // New sites start at the top of the list; they are dragged into folders.
            folder: existing
                .as_ref()
                .map_or_else(String::new, |site| site.folder.clone()),
            verify: self.verify,
        };
        if let Some(entry) = old_passphrase {
            sender.oneshot_command(async move {
                LoginCmd::PasswordForgotten(
                    secrets::delete_password(&entry)
                        .await
                        .map_err(|error| error.to_string()),
                )
            });
        }
        // Capture the typed password and the "Save password" choice now: `select` below
        // reloads the form for the saved site, which clears the field and resets the box.
        let typed = (!self.password.text().is_empty())
            .then(|| SecretString::from(self.password.text().as_str()));
        let keyring_action =
            KeyringAction::decide(self.save_password, typed.is_some(), site.password_saved);
        let name = site.display_name();
        let (site_id, label) = (site.id.clone(), session::keyring_label(&site));

        let index = match self.selection {
            Selection::Saved(index) if index < self.book.sites.len() => {
                self.book.sites[index] = site;
                index
            }
            Selection::Saved(_)
            | Selection::Nothing
            | Selection::NewSite
            | Selection::Folder(_)
            | Selection::SshConfig(_) => {
                self.book.sites.push(site);
                self.book.sites.len() - 1
            }
        };
        self.write_sites(&format!("saved site {name}"));
        self.select(Selection::Saved(index));

        match (keyring_action, typed) {
            (KeyringAction::Store, Some(password)) => {
                self.status = tr!("login-password-saving");
                sender.oneshot_command(async move {
                    let result = secrets::store_password(&site_id, &label, &password).await;
                    LoginCmd::PasswordChanged {
                        site_id,
                        saved: true,
                        unsaved: result.is_err().then_some(password),
                        result: result.map_err(|error| error.to_string()),
                    }
                });
            }
            (KeyringAction::Remove, _) => {
                sender.oneshot_command(async move {
                    let result = secrets::delete_password(&site_id).await;
                    LoginCmd::PasswordChanged {
                        site_id,
                        saved: false,
                        result: result.map_err(|error| error.to_string()),
                        unsaved: None,
                    }
                });
            }
            (KeyringAction::Store, None) | (KeyringAction::Keep, _) => {}
        }
    }

    /// Remove the picked saved site, its keyring entry, and write all sites to disk.
    ///
    /// # Arguments
    ///
    /// * `sender` - Used to remove the keyring entry
    fn delete(&mut self, sender: &ComponentSender<Self>) {
        if let Selection::Folder(path) = &self.selection {
            let path = path.clone();
            self.book.delete_folder(&path);
            self.write_sites(&format!("deleted site folder {path}"));
            self.status.clear();
            self.select(Selection::Nothing);
            return;
        }
        let Selection::Saved(index) = self.selection else {
            return;
        };
        if index >= self.book.sites.len() || self.editing {
            return;
        }
        let site = self.book.sites.remove(index);
        self.write_sites(&format!("deleted site {}", site.display_name()));
        // Its saved folder listings hold the server's file names: delete them too.
        shuttlescp_core::listing_cache::forget_site(&site.id);
        if site.ssh.passphrase_saved {
            let entry = session::passphrase_entry(&site.id);
            sender.oneshot_command(async move {
                LoginCmd::PasswordForgotten(
                    secrets::delete_password(&entry)
                        .await
                        .map_err(|error| error.to_string()),
                )
            });
        }
        if site.password_saved {
            sender.oneshot_command(async move {
                LoginCmd::PasswordForgotten(
                    secrets::delete_password(&site.id)
                        .await
                        .map_err(|error| error.to_string()),
                )
            });
        }
        self.status.clear();
        self.select(Selection::Nothing);
    }

    /// Make a folder named `name` in the picked folder, or in the picked site's.
    fn new_folder(&mut self, name: &str) {
        let path = join_folder(&self.picked_folder(), name.trim());
        if self.book.all_folders().contains(&path) {
            self.status = tr!("login-folder-exists", folder = path);
            return;
        }
        self.book.add_folder(&path);
        self.write_sites(&format!("made site folder {path}"));
        self.status.clear();
        self.select(Selection::Folder(path));
    }

    /// Move or rename a folder, keeping it picked if it was.
    ///
    /// # Arguments
    ///
    /// * `from` - The folder's path now
    /// * `to` - Its new path
    fn move_folder(&mut self, from: &str, to: &str) {
        match self.book.move_folder(from, to) {
            Ok(()) if from == to => {}
            Ok(()) => {
                self.write_sites(&format!("moved site folder {from} to {to}"));
                self.status.clear();
                let picked = match &self.selection {
                    Selection::Folder(path) if path == from => Selection::Folder(to.to_owned()),
                    other => other.clone(),
                };
                self.select(picked);
            }
            Err(error) => {
                self.status = tr!(
                    "login-folder-move-failed",
                    folder = from.to_owned(),
                    error = error.to_string()
                );
            }
        }
    }

    /// Put a dragged site or folder in `folder` (`""` is the top of the list).
    fn drop_into(&mut self, dragged: Dragged, folder: &str) {
        if self.editing || self.busy {
            return;
        }
        match dragged {
            Dragged::Site(id) => {
                let Some(site) = self.book.sites.iter_mut().find(|site| site.id == id) else {
                    return;
                };
                if site.folder == folder {
                    return;
                }
                site.folder = folder.to_owned();
                let name = site.label();
                self.write_sites(&format!("moved site {name} to folder \"{folder}\""));
                self.status.clear();
                self.select(self.selection.clone());
            }
            Dragged::Folder(path) => {
                let to = join_folder(folder, folder_name(&path));
                self.move_folder(&path, &to);
            }
        }
    }

    /// Persist the site book, logging `done` on success.
    ///
    /// # Arguments
    ///
    /// * `done` - What was changed, for the log
    fn write_sites(&mut self, done: &str) {
        match self.book.save(&self.sites_path) {
            Ok(()) => tracing::info!("{done}"),
            Err(error) => {
                tracing::error!("cannot save sites: {error}");
                self.status = tr!("login-save-failed", error = error.to_string());
            }
        }
    }

    /// Open a file dialog for the private key file, starting in `~/.ssh`.
    ///
    /// # Arguments
    ///
    /// * `root` - The dialog window
    /// * `sender` - Receives the chosen file
    fn choose_key_file(root: &gtk::Window, sender: &ComponentSender<Self>) {
        let dialog = gtk::FileDialog::builder()
            .title(tr!("login-key-chooser-title"))
            .accept_label(tr!("login-key-chooser-choose"))
            .modal(true)
            .build();
        if let Some(ssh) = std::env::home_dir().map(|home| home.join(".ssh"))
            && ssh.is_dir()
        {
            dialog.set_initial_folder(Some(&gtk::gio::File::for_path(ssh)));
        }
        let sender = sender.clone();
        // The dialog keeps itself alive until it calls back: with the file, or with an
        // error when the user cancels.
        dialog.open(Some(root), gtk::gio::Cancellable::NONE, move |result| {
            let path = result.ok().and_then(|file| file.path());
            sender.input(path.map_or(LoginMsg::Abandoned, LoginMsg::KeyFileChosen));
        });
    }

    /// Open a file dialog over the dialog: a save dialog to export sites, an open
    /// dialog to import them.
    ///
    /// # Arguments
    ///
    /// * `root` - The dialog window
    /// * `exporting` - Save dialog for export, open dialog for import
    /// * `sender` - Receives the chosen file
    fn choose_file(root: &gtk::Window, exporting: bool, sender: &ComponentSender<Self>) {
        let filter = gtk::FileFilter::new();
        filter.set_name(Some(&tr!("login-chooser-filter")));
        filter.add_pattern("*.json");
        let filters = gtk::gio::ListStore::new::<gtk::FileFilter>();
        filters.append(&filter);
        let dialog = gtk::FileDialog::builder()
            .title(if exporting {
                tr!("passphrase-export-title")
            } else {
                tr!("passphrase-import-title")
            })
            .accept_label(if exporting {
                tr!("login-chooser-export")
            } else {
                tr!("login-chooser-import")
            })
            .modal(true)
            .filters(&filters)
            .default_filter(&filter)
            .build();
        let sender = sender.clone();
        // With the file, or with an error when the user cancels.
        let answer = move |result: Result<gtk::gio::File, gtk::glib::Error>| {
            sender.input(match result.ok().and_then(|file| file.path()) {
                Some(path) if exporting => LoginMsg::ExportTo(path),
                Some(path) => LoginMsg::ImportFrom(path),
                None => LoginMsg::Abandoned,
            });
        };
        if exporting {
            dialog.set_initial_name(Some(EXPORT_FILE_NAME));
            dialog.save(Some(root), gtk::gio::Cancellable::NONE, answer);
        } else {
            dialog.open(Some(root), gtk::gio::Cancellable::NONE, answer);
        }
    }
}

#[relm4::component(pub)]
impl Component for LoginDialog {
    type Init = LoginInit;
    type Input = LoginMsg;
    type Output = LoginOutput;
    type CommandOutput = LoginCmd;

    view! {
        gtk::Window {
            set_title: Some(&tr!("login-title")),
            set_modal: true,
            // Closing only hides the dialog, so it can be shown again from the menu.
            set_hide_on_close: true,
            set_default_size: (760, 620),

            gtk::Box {
                set_orientation: gtk::Orientation::Vertical,
                set_spacing: 12,
                set_margin_all: 12,

                // The two ways to connect, as tabs: Direct (this computer and a server)
                // and Site to site (two servers).
                #[name = "tab_switcher"]
                gtk::StackSwitcher {
                    add_css_class: "login-tabs",
                    set_halign: gtk::Align::Start,
                    #[watch]
                    set_sensitive: !model.busy && !model.editing,
                },
                // Each tab's page sits in one outlined area under the tab buttons, so the
                // buttons and what they show read as one group (see style.css).
                #[name = "tabs"]
                gtk::Stack {
                    set_vexpand: true,
                    add_css_class: "login-tabs-page",
                    set_transition_type: gtk::StackTransitionType::None,

                        add_child = &gtk::Box {
                            set_orientation: gtk::Orientation::Horizontal,
                            set_spacing: 14,
                            set_vexpand: true,

                            // Left: saved sites, with the buttons that act on the picked one.
                            gtk::Box {
                                set_orientation: gtk::Orientation::Vertical,
                                set_spacing: 4,

                                gtk::ScrolledWindow {
                                    set_width_request: 230,
                                    set_vexpand: true,
                                    set_hscrollbar_policy: gtk::PolicyType::Never,
                                    add_css_class: "frame",
                                    // Finish with Save or Cancel before picking another entry.
                                    #[watch]
                                    set_sensitive: !model.editing && !model.busy,

                                    #[local_ref]
                                    site_list_box -> gtk::ListBox {},
                                },
                                gtk::Box {
                                    set_orientation: gtk::Orientation::Horizontal,
                                    set_spacing: 4,

                                    gtk::Button {
                                        set_icon_name: "folder-new-symbolic",
                                        set_tooltip_text: Some(
                                            &tr!("login-new-folder-tooltip"),
                                        ),
                                        #[watch]
                                        set_sensitive: !model.editing && !model.busy,
                                        connect_clicked => LoginMsg::NewFolder,
                                    },
                                    gtk::Box {
                                        set_orientation: gtk::Orientation::Horizontal,
                                        set_spacing: 4,
                                        set_homogeneous: true,
                                        set_hexpand: true,

                                        gtk::Button {
                                            #[watch]
                                            set_label: &if matches!(model.selection, Selection::Folder(_)) {
                                                tr!("login-rename")
                                            } else {
                                                tr!("login-edit")
                                            },
                                            #[watch]
                                            set_sensitive: model.picked_idle(),
                                            connect_clicked => LoginMsg::Edit,
                                        },
                                        gtk::Button {
                                            set_label: &tr!("delete-title"),
                                            add_css_class: "destructive-action",
                                            #[watch]
                                            set_sensitive: model.picked_idle(),
                                            connect_clicked => LoginMsg::Delete,
                                        },
                                    },
                                },
                            },

                            // Right: the session details and their Save / Cancel buttons, grouped
                            // in a dashed outline (drawn by the "session-group" style). It fills
                            // the height of the site list column so the two sides line up, with
                            // Save / Cancel level with Edit / Delete.
                            gtk::Box {
                                set_orientation: gtk::Orientation::Vertical,
                                set_spacing: 8,
                                set_hexpand: true,
                                add_css_class: "session-group",

                                gtk::Label {
                                    set_label: &tr!("login-session"),
                                    set_xalign: 0.0,
                                    add_css_class: "heading",
                                },

                                // The site's alias, shown in the site list with its address.
                                gtk::Box {
                                    set_orientation: gtk::Orientation::Vertical,
                                    set_spacing: 2,

                                    gtk::Label {
                                        set_label: &tr!("login-alias"),
                                        set_xalign: 0.0,
                                    },
                                    gtk::Entry::with_buffer(&model.alias) {
                                        set_tooltip_text: Some(
                                            &tr!("login-alias-tooltip"),
                                        ),
                                        #[watch]
                                        set_sensitive: model.editing,
                                        #[watch]
                                        set_placeholder_text: Some(&model.alias_placeholder()),
                                    },
                                },

                                // File protocol.
                                gtk::Box {
                                    set_orientation: gtk::Orientation::Vertical,
                                    set_spacing: 2,

                                    gtk::Label {
                                        set_label: &tr!("login-protocol"),
                                        set_xalign: 0.0,
                                    },
                                    gtk::Box {
                                        set_orientation: gtk::Orientation::Horizontal,
                                        set_spacing: 8,

                                        gtk::DropDown::from_strings(&protocol_labels) {
                                            set_halign: gtk::Align::Start,
                                            // Read-only until "New Site" or Edit.
                                            #[watch]
                                            set_sensitive: model.editing,
                                            #[watch]
                                            set_selected: model.protocol.index(),
                                            connect_selected_notify[sender] => move |dropdown| {
                                                sender.input(LoginMsg::ProtocolSelected(dropdown.selected()));
                                            },
                                        },
                                        // FTP only: encryption and passive mode.
                                        gtk::DropDown::from_strings(&encryption_labels) {
                                            set_tooltip_text: Some(&tr!("login-encryption-tooltip")),
                                            #[watch]
                                            set_visible: model.protocol == Protocol::Ftp,
                                            #[watch]
                                            set_sensitive: model.editing,
                                            #[watch]
                                            set_selected: model.ftp.encryption.index(),
                                            connect_selected_notify[sender] => move |dropdown| {
                                                sender.input(LoginMsg::EncryptionSelected(dropdown.selected()));
                                            },
                                        },
                                        gtk::CheckButton::with_label(&tr!("login-passive")) {
                                            set_tooltip_text: Some(
                                                &tr!("login-passive-tooltip"),
                                            ),
                                            #[watch]
                                            set_visible: model.protocol == Protocol::Ftp,
                                            #[watch]
                                            set_sensitive: model.editing,
                                            #[watch]
                                            set_active: model.ftp.passive,
                                            connect_toggled[sender] => move |check| {
                                                sender.input(LoginMsg::PassiveToggled(check.is_active()));
                                            },
                                        },
                                    },
                                },

                                // Host name (wide) and port number (short).
                                gtk::Box {
                                    set_orientation: gtk::Orientation::Horizontal,
                                    set_spacing: 12,

                                    gtk::Box {
                                        set_orientation: gtk::Orientation::Vertical,
                                        set_spacing: 2,
                                        set_hexpand: true,

                                        gtk::Label {
                                            set_label: &tr!("login-host"),
                                            set_xalign: 0.0,
                                        },
                                        gtk::Entry::with_buffer(&model.host) {
                                            #[watch]
                                            set_sensitive: model.editing,
                                            connect_changed => LoginMsg::FormEdited,
                                        },
                                    },
                                    gtk::Box {
                                        set_orientation: gtk::Orientation::Vertical,
                                        set_spacing: 2,

                                        gtk::Label {
                                            set_label: &tr!("login-port"),
                                            set_xalign: 0.0,
                                        },
                                        gtk::SpinButton::with_range(1.0, 65535.0, 1.0) {
                                            set_digits: 0,
                                            // Room for five digits ("65535") and no more.
                                            set_width_chars: 5,
                                            add_css_class: "port",
                                            #[watch]
                                            set_sensitive: model.editing,
                                            #[watch]
                                            set_value: f64::from(model.port),
                                            connect_value_changed[sender] => move |spin| {
                                                sender.input(LoginMsg::PortChanged(spin.value_as_int()));
                                            },
                                            // A typed number only becomes the value on Enter
                                            // or leaving the field: taken as typed, so Save
                                            // right after typing keeps it.
                                            connect_changed[sender] => move |spin| {
                                                if let Some(value) = typed_number(spin) {
                                                    sender.input(LoginMsg::PortChanged(value));
                                                }
                                            },
                                        },
                                    },
                                },

                                // User name and password, side by side at equal widths.
                                gtk::Box {
                                    set_orientation: gtk::Orientation::Horizontal,
                                    set_spacing: 12,
                                    set_homogeneous: true,

                                    gtk::Box {
                                        set_orientation: gtk::Orientation::Vertical,
                                        set_spacing: 2,

                                        gtk::Label {
                                            set_label: &tr!("login-user"),
                                            set_xalign: 0.0,
                                        },
                                        gtk::Entry::with_buffer(&model.user) {
                                            #[watch]
                                            set_sensitive: model.editing,
                                            // The Alias field's hint shows the user name.
                                            connect_changed => LoginMsg::FormEdited,
                                        },
                                    },
                                    gtk::Box {
                                        set_orientation: gtk::Orientation::Vertical,
                                        set_spacing: 2,

                                        gtk::Label {
                                            set_label: &tr!("login-password"),
                                            set_xalign: 0.0,
                                        },
                                        gtk::Entry::with_buffer(&model.password) {
                                            set_visibility: false,
                                            set_input_purpose: gtk::InputPurpose::Password,
                                            // Usable for a picked saved site or SSH config host
                                            // too, to log in with a password that is not saved.
                                            #[watch]
                                            set_sensitive: model.editing || model.selected_connectable(),
                                            #[watch]
                                            set_placeholder_text: Some(&model.password_placeholder()),
                                            // Enter in the password field logs in.
                                            connect_activate => LoginMsg::Login,
                                            set_secondary_icon_name: Some(SHOW_PASSWORD_ICON),
                                            set_secondary_icon_tooltip_text: Some(&tr!("login-show-password")),
                                            connect_icon_press => move |entry, _| {
                                                // Spelled out because `Widget` also has an `is_visible`.
                                                let show = !EntryExt::is_visible(entry);
                                                entry.set_visibility(show);
                                                entry.set_secondary_icon_name(Some(if show {
                                                    HIDE_PASSWORD_ICON
                                                } else {
                                                    SHOW_PASSWORD_ICON
                                                }));
                                            },
                                        },
                                        gtk::CheckButton {
                                            set_label: Some(&tr!("login-save-password")),
                                            #[watch]
                                            set_sensitive: model.editing,
                                            set_tooltip_text: Some(
                                                &tr!("login-save-password-tooltip")
                                            ),
                                            #[watch]
                                            set_active: model.save_password,
                                            connect_toggled[sender] => move |check| {
                                                sender.input(LoginMsg::SavePasswordToggled(check.is_active()));
                                            },
                                        },
                                    },
                                },

                                // SSH keys (SFTP and SCP): a private key file, tried first, and the
                                // keys of the desktop's SSH agent; the password comes after them.
                                gtk::Box {
                                    set_orientation: gtk::Orientation::Vertical,
                                    set_spacing: 2,
                                    #[watch]
                                    set_visible: model.protocol != Protocol::Ftp,

                                    gtk::Label {
                                        set_label: &tr!("login-key-file"),
                                        set_xalign: 0.0,
                                    },
                                    gtk::Box {
                                        set_orientation: gtk::Orientation::Horizontal,
                                        set_spacing: 8,

                                        gtk::Entry::with_buffer(&model.key_file) {
                                            set_hexpand: true,
                                            set_placeholder_text: Some(&tr!("login-key-file-placeholder")),
                                            #[watch]
                                            set_sensitive: model.editing,
                                            connect_changed => LoginMsg::FormEdited,
                                        },
                                        gtk::Button {
                                            set_label: &tr!("login-browse"),
                                            set_tooltip_text: Some(&tr!("login-browse-tooltip")),
                                            #[watch]
                                            set_sensitive: model.editing,
                                            connect_clicked => LoginMsg::BrowseKeyFile,
                                        },
                                        gtk::CheckButton {
                                            set_label: Some(&tr!("login-use-agent")),
                                            set_tooltip_text: Some(
                                                &tr!("login-use-agent-tooltip")
                                            ),
                                            #[watch]
                                            set_sensitive: model.editing,
                                            #[watch]
                                            set_active: model.use_agent,
                                            connect_toggled[sender] => move |check| {
                                                sender.input(LoginMsg::UseAgentToggled(check.is_active()));
                                            },
                                        },
                                    },
                                },

                                // Notes about the site, a few lines high (hidden for
                                // read-only SSH config entries, which show their config
                                // metadata below instead).
                                gtk::Box {
                                    set_orientation: gtk::Orientation::Vertical,
                                    set_spacing: 2,
                                    #[watch]
                                    set_visible: !model.is_ssh_config_selected(),

                                    gtk::Label {
                                        set_label: &tr!("login-description"),
                                        set_xalign: 0.0,
                                    },
                                    gtk::ScrolledWindow {
                                        set_min_content_height: 52,
                                        set_hscrollbar_policy: gtk::PolicyType::Never,
                                        add_css_class: "frame",
                                        add_css_class: "site-description",

                                        gtk::TextView::with_buffer(&model.description) {
                                            set_wrap_mode: gtk::WrapMode::WordChar,
                                            // Tab moves on to the next field.
                                            set_accepts_tab: false,
                                            set_top_margin: 3,
                                            set_bottom_margin: 3,
                                            set_left_margin: 5,
                                            set_right_margin: 5,
                                            #[watch]
                                            set_sensitive: model.editing,
                                        },
                                    },
                                },

                                // Read-only SSH config details (source file, ProxyJump,
                                // HostKeyAlias, extra keys / IdentitiesOnly, and
                                // ProxyCommand hint), shown when an entry read from
                                // `~/.ssh/config` is picked.
                                gtk::Box {
                                    set_orientation: gtk::Orientation::Vertical,
                                    set_spacing: 3,
                                    add_css_class: "ssh-config-details",
                                    #[watch]
                                    set_visible: model.is_ssh_config_selected(),

                                    gtk::Box {
                                        set_orientation: gtk::Orientation::Horizontal,
                                        set_spacing: 8,

                                        gtk::Label {
                                            set_label: &tr!("login-ssh-config-detail-source"),
                                            set_xalign: 0.0,
                                            add_css_class: "dim-label",
                                        },
                                        gtk::Label {
                                            set_xalign: 0.0,
                                            set_hexpand: true,
                                            set_ellipsize: gtk::pango::EllipsizeMode::Middle,
                                            #[watch]
                                            set_label: &model.ssh_config_source(),
                                            #[watch]
                                            set_tooltip_text: Some(&model.ssh_config_source()),
                                        },
                                    },
                                    gtk::Box {
                                        set_orientation: gtk::Orientation::Horizontal,
                                        set_spacing: 8,
                                        #[watch]
                                        set_visible: model.ssh_config_has_proxy_jump(),

                                        gtk::Label {
                                            set_label: &tr!("login-ssh-config-detail-jump"),
                                            set_xalign: 0.0,
                                            add_css_class: "dim-label",
                                        },
                                        gtk::Label {
                                            set_xalign: 0.0,
                                            set_hexpand: true,
                                            set_ellipsize: gtk::pango::EllipsizeMode::End,
                                            #[watch]
                                            set_label: &model.ssh_config_proxy_jump_text(),
                                            #[watch]
                                            set_tooltip_text: Some(&model.ssh_config_proxy_jump_text()),
                                        },
                                    },
                                    gtk::Box {
                                        set_orientation: gtk::Orientation::Horizontal,
                                        set_spacing: 8,
                                        #[watch]
                                        set_visible: model.ssh_config_has_host_key_alias(),

                                        gtk::Label {
                                            set_label: &tr!("login-ssh-config-detail-host-key-alias"),
                                            set_xalign: 0.0,
                                            add_css_class: "dim-label",
                                        },
                                        gtk::Label {
                                            set_xalign: 0.0,
                                            set_hexpand: true,
                                            set_ellipsize: gtk::pango::EllipsizeMode::End,
                                            #[watch]
                                            set_label: &model.ssh_config_host_key_alias_text(),
                                            #[watch]
                                            set_tooltip_text: Some(
                                                &model.ssh_config_host_key_alias_text(),
                                            ),
                                        },
                                    },
                                    gtk::Box {
                                        set_orientation: gtk::Orientation::Horizontal,
                                        set_spacing: 8,
                                        #[watch]
                                        set_visible: model.ssh_config_has_extra_keys(),

                                        gtk::Label {
                                            set_label: &tr!("login-ssh-config-detail-keys"),
                                            set_xalign: 0.0,
                                            add_css_class: "dim-label",
                                        },
                                        gtk::Label {
                                            set_xalign: 0.0,
                                            set_hexpand: true,
                                            set_ellipsize: gtk::pango::EllipsizeMode::End,
                                            #[watch]
                                            set_label: &model.ssh_config_extra_keys_text(),
                                            #[watch]
                                            set_tooltip_text: Some(
                                                &model.ssh_config_extra_keys_text(),
                                            ),
                                        },
                                    },
                                    gtk::Label {
                                        set_label: &tr!("login-ssh-config-proxy-command-unsupported"),
                                        set_xalign: 0.0,
                                        set_wrap: true,
                                        add_css_class: "hint",
                                        add_css_class: "error",
                                        #[watch]
                                        set_visible: model.ssh_config_has_proxy_command(),
                                    },
                                },

                                // Settings few sites need, folded away; open for a site that
                                // changed them, so a changed setting is never out of sight.
                                gtk::Expander {
                                    set_label: Some(&tr!("login-advanced")),
                                    #[watch]
                                    set_visible: !model.is_ssh_config_selected(),
                                    #[watch]
                                    set_expanded: model.advanced_open,
                                    connect_expanded_notify[sender] => move |expander| {
                                        sender.input(LoginMsg::AdvancedToggled(expander.is_expanded()));
                                    },

                                    gtk::Box {
                                        set_orientation: gtk::Orientation::Vertical,
                                        set_spacing: 4,
                                        set_margin_top: 4,

                                    gtk::Box {
                                        set_orientation: gtk::Orientation::Horizontal,
                                        set_spacing: 8,
                                        set_tooltip_text: Some(
                                            &tr!("login-files-at-once-tooltip"),
                                        ),

                                        gtk::Label {
                                            set_label: &tr!("login-files-at-once"),
                                        },
                                        gtk::SpinButton::with_range(1.0, f64::from(MAX_FILES_AT_ONCE), 1.0) {
                                            set_digits: 0,
                                            set_width_chars: 2,
                                            #[watch]
                                            set_sensitive: model.editing,
                                            #[watch]
                                            set_value: f64::from(model.files_at_once),
                                            connect_value_changed[sender] => move |spin| {
                                                sender.input(LoginMsg::FilesAtOnceChanged(spin.value_as_int()));
                                            },
                                            connect_changed[sender] => move |spin| {
                                                if let Some(value) = typed_number(spin) {
                                                    sender.input(LoginMsg::FilesAtOnceChanged(value));
                                                }
                                            },
                                        },
                                        gtk::Label {
                                            set_label: &tr!("login-files-at-once-usual", count = DEFAULT_FILES_AT_ONCE),
                                            add_css_class: "dim-label",
                                        },
                                    },

                                    gtk::Box {
                                        set_orientation: gtk::Orientation::Horizontal,
                                        set_spacing: 8,
                                        set_tooltip_text: Some(
                                            &tr!("login-parts-per-file-tooltip"),
                                        ),

                                        gtk::Label {
                                            set_label: &tr!("login-parts-per-file"),
                                        },
                                        gtk::SpinButton::with_range(1.0, f64::from(MAX_PARTS_PER_FILE), 1.0) {
                                            set_digits: 0,
                                            set_width_chars: 2,
                                            #[watch]
                                            set_sensitive: model.editing,
                                            #[watch]
                                            set_value: f64::from(model.parts_per_file),
                                            connect_value_changed[sender] => move |spin| {
                                                sender.input(LoginMsg::PartsPerFileChanged(spin.value_as_int()));
                                            },
                                            connect_changed[sender] => move |spin| {
                                                if let Some(value) = typed_number(spin) {
                                                    sender.input(LoginMsg::PartsPerFileChanged(value));
                                                }
                                            },
                                        },
                                        gtk::Label {
                                            set_label: &tr!("login-files-at-once-usual", count = DEFAULT_PARTS_PER_FILE),
                                            add_css_class: "dim-label",
                                        },
                                    },

                                    gtk::Box {
                                        set_orientation: gtk::Orientation::Horizontal,
                                        set_spacing: 8,
                                        set_tooltip_text: Some(&tr!("login-verify-tooltip")),

                                        gtk::Label {
                                            set_label: &tr!("login-verify"),
                                        },
                                        gtk::DropDown::from_strings(&[
                                            &tr!("login-verify-same"),
                                            &tr!("login-verify-checksums"),
                                            &tr!("login-verify-off"),
                                        ]) {
                                            #[watch]
                                            set_sensitive: model.editing,
                                            #[watch]
                                            set_selected: site_verify_position(model.verify),
                                            connect_selected_notify[sender] => move |choice| {
                                                sender.input(LoginMsg::VerifyChanged(choice.selected()));
                                            },
                                        },
                                    },
                                    },
                                },

                                // Saved-password or read-only SSH config indicator (left;
                                // stays readable while the fields are disabled) and Save /
                                // Cancel (or Save as Site) on the right, along the bottom
                                // edge.
                                gtk::Box {
                                    set_orientation: gtk::Orientation::Horizontal,
                                    set_spacing: 4,
                                    set_vexpand: true,
                                    set_valign: gtk::Align::End,

                                    gtk::Box {
                                        set_orientation: gtk::Orientation::Horizontal,
                                        set_spacing: 4,
                                        set_hexpand: true,
                                        #[watch]
                                        set_visible: model.selected_site().is_some(),

                                        gtk::Image {
                                            set_icon_name: Some(PASSWORD_ICON),
                                        },
                                        gtk::Label {
                                            set_xalign: 0.0,
                                            #[watch]
                                            set_label: &model.password_status(),
                                        },
                                    },
                                    gtk::Box {
                                        set_orientation: gtk::Orientation::Horizontal,
                                        set_spacing: 4,
                                        set_hexpand: true,
                                        #[watch]
                                        set_visible: model.is_ssh_config_selected(),

                                        gtk::Image {
                                            set_icon_name: Some(SSH_CONFIG_ICON),
                                            add_css_class: "dim-label",
                                        },
                                        gtk::Label {
                                            set_xalign: 0.0,
                                            set_ellipsize: gtk::pango::EllipsizeMode::Middle,
                                            add_css_class: "dim-label",
                                            #[watch]
                                            set_label: &model.ssh_config_readonly_status(),
                                            #[watch]
                                            set_tooltip_text: Some(
                                                &model.ssh_config_readonly_status(),
                                            ),
                                        },
                                    },
                                    // Keeps the buttons right-aligned when neither indicator is shown.
                                    gtk::Box {
                                        set_hexpand: true,
                                        #[watch]
                                        set_visible: !model.selected_connectable(),
                                    },

                                    gtk::Button {
                                        set_label: &tr!("login-ssh-config-save-as-site"),
                                        set_tooltip_text: Some(
                                            &tr!("login-ssh-config-save-as-site-tooltip"),
                                        ),
                                        #[watch]
                                        set_visible: model.is_ssh_config_selected(),
                                        #[watch]
                                        set_sensitive: !model.busy,
                                        connect_clicked => LoginMsg::SaveAsSite,
                                    },
                                    gtk::Button {
                                        set_label: &tr!("login-save"),
                                        #[watch]
                                        set_visible: !model.is_ssh_config_selected(),
                                        #[watch]
                                        set_sensitive: model.editing && model.can_save(),
                                        connect_clicked => LoginMsg::Save,
                                    },
                                    gtk::Button {
                                        set_label: &tr!("dialog-cancel"),
                                        #[watch]
                                        set_visible: !model.is_ssh_config_selected(),
                                        #[watch]
                                        set_sensitive: model.editing,
                                        connect_clicked => LoginMsg::Cancel,
                                    },
                                },
                            },
                        } -> {
                            set_name: DIRECT_TAB,
                            set_title: &tr!("login-tab-direct"),
                        },

                        // Site to site: a saved site for each pane; copies between them
                        // pass through this computer.
                        add_child = &gtk::Box {
                            set_orientation: gtk::Orientation::Vertical,
                            set_spacing: 8,

                            gtk::Label {
                                set_label: &tr!("login-site-to-site-intro"),
                                set_xalign: 0.0,
                                set_wrap: true,
                                add_css_class: "dim-label",
                            },
                            gtk::Box {
                                set_orientation: gtk::Orientation::Horizontal,
                                set_spacing: 14,
                                set_homogeneous: true,
                                set_vexpand: true,

                            // The left pane's site: a list of saved sites, and a summary
                            // of the picked one.
                            gtk::Box {
                                set_orientation: gtk::Orientation::Vertical,
                                set_spacing: 4,
                                set_hexpand: true,

                                gtk::Label {
                                    set_label: &tr!("login-connection-1"),
                                    set_tooltip_text: Some(&tr!("login-connection-1-tooltip")),
                                    set_xalign: 0.0,
                                    add_css_class: "heading",
                                },
                                // The list takes the room left above the picked site's
                                // details, which stay at the bottom.
                                gtk::ScrolledWindow {
                                    set_height_request: 150,
                                    set_vexpand: true,
                                    set_hscrollbar_policy: gtk::PolicyType::Never,
                                    add_css_class: "frame",
                                    #[watch]
                                    set_sensitive: !model.busy,

                                    #[local_ref]
                                    left_list_box -> gtk::ListBox {},
                                },
                                // The picked site's details.
                                gtk::Grid {
                                    set_column_spacing: 10,
                                    set_row_spacing: 3,
                                    add_css_class: "site-details",
                                    attach[0, 0, 1, 1] = &gtk::Label {
                                        set_label: &tr!("login-detail-protocol"),
                                        set_xalign: 0.0,
                                        add_css_class: "dim-label",
                                    },
                                    attach[1, 0, 1, 1] = &gtk::Label {
                                        set_xalign: 0.0,
                                        set_hexpand: true,
                                        set_ellipsize: gtk::pango::EllipsizeMode::End,
                                        #[watch]
                                        set_label: &model.pair_detail(0, PairDetail::Protocol),
                                        #[watch]
                                        set_tooltip_text: Some(&model.pair_detail(0, PairDetail::Protocol)),
                                    },
                                    attach[0, 1, 1, 1] = &gtk::Label {
                                        set_label: &tr!("login-detail-address"),
                                        set_xalign: 0.0,
                                        add_css_class: "dim-label",
                                    },
                                    attach[1, 1, 1, 1] = &gtk::Label {
                                        set_xalign: 0.0,
                                        set_hexpand: true,
                                        set_ellipsize: gtk::pango::EllipsizeMode::End,
                                        #[watch]
                                        set_label: &model.pair_detail(0, PairDetail::Address),
                                        #[watch]
                                        set_tooltip_text: Some(&model.pair_detail(0, PairDetail::Address)),
                                    },
                                    attach[0, 2, 1, 1] = &gtk::Label {
                                        set_label: &tr!("login-detail-user"),
                                        set_xalign: 0.0,
                                        add_css_class: "dim-label",
                                    },
                                    attach[1, 2, 1, 1] = &gtk::Label {
                                        set_xalign: 0.0,
                                        set_hexpand: true,
                                        set_ellipsize: gtk::pango::EllipsizeMode::End,
                                        #[watch]
                                        set_label: &model.pair_detail(0, PairDetail::User),
                                        #[watch]
                                        set_tooltip_text: Some(&model.pair_detail(0, PairDetail::User)),
                                    },
                                    attach[0, 3, 1, 1] = &gtk::Label {
                                        set_label: &tr!("login-detail-login"),
                                        set_xalign: 0.0,
                                        add_css_class: "dim-label",
                                    },
                                    attach[1, 3, 1, 1] = &gtk::Label {
                                        set_xalign: 0.0,
                                        set_hexpand: true,
                                        set_ellipsize: gtk::pango::EllipsizeMode::End,
                                        #[watch]
                                        set_label: &model.pair_detail(0, PairDetail::Login),
                                        #[watch]
                                        set_tooltip_text: Some(&model.pair_detail(0, PairDetail::Login)),
                                    },
                                },
                            },

                            // The right pane's site: a list of saved sites, and a summary
                            // of the picked one.
                            gtk::Box {
                                set_orientation: gtk::Orientation::Vertical,
                                set_spacing: 4,
                                set_hexpand: true,

                                gtk::Label {
                                    set_label: &tr!("login-connection-2"),
                                    set_tooltip_text: Some(&tr!("login-connection-2-tooltip")),
                                    set_xalign: 0.0,
                                    add_css_class: "heading",
                                },
                                // The list takes the room left above the picked site's
                                // details, which stay at the bottom.
                                gtk::ScrolledWindow {
                                    set_height_request: 150,
                                    set_vexpand: true,
                                    set_hscrollbar_policy: gtk::PolicyType::Never,
                                    add_css_class: "frame",
                                    #[watch]
                                    set_sensitive: !model.busy,

                                    #[local_ref]
                                    right_list_box -> gtk::ListBox {},
                                },
                                // The picked site's details.
                                gtk::Grid {
                                    set_column_spacing: 10,
                                    set_row_spacing: 3,
                                    add_css_class: "site-details",
                                    attach[0, 0, 1, 1] = &gtk::Label {
                                        set_label: &tr!("login-detail-protocol"),
                                        set_xalign: 0.0,
                                        add_css_class: "dim-label",
                                    },
                                    attach[1, 0, 1, 1] = &gtk::Label {
                                        set_xalign: 0.0,
                                        set_hexpand: true,
                                        set_ellipsize: gtk::pango::EllipsizeMode::End,
                                        #[watch]
                                        set_label: &model.pair_detail(1, PairDetail::Protocol),
                                        #[watch]
                                        set_tooltip_text: Some(&model.pair_detail(1, PairDetail::Protocol)),
                                    },
                                    attach[0, 1, 1, 1] = &gtk::Label {
                                        set_label: &tr!("login-detail-address"),
                                        set_xalign: 0.0,
                                        add_css_class: "dim-label",
                                    },
                                    attach[1, 1, 1, 1] = &gtk::Label {
                                        set_xalign: 0.0,
                                        set_hexpand: true,
                                        set_ellipsize: gtk::pango::EllipsizeMode::End,
                                        #[watch]
                                        set_label: &model.pair_detail(1, PairDetail::Address),
                                        #[watch]
                                        set_tooltip_text: Some(&model.pair_detail(1, PairDetail::Address)),
                                    },
                                    attach[0, 2, 1, 1] = &gtk::Label {
                                        set_label: &tr!("login-detail-user"),
                                        set_xalign: 0.0,
                                        add_css_class: "dim-label",
                                    },
                                    attach[1, 2, 1, 1] = &gtk::Label {
                                        set_xalign: 0.0,
                                        set_hexpand: true,
                                        set_ellipsize: gtk::pango::EllipsizeMode::End,
                                        #[watch]
                                        set_label: &model.pair_detail(1, PairDetail::User),
                                        #[watch]
                                        set_tooltip_text: Some(&model.pair_detail(1, PairDetail::User)),
                                    },
                                    attach[0, 3, 1, 1] = &gtk::Label {
                                        set_label: &tr!("login-detail-login"),
                                        set_xalign: 0.0,
                                        add_css_class: "dim-label",
                                    },
                                    attach[1, 3, 1, 1] = &gtk::Label {
                                        set_xalign: 0.0,
                                        set_hexpand: true,
                                        set_ellipsize: gtk::pango::EllipsizeMode::End,
                                        #[watch]
                                        set_label: &model.pair_detail(1, PairDetail::Login),
                                        #[watch]
                                        set_tooltip_text: Some(&model.pair_detail(1, PairDetail::Login)),
                                    },
                                },
                            },
                            },
                        } -> {
                            set_name: SITE_TO_SITE_TAB,
                            set_title: &tr!("login-tab-site-to-site"),
                        },

                        // Unfinished: transfers interrupted earlier, to resume (logging in
                        // to their site and opening it where they were) or give up.
                        add_child = &gtk::Box {
                            set_orientation: gtk::Orientation::Vertical,
                            set_spacing: 8,

                            gtk::Label {
                                set_label: &tr!("login-unfinished-intro"),
                                set_xalign: 0.0,
                                set_wrap: true,
                                add_css_class: "dim-label",
                            },
                            gtk::ScrolledWindow {
                                set_vexpand: true,
                                set_hscrollbar_policy: gtk::PolicyType::Never,
                                add_css_class: "frame",
                                #[watch]
                                set_sensitive: !model.busy,

                                #[local_ref]
                                unfinished_list_box -> gtk::ListBox {},
                            },
                            // The picked transfer's details.
                            gtk::Grid {
                                set_column_spacing: 10,
                                set_row_spacing: 3,
                                add_css_class: "site-details",
                                attach[0, 0, 1, 1] = &gtk::Label {
                                    set_label: &tr!("login-detail-transfer"),
                                    set_xalign: 0.0,
                                    add_css_class: "dim-label",
                                },
                                attach[1, 0, 1, 1] = &gtk::Label {
                                    set_xalign: 0.0,
                                    set_hexpand: true,
                                    set_ellipsize: gtk::pango::EllipsizeMode::Middle,
                                    #[watch]
                                    set_label: &model.unfinished_detail(UnfinishedDetail::What),
                                    #[watch]
                                    set_tooltip_text: Some(&model.unfinished_detail(UnfinishedDetail::What)),
                                },
                                attach[0, 1, 1, 1] = &gtk::Label {
                                    set_label: &tr!("login-detail-from"),
                                    set_xalign: 0.0,
                                    add_css_class: "dim-label",
                                },
                                attach[1, 1, 1, 1] = &gtk::Label {
                                    set_xalign: 0.0,
                                    set_hexpand: true,
                                    set_ellipsize: gtk::pango::EllipsizeMode::Middle,
                                    #[watch]
                                    set_label: &model.unfinished_detail(UnfinishedDetail::From),
                                    #[watch]
                                    set_tooltip_text: Some(&model.unfinished_detail(UnfinishedDetail::From)),
                                },
                                attach[0, 2, 1, 1] = &gtk::Label {
                                    set_label: &tr!("login-detail-to"),
                                    set_xalign: 0.0,
                                    add_css_class: "dim-label",
                                },
                                attach[1, 2, 1, 1] = &gtk::Label {
                                    set_xalign: 0.0,
                                    set_hexpand: true,
                                    set_ellipsize: gtk::pango::EllipsizeMode::Middle,
                                    #[watch]
                                    set_label: &model.unfinished_detail(UnfinishedDetail::To),
                                    #[watch]
                                    set_tooltip_text: Some(&model.unfinished_detail(UnfinishedDetail::To)),
                                },
                                attach[0, 3, 1, 1] = &gtk::Label {
                                    set_label: &tr!("login-detail-saved"),
                                    set_xalign: 0.0,
                                    add_css_class: "dim-label",
                                },
                                attach[1, 3, 1, 1] = &gtk::Label {
                                    set_xalign: 0.0,
                                    set_hexpand: true,
                                    #[watch]
                                    set_label: &model.unfinished_detail(UnfinishedDetail::Saved),
                                },
                                attach[0, 4, 1, 1] = &gtk::Label {
                                    set_label: &tr!("login-detail-then"),
                                    set_xalign: 0.0,
                                    add_css_class: "dim-label",
                                },
                                attach[1, 4, 1, 1] = &gtk::Label {
                                    set_xalign: 0.0,
                                    set_hexpand: true,
                                    set_ellipsize: gtk::pango::EllipsizeMode::End,
                                    #[watch]
                                    set_label: &model.unfinished_detail(UnfinishedDetail::Then),
                                    #[watch]
                                    set_tooltip_text: Some(&model.unfinished_detail(UnfinishedDetail::Then)),
                                },
                            },
                            gtk::Box {
                                set_orientation: gtk::Orientation::Horizontal,
                                set_spacing: 6,
                                set_halign: gtk::Align::End,

                                gtk::Button {
                                    set_label: &tr!("transfers-discard"),
                                    add_css_class: "destructive-action",
                                    set_tooltip_text: Some(&tr!("login-discard-tooltip")),
                                    #[watch]
                                    set_sensitive: !model.busy && !model.unfinished_ticked.is_empty(),
                                    connect_clicked => LoginMsg::DiscardUnfinished,
                                },
                                gtk::Button {
                                    set_label: &tr!("transfers-resume"),
                                    add_css_class: "suggested-action",
                                    set_tooltip_text: Some(&tr!("login-resume-tooltip")),
                                    #[watch]
                                    set_sensitive: !model.busy && model.unfinished_sites().is_ok(),
                                    connect_clicked => LoginMsg::ResumeUnfinished,
                                },
                            },
                        } -> {
                            set_name: UNFINISHED_TAB,
                            // With the count once there are any (`show_unfinished_count`).
                            set_title: &tr!("login-unfinished-tab"),
                        },
                },

                gtk::Box {
                    set_orientation: gtk::Orientation::Horizontal,
                    set_spacing: 6,

                    gtk::CheckButton {
                        set_label: Some(&tr!("login-show-at-startup")),
                        set_tooltip_text: Some(&tr!("login-show-at-startup-tooltip")),
                        set_margin_end: 6,
                        #[watch]
                        set_active: model.show_at_startup,
                        connect_toggled[sender] => move |check| {
                            sender.input(LoginMsg::ShowAtStartupToggled(check.is_active()));
                        },
                    },
                    gtk::Button {
                        set_label: &tr!("login-import"),
                        set_tooltip_text: Some(&tr!("login-import-tooltip")),
                        #[watch]
                        set_sensitive: !model.editing && !model.busy,
                        connect_clicked => LoginMsg::ImportClicked,
                    },
                    gtk::Button {
                        set_label: &tr!("login-export"),
                        set_tooltip_text: Some(&tr!("login-export-tooltip")),
                        #[watch]
                        set_sensitive: !model.editing && !model.busy && !model.book.sites.is_empty(),
                        connect_clicked => LoginMsg::ExportClicked,
                    },
                    gtk::Label {
                        set_hexpand: true,
                        set_xalign: 0.0,
                        set_margin_start: 6,
                        set_ellipsize: gtk::pango::EllipsizeMode::End,
                        add_css_class: "dim-label",
                        #[watch]
                        set_label: &model.status,
                        #[watch]
                        set_tooltip_text: Some(&model.status),
                    },
                    gtk::Button {
                        set_label: &tr!("login-title"),
                        add_css_class: "suggested-action",
                        set_tooltip_text: Some(&tr!("login-login-tooltip")),
                        #[watch]
                        set_sensitive: model.can_login(),
                        connect_clicked => LoginMsg::Login,
                    },
                    gtk::Button {
                        set_label: &tr!("dialog-close"),
                        connect_clicked => LoginMsg::Close,
                    },
                },
            },
        }
    }

    fn init(
        init: Self::Init,
        root: Self::Root,
        sender: ComponentSender<Self>,
    ) -> ComponentParts<Self> {
        let LoginInit {
            sites_path,
            ssh_config_path,
            show_at_startup,
            pending,
        } = init;
        let book = SiteBook::load(&sites_path).unwrap_or_else(|error| {
            tracing::warn!("{error}; starting with no saved sites");
            SiteBook::default()
        });
        tracing::debug!("loaded {} saved sites", book.sites.len());

        let click_sender = sender.clone();
        let double_click_sender = sender.clone();
        let drop_sender = sender.clone();
        let reload_sender = sender.clone();
        let site_list = SiteList::new(
            move |selection| click_sender.input(LoginMsg::SiteClicked(selection)),
            move |selection| double_click_sender.input(LoginMsg::SiteDoubleClicked(selection)),
            Some(Box::new(move |dragged, folder| {
                drop_sender.input(LoginMsg::Dropped { dragged, folder });
            })),
            Some(Box::new(move || {
                reload_sender.input(LoginMsg::ReloadSshConfig);
            })),
        );
        let pair_list = |pane: usize| {
            let sender = sender.clone();
            SiteList::new(
                move |selection| sender.input(LoginMsg::PairSitePicked { pane, selection }),
                |_| {},
                None,
                None,
            )
        };
        let pair_lists = [pair_list(0), pair_list(1)];
        // Shown while no site is saved: they are saved on the Direct tab.
        for list in &pair_lists {
            let hint = gtk::Label::builder()
                .label(tr!("login-pair-none"))
                .wrap(true)
                .justify(gtk::Justification::Center)
                .margin_start(12)
                .margin_end(12)
                .css_classes(["dim-label"])
                .build();
            list.widget().set_placeholder(Some(&hint));
        }
        // Clicking a line shows its details; its box ticks it for Resume or Discard.
        let unfinished_list = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::Single)
            .build();
        let nothing = gtk::Label::new(Some(&tr!("login-unfinished-none")));
        nothing.add_css_class("dim-label");
        unfinished_list.set_placeholder(Some(&nothing));
        {
            let sender = sender.clone();
            unfinished_list.connect_row_selected(move |_, row| {
                sender.input(LoginMsg::UnfinishedPicked(
                    row.map(|row| row.widget_name().to_string()),
                ));
            });
        }

        let mut model = Self {
            book,
            sites_path,
            ssh_config_path,
            ssh_config_hosts: Vec::new(),
            selection: Selection::Nothing,
            editing: false,
            protocol: Protocol::default(),
            port: Protocol::default().default_port(),
            files_at_once: DEFAULT_FILES_AT_ONCE,
            parts_per_file: DEFAULT_PARTS_PER_FILE,
            verify: SiteVerify::default(),
            advanced_open: false,
            ftp: FtpOptions::default(),
            save_password: true,
            host: gtk::EntryBuffer::default(),
            user: gtk::EntryBuffer::default(),
            password: gtk::EntryBuffer::default(),
            alias: gtk::EntryBuffer::default(),
            description: gtk::TextBuffer::new(None),
            key_file: gtk::EntryBuffer::default(),
            use_agent: true,
            pending_passphrase: None,
            site_list,
            status: String::new(),
            busy: false,
            show_at_startup,
            tab: LoginTab::Direct,
            pair_lists,
            pair_picks: [None, None],
            group_login: None,
            pending,
            unfinished: Vec::new(),
            unfinished_ticked: HashSet::new(),
            unfinished_picked: None,
            unfinished_list,
            tabs: None,
        };
        model.reload_ssh_config(false);
        model.select(Selection::Nothing);
        model.fill_pair_lists();
        model.refresh_unfinished(&sender);

        let protocol_labels: Vec<&str> = Protocol::ALL.iter().map(|p| p.label()).collect();
        let encryption_names: Vec<String> = FtpEncryption::ALL.iter().map(|e| e.label()).collect();
        let encryption_labels: Vec<&str> = encryption_names.iter().map(String::as_str).collect();
        let site_list_box = model.site_list.widget();
        let left_list_box = model.pair_lists[0].widget();
        let right_list_box = model.pair_lists[1].widget();
        let unfinished_list_box = &model.unfinished_list;
        let widgets = view_output!();
        widgets.tab_switcher.set_stack(Some(&widgets.tabs));
        model.tabs = Some(widgets.tabs.clone());
        model.show_unfinished_count();
        {
            let sender = sender.clone();
            widgets
                .tabs
                .connect_visible_child_name_notify(move |stack| {
                    sender.input(LoginMsg::TabShown(
                        match stack.visible_child_name().as_deref() {
                            Some(SITE_TO_SITE_TAB) => LoginTab::SiteToSite,
                            Some(UNFINISHED_TAB) => LoginTab::Unfinished,
                            _ => LoginTab::Direct,
                        },
                    ));
                });
        }
        // The same title bar and compact controls as the other dialogs.
        dialog::style_window(&root, &tr!("login-title"));
        ComponentParts { model, widgets }
    }

    fn update(&mut self, message: Self::Input, sender: ComponentSender<Self>, root: &Self::Root) {
        let _watch = crate::watchdog::handling("Login", &message);
        match message {
            LoginMsg::Show => {
                // Pick up any edits the user made to `~/.ssh/config` since the dialog
                // last opened.
                self.reload_ssh_config(false);
                // Reopen without half-finished edits: keep a picked saved site, folder,
                // or still-present SSH config entry; drop the rest.
                let keep = match &self.selection {
                    Selection::Saved(_) | Selection::Folder(_) => self.selection.clone(),
                    Selection::SshConfig(alias)
                        if self
                            .ssh_config_hosts
                            .iter()
                            .any(|host| &host.alias == alias) =>
                    {
                        self.selection.clone()
                    }
                    Selection::Nothing | Selection::NewSite | Selection::SshConfig(_) => {
                        Selection::Nothing
                    }
                };
                self.select(keep);
                self.group_login = None;
                // Always open on Direct, the usual way in.
                if let Some(tabs) = &self.tabs {
                    tabs.set_visible_child_name(DIRECT_TAB);
                }
                self.tab = LoginTab::Direct;
                self.fill_pair_lists();
                self.refresh_unfinished(&sender);
                // Point out transfers waiting to be resumed (the tab is highlighted too).
                self.status = match self.unfinished.len() {
                    0 => String::new(),
                    count => tr!("login-unfinished-notice", count = count),
                };
                root.present();
            }
            LoginMsg::Close => root.close(),
            LoginMsg::SiteDoubleClicked(
                selection @ (Selection::Saved(_) | Selection::SshConfig(_)),
            ) => {
                // The first click of the double-click has already picked the site; this
                // only makes sure, then logs in as the Login button would.
                if !self.editing && !self.busy {
                    if self.selection != selection {
                        self.select(selection);
                    }
                    self.start_login(&sender, None);
                }
            }
            // Double-clicking "New Site" needs nothing beyond its single click, and a
            // folder opens or closes in the list itself.
            LoginMsg::SiteDoubleClicked(
                Selection::NewSite | Selection::Nothing | Selection::Folder(_),
            ) => {}
            LoginMsg::SiteClicked(selection) => {
                if !self.editing && !self.busy {
                    self.select(selection);
                }
            }
            LoginMsg::Edit => {
                if let Selection::Folder(path) = &self.selection
                    && self.picked_idle()
                {
                    let prompt = tr!(
                        "login-rename-folder-prompt",
                        folder = folder_name(path).to_owned()
                    );
                    let (title, confirm) = (tr!("login-rename-folder"), tr!("login-rename"));
                    let wording = NamePrompt {
                        title: &title,
                        prompt: &prompt,
                        initial: folder_name(path),
                        confirm_label: &confirm,
                        side: Side::Remote,
                    };
                    let sender = sender.clone();
                    name_dialog::ask(root.upcast_ref(), wording, move |name| {
                        sender.input(LoginMsg::FolderRenamed(name));
                    });
                } else if self.saved_site_idle() {
                    self.editing = true;
                }
            }
            LoginMsg::Delete => {
                if let Selection::Folder(path) = &self.selection
                    && self.picked_idle()
                {
                    let question = tr!(
                        "login-delete-folder-question",
                        folder = folder_name(path).to_owned()
                    );
                    let detail = match parent_folder(path) {
                        "" => tr!("login-delete-folder-to-top"),
                        parent => tr!(
                            "login-delete-folder-to-parent",
                            folder = folder_name(parent).to_owned()
                        ),
                    };
                    let (title, confirm) = (tr!("login-delete-folder"), tr!("delete-title"));
                    let wording = Confirmation {
                        title: &title,
                        question: &question,
                        detail: &detail,
                        confirm_label: &confirm,
                    };
                    let sender = sender.clone();
                    confirm_dialog::ask(root.upcast_ref(), wording, move |confirmed| {
                        if confirmed {
                            sender.input(LoginMsg::DeleteConfirmed);
                        }
                    });
                    return;
                }
                if !self.saved_site_idle() {
                    return;
                }
                let Some(site) = self.selected_site() else {
                    return;
                };
                let question = tr!("login-delete-site-question", name = site.label());
                let detail = if site.password_saved {
                    tr!("login-delete-site-with-password")
                } else {
                    tr!("login-delete-site-detail")
                };
                let (title, confirm) = (tr!("login-delete-site"), tr!("delete-title"));
                let wording = Confirmation {
                    title: &title,
                    question: &question,
                    detail: &detail,
                    confirm_label: &confirm,
                };
                let sender = sender.clone();
                confirm_dialog::ask(root.upcast_ref(), wording, move |confirmed| {
                    if confirmed {
                        sender.input(LoginMsg::DeleteConfirmed);
                    }
                });
            }
            LoginMsg::DeleteConfirmed => self.delete(&sender),
            LoginMsg::NewFolder => {
                if self.editing || self.busy {
                    return;
                }
                let prompt = match self.picked_folder() {
                    parent if parent.is_empty() => tr!("login-new-folder-prompt"),
                    parent => tr!(
                        "login-new-folder-prompt-in",
                        folder = folder_name(&parent).to_owned()
                    ),
                };
                let (title, confirm) =
                    (tr!("pane-new-folder-title"), tr!("pane-new-folder-create"));
                let wording = NamePrompt {
                    title: &title,
                    prompt: &prompt,
                    initial: "",
                    confirm_label: &confirm,
                    side: Side::Remote,
                };
                let sender = sender.clone();
                name_dialog::ask(root.upcast_ref(), wording, move |name| {
                    sender.input(LoginMsg::NewFolderNamed(name));
                });
            }
            LoginMsg::NewFolderNamed(name) => self.new_folder(&name),
            LoginMsg::FolderRenamed(name) => {
                if let Selection::Folder(path) = self.selection.clone() {
                    let to = join_folder(parent_folder(&path), name.trim());
                    self.move_folder(&path, &to);
                }
            }
            LoginMsg::Dropped { dragged, folder } => self.drop_into(dragged, &folder),
            LoginMsg::Save => self.save(&sender),
            LoginMsg::SaveAsSite => {
                if !self.editing
                    && !self.busy
                    && let Some(host) = self.selected_ssh_host().cloned()
                {
                    self.selection = Selection::NewSite;
                    self.site_list
                        .fill(&self.book, &self.ssh_config_hosts, &self.selection);
                    self.protocol = Protocol::Sftp;
                    self.ftp = FtpOptions::default();
                    self.port = host.port;
                    self.files_at_once = DEFAULT_FILES_AT_ONCE;
                    self.parts_per_file = DEFAULT_PARTS_PER_FILE;
                    self.verify = SiteVerify::default();
                    self.advanced_open = false;
                    // Keep the alias as Host when advanced SSH config directives apply so
                    // connecting continues to resolve ProxyJump / HostKeyAlias / multiple
                    // keys via `~/.ssh/config`.
                    let use_alias_as_host = host.proxy_jump.is_some()
                        || host.host_key_alias.is_some()
                        || host.identities_only
                        || host.identity_files.len() > 1;
                    self.host.set_text(if use_alias_as_host {
                        &host.alias
                    } else {
                        &host.hostname
                    });
                    self.user
                        .set_text(host.effective_user().as_deref().unwrap_or(""));
                    self.alias.set_text(&host.alias);
                    self.description.set_text("");
                    self.password.set_text("");
                    self.key_file.set_text(
                        host.identity_files
                            .first()
                            .map_or_else(String::new, |path| path.display().to_string()),
                    );
                    self.use_agent = true;
                    self.pending_passphrase = None;
                    self.save_password = true;
                    self.editing = true;
                }
            }
            LoginMsg::ReloadSshConfig => {
                if !self.editing && !self.busy {
                    self.reload_ssh_config(true);
                    let keep = match &self.selection {
                        Selection::SshConfig(alias)
                            if self
                                .ssh_config_hosts
                                .iter()
                                .any(|host| &host.alias == alias) =>
                        {
                            self.selection.clone()
                        }
                        Selection::SshConfig(_) => Selection::Nothing,
                        other => other.clone(),
                    };
                    self.select(keep);
                    self.fill_pair_lists();
                }
            }
            LoginMsg::Cancel => {
                // A new site is abandoned entirely; a saved one goes back to its details.
                let back_to = match &self.selection {
                    Selection::NewSite => Selection::Nothing,
                    Selection::Nothing
                    | Selection::Saved(_)
                    | Selection::Folder(_)
                    | Selection::SshConfig(_) => self.selection.clone(),
                };
                self.select(back_to);
            }
            LoginMsg::ProtocolSelected(index) => {
                if let Some(protocol) = Protocol::from_index(index)
                    && protocol != self.protocol
                {
                    // Follow the protocol's usual port unless a custom one was entered.
                    if self.port == self.default_port() {
                        self.port = default_port(protocol, self.ftp.encryption);
                    }
                    self.protocol = protocol;
                }
            }
            LoginMsg::EncryptionSelected(index) => {
                if let Some(encryption) = FtpEncryption::from_index(index)
                    && encryption != self.ftp.encryption
                {
                    // Implicit TLS has its own usual port (990).
                    if self.port == self.default_port() {
                        self.port = encryption.default_port();
                    }
                    self.ftp.encryption = encryption;
                }
            }
            LoginMsg::PassiveToggled(passive) => self.ftp.passive = passive,
            LoginMsg::PortChanged(value) => {
                if let Ok(port) = u16::try_from(value) {
                    self.port = port;
                }
            }
            LoginMsg::FilesAtOnceChanged(value) => {
                if let Ok(count) = u8::try_from(value) {
                    self.files_at_once = count;
                }
            }
            LoginMsg::PartsPerFileChanged(value) => {
                if let Ok(count) = u8::try_from(value) {
                    self.parts_per_file = count;
                }
            }
            LoginMsg::VerifyChanged(position) => self.verify = site_verify_at(position),
            LoginMsg::AdvancedToggled(open) => self.advanced_open = open,
            LoginMsg::SavePasswordToggled(active) => self.save_password = active,
            LoginMsg::BrowseKeyFile => Self::choose_key_file(root.upcast_ref(), &sender),
            LoginMsg::KeyFileChosen(path) => {
                self.key_file.set_text(path.display().to_string());
            }
            LoginMsg::UseAgentToggled(active) => self.use_agent = active,
            LoginMsg::KeyPassphraseGiven(answer) => {
                self.pending_passphrase = Some(answer);
                self.start_login(&sender, None);
            }
            LoginMsg::Login => {
                self.group_login = None;
                self.pending_passphrase = None;
                if self.tab == LoginTab::SiteToSite
                    && let Some(sites) = self.pair_sites()
                {
                    tracing::info!(
                        "connecting site to site: {} and {}",
                        sites[0].display_name(),
                        sites[1].display_name()
                    );
                    self.group_login = Some(GroupLogin {
                        sites: sites.to_vec(),
                        opened: Vec::new(),
                        then: AfterLogin::Open,
                    });
                }
                self.start_login(&sender, None);
            }
            LoginMsg::TabShown(tab) => {
                if !self.busy {
                    // Opening the dialog brings Direct forward too: keep its hint.
                    if tab != self.tab {
                        self.status.clear();
                    }
                    self.tab = tab;
                    // Sites may have been added, changed or deleted on Direct, and
                    // sessions may have recorded or finished transfers.
                    match tab {
                        LoginTab::SiteToSite => self.fill_pair_lists(),
                        LoginTab::Unfinished => self.refresh_unfinished(&sender),
                        LoginTab::Direct => {}
                    }
                }
            }
            LoginMsg::PairSitePicked { pane, selection } => {
                if !self.busy {
                    let picked_id = match selection {
                        Selection::Saved(index) => {
                            self.book.sites.get(index).map(|site| site.id.clone())
                        }
                        Selection::SshConfig(alias) => self
                            .ssh_config_hosts
                            .iter()
                            .find(|host| host.alias == alias)
                            .map(SshConfigHost::site_id),
                        Selection::Nothing | Selection::NewSite | Selection::Folder(_) => None,
                    };
                    if let Some(id) = picked_id {
                        self.pair_picks[pane] = Some(id);
                        self.fill_pair_lists();
                    }
                }
            }
            LoginMsg::UnfinishedTicked { key, ticked } => {
                if ticked {
                    self.unfinished_ticked.insert(key);
                } else {
                    self.unfinished_ticked.remove(&key);
                }
                self.status.clear();
            }
            LoginMsg::UnfinishedPicked(key) => self.unfinished_picked = key,
            LoginMsg::ResumeUnfinished => self.act_on_unfinished(true, &sender),
            LoginMsg::DiscardUnfinished => self.act_on_unfinished(false, &sender),
            LoginMsg::TrustHostKey(key) => self.start_login(&sender, Some(*key)),
            LoginMsg::TrustCertificate {
                host,
                port,
                fingerprint,
            } => match shuttlescp_core::remote::trust_certificate(&host, port, &fingerprint) {
                Ok(()) => self.start_login(&sender, None),
                Err(error) => {
                    tracing::warn!("cannot remember the certificate: {error}");
                    self.status = error.to_string();
                }
            },
            LoginMsg::ShowAtStartupToggled(show) => {
                if show != self.show_at_startup {
                    self.show_at_startup = show;
                    // Sending fails only if the main window is gone; nothing to do then.
                    let _ = sender.output(LoginOutput::ShowAtStartupChanged(show));
                }
            }
            // Nothing to store: the update itself refreshes the Save button.
            LoginMsg::FormEdited => {}
            LoginMsg::ExportClicked => Self::choose_file(root.upcast_ref(), true, &sender),
            LoginMsg::ImportClicked => Self::choose_file(root.upcast_ref(), false, &sender),
            // Nothing was left open waiting for the answer.
            LoginMsg::Abandoned => {}
            LoginMsg::ExportTo(path) => {
                if self.book.sites.iter().any(|site| site.password_saved) {
                    let sender = sender.clone();
                    passphrase_dialog::ask(root, PassphrasePurpose::Export, move |answer| {
                        sender.input(match answer {
                            Some(PassphraseAnswer::Passphrase(passphrase)) => {
                                LoginMsg::ExportConfirmed {
                                    path: path.clone(),
                                    passphrase: Some(passphrase),
                                }
                            }
                            Some(PassphraseAnswer::WithoutPasswords) => LoginMsg::ExportConfirmed {
                                path: path.clone(),
                                passphrase: None,
                            },
                            None => LoginMsg::Abandoned,
                        });
                    });
                } else {
                    sender.input(LoginMsg::ExportConfirmed {
                        path,
                        passphrase: None,
                    });
                }
            }
            LoginMsg::ExportConfirmed { path, passphrase } => {
                self.busy = true;
                self.status = tr!("login-exporting");
                let sites = self.book.sites.clone();
                sender.oneshot_command(async move {
                    LoginCmd::Exported(session::export_to_file(sites, path, passphrase).await)
                });
            }
            LoginMsg::ImportFrom(path) => match ExportFile::read(&path) {
                Err(error) => {
                    self.status = tr!("login-import-failed", error = error.to_string());
                }
                Ok(file) if file.has_passwords() => {
                    let sender = sender.clone();
                    passphrase_dialog::ask(root, PassphrasePurpose::Import, move |answer| {
                        sender.input(match answer {
                            Some(PassphraseAnswer::Passphrase(passphrase)) => {
                                LoginMsg::ImportConfirmed {
                                    file: file.clone(),
                                    passphrase: Some(passphrase),
                                }
                            }
                            Some(PassphraseAnswer::WithoutPasswords) | None => LoginMsg::Abandoned,
                        });
                    });
                }
                Ok(file) => sender.input(LoginMsg::ImportConfirmed {
                    file,
                    passphrase: None,
                }),
            },
            LoginMsg::ImportConfirmed { file, passphrase } => {
                self.busy = true;
                self.status = tr!("login-importing");
                sender.oneshot_command(async move {
                    LoginCmd::Imported(session::import_from_file(file, passphrase).await)
                });
            }
        }
    }

    fn update_cmd(
        &mut self,
        message: Self::CommandOutput,
        sender: ComponentSender<Self>,
        root: &Self::Root,
    ) {
        let _watch = crate::watchdog::handling("Login", &message);
        match message {
            LoginCmd::Discarded {
                keys,
                deleted,
                failed,
            } => {
                self.busy = false;
                self.pending.forget(&keys);
                self.refresh_unfinished(&sender);
                self.status = match failed.first() {
                    Some(reason) => tr!("login-not-discarded", reason = reason.clone()),
                    None => tr!("login-discarded", count = keys.len(), deleted = deleted),
                };
            }
            LoginCmd::Connected(result) => {
                self.busy = false;
                match result {
                    Ok((site, remote)) => {
                        self.status.clear();
                        self.password.set_text("");
                        let more_to_open = self
                            .group_login
                            .as_ref()
                            .is_some_and(GroupLogin::more_to_open);
                        // The passphrase opened the key: save it if asked to (saved sites
                        // only; read-only `~/.ssh/config` entries do not persist keyring
                        // flags or rewrite `sites.json`).
                        if let Some(pending) = self.pending_passphrase.take()
                            && pending.save
                            && self.is_saved_site_id(&site.id)
                        {
                            let (site_id, entry, label) = (
                                site.id.clone(),
                                session::passphrase_entry(&site.id),
                                session::passphrase_label(&site),
                            );
                            sender.oneshot_command(async move {
                                let result =
                                    secrets::store_password(&entry, &label, &pending.passphrase)
                                        .await;
                                LoginCmd::PassphraseSaved {
                                    site_id,
                                    result: result.map_err(|error| error.to_string()),
                                }
                            });
                        }
                        if more_to_open {
                            // The left site is open: now the right one.
                            if let Some(group) = &mut self.group_login {
                                group.opened.push(remote);
                            }
                            self.start_login(&sender, None);
                            return;
                        }
                        let (left, then) = match self.group_login.take() {
                            Some(GroupLogin {
                                sites,
                                opened,
                                then,
                            }) => (sites.into_iter().zip(opened).next(), then),
                            None => (None, AfterLogin::Open),
                        };
                        let resume = match then {
                            AfterLogin::Open => None,
                            AfterLogin::Resume(resume) => Some(resume),
                            AfterLogin::Discard(jobs) => {
                                let left = left.map(|(_, remote)| remote);
                                self.discard_partials(jobs, left, remote, &sender);
                                return;
                            }
                        };
                        let output = match left {
                            Some(left) => LoginOutput::ConnectedPair {
                                left: Box::new(left),
                                right: Box::new((site, remote)),
                                resume,
                            },
                            None => LoginOutput::Connected {
                                site,
                                remote,
                                resume,
                            },
                        };
                        // Sending fails only if the main window is gone; nothing to do then.
                        let _ = sender.output(output);
                        root.close();
                    }
                    Err(ConnectError::UnknownHostKey {
                        host,
                        fingerprint,
                        key,
                    }) => {
                        self.status = tr!("login-waiting-key");
                        let question = tr!("login-trust-key-question", host = host);
                        let detail = tr!(
                            "login-trust-key-detail",
                            fingerprint = fingerprint.to_string()
                        );
                        let (title, confirm) = (tr!("login-trust-key"), tr!("login-trust"));
                        let wording = Confirmation {
                            title: &title,
                            question: &question,
                            detail: &detail,
                            confirm_label: &confirm,
                        };
                        let sender = sender.clone();
                        confirm_dialog::ask(root.upcast_ref(), wording, move |trusted| {
                            if trusted {
                                sender.input(LoginMsg::TrustHostKey(key.clone()));
                            }
                        });
                    }
                    Err(ConnectError::UntrustedCertificate {
                        host,
                        port,
                        fingerprint,
                        reason,
                    }) => {
                        self.status = tr!("login-waiting-certificate");
                        let question = tr!("login-trust-certificate-question", host = host.clone());
                        let detail = tr!(
                            "login-trust-certificate-detail",
                            reason = reason.clone(),
                            fingerprint = fingerprint.clone()
                        );
                        let (title, confirm) = (tr!("login-trust-certificate"), tr!("login-trust"));
                        let wording = Confirmation {
                            title: &title,
                            question: &question,
                            detail: &detail,
                            confirm_label: &confirm,
                        };
                        let sender = sender.clone();
                        confirm_dialog::ask(root.upcast_ref(), wording, move |trusted| {
                            if trusted {
                                sender.input(LoginMsg::TrustCertificate {
                                    host: host.clone(),
                                    port,
                                    fingerprint: fingerprint.clone(),
                                });
                            }
                        });
                    }
                    Err(ConnectError::KeyPassphraseRequired { path, wrong }) => {
                        let save = self
                            .pending_passphrase
                            .take()
                            .is_some_and(|pending| pending.save);
                        let allow_save = self
                            .login_site()
                            .is_some_and(|site| self.is_saved_site_id(&site.id));
                        self.status = tr!("login-waiting-passphrase");
                        let sender = sender.clone();
                        key_passphrase_dialog::ask(
                            root.upcast_ref(),
                            &path,
                            wrong,
                            allow_save,
                            move |answer| {
                                sender.input(match answer {
                                    Some(mut answer) => {
                                        // Keep the earlier "save" choice when asked again.
                                        answer.save = allow_save && (answer.save || save);
                                        LoginMsg::KeyPassphraseGiven(answer)
                                    }
                                    None => LoginMsg::Abandoned,
                                });
                            },
                        );
                    }
                    Err(error) => {
                        tracing::warn!("login failed: {error}");
                        self.pending_passphrase = None;
                        // Site to site, say which site, and drop the other's connection.
                        self.status = match self.group_login.take() {
                            Some(pair) if matches!(error, ConnectError::PasswordRequired) => {
                                tr!("login-pair-needs-password", name = pair.current().label())
                            }
                            Some(pair) => format!("{}: {error}", pair.current().label()),
                            None => error.to_string(),
                        };
                    }
                }
            }
            LoginCmd::PasswordChanged {
                site_id,
                saved,
                result,
                unsaved,
            } => match result {
                Ok(()) => {
                    if let Some(site) = self.book.sites.iter_mut().find(|site| site.id == site_id) {
                        site.password_saved = saved;
                    }
                    self.write_sites(if saved {
                        "stored a site password in the keyring"
                    } else {
                        "removed a site password from the keyring"
                    });
                    // The list and form were drawn before the keyring answered: refresh
                    // the key icon, and the "Save password" box if this site is shown.
                    self.site_list
                        .fill(&self.book, &self.ssh_config_hosts, &self.selection);
                    if !self.editing && self.selected_site().is_some_and(|site| site.id == site_id)
                    {
                        self.save_password = saved;
                    }
                    self.status = if saved {
                        tr!("login-password-saved")
                    } else {
                        tr!("login-password-removed")
                    };
                }
                Err(error) => {
                    tracing::error!("keyring update failed: {error}");
                    self.status = tr!("login-keyring-error", error = error.clone());
                    // Put the password back, so Login still works with it.
                    if let Some(password) = unsaved
                        && !self.editing
                        && self.selected_site().is_some_and(|site| site.id == site_id)
                    {
                        self.password.set_text(password.expose_secret());
                        self.status = tr!("login-password-kept", error = error.clone());
                    }
                }
            },
            LoginCmd::PassphraseSaved { site_id, result } => match result {
                Ok(()) => {
                    if let Some(site) = self.book.sites.iter_mut().find(|site| site.id == site_id) {
                        site.ssh.passphrase_saved = true;
                        self.write_sites("stored a key passphrase in the keyring");
                    }
                }
                Err(error) => tracing::error!("cannot save the key passphrase: {error}"),
            },
            LoginCmd::PasswordForgotten(result) => {
                if let Err(error) = result {
                    tracing::warn!("could not remove a deleted site's password: {error}");
                }
            }
            LoginCmd::Exported(result) => {
                self.busy = false;
                self.status = match result {
                    Ok(report) => {
                        let mut summary = tr!(
                            "login-exported",
                            count = report.sites,
                            passwords = report.with_passwords,
                            file = report.path.display().to_string()
                        );
                        if report.unreadable > 0 {
                            summary.push_str(&tr!(
                                "login-exported-unreadable",
                                count = report.unreadable
                            ));
                        }
                        tracing::info!("{summary}");
                        summary
                    }
                    Err(error) => {
                        tracing::error!("export failed: {error}");
                        tr!("login-export-failed", error = error.clone())
                    }
                };
            }
            LoginCmd::Imported(result) => {
                self.busy = false;
                match result {
                    Ok(ImportReport {
                        sites,
                        failed_passwords,
                    }) => {
                        let with_passwords = sites.iter().filter(|s| s.password_saved).count();
                        let (added, replaced) = self.book.merge(sites);
                        let mut summary = tr!(
                            "login-imported",
                            count = added + replaced,
                            added = added,
                            replaced = replaced,
                            passwords = with_passwords
                        );
                        if failed_passwords > 0 {
                            summary.push_str(&tr!(
                                "login-imported-unstored",
                                count = failed_passwords
                            ));
                        }
                        self.write_sites(&summary);
                        self.select(Selection::Nothing);
                        self.status = summary;
                    }
                    Err(error) => {
                        tracing::error!("import failed: {error}");
                        self.status = tr!("login-import-failed", error = error.clone());
                    }
                }
            }
        }
    }
}

/// What a line of a site list stands for.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ListRow {
    /// "New Site".
    NewSite,
    /// A folder, by path.
    Folder(String),
    /// A saved site, by index into the site book.
    Site(usize),
    /// Collapsible header for entries read from `~/.ssh/config`.
    SshConfigHeader,
    /// A host read from `~/.ssh/config`, by index into the loaded list.
    SshConfigHost(usize),
}

impl ListRow {
    /// What clicking the line picks (`None` for the collapsible SSH config header).
    fn selection(&self, ssh_hosts: &[SshConfigHost]) -> Option<Selection> {
        match self {
            Self::NewSite => Some(Selection::NewSite),
            Self::Folder(path) => Some(Selection::Folder(path.clone())),
            Self::Site(index) => Some(Selection::Saved(*index)),
            Self::SshConfigHeader => None,
            Self::SshConfigHost(index) => ssh_hosts
                .get(*index)
                .map(|host| Selection::SshConfig(host.alias.clone())),
        }
    }
}

/// The lines of a site list, top to bottom: "New Site" if wanted, then each level's
/// folders (by name) before its sites (in saved order), leaving out what is inside a
/// closed folder, followed by the collapsible `~/.ssh/config` section when any SSH
/// config hosts are loaded. Each line comes with its depth.
///
/// # Arguments
///
/// * `book` - The saved sites and folders
/// * `ssh_hosts` - Hosts loaded from `~/.ssh/config`
/// * `with_new_site` - Whether to start with "New Site"
/// * `closed` - The folders shown closed
/// * `ssh_config_closed` - Whether the `~/.ssh/config` section is collapsed
fn list_rows(
    book: &SiteBook,
    ssh_hosts: &[SshConfigHost],
    with_new_site: bool,
    closed: &HashSet<String>,
    ssh_config_closed: bool,
) -> Vec<(ListRow, usize)> {
    fn level(
        book: &SiteBook,
        parent: &str,
        depth: usize,
        closed: &HashSet<String>,
        rows: &mut Vec<(ListRow, usize)>,
    ) {
        for folder in book.child_folders(parent) {
            let open = !closed.contains(&folder);
            rows.push((ListRow::Folder(folder.clone()), depth));
            if open {
                level(book, &folder, depth + 1, closed, rows);
            }
        }
        for (index, site) in book.sites.iter().enumerate() {
            if site.folder == parent {
                rows.push((ListRow::Site(index), depth));
            }
        }
    }
    let mut rows = Vec::new();
    if with_new_site {
        rows.push((ListRow::NewSite, 0));
    }
    level(book, "", 0, closed, &mut rows);
    if !ssh_hosts.is_empty() {
        rows.push((ListRow::SshConfigHeader, 0));
        if !ssh_config_closed {
            for index in 0..ssh_hosts.len() {
                rows.push((ListRow::SshConfigHost(index), 1));
            }
        }
    }
    rows
}

/// Called with what a site or folder was dropped on: the folder it goes in.
type OnDrop = Box<dyn Fn(Dragged, String)>;
/// Called when the user clicks the reload button on the SSH config section header.
type OnReload = Box<dyn Fn()>;

/// The site list: on the Direct tab "New Site", then the saved sites in their folders
/// (whose sites and folders can be dragged onto other folders), then the read-only
/// `~/.ssh/config` hosts; on the Site to site tab just the sites in their folders and
/// `~/.ssh/config` hosts. Clicking a folder's arrow, or double-clicking it, opens or
/// closes it; clicking the SSH Config header opens or closes that section.
struct SiteList {
    inner: Rc<SiteListInner>,
}

/// The list's state, shared with its event handlers.
struct SiteListInner {
    list: gtk::ListBox,
    /// Whether row 0 is "New Site" (the Direct tab's list; not the site-to-site ones).
    with_new_site: bool,
    /// What each row of the list stands for.
    rows: RefCell<Vec<ListRow>>,
    /// The folders shown closed.
    closed: RefCell<HashSet<String>>,
    /// Whether the `~/.ssh/config` section is collapsed (open by default).
    ssh_config_closed: Cell<bool>,
    /// What the list shows, to draw it again when a folder or section opens or closes.
    shown: RefCell<(SiteBook, Vec<SshConfigHost>, Selection)>,
    /// Where dragged sites and folders go; `None` turns dragging off.
    on_drop: Option<OnDrop>,
    /// Called to reload `~/.ssh/config` from the section header button (Direct tab only).
    on_reload_ssh_config: Option<OnReload>,
}

impl SiteList {
    /// Build an empty list.
    ///
    /// # Arguments
    ///
    /// * `on_click` - Called with the clicked entry. Clicks are used rather than selection
    ///   changes so that clicking an already highlighted "New Site" still starts a site.
    ///   Without "New Site" (the site-to-site lists) a click on a folder opens or
    ///   closes it instead.
    /// * `on_double_click` - Called with the double-clicked entry (after its first click
    ///   has reached `on_click`); double-clicked folders open or close instead
    /// * `on_drop` - Receives sites and folders dropped on a folder; `None` for a list
    ///   whose entries cannot be dragged. Its presence also gives the list "New Site".
    /// * `on_reload_ssh_config` - Called when clicking the reload icon on the SSH config
    ///   section header (`None` hides the button)
    fn new(
        on_click: impl Fn(Selection) + 'static,
        on_double_click: impl Fn(Selection) + 'static,
        on_drop: Option<OnDrop>,
        on_reload_ssh_config: Option<OnReload>,
    ) -> Self {
        // GTK's own selection is off: it would also highlight whichever row merely has
        // keyboard focus (the first row when the dialog opens). The picked row is marked
        // with the "picked" style class instead.
        let list = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .activate_on_single_click(true)
            .css_classes(["site-list"])
            .build();
        let with_new_site = on_drop.is_some();
        let inner = Rc::new(SiteListInner {
            list: list.clone(),
            with_new_site,
            rows: RefCell::new(Vec::new()),
            closed: RefCell::new(HashSet::new()),
            ssh_config_closed: Cell::new(false),
            shown: RefCell::new((SiteBook::default(), Vec::new(), Selection::Nothing)),
            on_drop,
            on_reload_ssh_config,
        });

        let weak = Rc::downgrade(&inner);
        list.connect_row_activated(move |_, row| {
            let Some(inner) = weak.upgrade() else {
                return;
            };
            match inner.row(row.index()) {
                Some(ListRow::Folder(path)) if !inner.with_new_site => inner.toggle(path),
                Some(ListRow::SshConfigHeader) => inner.toggle_ssh_config(),
                Some(entry) => {
                    if let Some(selection) = inner.selection_for(&entry) {
                        on_click(selection);
                    }
                }
                None => {}
            }
        });

        // Watch for double-clicks without taking the clicks away from the list: the
        // capture phase sees each press before the list does, and the gesture never
        // claims it, so single-click picking keeps working.
        let double_click = gtk::GestureClick::new();
        double_click.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = Rc::downgrade(&inner);
        double_click.connect_pressed(move |_, presses, _x, y| {
            let Some(inner) = weak.upgrade().filter(|_| presses == 2) else {
                return;
            };
            // `y` is a fractional pixel position; rows are found by whole pixels.
            let entry = inner
                .list
                .row_at_y(y as i32)
                .and_then(|row| inner.row(row.index()));
            match entry {
                // The site-to-site lists' single click has already done it.
                Some(ListRow::Folder(path)) if inner.with_new_site => inner.toggle(path),
                Some(ListRow::Folder(_) | ListRow::SshConfigHeader) | None => {}
                Some(entry) => {
                    if let Some(selection) = inner.selection_for(&entry) {
                        on_double_click(selection);
                    }
                }
            }
        });
        list.add_controller(double_click);

        // Dropped below the last line: to the top of the list.
        if with_new_site {
            list.add_controller(drop_target(Rc::downgrade(&inner), String::new()));
        }
        Self { inner }
    }

    /// The list widget, for placing in a layout.
    fn widget(&self) -> &gtk::ListBox {
        &self.inner.list
    }

    /// Show `book` and `ssh_hosts`, and highlight `selection` (nothing is highlighted for
    /// [`Selection::Nothing`]), opening the folders or SSH Config section around the
    /// highlighted entry.
    ///
    /// # Arguments
    ///
    /// * `book` - The saved sites and folders
    /// * `ssh_hosts` - Hosts loaded from `~/.ssh/config`
    /// * `selection` - Entry to highlight
    fn fill(&self, book: &SiteBook, ssh_hosts: &[SshConfigHost], selection: &Selection) {
        let folder = match selection {
            Selection::Saved(index) => book.sites.get(*index).map(|site| site.folder.as_str()),
            Selection::Folder(path) => Some(parent_folder(path)),
            Selection::SshConfig(_) => {
                self.inner.ssh_config_closed.set(false);
                None
            }
            Selection::Nothing | Selection::NewSite => None,
        };
        if let Some(mut folder) = folder {
            let mut closed = self.inner.closed.borrow_mut();
            while !folder.is_empty() {
                closed.remove(folder);
                folder = parent_folder(folder);
            }
        }
        *self.inner.shown.borrow_mut() = (book.clone(), ssh_hosts.to_vec(), selection.clone());
        self.inner.draw();
    }
}

impl SiteListInner {
    /// What row `index` stands for.
    fn row(&self, index: i32) -> Option<ListRow> {
        usize::try_from(index)
            .ok()
            .and_then(|index| self.rows.borrow().get(index).cloned())
    }

    /// Selection corresponding to `entry` in the currently shown data.
    fn selection_for(&self, entry: &ListRow) -> Option<Selection> {
        let shown = self.shown.borrow();
        entry.selection(&shown.1)
    }

    /// Open a closed folder or close an open one. The list is drawn again once the
    /// click being handled is over: its row is about to be replaced.
    fn toggle(self: &Rc<Self>, path: String) {
        {
            let mut closed = self.closed.borrow_mut();
            if !closed.remove(&path) {
                closed.insert(path);
            }
        }
        self.schedule_draw();
    }

    /// Collapse or expand the `~/.ssh/config` section.
    fn toggle_ssh_config(self: &Rc<Self>) {
        self.ssh_config_closed.set(!self.ssh_config_closed.get());
        self.schedule_draw();
    }

    /// Redraw once the current click event has finished.
    fn schedule_draw(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        gtk::glib::idle_add_local_once(move || {
            if let Some(inner) = weak.upgrade() {
                inner.draw();
            }
        });
    }

    /// Fill the list from what it shows.
    fn draw(self: &Rc<Self>) {
        // Row by row: `remove_all` would also take away the placeholder (some GTK 4
        // versions count it as a child).
        while let Some(row) = self.list.row_at_index(0) {
            self.list.remove(&row);
        }
        let shown = self.shown.borrow();
        let (book, ssh_hosts, selection) = &*shown;
        let rows = list_rows(
            book,
            ssh_hosts,
            self.with_new_site,
            &self.closed.borrow(),
            self.ssh_config_closed.get(),
        );
        // Sites line up with folders' icons, past their arrows, once there are folders
        // (or the collapsible SSH Config header).
        let arrow_slot = rows
            .iter()
            .any(|(row, _)| matches!(row, ListRow::Folder(_) | ListRow::SshConfigHeader));
        for (pos, (entry, depth)) in rows.iter().enumerate() {
            let row = self.draw_row(book, ssh_hosts, entry, *depth, arrow_slot, pos > 0);
            if entry.selection(ssh_hosts).as_ref() == Some(selection) {
                row.add_css_class("picked");
            }
            self.list.append(&row);
        }
        *self.rows.borrow_mut() = rows.into_iter().map(|(row, _)| row).collect();
    }

    /// One line of the list: (for folders / SSH Config header) an arrow, an icon, a name
    /// (for sites or SSH config entries with an alias, then their address), and a key
    /// icon for sites with a saved password; indented by its depth. On the Direct tab
    /// saved sites and folders can be dragged, and things can be dropped on them.
    fn draw_row(
        self: &Rc<Self>,
        book: &SiteBook,
        ssh_hosts: &[SshConfigHost],
        entry: &ListRow,
        depth: usize,
        arrow_slot: bool,
        after_saved: bool,
    ) -> gtk::ListBoxRow {
        let line = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        line.set_margin_start(i32::try_from(depth).unwrap_or(0) * FOLDER_INDENT);
        let (icon, name, tooltip, has_password, dragged, drop_folder, show_reload) = match entry {
            ListRow::NewSite => (
                NEW_SITE_ICON,
                new_site_label(),
                None,
                false,
                None,
                Some(String::new()),
                false,
            ),
            ListRow::Folder(path) => {
                let open = !self.closed.borrow().contains(path);
                let arrow = gtk::Image::from_icon_name(if open {
                    FOLDER_OPEN_ICON
                } else {
                    FOLDER_CLOSED_ICON
                });
                arrow.set_tooltip_text(Some(&if open {
                    tr!("login-folder-close")
                } else {
                    tr!("login-folder-open")
                }));
                let click = gtk::GestureClick::new();
                let (weak, toggled) = (Rc::downgrade(self), path.clone());
                click.connect_pressed(move |gesture, _, _, _| {
                    // Opening a folder does not pick it.
                    gesture.set_state(gtk::EventSequenceState::Claimed);
                    if let Some(inner) = weak.upgrade() {
                        inner.toggle(toggled.clone());
                    }
                });
                arrow.add_controller(click);
                line.append(&arrow);
                (
                    FOLDER_ICON,
                    folder_name(path).to_owned(),
                    None,
                    false,
                    Some(Dragged::Folder(path.clone())),
                    Some(path.clone()),
                    false,
                )
            }
            ListRow::Site(index) => {
                let site = &book.sites[*index];
                if arrow_slot {
                    // As wide as a folder's arrow.
                    let slot = gtk::Box::new(gtk::Orientation::Horizontal, 0);
                    slot.set_width_request(16);
                    line.append(&slot);
                }
                (
                    SITE_ICON,
                    site.label(),
                    site_tooltip(site),
                    site.password_saved,
                    Some(Dragged::Site(site.id.clone())),
                    Some(site.folder.clone()),
                    false,
                )
            }
            ListRow::SshConfigHeader => {
                let open = !self.ssh_config_closed.get();
                let arrow = gtk::Image::from_icon_name(if open {
                    FOLDER_OPEN_ICON
                } else {
                    FOLDER_CLOSED_ICON
                });
                arrow.set_tooltip_text(Some(&if open {
                    tr!("login-folder-close")
                } else {
                    tr!("login-folder-open")
                }));
                line.append(&arrow);
                (
                    SSH_CONFIG_ICON,
                    tr!("login-ssh-config-section", count = ssh_hosts.len()),
                    Some(tr!("login-ssh-config-section-tooltip")),
                    false,
                    None,
                    None,
                    self.on_reload_ssh_config.is_some(),
                )
            }
            ListRow::SshConfigHost(index) => {
                let host = &ssh_hosts[*index];
                (
                    SITE_ICON,
                    host.alias.clone(),
                    Some(ssh_config_tooltip(host)),
                    false,
                    None,
                    None,
                    false,
                )
            }
        };
        // A site or SSH config entry with an alias also shows its address, greyed.
        let address = match entry {
            ListRow::Site(index) if !book.sites[*index].alias.trim().is_empty() => {
                Some(book.sites[*index].display_name())
            }
            ListRow::SshConfigHost(index) => ssh_config_list_address(&ssh_hosts[*index]),
            ListRow::NewSite | ListRow::Folder(_) | ListRow::Site(_) | ListRow::SshConfigHeader => {
                None
            }
        };
        line.append(&gtk::Image::from_icon_name(icon));
        // One label, so a long line cuts the address short before the alias.
        let label = gtk::Label::builder()
            .xalign(0.0)
            .hexpand(true)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .build();
        match address {
            Some(address) => label.set_markup(&format!(
                "{}  <span alpha=\"55%\">{}</span>",
                gtk::glib::markup_escape_text(&name),
                gtk::glib::markup_escape_text(&address)
            )),
            None => label.set_label(&name),
        }
        line.append(&label);
        if has_password {
            let key = gtk::Image::from_icon_name(PASSWORD_ICON);
            key.set_tooltip_text(Some(&tr!("login-password-saved-tooltip")));
            key.add_css_class("dim-label");
            line.append(&key);
        }
        if show_reload {
            let reload = gtk::Button::builder()
                .icon_name(RELOAD_ICON)
                .has_frame(false)
                .css_classes(["ssh-config-reload"])
                .tooltip_text(tr!("login-ssh-config-reload-tooltip"))
                .build();
            let weak = Rc::downgrade(self);
            reload.connect_clicked(move |_| {
                if let Some(inner) = weak.upgrade()
                    && let Some(on_reload) = &inner.on_reload_ssh_config
                {
                    on_reload();
                }
            });
            line.append(&reload);
        }
        let row = gtk::ListBoxRow::builder().child(&line).build();
        row.set_tooltip_text(tooltip.as_deref());
        match entry {
            ListRow::Folder(_) => row.add_css_class("folder"),
            ListRow::SshConfigHeader => {
                // Keep "folder" too so `ui_gallery` skips collapsible headers when
                // picking sites on the Site to site tab.
                row.add_css_class("folder");
                row.add_css_class("ssh-config-header");
                if after_saved {
                    row.add_css_class("after-saved");
                }
            }
            ListRow::SshConfigHost(_) => row.add_css_class("ssh-config-host"),
            ListRow::NewSite | ListRow::Site(_) => {}
        }
        if self.on_drop.is_some() {
            // Dropped on a saved site or folder, it joins that folder; read-only SSH
            // config rows do not accept drops or dragging.
            if let Some(folder) = drop_folder {
                row.add_controller(drop_target(Rc::downgrade(self), folder));
            }
            if let Some(dragged) = dragged {
                row.add_controller(drag_source(&line, dragged));
            }
        }
        row
    }
}

/// Lets a site or folder be dragged by its line.
///
/// # Arguments
///
/// * `line` - The line's contents, pictured under the pointer while dragging
/// * `dragged` - What the line is
fn drag_source(line: &gtk::Box, dragged: Dragged) -> gtk::DragSource {
    let source = gtk::DragSource::builder()
        .actions(gtk::gdk::DragAction::MOVE)
        .build();
    let text = dragged.to_text();
    source.connect_prepare(move |_, _, _| {
        Some(gtk::gdk::ContentProvider::for_value(&text.to_value()))
    });
    let line = line.downgrade();
    source.connect_drag_begin(move |source, _| {
        if let Some(line) = line.upgrade() {
            source.set_icon(Some(&gtk::WidgetPaintable::new(Some(&line))), 0, 0);
        }
    });
    source
}

/// Accepts a site or folder dropped on a line (or the empty end of the list) and
/// hands it on to go in `folder`.
fn drop_target(list: Weak<SiteListInner>, folder: String) -> gtk::DropTarget {
    let target = gtk::DropTarget::new(String::static_type(), gtk::gdk::DragAction::MOVE);
    target.connect_drop(move |_, value, _, _| {
        let dragged = value
            .get::<String>()
            .ok()
            .and_then(|text| Dragged::from_text(&text));
        match (dragged, list.upgrade()) {
            (Some(dragged), Some(list)) => {
                if let Some(on_drop) = &list.on_drop {
                    on_drop(dragged, folder.clone());
                }
                true
            }
            _ => false,
        }
    });
    target
}

/// A site line's tooltip: its address when it has its own name, and its description.
fn site_tooltip(site: &Site) -> Option<String> {
    let mut lines = Vec::new();
    if !site.alias.trim().is_empty() {
        lines.push(site.display_name());
    }
    if !site.description.trim().is_empty() {
        lines.push(site.description.trim().to_owned());
    }
    (!lines.is_empty()).then(|| lines.join("\n"))
}

/// Format `path` with a leading `~/` when it lies inside the user's home folder.
fn shorten_home_path(path: &Path) -> String {
    if let Some(home) = std::env::home_dir()
        && let Ok(rest) = path.strip_prefix(&home)
    {
        if rest.as_os_str().is_empty() {
            return String::from("~");
        }
        return format!("~/{}", rest.display());
    }
    path.display().to_string()
}

/// Display names (basenames) of key files.
fn key_file_names(paths: &[PathBuf]) -> Vec<String> {
    paths
        .iter()
        .map(|path| {
            path.file_name().map_or_else(
                || path.display().to_string(),
                |name| name.to_string_lossy().into_owned(),
            )
        })
        .collect()
}

/// Secondary dim address shown beside an `~/.ssh/config` alias in the site list, omitted
/// when it would only repeat the alias itself.
fn ssh_config_list_address(host: &SshConfigHost) -> Option<String> {
    let label = address_label(
        host.user.as_deref().unwrap_or(""),
        &host.hostname,
        host.port,
        Protocol::Sftp.default_port(),
    );
    (label != host.alias).then_some(label)
}

/// Tooltip of an `~/.ssh/config` entry in the site list: effective target, ProxyJump,
/// configured keys, unsupported ProxyCommand hint, and source config file.
fn ssh_config_tooltip(host: &SshConfigHost) -> String {
    let user = host.effective_user().unwrap_or_default();
    let mut lines = vec![address_label(
        &user,
        &host.hostname,
        host.port,
        Protocol::Sftp.default_port(),
    )];
    if let Some(jump) = &host.proxy_jump {
        lines.push(tr!("login-ssh-config-tooltip-jump", jump = jump.clone()));
    }
    if !host.identity_files.is_empty() {
        let keys = key_file_names(&host.identity_files).join(", ");
        lines.push(tr!("login-ssh-config-tooltip-keys", keys = keys));
    }
    if host.proxy_command.is_some() {
        lines.push(tr!("login-ssh-config-proxy-command-unsupported"));
    }
    let source = host
        .source
        .as_deref()
        .map_or_else(|| String::from("~/.ssh/config"), shorten_home_path);
    lines.push(tr!("login-ssh-config-tooltip-source", source = source));
    lines.join("\n")
}

/// How an `~/.ssh/config` entry logs in, for the Site to site details summary.
fn ssh_config_login_ways(host: &SshConfigHost) -> String {
    let mut ways: Vec<String> = key_file_names(&host.identity_files)
        .into_iter()
        .map(|key| tr!("login-way-key", key = key))
        .collect();
    if !host.identities_only {
        ways.push(tr!("login-way-agent"));
    }
    if ways.is_empty() {
        tr!("login-way-none")
    } else {
        ways.join(&tr!("login-way-then"))
    }
}

/// A line of the Unfinished list: a tick box, what the transfer does, and below it
/// where it runs and when it was saved. The row is named after the record's key.
///
/// # Arguments
///
/// * `pending` - The unfinished transfer
/// * `route` - Its site, or site to site "left ⇄ right"
/// * `ticked` - Whether its box starts ticked
/// * `sender` - Receives [`LoginMsg::UnfinishedTicked`]
fn unfinished_row(
    pending: &PendingJob,
    route: &str,
    ticked: bool,
    sender: &ComponentSender<LoginDialog>,
) -> gtk::ListBoxRow {
    let job = &pending.job;
    let title = match (&pending.left_site_id, job.kind) {
        (Some(_), JobKind::Move) => {
            tr!(
                "login-unfinished-what",
                kind = "move",
                subject = job.subject()
            )
        }
        (Some(_), _) => tr!(
            "login-unfinished-what",
            kind = "copy",
            subject = job.subject()
        ),
        (None, _) => job.title(),
    };
    let when = pending.saved_at.map_or_else(String::new, |seconds| {
        format!(
            " \u{b7} {}",
            format_modified(UNIX_EPOCH + Duration::from_secs(seconds))
        )
    });
    let check = gtk::CheckButton::builder()
        .active(ticked)
        .valign(gtk::Align::Center)
        .tooltip_text(tr!("login-unfinished-tick-tooltip"))
        .build();
    {
        let (sender, key) = (sender.clone(), pending.key.clone());
        check.connect_toggled(move |check| {
            sender.input(LoginMsg::UnfinishedTicked {
                key: key.clone(),
                ticked: check.is_active(),
            });
        });
    }
    let text = gtk::Box::new(gtk::Orientation::Vertical, 1);
    let subtitle = format!("{route}{when}");
    for (label, class) in [
        (title.as_str(), None),
        (subtitle.as_str(), Some("dim-label")),
    ] {
        let label = gtk::Label::builder()
            .label(label)
            .tooltip_text(label)
            .xalign(0.0)
            .ellipsize(gtk::pango::EllipsizeMode::Middle)
            .build();
        if let Some(class) = class {
            label.add_css_class(class);
        }
        text.append(&label);
    }
    let line = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    line.append(&check);
    line.append(&gtk::Image::from_icon_name(match job.kind {
        JobKind::Delete => "user-trash-symbolic",
        _ if pending.left_site_id.is_some() => "computer-symbolic",
        _ if job.side == Side::Local => "go-up-symbolic",
        _ => "go-down-symbolic",
    }));
    line.append(&text);
    let row = gtk::ListBoxRow::builder().child(&line).build();
    row.set_widget_name(&pending.key);
    row
}

/// The usual port for a protocol and, for FTP, its encryption.
fn default_port(protocol: Protocol, encryption: FtpEncryption) -> u16 {
    match protocol {
        Protocol::Ftp => encryption.default_port(),
        Protocol::Sftp | Protocol::Scp => protocol.default_port(),
    }
}

/// The whole number typed in a number field, if it is one within the field's range
/// (a number typed but not yet entered is not the field's value yet).
fn typed_number(spin: &gtk::SpinButton) -> Option<i32> {
    let value: i32 = spin.text().trim().parse().ok()?;
    let (low, high) = spin.range();
    (low..=high).contains(&f64::from(value)).then_some(value)
}

/// The key file path typed in the form: `None` when empty; a leading `~/` means the
/// home folder, as in a shell.
fn key_file_path(text: &str) -> Option<PathBuf> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    match (text.strip_prefix("~/"), std::env::home_dir()) {
        (Some(rest), Some(home)) => Some(home.join(rest)),
        _ => Some(Path::new(text).to_path_buf()),
    }
}

/// Where a site's "Verify checksums" choice is in its list.
fn site_verify_position(verify: SiteVerify) -> u32 {
    match verify {
        SiteVerify::SameAsPreferences => 0,
        SiteVerify::ChecksumsOnly => 1,
        SiteVerify::Off => 2,
    }
}

/// The "Verify checksums" choice at `position` in its list.
fn site_verify_at(position: u32) -> SiteVerify {
    match position {
        1 => SiteVerify::ChecksumsOnly,
        2 => SiteVerify::Off,
        _ => SiteVerify::SameAsPreferences,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_file_paths_expand_the_home_folder() {
        let home = std::env::home_dir().expect("home");

        assert_eq!(key_file_path("  "), None);
        assert_eq!(
            key_file_path("~/.ssh/id_ed25519"),
            Some(home.join(".ssh/id_ed25519"))
        );
        assert_eq!(
            key_file_path(" /keys/server.ppk "),
            Some(PathBuf::from("/keys/server.ppk"))
        );
    }

    fn book() -> SiteBook {
        let site = |folder: &str| Site {
            id: new_site_id(),
            protocol: Protocol::Sftp,
            host: String::from("example.com"),
            port: 22,
            user: String::new(),
            password_saved: false,
            ftp: FtpOptions::default(),
            ssh: SshAuth::default(),
            files_at_once: DEFAULT_FILES_AT_ONCE,
            parts_per_file: DEFAULT_PARTS_PER_FILE,
            alias: String::new(),
            description: String::new(),
            folder: folder.to_owned(),
            verify: SiteVerify::default(),
        };
        SiteBook {
            sites: vec![site(""), site("Work/Clients"), site("Work")],
            folders: vec![String::from("Empty")],
        }
    }

    fn sample_ssh_hosts() -> Vec<SshConfigHost> {
        let config = SshConfig::parse(
            "\
Host prod-web
    HostName 10.0.0.5
    Port 2222
    User alice
    IdentityFile ~/.ssh/id_prod
    ProxyJump bastion

Host simple.example.com
    IdentityFile ~/.ssh/id_simple
    IdentitiesOnly yes
",
        );
        config.list_hosts()
    }

    #[test]
    fn list_rows_put_folders_before_sites_at_each_level() {
        let rows = list_rows(&book(), &[], true, &HashSet::new(), false);

        assert_eq!(
            rows,
            [
                (ListRow::NewSite, 0),
                (ListRow::Folder(String::from("Empty")), 0),
                (ListRow::Folder(String::from("Work")), 0),
                (ListRow::Folder(String::from("Work/Clients")), 1),
                (ListRow::Site(1), 2),
                (ListRow::Site(2), 1),
                (ListRow::Site(0), 0),
            ]
        );
    }

    #[test]
    fn list_rows_leave_out_what_closed_folders_hold() {
        let closed = HashSet::from([String::from("Work")]);

        let rows = list_rows(&book(), &[], false, &closed, false);

        assert_eq!(
            rows,
            [
                (ListRow::Folder(String::from("Empty")), 0),
                (ListRow::Folder(String::from("Work")), 0),
                (ListRow::Site(0), 0),
            ]
        );
    }

    #[test]
    fn list_rows_append_collapsible_ssh_config_section() {
        let hosts = sample_ssh_hosts();
        let open = list_rows(&SiteBook::default(), &hosts, true, &HashSet::new(), false);
        assert_eq!(
            open,
            [
                (ListRow::NewSite, 0),
                (ListRow::SshConfigHeader, 0),
                (ListRow::SshConfigHost(0), 1),
                (ListRow::SshConfigHost(1), 1),
            ]
        );
        assert_eq!(ListRow::SshConfigHeader.selection(&hosts), None);
        assert_eq!(
            ListRow::SshConfigHost(0).selection(&hosts),
            Some(Selection::SshConfig(String::from("prod-web")))
        );

        let collapsed = list_rows(&SiteBook::default(), &hosts, false, &HashSet::new(), true);
        assert_eq!(collapsed, [(ListRow::SshConfigHeader, 0)]);
    }

    #[test]
    fn ssh_config_list_address_omits_exact_alias_duplicate() {
        let hosts = sample_ssh_hosts();
        assert_eq!(
            ssh_config_list_address(&hosts[0]).as_deref(),
            Some("alice@10.0.0.5:2222")
        );
        assert_eq!(ssh_config_list_address(&hosts[1]), None);
    }

    #[test]
    fn ssh_config_login_ways_reflects_keys_and_identities_only() {
        let hosts = sample_ssh_hosts();
        let with_agent = ssh_config_login_ways(&hosts[0]);
        assert!(with_agent.contains("id_prod"), "{with_agent}");
        assert!(with_agent.contains("SSH agent"), "{with_agent}");

        let keys_only = ssh_config_login_ways(&hosts[1]);
        assert!(keys_only.contains("id_simple"), "{keys_only}");
        assert!(!keys_only.contains("SSH agent"), "{keys_only}");
    }

    #[test]
    fn ssh_config_tooltip_includes_jump_keys_and_source() {
        let hosts = sample_ssh_hosts();
        let tip = ssh_config_tooltip(&hosts[0]);
        assert!(tip.contains("alice@10.0.0.5:2222"), "{tip}");
        assert!(tip.contains("bastion"), "{tip}");
        assert!(tip.contains("id_prod"), "{tip}");
        assert!(tip.contains("~/.ssh/config"), "{tip}");
    }

    #[test]
    fn dragged_text_round_trips_and_ignores_other_text() {
        for dragged in [
            Dragged::Site(String::from("abc")),
            Dragged::Folder(String::from("Work/Clients")),
        ] {
            assert_eq!(Dragged::from_text(&dragged.to_text()), Some(dragged));
        }
        assert_eq!(Dragged::from_text("some text"), None);
    }
}
