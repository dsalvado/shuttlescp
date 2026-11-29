//! User preferences persisted as JSON in the XDG config directory.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::logging::LogLevel;
use crate::transfer::{DEFAULT_READ_BACK_UP_TO, Direction, Verify};

/// Error raised while loading or saving the configuration file.
#[derive(Debug, Error)]
pub enum ConfigError {
    /// The file or its directory could not be read or written.
    Io {
        /// File or directory involved.
        path: PathBuf,
        /// Underlying OS error.
        #[source]
        source: io::Error,
    },
    /// The file exists but does not contain valid settings.
    Json {
        /// File involved.
        path: PathBuf,
        /// Underlying parse error.
        #[source]
        source: serde_json::Error,
    },
}

// Written by hand: the messages are in the interface language.
impl std::fmt::Display for ConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let text = match self {
            Self::Io { path, source } => crate::i18n::cannot("access", path.display(), source),
            Self::Json { path, source } => crate::tr!(
                "settings-error-invalid",
                path = path.display().to_string(),
                reason = source.to_string()
            ),
        };
        f.write_str(&text)
    }
}

/// Appearance the user picked. Which themes exist, and how one is applied, is up to the
/// front end; this only records the choice.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemeChoice {
    /// Follow the desktop's theme.
    #[default]
    System,
    /// Use a specific theme by name.
    Named(String),
}

impl ThemeChoice {
    /// Parse a key made by [`ThemeChoice::key`]; the empty string means
    /// [`ThemeChoice::System`] (no theme can have an empty name).
    ///
    /// # Arguments
    ///
    /// * `key` - The key
    ///
    /// # Returns
    ///
    /// The choice the key represents
    pub fn from_key(key: &str) -> Self {
        if key.is_empty() {
            Self::System
        } else {
            Self::Named(key.to_owned())
        }
    }

    /// A single string identifying the choice, e.g. for a menu item's value.
    ///
    /// # Returns
    ///
    /// The empty string for [`ThemeChoice::System`], otherwise the theme name
    pub fn key(&self) -> &str {
        match self {
            Self::System => "",
            Self::Named(name) => name,
        }
    }
}

/// Size of the main window, in pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowSize {
    /// Width in pixels.
    pub width: i32,
    /// Height in pixels.
    pub height: i32,
}

impl WindowSize {
    /// Smallest size a saved window is restored at, so a damaged or odd settings file
    /// can never bring the window back too small to use.
    pub const MIN: Self = Self {
        width: 480,
        height: 320,
    };

    /// This size, raised to at least [`WindowSize::MIN`] in each direction.
    ///
    /// # Returns
    ///
    /// A size safe to open the window at
    pub fn at_least_min(self) -> Self {
        Self {
            width: self.width.max(Self::MIN.width),
            height: self.height.max(Self::MIN.height),
        }
    }
}

/// The interface language until the user picks one (a BCP 47 language tag, as the
/// translation folders are named).
pub const DEFAULT_LANGUAGE: &str = "en-US";

/// The transfer limit's number until the user picks one.
pub const DEFAULT_TRANSFER_LIMIT: u32 = 10;
/// The highest transfer limit that can be set.
pub const MAX_TRANSFER_LIMIT: u32 = 99;

/// A speed limit's number until the user picks one, in KiB a second (10 MiB/s).
pub const DEFAULT_SPEED_LIMIT_KIB: u32 = 10 * 1024;
/// The lowest speed limit that can be set, in KiB a second (0.1 MiB/s, roughly).
pub const MIN_SPEED_LIMIT_KIB: u32 = 100;
/// The highest speed limit that can be set, in KiB a second (10 000 MiB/s).
pub const MAX_SPEED_LIMIT_KIB: u32 = 10_000 * 1024;

/// Persisted user preferences.
// `#[serde(default)]` fills fields missing from older files from `Config::default()`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    theme: ThemeChoice,
    /// Directory the local pane showed when the app was last closed.
    last_local_dir: Option<PathBuf>,
    /// Last directory shown on each disk, keyed by mount point. A `BTreeMap` keeps the
    /// keys sorted, so the saved file lists disks in a stable order.
    last_dir_on_disk: BTreeMap<PathBuf, PathBuf>,
    log_level: LogLevel,
    /// Open the Login dialog when the app starts.
    show_login_at_startup: bool,
    /// Leave finished files out of the transfer list ("Hide finished files").
    hide_finished_files: bool,
    /// Interface language, as a language tag such as "en-US" or "fr-FR".
    language: String,
    /// Limit how many transfers run at once (see `transfer_limit`).
    limit_transfers: bool,
    /// Most transfers running at once while `limit_transfers` is on; kept while it is
    /// off, for when it is turned on again.
    transfer_limit: u32,
    /// Limit how fast files are downloaded (see `download_limit`).
    limit_downloads: bool,
    /// Most KiB a second downloaded while `limit_downloads` is on; kept while it is
    /// off, for when it is turned on again.
    download_limit: u32,
    /// Limit how fast files are uploaded (see `upload_limit`).
    limit_uploads: bool,
    /// Most KiB a second uploaded while `limit_uploads` is on (kept while off).
    upload_limit: u32,
    /// The fastest download speed seen, bytes a second, shown to help pick a limit.
    fastest_download: u64,
    /// The fastest upload speed seen, bytes a second.
    fastest_upload: u64,
    /// Main window size when the app was last closed (its normal size, even if it was
    /// maximized then); `None` until the app has been closed once.
    window_size: Option<WindowSize>,
    /// Whether the main window was maximized when the app was last closed.
    window_maximized: bool,
    /// Look for a newer release at startup (at most once a day).
    check_for_updates: bool,
    /// When the app last looked for a newer release, in seconds since 1970.
    last_update_check: Option<u64>,
    /// Check each copy against its source (see `verify`).
    verify_copies: bool,
    /// Largest file read back to check it when a server cannot compute checksums;
    /// `None`: never.
    read_back_up_to: Option<u64>,
    /// File pane columns the user hid ("size", "modified", "permissions", "owner").
    hidden_columns: Vec<String>,
}

// Written out by hand (not derived) because the Login dialog should show at startup
// unless the user turns it off, and a derived default would make that `false`.
impl Default for Config {
    fn default() -> Self {
        Self {
            theme: ThemeChoice::default(),
            last_local_dir: None,
            last_dir_on_disk: BTreeMap::new(),
            log_level: LogLevel::default(),
            show_login_at_startup: true,
            hide_finished_files: true,
            language: String::from(DEFAULT_LANGUAGE),
            limit_transfers: false,
            transfer_limit: DEFAULT_TRANSFER_LIMIT,
            limit_downloads: false,
            download_limit: DEFAULT_SPEED_LIMIT_KIB,
            limit_uploads: false,
            upload_limit: DEFAULT_SPEED_LIMIT_KIB,
            fastest_download: 0,
            fastest_upload: 0,
            window_size: None,
            window_maximized: false,
            check_for_updates: true,
            last_update_check: None,
            verify_copies: true,
            read_back_up_to: Some(DEFAULT_READ_BACK_UP_TO),
            hidden_columns: Vec::new(),
        }
    }
}

/// The app's folder for user files: `$XDG_CONFIG_HOME/shuttlescp` on Linux (usually
/// `~/.config/shuttlescp`), and the platform's equivalent elsewhere (e.g. `%APPDATA%\shuttlescp`
/// on Windows, `~/Library/Application Support/shuttlescp` on macOS).
pub fn config_dir() -> PathBuf {
    dirs::config_dir()
        .or_else(|| dirs::home_dir().map(|home| home.join(".config")))
        .unwrap_or_default()
        .join("shuttlescp")
}

/// The app's folder for state it keeps between runs (logs, unfinished transfers):
/// `$XDG_STATE_HOME/shuttlescp` on Linux (usually `~/.local/state/shuttlescp`), and the
/// platform's local data folder elsewhere.
pub fn state_dir() -> PathBuf {
    dirs::state_dir()
        .or_else(dirs::data_local_dir)
        .or_else(|| dirs::home_dir().map(|home| home.join(".local/state")))
        .unwrap_or_default()
        .join("shuttlescp")
}

/// The app's folder for data it can rebuild (saved folder listings):
/// `$XDG_CACHE_HOME/shuttlescp` on Linux (usually `~/.cache/shuttlescp`), the platform's
/// cache folder elsewhere (e.g. `~/Library/Caches/shuttlescp` on macOS).
pub fn cache_dir() -> PathBuf {
    dirs::cache_dir()
        .or_else(|| dirs::home_dir().map(|home| home.join(".cache")))
        .unwrap_or_default()
        .join("shuttlescp")
}

/// Folder name the app's folders had while it was called GuiSCP.
const LEGACY_DIR_NAME: &str = "guiscp";

/// Carry the app's files over from its earlier name: the first time ShuttleSCP runs,
/// copy the GuiSCP config and state folders (sites, settings, trusted certificates,
/// logs, unfinished transfers) to the new ones. The old folders are left as they are,
/// so an older version still finds its files. Does nothing once the new folders exist.
///
/// Call before reading any settings. Logging is not running yet, so the outcome is
/// returned to be logged later.
///
/// # Returns
///
/// One line per folder copied (or that could not be)
pub fn migrate_from_legacy_name() -> Vec<String> {
    [config_dir(), state_dir()]
        .into_iter()
        .filter_map(|new| {
            let old = new.parent()?.join(LEGACY_DIR_NAME);
            let copied = migrate_dir(&old, &new)?;
            Some(match copied {
                Ok(files) => format!(
                    "copied {files} files from {} to {}",
                    old.display(),
                    new.display()
                ),
                Err(error) => format!(
                    "cannot copy {} to {}: {error}",
                    old.display(),
                    new.display()
                ),
            })
        })
        .collect()
}

/// Copy `old` to `new` if `new` does not exist yet and `old` does.
///
/// # Returns
///
/// `None` when there is nothing to do, otherwise how many files were copied
fn migrate_dir(old: &Path, new: &Path) -> Option<io::Result<usize>> {
    (!new.exists() && old.is_dir()).then(|| copy_dir(old, new))
}

/// Copy a folder and everything in it (symbolic links are skipped).
///
/// # Returns
///
/// How many files were copied
fn copy_dir(from: &Path, to: &Path) -> io::Result<usize> {
    fs::create_dir_all(to)?;
    let mut files = 0;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        let target = to.join(entry.file_name());
        if kind.is_dir() {
            files += copy_dir(&entry.path(), &target)?;
        } else if kind.is_file() {
            fs::copy(entry.path(), &target)?;
            files += 1;
        }
    }
    Ok(files)
}

/// Read a JSON file into `T`.
///
/// # Arguments
///
/// * `path` - JSON file to read
///
/// # Returns
///
/// The stored value, or `T::default()` if the file does not exist yet
///
/// # Errors
///
/// Returns [`ConfigError::Io`] if the file exists but cannot be read, or
/// [`ConfigError::Json`] if it is not valid JSON for `T`
pub fn load_json<T: DeserializeOwned + Default>(path: &Path) -> Result<T, ConfigError> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(T::default()),
        Err(source) => {
            return Err(ConfigError::Io {
                path: path.to_path_buf(),
                source,
            });
        }
    };
    serde_json::from_str(&text).map_err(|source| ConfigError::Json {
        path: path.to_path_buf(),
        source,
    })
}

/// Write `value` to `path` as pretty-printed JSON, creating parent directories as needed.
///
/// # Arguments
///
/// * `value` - Data to write
/// * `path` - JSON file to write
///
/// # Errors
///
/// Returns [`ConfigError::Io`] if the directory or file cannot be written
pub fn save_json<T: Serialize>(value: &T, path: &Path) -> Result<(), ConfigError> {
    let io_error = |path: &Path| {
        let path = path.to_path_buf();
        move |source| ConfigError::Io { path, source }
    };
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(io_error(dir))?;
    }
    let json = serde_json::to_string_pretty(value).map_err(|source| ConfigError::Json {
        path: path.to_path_buf(),
        source,
    })?;
    fs::write(path, json).map_err(io_error(path))
}

impl Config {
    /// Default location: `settings.json` in [`config_dir`].
    pub fn default_path() -> PathBuf {
        config_dir().join("settings.json")
    }

    /// Read the configuration from `path` (see [`load_json`]).
    ///
    /// # Arguments
    ///
    /// * `path` - JSON file to read
    ///
    /// # Errors
    ///
    /// Returns a [`ConfigError`] if the file exists but cannot be read or parsed
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        load_json(path)
    }

    /// Write the configuration to `path` (see [`save_json`]).
    ///
    /// # Arguments
    ///
    /// * `path` - JSON file to write
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError::Io`] if the directory or file cannot be written
    pub fn save(&self, path: &Path) -> Result<(), ConfigError> {
        save_json(self, path)
    }

    /// Theme the user picked.
    pub fn theme(&self) -> &ThemeChoice {
        &self.theme
    }

    /// Change the theme preference (call [`Config::save`] to persist it).
    ///
    /// # Arguments
    ///
    /// * `theme` - New theme preference
    pub fn set_theme(&mut self, theme: ThemeChoice) {
        self.theme = theme;
    }

    /// Directory the local pane showed when the app was last closed, if any.
    pub fn last_local_dir(&self) -> Option<&Path> {
        self.last_local_dir.as_deref()
    }

    /// Remember the local pane's directory (call [`Config::save`] to persist it).
    ///
    /// # Arguments
    ///
    /// * `dir` - Directory currently shown in the local pane
    pub fn set_last_local_dir(&mut self, dir: PathBuf) {
        self.last_local_dir = Some(dir);
    }

    /// Last directory shown on each disk, keyed by the disk's mount point.
    pub fn last_dir_on_disk(&self) -> &BTreeMap<PathBuf, PathBuf> {
        &self.last_dir_on_disk
    }

    /// Remember the directory last shown on a disk (call [`Config::save`] to persist it).
    ///
    /// # Arguments
    ///
    /// * `disk_root` - Mount point of the disk
    /// * `dir` - Directory shown on that disk
    pub fn set_last_dir_on_disk(&mut self, disk_root: PathBuf, dir: PathBuf) {
        self.last_dir_on_disk.insert(disk_root, dir);
    }

    /// Whether the Login dialog opens when the app starts.
    pub fn show_login_at_startup(&self) -> bool {
        self.show_login_at_startup
    }

    /// Change whether the Login dialog opens at startup (call [`Config::save`] to persist).
    ///
    /// # Arguments
    ///
    /// * `show` - `true` to open it at startup
    pub fn set_show_login_at_startup(&mut self, show: bool) {
        self.show_login_at_startup = show;
    }

    /// The file pane columns the user hid, by name ("size", "owner", ...).
    pub fn hidden_columns(&self) -> &[String] {
        &self.hidden_columns
    }

    /// Change which file pane columns are hidden (call [`Config::save`] to persist).
    ///
    /// # Arguments
    ///
    /// * `hidden` - The hidden columns' names
    pub fn set_hidden_columns(&mut self, hidden: Vec<String>) {
        self.hidden_columns = hidden;
    }

    /// Whether transfer lists leave finished files out.
    pub fn hide_finished_files(&self) -> bool {
        self.hide_finished_files
    }

    /// Change whether transfer lists leave finished files out (call [`Config::save`]
    /// to persist).
    ///
    /// # Arguments
    ///
    /// * `hide` - `true` to leave them out
    pub fn set_hide_finished_files(&mut self, hide: bool) {
        self.hide_finished_files = hide;
    }

    /// The interface language, as a language tag ("en-US" unless the user chose
    /// another).
    pub fn language(&self) -> &str {
        &self.language
    }

    /// Change the interface language (call [`Config::save`] to persist; it applies from
    /// the next start).
    ///
    /// # Arguments
    ///
    /// * `language` - A language tag, such as "fr-FR"
    pub fn set_language(&mut self, language: &str) {
        language.clone_into(&mut self.language);
    }

    /// Most transfers to run at once: `None` for no limit.
    pub fn transfer_limit(&self) -> Option<usize> {
        self.limit_transfers
            .then(|| self.transfer_limit_number() as usize)
    }

    /// The limit's number, whether the limit is on or not (within 1 and
    /// [`MAX_TRANSFER_LIMIT`], whatever the file says).
    pub fn transfer_limit_number(&self) -> u32 {
        self.transfer_limit.clamp(1, MAX_TRANSFER_LIMIT)
    }

    /// Change the transfer limit (call [`Config::save`] to persist).
    ///
    /// # Arguments
    ///
    /// * `limited` - Whether to limit transfers at all
    /// * `number` - Most transfers at once when limited
    pub fn set_transfer_limit(&mut self, limited: bool, number: u32) {
        self.limit_transfers = limited;
        self.transfer_limit = number.clamp(1, MAX_TRANSFER_LIMIT);
    }

    /// The most bytes a second that may move `direction`: `None` for no limit.
    pub fn speed_limit(&self, direction: Direction) -> Option<u64> {
        let limited = match direction {
            Direction::Down => self.limit_downloads,
            Direction::Up => self.limit_uploads,
        };
        limited.then(|| u64::from(self.speed_limit_kib(direction)) * 1024)
    }

    /// A speed limit's number in KiB a second, whether the limit is on or not (within
    /// [`MIN_SPEED_LIMIT_KIB`] and [`MAX_SPEED_LIMIT_KIB`], whatever the file says).
    pub fn speed_limit_kib(&self, direction: Direction) -> u32 {
        match direction {
            Direction::Down => self.download_limit,
            Direction::Up => self.upload_limit,
        }
        .clamp(MIN_SPEED_LIMIT_KIB, MAX_SPEED_LIMIT_KIB)
    }

    /// Change a speed limit (call [`Config::save`] to persist).
    ///
    /// # Arguments
    ///
    /// * `direction` - Downloads or uploads
    /// * `limited` - Whether to limit them at all
    /// * `kib` - Most KiB a second when limited
    pub fn set_speed_limit(&mut self, direction: Direction, limited: bool, kib: u32) {
        let kib = kib.clamp(MIN_SPEED_LIMIT_KIB, MAX_SPEED_LIMIT_KIB);
        match direction {
            Direction::Down => (self.limit_downloads, self.download_limit) = (limited, kib),
            Direction::Up => (self.limit_uploads, self.upload_limit) = (limited, kib),
        }
    }

    /// The fastest speeds seen, bytes a second: (downloads, uploads).
    pub fn fastest_speeds(&self) -> (u64, u64) {
        (self.fastest_download, self.fastest_upload)
    }

    /// Remember the fastest speeds seen (call [`Config::save`] to persist).
    pub fn set_fastest_speeds(&mut self, down: u64, up: u64) {
        (self.fastest_download, self.fastest_upload) = (down, up);
    }

    /// How the Preferences say copies are checked (each site may make it stricter, see
    /// [`Verify::for_sites`]).
    pub fn verify(&self) -> Verify {
        Verify {
            enabled: self.verify_copies,
            read_back_up_to: self.read_back_up_to,
        }
    }

    /// Change how copies are checked (call [`Config::save`] to persist).
    ///
    /// # Arguments
    ///
    /// * `verify` - Whether to check copies, and the largest file read back
    pub fn set_verify(&mut self, verify: Verify) {
        self.verify_copies = verify.enabled;
        self.read_back_up_to = verify.read_back_up_to;
    }

    /// Whether to look for a newer release at startup.
    pub fn check_for_updates(&self) -> bool {
        self.check_for_updates
    }

    /// Change whether to look for a newer release at startup (call [`Config::save`] to
    /// persist).
    pub fn set_check_for_updates(&mut self, check: bool) {
        self.check_for_updates = check;
    }

    /// When the app last looked for a newer release, in seconds since 1970.
    pub fn last_update_check(&self) -> Option<u64> {
        self.last_update_check
    }

    /// Record that the app looked for a newer release at `when` (seconds since 1970).
    pub fn set_last_update_check(&mut self, when: u64) {
        self.last_update_check = Some(when);
    }

    /// Main window size when the app was last closed, if known.
    pub fn window_size(&self) -> Option<WindowSize> {
        self.window_size
    }

    /// Remember the main window's normal (not maximized) size (call [`Config::save`] to
    /// persist it).
    ///
    /// # Arguments
    ///
    /// * `size` - Current window size
    pub fn set_window_size(&mut self, size: WindowSize) {
        self.window_size = Some(size);
    }

    /// Whether the main window was maximized when the app was last closed.
    pub fn window_maximized(&self) -> bool {
        self.window_maximized
    }

    /// Remember whether the main window is maximized (call [`Config::save`] to persist).
    ///
    /// # Arguments
    ///
    /// * `maximized` - `true` if the window is maximized
    pub fn set_window_maximized(&mut self, maximized: bool) {
        self.window_maximized = maximized;
    }

    /// Log level the user picked.
    pub fn log_level(&self) -> LogLevel {
        self.log_level
    }

    /// Change the log level preference (call [`Config::save`] to persist it).
    ///
    /// # Arguments
    ///
    /// * `level` - New log level
    pub fn set_log_level(&mut self, level: LogLevel) {
        self.log_level = level;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn theme_choice_key_round_trips() {
        for choice in [
            ThemeChoice::System,
            ThemeChoice::Named(String::from("Zorin")),
        ] {
            assert_eq!(ThemeChoice::from_key(choice.key()), choice);
        }
        assert_eq!(ThemeChoice::System.key(), "");
    }

    #[test]
    fn window_size_at_least_min_raises_only_small_sides() {
        let tiny = WindowSize {
            width: 10,
            height: 2000,
        };
        assert_eq!(
            tiny.at_least_min(),
            WindowSize {
                width: WindowSize::MIN.width,
                height: 2000
            }
        );
    }

    #[test]
    fn migrate_dir_copies_once_and_keeps_the_old_folder() {
        let temp = tempfile::tempdir().expect("create temp dir");
        let (old, new) = (temp.path().join("guiscp"), temp.path().join("shuttlescp"));
        fs::create_dir_all(old.join("logs")).expect("create old");
        fs::write(old.join("sites.json"), "{}").expect("write");
        fs::write(old.join("logs/guiscp.log"), "x").expect("write");

        assert_eq!(migrate_dir(&old, &new).expect("copied").expect("ok"), 2);
        assert!(new.join("logs/guiscp.log").exists());
        assert!(old.join("sites.json").exists(), "the old folder stays");
        // Once the new folder exists, nothing is copied again.
        assert!(migrate_dir(&old, &new).is_none());
        // Nothing to copy from.
        assert!(migrate_dir(&temp.path().join("absent"), &temp.path().join("other")).is_none());
    }

    #[test]
    fn missing_file_loads_defaults() {
        let temp = tempfile::tempdir().expect("create temp dir");
        let config = Config::load(&temp.path().join("absent.json")).expect("load defaults");
        assert_eq!(config, Config::default());
    }

    #[test]
    fn save_then_load_round_trips_into_new_directory() {
        // Arrange
        let temp = tempfile::tempdir().expect("create temp dir");
        let path = temp.path().join("nested/settings.json");
        let mut config = Config::default();
        config.set_theme(ThemeChoice::Named(String::from("Adwaita-dark")));
        config.set_last_local_dir(PathBuf::from("/srv/data"));
        config.set_log_level(LogLevel::Warn);
        config.set_last_dir_on_disk(PathBuf::from("/media/usb"), PathBuf::from("/media/usb/a"));
        config.set_window_size(WindowSize {
            width: 1400,
            height: 900,
        });
        config.set_window_maximized(true);
        config.set_hide_finished_files(false);
        config.set_transfer_limit(true, 4);
        config.set_speed_limit(Direction::Down, true, 2048);
        config.set_speed_limit(Direction::Up, false, 512);
        config.set_fastest_speeds(11 * 1024 * 1024, 300_000);
        config.set_language("fr-FR");
        config.set_verify(Verify {
            enabled: false,
            read_back_up_to: None,
        });
        config.set_hidden_columns(vec![String::from("owner")]);

        // Act
        config.save(&path).expect("save config");
        let loaded = Config::load(&path).expect("load config");

        // Assert
        assert_eq!(loaded, config);
    }

    #[test]
    fn empty_object_uses_defaults_and_garbage_is_an_error() {
        let temp = tempfile::tempdir().expect("create temp dir");
        let path = temp.path().join("settings.json");

        fs::write(&path, "{}").expect("write file");
        let loaded = Config::load(&path).expect("load");
        assert_eq!(loaded, Config::default());
        // Settings files from before this option existed keep showing the dialog.
        assert!(loaded.show_login_at_startup());
        // And keep hiding finished files, as before the choice was saved.
        assert!(loaded.hide_finished_files());
        // Transfers are not limited until the user says so; the number starts at 10.
        assert_eq!(loaded.transfer_limit(), None);
        assert_eq!(loaded.transfer_limit_number(), DEFAULT_TRANSFER_LIMIT);
        // Nor slowed down; each speed limit's number starts at 10 MiB/s.
        for direction in [Direction::Down, Direction::Up] {
            assert_eq!(loaded.speed_limit(direction), None);
            assert_eq!(loaded.speed_limit_kib(direction), DEFAULT_SPEED_LIMIT_KIB);
        }
        assert_eq!(loaded.fastest_speeds(), (0, 0));
        // English until the user picks another language.
        assert_eq!(loaded.language(), DEFAULT_LANGUAGE);
        // Every file pane column shows until the user hides one.
        assert!(loaded.hidden_columns().is_empty());
        // Copies are checked, reading back files up to 1 GB.
        assert_eq!(
            loaded.verify(),
            Verify {
                enabled: true,
                read_back_up_to: Some(DEFAULT_READ_BACK_UP_TO),
            }
        );

        fs::write(&path, "not json").expect("write file");
        assert!(matches!(Config::load(&path), Err(ConfigError::Json { .. })));
    }
}
