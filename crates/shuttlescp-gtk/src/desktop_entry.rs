//! Desktop integration: the app's icon and its launcher entry.
//!
//! On Wayland, GNOME and other desktops pick a running app's icon from the desktop
//! entry whose name matches the app id, not from the window. So at startup the app
//! writes (or updates) `~/.local/share/applications/<app id>.desktop`, which also makes
//! ShuttleSCP appear in the desktop's app launcher. Other systems only get the icon.
//! Development builds do not replace an existing entry. A copy installed by a .deb or
//! .rpm package (under `/usr`) writes neither: the package installs both for everyone.

use std::path::Path;

use relm4::gtk;
use relm4::gtk::glib;

use shuttlescp_core::about;

/// Desktop entries earlier versions installed under other app ids (while the app was
/// called GuiSCP, and before its id named the GitHub account); removed so the launcher
/// does not list the app twice.
const LEGACY_ENTRIES: [&str; 2] = [
    "io.github.guiscp.GuiScp.desktop",
    "io.github.shuttlescp.ShuttleSCP.desktop",
];

/// The app's icon name (also on the About dialog): its own icon, saved under the
/// user's icons by [`install`] (and inside the AppImage).
pub const APP_ICON: &str = "io.github.dsalvado.ShuttleSCP";
/// The icon itself, built into the program.
const APP_ICON_SVG: &[u8] =
    include_bytes!("../../../packaging/linux/io.github.dsalvado.ShuttleSCP.svg");

/// Set the app's icon and make sure its desktop entry is installed and up to date.
/// Failures are logged, never fatal: they only cost the icon.
///
/// # Arguments
///
/// * `app_id` - The application id (reverse-DNS), which names the desktop entry
pub fn install(app_id: &str) {
    let packaged = cfg!(target_os = "linux") && system_install();
    if !packaged {
        install_icon();
    }
    // Used for windows on X11, and by desktops that read the window's icon.
    gtk::Window::set_default_icon_name(APP_ICON);
    // Desktop entries are a Linux (freedesktop) thing: a macOS .app bundle carries its
    // own launcher details.
    if !cfg!(target_os = "linux") {
        return;
    }

    // From an AppImage, the program itself lives in a temporary mount that is gone once
    // it exits: the launcher must start the AppImage file instead.
    let appimage = shuttlescp_core::update::running_appimage();
    let from_appimage = appimage.is_some();
    let exe = match appimage.map_or_else(std::env::current_exe, Ok) {
        Ok(exe) => exe,
        Err(error) => {
            tracing::warn!("cannot find the program's path for its desktop entry: {error}");
            return;
        }
    };
    let applications = glib::user_data_dir().join("applications");
    for legacy in LEGACY_ENTRIES.map(|name| applications.join(name)) {
        if legacy.exists() {
            match std::fs::remove_file(&legacy) {
                Ok(()) => tracing::info!("removed the old desktop entry {}", legacy.display()),
                Err(error) => tracing::warn!("cannot remove {}: {error}", legacy.display()),
            }
        }
    }
    let path = applications.join(format!("{app_id}.desktop"));
    // A user's entry with the same name hides the package's. One left by an AppImage
    // that is gone would start nothing: remove it. One whose AppImage is still there is
    // the user's to keep.
    if packaged {
        if is_stale(&path) {
            match std::fs::remove_file(&path) {
                Ok(()) => tracing::info!("removed the stale desktop entry {}", path.display()),
                Err(error) => tracing::warn!("cannot remove {}: {error}", path.display()),
            }
        }
        return;
    }
    // Only an AppImage replaces an existing entry. A build run from the source tree
    // (`cargo run`, debug or release) leaves it alone: otherwise the launcher would
    // start that build instead of the installed AppImage, and updates (which replace
    // the AppImage) would no longer reach it. Without any entry it writes one, for the
    // icon.
    if !from_appimage && path.exists() {
        return;
    }
    let entry = entry_text(app_id, &exe);
    if std::fs::read_to_string(&path).is_ok_and(|current| current == entry) {
        return;
    }
    let written = path
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| std::fs::write(&path, &entry));
    match written {
        Ok(()) => tracing::info!("installed desktop entry {}", path.display()),
        Err(error) => tracing::warn!("cannot write {}: {error}", path.display()),
    }
}

/// Whether this copy was installed by a system package: not from an AppImage, and the
/// program is under `/usr` (`/usr/bin`, or `/usr/local/bin` for a hand install).
fn system_install() -> bool {
    shuttlescp_core::update::running_appimage().is_none()
        && std::env::current_exe().is_ok_and(|exe| exe.starts_with("/usr"))
}

/// Whether the desktop entry at `path` starts a program that no longer exists. `false`
/// when there is no entry, or it names its program without a full path.
fn is_stale(path: &Path) -> bool {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|entry| exec_program(&entry))
        .is_some_and(|program| program.is_absolute() && !program.exists())
}

/// The program a desktop entry's `Exec=` line starts: undoes [`quote_exec`], and for an
/// unquoted line takes its first word.
fn exec_program(entry: &str) -> Option<std::path::PathBuf> {
    let value = entry
        .lines()
        .find_map(|line| line.strip_prefix("Exec="))?
        // The entry's own escaping: a backslash in a value is written twice.
        .replace("\\\\", "\\");
    let Some(quoted) = value.strip_prefix('"') else {
        return value.split_whitespace().next().map(Into::into);
    };
    let mut program = String::new();
    let mut characters = quoted.chars();
    while let Some(character) = characters.next() {
        match character {
            '"' => return Some(program.replace("%%", "%").into()),
            '\\' => program.push(characters.next()?),
            _ => program.push(character),
        }
    }
    None
}

/// Save the app's icon where desktops and GTK look for icons
/// (`~/.local/share/icons/hicolor/scalable/apps`), unless it is already there.
fn install_icon() {
    let path = glib::user_data_dir()
        .join("icons/hicolor/scalable/apps")
        .join(format!("{APP_ICON}.svg"));
    if std::fs::read(&path).is_ok_and(|current| current == APP_ICON_SVG) {
        return;
    }
    let written = path
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| std::fs::write(&path, APP_ICON_SVG));
    match written {
        Ok(()) => tracing::info!("installed the app icon {}", path.display()),
        Err(error) => tracing::warn!("cannot write {}: {error}", path.display()),
    }
}

/// The desktop entry's contents (see the freedesktop Desktop Entry Specification).
fn entry_text(app_id: &str, exe: &Path) -> String {
    format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name={name}\n\
         Comment={comment}\n\
         Exec={exec}\n\
         Icon={APP_ICON}\n\
         Terminal=false\n\
         Categories=Network;FileTransfer;\n\
         StartupNotify=true\n\
         StartupWMClass={app_id}\n",
        name = about::APP_NAME,
        comment = about::DESCRIPTION,
        exec = quote_exec(&exe.to_string_lossy()),
    )
}

/// Quote a program path for an `Exec=` line: wrapped in double quotes, with `"`, `` ` ``,
/// `$` and `\` escaped by a backslash, and `%` doubled (it introduces field codes).
fn quote_exec(path: &str) -> String {
    let mut quoted = String::from("\"");
    for character in path.chars() {
        match character {
            '"' | '`' | '$' | '\\' => {
                quoted.push('\\');
                quoted.push(character);
            }
            '%' => quoted.push_str("%%"),
            _ => quoted.push(character),
        }
    }
    quoted.push('"');
    // The entry is itself escaped once more: a backslash in a value is written twice.
    quoted.replace('\\', "\\\\")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exec_paths_are_quoted_and_escaped() {
        assert_eq!(
            quote_exec("/opt/gui scp/shuttlescp"),
            "\"/opt/gui scp/shuttlescp\""
        );
        assert_eq!(quote_exec("/a$b"), "\"/a\\\\$b\"");
        assert_eq!(quote_exec("/100%"), "\"/100%%\"");
    }

    #[test]
    fn the_program_is_read_back_from_an_entry() {
        for program in ["/usr/bin/shuttlescp", "/opt/a b/$x\\y\"z`%.AppImage"] {
            let text = entry_text("io.example.App", Path::new(program));
            assert_eq!(exec_program(&text), Some(program.into()), "{program}");
        }
        assert_eq!(
            exec_program("[Desktop Entry]\nExec=shuttlescp %U\n"),
            Some("shuttlescp".into())
        );
        assert_eq!(exec_program("[Desktop Entry]\nName=X\n"), None);
    }

    #[test]
    fn only_an_entry_whose_program_is_gone_is_stale() {
        let dir = tempfile::tempdir().expect("temp dir");
        let kept = dir.path().join("ShuttleSCP.AppImage");
        std::fs::write(&kept, "").expect("write");
        let entry = |name: &str, program: &Path| {
            let path = dir.path().join(name);
            std::fs::write(&path, entry_text("io.example.App", program)).expect("write");
            path
        };

        assert!(is_stale(&entry(
            "gone.desktop",
            &dir.path().join("deleted.AppImage")
        )));
        assert!(!is_stale(&entry("kept.desktop", &kept)));
        assert!(!is_stale(&dir.path().join("missing.desktop")));
        std::fs::write(dir.path().join("plain.desktop"), "Exec=shuttlescp\n").expect("write");
        assert!(!is_stale(&dir.path().join("plain.desktop")));
    }

    #[test]
    fn entry_names_the_icon_and_window_class() {
        let text = entry_text("io.example.App", Path::new("/usr/bin/shuttlescp"));
        assert!(text.starts_with("[Desktop Entry]\n"));
        assert!(text.contains("\nIcon=io.github.dsalvado.ShuttleSCP\n"));
        assert!(text.contains("\nStartupWMClass=io.example.App\n"));
        assert!(text.contains("\nExec=\"/usr/bin/shuttlescp\"\n"));
    }
}
