# Changelog

All notable changes to ShuttleSCP are recorded here, newest first. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow
[Semantic Versioning](https://semver.org/spec/v2.0.0.html). Each release's section
becomes its release notes on GitHub.

## [Unreleased]

## [0.33.0] - 2026-12-15

### Added

- Back, Forward, Up and Home buttons above each file pane, with the keys Alt+←, Alt+→,
  Alt+↑ (or Backspace) and Alt+Home. Home is your home folder on this computer, or on a
  server the folder you logged in to.

### Changed

- The file lists' column titles are easier to read, and line up with the values under
  them.
- "Hide finished files" moved into the row of transfer tabs, so the Queue no longer
  gives it a line of its own. It is one setting for every connection.
- A transfer with actions waiting for it to complete shows them as a small badge, "When
  complete: 2 actions", with the list in its tooltip, instead of a line cut short.
- The status bar shows the log level only once it is changed from the default, and the
  update notice is easier to read in dark themes.
- The transfer menu's headings are grey and on the left, like the other menus', and the
  View menu's theme names are on the left too.
- The Login dialog's tab switch looks the same in dark themes as in light ones, and the
  site-to-site lists say where to save a site when there is none.
- Shorter buttons in the Quit dialog: "Delete and Quit" and "Keep and Quit".

## [0.32.0] - 2026-12-14

### Added

- Linux packages: a `.deb` for Ubuntu 24.04, Debian 13 and newer, and an `.rpm` for
  Fedora 40 and newer and openSUSE Tumbleweed, beside the AppImage. They use the system's
  own GTK, which the package manager installs if it is missing, so they are much smaller
  (about 7 MB). Install with `sudo apt install ./ShuttleSCP-…-amd64.deb` or
  `sudo dnf install ./ShuttleSCP-…-x86_64.rpm`. A packaged copy tells you about new
  versions; install the new package to update.

## [0.31.6] - 2026-12-14

### Security

- Updated the `ecdsa` and `p521` libraries, which SSH uses for ECDSA keys
  (RUSTSEC-2026-0675, RUSTSEC-2026-0662): signing with a P-521 key in some ways could
  reveal the private key.
- Updated `russh` (SSH) to 0.66, which fixes GHSA-x27v-4rm5-89m6 and
  GHSA-x28r-6p66-v6mv. Neither affected ShuttleSCP: it does not use SSH certificates
  or russh's agent server.

### Changed

- Libraries updated: `serde`, `getrandom`, `ureq`, `jiff` 1.1 and `file_icon_provider`.

## [0.31.5] - 2026-12-08

### Changed

- SSH, FTPS and the update check use the aws-lc-rs cryptography library instead of
  ring, which rustls now marks as outdated. FTPS connections use post-quantum key
  exchange (X25519MLKEM768) with servers that offer it.
- A file name cut short in a file pane shows in full when the pointer rests on it.
- In the transfer panel, the status after each bar takes a share of the panel's width:
  a narrow window leaves the room to the file names, a wide one shows the whole status.
  Before, the status kept the same width and only the names were cut short.

## [0.31.4] - 2026-12-07

### Changed

- Libraries updated: `suppaftp` 13.1 (FTP), which reads dates with `jiff` 1.0 instead
  of the unmaintained `chrono`, and `jiff` 1.0.

### Fixed

- FTP: stopping a copy, or one part of a copy in parts failing, could leave a
  connection with a reply from the server still on its way. The next command on that
  connection then took it for its own answer, so a listing or another download failed
  with a message such as "cannot open … 150 Opening BINARY mode data connection".
  Such a connection is now closed instead of being used again.

## [0.31.3] - 2026-12-07

### Changed

- Libraries updated: `russh-sftp` 4.0 (SFTP), `rustls` 0.23.48 (FTPS, which now prefers
  the P-384 key exchange when the server offers it), `sha2` 0.11.3 and `nix` 0.32.

## [0.31.2] - 2026-12-07

### Fixed

- A copy to this computer now checks first that the disk has room for it, and if not,
  stops before writing anything, saying how much it needs and how much is free. Before,
  it failed partway through; copied in parts on Windows, it failed at the first large
  file, whose full size is set aside before its data arrives.

### Security

- `serde_json` updated to 1.0.157 for RUSTSEC-2026-0649 (a raw value read from a map
  was not checked to be valid JSON) and RUSTSEC-2026-0650 (deeply nested input could
  overflow the stack).

## [0.31.1] - 2026-11-29

### Changed

- The Multi-part copy is offered for folders too: files of 1 GiB or more inside them are
  copied in parts, the others whole.

### Fixed

- Browsing an FTP site while transfers use all its connections (several downloads, or a
  file in parts) no longer waits for one of them to finish: two connections are always
  kept for listings and other commands.

### Security

- `curve25519-dalek` (used by SSH) updated to 5.1.0 for RUSTSEC-2026-0620, a
  miscalculation in its AVX-512 code. ShuttleSCP's builds do not use that code.

## [0.31.0] - 2026-11-29

### Added

- "Actions when complete" on a running transfer (right-click its line): rename the copy,
  set the copies' permissions, or delete the source, once every file has arrived. The
  line is yellow while they wait; they run in that order, wait for a retry if some files
  fail, and come back when the transfer is resumed after a restart (the Login dialog's
  Unfinished tab lists them). Each can be undone from the same menu until it runs.

## [0.30.0] - 2026-11-28

### Added

- Speed limits for downloads and uploads, apart, in the status bar's Files panel: each
  "Unlimited" or "At most" a number of MiB/s, shared by every transfer (and every part of
  a Multi-part copy) and applied at once. A copy between two servers counts as a
  download.
- The status bar shows the speed each way while files move ("↓ 6.7 MiB/s"), and the
  Files panel the fastest speed seen each way, as a guide for setting a limit.

## [0.29.0] - 2026-11-26

### Added

- A site's "Parts per file" (under Advanced in the Login dialog, usually 8): how many
  connections a Multi-part copy may use, apart from "Files at once", which counts whole
  files. It used to be held to Files at once (usually 4). A server that refuses that many
  connections gets fewer; the other parts wait for one.
- "Raise Priority" on a file being copied in parts (right-click its line in Transfers):
  other files step back, newest first, only as many as it can use more connections, and
  their places go to its parts. They continue from their partial copies afterwards. A
  file waiting for a place can be raised too, to go first. It is also a button beside
  Pause and Cancel.
- Hovering over "Files:" in the status bar lists what uses the places, under each tab:
  every file copied and its connections, every file waiting for a place, and how many
  more wait to start.

## [0.28.1] - 2026-11-26

### Security

- Updated the SSH library (russh 0.65.4): security fixes for a server that could make
  ShuttleSCP's memory grow without limit before login, offer a host key of another type
  than the one agreed, or answer for channels that were never opened.
- Updated the password store library on Linux (oo7 0.7.3): crafted keyring files no
  longer crash it. Saved passwords stay where they are.
- Also updated: the web library used for update checks (ureq 3.5.2), the macOS and
  Windows password store (keyring-core 1.1.0) and zeroize 1.9.2.

## [0.28.0] - 2026-11-26

### Added

- Large files can be copied in parts, all at the same time: from FTP servers, which often
  limit each connection's speed, and uploads to SFTP servers, where one file uses only
  part of the network. Right-click a file of 1 GiB or more and choose "Multi-part
  Download to this computer" (or "Multi-part Upload to …", "Multi-part Copy to …"). The
  parts share the transfer limit; a connection that frees up joins in, taking half of the
  part with the most left. The file's bar shows a piece per part.
- A copy in parts is always checked, part by part, against checksums taken as it arrived;
  a part that differs is copied again. A paused or interrupted copy in parts continues
  where each part was, also after ShuttleSCP restarts.

## [0.27.3] - 2026-11-24

### Fixed

- A dialog that opens by itself, like the offer of a new version, no longer hides behind
  the Login dialog. Only the newer window took input, so the Login dialog could not be
  closed and the app seemed frozen. A new dialog now opens on top of any dialog already
  open.
- An updated AppImage now takes the new version's name, such as
  `ShuttleSCP-0.27.3-x86_64.AppImage`, and the old file is removed. It used to keep the
  name of the first version installed. An AppImage you renamed keeps your name.

## [0.27.2] - 2026-11-22

### Fixed

- A long FTP download no longer stays at 100% for good. While a file moves, the FTP
  control connection is silent, and routers or servers can drop it; the server's "transfer
  complete" then never arrives. ShuttleSCP now keeps that connection alive while the file
  moves. If the confirmation still has not come 60 seconds after the last byte, the
  connection is closed, and the copy finishes from the partial file, which is complete.
- Resuming a paused or cancelled FTP transfer no longer hangs. The connection that still
  owed the server's reply to the interrupted transfer was reused for the next command,
  which then waited for that reply. Such connections are now closed instead.

## [0.27.1] - 2026-11-21

### Added

- The log notes when the window stops responding for 10 seconds or more, and what it
  was doing, and again when it recovers. This is to track down a rare hang of an app
  left open for a long time: please send the log if it happens to you.

### Fixed

- Cancel, Pause and Stop work at once on a server that stopped answering. Before, each
  one waited for the server's two-minute timeout and the retries after it, so the
  buttons seemed to do nothing.

## [0.27.0] - 2026-11-21

### Added

- Permissions and owners. The panes have Permissions and Owner columns, and
  right-click › Permissions… changes them for one item or many (boxes the items
  differ in show "mixed" and are left as they are), on SFTP, SCP, FTP (permissions
  only) and this computer. For a folder, the change can reach everything inside: files,
  folders or both, with "execute only on folders". It runs as a transfer, item by
  item, and every change is logged. Files you don't own can be changed as root with
  sudo; its password is asked for when needed and never saved.
- Show or hide columns: right-click a column title. The choice applies to every pane
  and is kept.
- Show codes in the two-factor dialog, ticked by default, so a mistyped digit can be
  seen before logging in. Password questions stay hidden either way.

### Fixed

- Two-factor servers that ask for a "one-time password" (pam_oath) no longer get your
  saved password as the code; the code is asked for instead.

## [0.26.0] - 2026-11-14

### Added

- Two-factor logins over SSH. A server that wants a key or password and then a code
  (OpenSSH with Google Authenticator and the like) is now logged in to: after your key,
  ShuttleSCP answers the server's questions. Its password question gets the password
  you typed or saved; the rest, such as the code from your authenticator app, is asked
  in a dialog, in the server's own words. The code is asked once per session: transfers
  share the connection instead of logging in again, and after a lost connection one
  login serves both.

### Fixed

- The New Connection tab stopped responding after the Login dialog it opened was
  cancelled.

## [0.25.0] - 2026-11-12

### Added

- A user guide, opened in your browser from Help › User Guide (or F1). It explains
  SSH, SFTP, SCP and FTP, connecting to a server, copying files, copying between two
  servers and what error messages mean, with short clips of copying files. It is
  installed with the app, so it works offline; it is in English for now.

## [0.24.0] - 2026-11-11

### Changed

- The transfer limit in the status bar now counts files, not transfers: with a limit of
  2, a transfer of one file and the first file of a transfer of five run, and the other
  four wait their turn. Files go oldest transfer first, each transfer's in its own order,
  and a site's own "Files at once" still applies too. The status bar shows "Files: 2 of
  2 · 4 waiting".
- Lowering the limit pauses the files that started last; they continue from their
  partial copies when there is room. Start now (right-click a transfer with files
  waiting, or a paused one) starts its next file at once.

## [0.23.4] - 2026-11-11

### Fixed

- On a server, going up out of a folder jumped back to the top of the list once the
  fresh listing replaced the saved one (since 0.23.2). The folder you came from now
  stays selected and in view.

## [0.23.3] - 2026-11-09

### Changed

- Updated the SHA-256 library (sha2 0.11), used for verifying file checksums and for
  certificate fingerprints, and the Linux keyring library (oo7 0.7), where saved
  passwords are kept. Passwords saved before keep working: checked against a real
  keyring.

## [0.23.2] - 2026-11-09

### Changed

- The file dialogs (choosing a private key, importing and exporting sites) use GTK's
  newer file dialog, which shows the desktop's own file picker where there is one.
- Going up out of a folder now also puts the keyboard cursor on the folder you came
  from, so Enter and the arrow keys carry on from there.

## [0.23.1] - 2026-11-08

### Security

- Updated the SSH library (russh 0.65.1): two security fixes, and fixes for valid
  packets being rejected with encrypt-then-MAC ciphers and for servers whose P-521
  ECDSA host keys could not connect.
- Updated the web library used for update checks and downloads (ureq 3.5.1): security
  fixes in its TLS libraries, and timeouts that now also cover the TLS handshake.

## [0.23.0] - 2026-11-08

### Added

- Start now: right-click a transfer that is waiting for room, held back by the
  transfer limit, or paused, and choose Start now to run it at once. At the limit, the
  transfer started last steps back to the front of the line and continues first, from
  its partial files, when there is room again.

## [0.22.2] - 2026-11-07

### Changed

- Going up out of a folder (with "..", Backspace or the path bar) selects the folder
  you came from and scrolls it into view, and a new folder is selected and scrolled
  to once created. Before, the list jumped back to the top.
- Clearer wording for checking copies: Preferences say "Verify file checksums after
  completion", and a site's Advanced section "Verify checksums: Same as Preferences /
  Server checksums only / Off".
- Updated the libraries behind password-protected site exports (argon2 0.6,
  chacha20poly1305 0.11, base64 0.23, getrandom 0.4). Exports made by earlier versions
  still open: a test now opens one made by 0.22.1. On Windows, getrandom 0.4 also checks
  that the system's random number source succeeded.

## [0.22.1] - 2026-11-07

### Fixed

- Windows: Help › Open Log File, double-clicking a local file and opening links failed
  with "Failed to execute helper program" (since 0.18). The installer now includes the
  helper programs GLib uses to start other programs, and the release check fails if
  they are missing.
- FTP: a server that answers `OPTS HASH SHA-256` with 501 ("Option not understood")
  was treated as failing, so its older `XSHA256` checksum command was never tried and
  copies were read back to check them. Any refusal of the option now moves on to
  `XSHA256`.
- A copy being read back to check it showed only "Verifying…" for as long as the read
  took, which looked stuck. It now shows how far the check has got ("Verifying… 35%"),
  and its progress bar fills again, also for Verify now. Checks done by the server
  still show "Verifying…".

## [0.22.0] - 2026-11-07

### Added

- Copies are checked against their originals. Once a file is copied (uploaded,
  downloaded, site to site or on this computer), its SHA-256 checksum is compared with
  the original's, each computed where the file is: by the server (`sha256sum` over SSH,
  or FTP's `HASH`/`XSHA256` where offered) or on this computer. A copy that differs
  counts as failed, and a move keeps its original. Where a server cannot compute
  checksums, the copy is read back to check it, for files up to a size you choose
  (1 GiB at first); larger ones show "not verified (large file)" and a Verify now
  button. The transfer list shows "Verifying…" (with a button to skip the check),
  then "verified" or "not verified" with the checksum or the reason; the log has every
  check, with both checksums.
- Preferences: "Check copies against their originals" (on) and "Read back files up
  to". Each site's Advanced section can follow them, check only by the server's
  checksums (never read back, for slow servers), or turn checking off.

## [0.21.5] - 2026-11-07

### Changed

- Transfers to and from an SFTP or SCP server run on a second connection of their own,
  opened with the session's login when the first one starts. Browsing no longer waits
  behind a running transfer: on a slow server, changing folders during a download took
  up to minutes. If the server refuses a second connection, transfers share the
  browsing one as before.

## [0.21.4] - 2026-11-06

### Changed

- An SFTP session whose connection was lost logs in again by itself, instead of failing
  every action with "session closed" until you log in again. The password stays in
  memory for the session to do so, as it already did for FTP.
- A file copy to or from a server that fails partway (usually a lost connection) is
  continued from its partial copy, up to three times, before it counts as failed.
- A GTK message repeated right after itself goes into the log once, followed by how
  many times it repeated. At the trace log level, GTK's "snapshot symbolic icon" line
  made up almost all of the log.

## [0.21.3] - 2026-11-06

### Fixed

- SFTP downloads from slow servers (below about 0.4 MB/s) no longer fail with
  "Timeout": a request may now wait up to 2 minutes for its answer, as several wait in
  line. Keepalives every 15 seconds still notice a dead connection within about a
  minute.
- Closing the window with a session open could end with a crash.

## [0.21.2] - 2026-11-06

### Security

- Updated the SSH library (russh 0.65). It fixes two problems a malicious SFTP or SCP
  server could cause: making ShuttleSCP use more and more memory, and stalling an upload
  forever. It also stops a CPU core from spinning during some logins.
- Updated the PuTTY agent library on Windows (pageant 0.2.5), which fixes unbounded
  memory use with a misbehaving agent.

## [0.21.1] - 2026-11-02

### Changed

- More of the interface follows the chosen language: error messages (connecting,
  copying, names, updates, site export and import, the keyring), transfer titles
  ("Upload report.pdf to /srv"), the progress line, log level and FTP encryption
  names, and sizes, written with the language's decimal mark and units (1,1 Mio in
  French). Reasons given by servers and the system stay as they give them, log lines
  stay English, and dates keep the international format (2026-11-02 10:30).

## [0.21.0] - 2026-11-01

### Added

- **Preferences window** (File › Preferences, Ctrl+,), with the interface language.
- **Interface languages:** French, Spanish, German, Brazilian Portuguese and Simplified
  Chinese, besides English. Pick one in Preferences and restart. The translations were
  made with AI and are marked "machine translation" in the language list until a native
  speaker has reviewed them; corrections are welcome (see CONTRIBUTING.md). Messages
  from servers, the system and parts of the program's core (such as some errors and
  transfer titles) are still in English.

### Changed

- The macOS version now needs macOS 26 (Tahoe) or newer, instead of macOS 14: GitHub
  retired the macOS 14 machines it was built on, and a Mac build runs on the macOS it
  was built on or newer. Macs on macOS 14 or 15 keep the version they have.

## [0.20.0] - 2026-11-01

### Added

- **A limit on transfers running at once,** over all connections, set from the status
  bar: click "Transfers: unlimited" and pick "At most" a number (1 to 99). Transfers
  beyond it wait in the Queue ("Waiting for a free transfer slot") and start, oldest
  first, as others finish. Raising the limit starts waiting transfers; lowering it
  pauses the ones started last, which continue by themselves, where they stopped, when
  there is room. The status bar shows how many run and wait, e.g. "Transfers: 2 of 4 ·
  3 waiting". Unlimited unless set; the choice is saved.

### Changed

- The files of a paused transfer say "Paused" (with a pause icon) instead of
  "Cancelled", and a transfer resumed in the Queue keeps its place in the list instead
  of moving to the end.

## [0.19.2] - 2026-11-01

### Fixed

- On Linux with Wayland, the menus open from the keyboard again (Alt+F, Alt+V, Alt+T,
  Alt+H). Since 0.19.1 the shortcuts went to GTK's own menu bar, hidden behind the
  new one, so nothing opened.

## [0.19.1] - 2026-11-01

### Fixed

- On Linux with Wayland, opening a menu and then moving to another (or into a
  submenu) could leave the whole window ignoring clicks until it was force-quit. GTK
  opened those menus without a fresh click, the desktop refused them, and GTK kept
  waiting for a menu that was gone. On Wayland the menus now open only when clicked:
  moving along the menu bar with a menu open no longer switches to the next one.
  X11, Windows and macOS are unchanged.

## [0.19.0] - 2026-10-28

### Added

- **Aliases, descriptions and folders for sites** in the Login dialog. A site can have
  an alias, shown in the site lists with its address greyed after it, and on its
  session's tab; left blank, the address is shown as before. A description, a few
  lines of notes, shows when pointing at the site. Sites can be grouped in folders,
  and folders inside folders: the new-folder button next to Edit makes one, Rename and
  Delete act on a picked folder (deleting one moves what it holds up a level, never
  deleting a site), and dragging a site or folder onto a folder moves it there. New
  sites start at the top of the list. Exports carry the alias, description and folder.
- **Hide finished files** is remembered: new sessions start the way it was last left.

### Changed

- Uploads from Windows restore names changed on download. A download to Windows
  writes characters Windows forbids as `%XX` ("test:1" arrives as "test%3A1"); sending
  that file back now names it "test:1" on the server again, as WinSCP does. Only names
  a download would have written are changed: "50% off" stays as it is.
- A crash is logged on one line, with its message and where it happened. A crash in a
  background task no longer says the session ended (the app kept running), and a
  crash that ends the app is logged once, like a normal end.
- A release build run from the source code no longer takes over the desktop launcher;
  only the AppImage replaces an existing launcher entry.

### Security

- Updated rustls-webpki to 0.103.16: checking an FTPS server's certificate could
  accept intermediate certificates that should not be trusted (RUSTSEC-2026-0382).
  Also updated crypto-bigint and ctutils for timing issues (RUSTSEC-2026-0387,
  RUSTSEC-2026-0385).
- The dependencies are now checked against the RustSec advisory database on every
  change and every week.

## [0.18.0] - 2026-10-26

### Added

- **Files at once, per site:** a site's Advanced section (in the Login dialog) sets
  how many files are copied at the same time to or from it, from 1 to 10 (usually 4).
  More can be faster when a server limits each connection's speed. FTP opens one
  connection per file, plus two for browsing. Site to site, the lower of the two
  settings applies. Sites saved before keep 4, and exported sites carry the setting.
- **Hide finished files** in the Queue (on by default): files copied without problems
  leave their job's list as they finish, so in a long job the ones being copied stay
  at the top. Failed, skipped and stopped files stay, and so does a folder with one of
  them inside. Completed and Failed still show everything.

### Changed

- When an FTP server refuses another connection while others are open (for example
  "421 too many connections"), ShuttleSCP carries on with those it has: it uses fewer
  for the rest of the session, notes it in the log, and the file waits for a free
  connection. Before, the file failed.
- A running copy's line shows what matters most first, since a long line is cut
  short: percent, time left, speed, files done, then bytes, e.g. "55% · 14:20 left ·
  2.6 MiB/s · 1204 of 2165 files · 2.6 GiB of 4.8 GiB".
- "Gathering information..." in the middle of a pane appears together with the
  spinner in its title bar, also over a list already shown.

### Fixed

- Tooltips now show while files are copying. Updating a tooltip restarts GTK's delay
  before showing one, and the transfer rows and file panes updated theirs several
  times a second. A transfer's full status also shows when hovering over its progress
  bar.
- "No completed transfers" no longer shows over a list of completed transfers, and
  the Completed tab's Clear button works without a paused job.
- A number typed in the Login dialog's Port or Files at once box is kept when Save is
  clicked straight away.
- The log's "file timing" line could count one file more than were copied at once.

## [0.17.2] - 2026-10-26

### Fixed

- Copying many files picked in one folder no longer takes hours to prepare. Each was
  looked up on its own; on FTP servers without MLST, that meant listing the whole
  folder again for every file (3,577 files picked in a folder of 40,000 never got
  past "preparing"). The folder is now listed once.
- The app no longer crashes when a transfer copies a long run of empty files: the
  time-left estimate overflowed.

## [0.17.1] - 2026-10-26

### Changed

- Tools › Log Level is now a submenu, so the Tools menu has two items: Log Level and
  Open Log File. The levels open beside it, with the current one marked.
- The log shows where transfer time goes, to help find what slows a transfer down.
  Each copied file's line splits its time into opening, moving the data and
  finishing. Each copy job adds a line with files per second, the most files copied
  at once, and the average of each part. For FTP, it also logs each new connection
  to the server, connections that cannot be opened, and the server's reply when it
  refuses a login (for example because of too many connections, which used to look
  like a wrong password).

## [0.17.0] - 2026-10-24

### Added

- Server folders open at once when revisited: each server folder's listing is saved
  (the 200 most recent per site, in the user's cache folder, readable only by the
  user), and shown immediately the next time, marked "Saved list from ... · gathering
  information", until the fresh listing replaces it. If the server cannot be read, the
  saved list stays with a note saying so. A site's saved lists are deleted with it.

### Changed

- Faster folder listings on servers far away: an FTP server that does not support
  MLSD or MLST is no longer asked again for every folder, each symbolic link is checked
  with a single command (SFTP checks them all at once), and a newly opened session no
  longer reads its folders twice.
- While a folder is being read, "Gathering information..." shows in the middle of the
  pane with a spinner (when moving to another folder, over the old list, dimmed), and
  the pane is read-only until the folder arrives. For a folder already shown (a
  refresh), it appears only if reading takes more than a couple of seconds; otherwise
  after a moment, so quick listings do not flicker.

### Fixed

- On FTP servers without MLST (such as vsftpd), symbolic links to folders were listed
  as files, and checking each one re-read the whole folder.
- A pane refreshed while moving to another folder (e.g. when switching session tabs)
  could cancel the move; after a transfer, a folder read just before it finished is
  read again so new files show.

## [0.16.1] - 2026-10-23

### Changed

- The direction arrowhead on transfer progress bars stands out more: it is dark and
  larger, on a slightly taller bar (the white one blended into the fill), and points
  from the very front of the fill.

## [0.16.0] - 2026-10-23

### Added

- **Unfinished transfers in the Login dialog:** a new Unfinished tab lists transfers
  that did not finish, with what each was doing, its site(s), its folders and when it
  was saved. Tick some and choose Resume: ShuttleSCP logs in to their site (or both
  sites, site to site) with the saved password or keys, opens each pane in the folder
  the transfer used, and continues them. Discard logs in, deletes their partial files
  and forgets them; transfers of a deleted site are just forgotten. While any wait, the
  tab is highlighted and the dialog opens with a hint pointing to it.

### Changed

- Transfer progress bars show which way files are going: they fill from the pane the
  files come from, with an arrowhead at the leading edge, and while data is moving their
  stripes slide toward the other pane (left to right from the left pane, right to left
  from the right one).
- Site-to-site transfer titles always name the left pane's server first, with the arrow
  showing the way: "Copy report.pdf: left → right" or "Copy report.pdf: left ← right",
  so a transfer reads the same however the list is ordered.

## [0.15.1] - 2026-10-23

### Fixed

- The Login dialog's Site to site lists now show sites added, renamed or deleted on the
  Direct tab without closing the dialog. Deleting a site could also leave a site-to-site
  pick pointing at the next site in the list.

## [0.15.0] - 2026-10-23

### Added

- **Site to site:** copy and move files between two servers, through this computer
  (like `scp -3`), in any combination of SFTP, SCP and FTP/FTPS. The Login dialog has a
  new Site to site tab: pick a saved site for each pane and log in. The session tab is
  titled "left ⇄ right", and between the panes a picture of this computer shows arrows
  for the way files are going and two disk-style lights (green receiving, amber
  sending) that blink while transfers run. Transfers are titled "Copy report.pdf:
  left → right", can be paused, stopped and resumed like any other, and are offered for
  resuming after a restart when the same two sites are connected again.
- Each file pane has a title bar naming what it shows: "This computer · <name>", or the
  server, with its host name once logged in (SFTP and SCP).
- The Site to site tab of the Login dialog shows the picked site's details under each
  list.

### Fixed

- Two transfers could write the same files at once: starting the same transfer again
  after an interrupted one left two resumable records, and resuming both ran them side
  by side over the same partial files. A transfer over files that another unfinished
  one (running or paused) is changing now does not start (it goes to Failed, to retry
  later), and a new transfer replaces older interrupted records over the same files.

### Changed

- Quitting with unfinished transfers, running or paused, asks what to do with them:
  keep them (and their partial files) to resume the next time you connect, or delete
  their partial files and quit. Paused transfers used to be dropped without a word.
- The right-click menu names where files go: "Upload to <server>", "Download to this
  computer", site to site "Copy to <server>", and "Move to ...".
- A transfer that fails stays in the Queue a few seconds, so its message can be read,
  before moving to Failed.

## [0.14.0] - 2026-10-22

### Changed

- The Linux AppImage now also runs on older systems: Ubuntu 20.04 and 22.04, Debian 12,
  Linux Mint 20 and 21 and the like, where it used to need a system from 2024 or later.
  It carries the C library and the few other libraries those systems have in older
  versions, and uses them only there; newer systems run it exactly as before. Every
  build is started on Ubuntu 22.04 and Debian 12 before it is released.

## [0.13.0] - 2026-10-22

### Added

- A single file or folder can be stopped while the rest of its transfer goes on: each
  unfinished item in the Queue has its own stop button. A stopped file's partial copy
  is removed (when moving, it stays where it was), and the transfer still counts as
  completed ("1 stopped").
- Transfers can be paused: the pause button on a running copy or move stops it but keeps
  what was copied (the partial files stay in place), and it waits in the Queue as
  "Paused" until resumed with its play button, continuing where it stopped. A paused
  transfer is also offered for resuming after ShuttleSCP restarts; its close button
  cancels it.
- Single files can be paused too: each file (or folder) being copied has its own pause
  button. A paused file gives its place to the next one, keeps its partial copy, and
  continues where it stopped when resumed with its play button; the rest of the
  transfer goes on meanwhile.

### Changed

- Selecting several files works as in a file manager: press the left button on an empty
  spot (anywhere but a file's icon or name, including the empty space below the rows)
  and drag a box over them. Ctrl (Cmd on macOS) adds to the selection, the list scrolls
  when the box reaches its edge, and a click on the empty space clears the selection.
  Dragging a file's icon or name still drags the selected files. This replaces
  selecting with a right-button drag.

### Fixed

- A ShuttleSCP built from source in debug mode (`cargo run`) no longer takes over the
  app launcher's ShuttleSCP entry, which then started that build instead of the
  installed AppImage.

## [0.12.0] - 2026-10-22

### Added

- Double-clicking a file in the local pane (or pressing Enter on it) opens it in the app
  your system uses for that type, as the file manager would.
- A newer release is shown in the status bar ("Update available: 1.0.0") until it is
  installed or the notice is closed, so it is not missed while another dialog is open.
  Clicking it offers the update again; once the update is in place it reads "Restart
  to finish updating".
- An update that finishes downloading while transfers run can wait for them: "When
  Transfers Finish" restarts ShuttleSCP into the new version by itself once the last
  transfer is done (the status bar says "Update waits for transfers" meanwhile).
  "Restart Now" stops them as before, and "Later" leaves the restart to the status bar.

### Fixed

- Building the macOS disk image tries again when macOS's disk-image tool fails for no
  reason of ours (it did once on GitHub's Mac machines), and shows its message.

## [0.11.0] - 2026-10-21

### Added

- **Windows version** (64-bit Windows 10 and 11), as an installer that needs no
  administrator rights, with a Start menu entry and an uninstaller. Passwords are saved
  in the Credential Manager, the file lists show Explorer's icons, SSH keys can come
  from Windows' OpenSSH agent or PuTTY's Pageant, and it updates itself through the
  next release's installer (checked against the release key). The installer is not
  code-signed, so Windows SmartScreen asks to confirm it the first time.
- On Windows, names Windows does not allow are refused when creating or renaming
  (`\ / : * ? " < > |`, a space or dot at the end, CON, NUL, COM1...), and server files
  with such names are downloaded with the character written as `%XX` (`notes:v2.txt`
  becomes `notes%3Av2.txt`), as WinSCP does.

### Changed

- The open menu's title in the menu bar is shown with a soft highlight.
- Messages from GTK and the libraries under it (warnings about icons or fonts) go to the
  log instead of the terminal.

### Fixed

- Deleting files in the local pane did nothing while no server was connected.
- Choosing System default (or a light theme) after a dark or high-contrast theme kept
  the dark or high-contrast look where the desktop does not set one (Windows).

## [0.10.0] - 2026-10-21

### Added

- **macOS version** (Apple silicon, macOS 14 or newer), as a disk image with a
  self-contained app. It follows the Mac: menus in the menu bar at the top of the screen,
  window buttons on the left, the system's light or dark appearance, Mac-sized text,
  Mac-style icons (from the WhiteSur icon theme) and the file icons Finder shows.
  Passwords are saved in the Keychain. It checks for new versions and offers the new
  disk image; it is not signed with an Apple Developer ID, so macOS asks to confirm it
  the first time it is opened.
- The server's pane has a drive list too: its mounted disks and network shares (Linux),
  volumes (macOS) or drive letters (Windows).

### Fixed

- A password whose saving to the keyring failed is kept in the field for logging in,
  instead of being lost.
- With GTK's default theme (no Adwaita-style theme installed), the selected session and
  transfer tabs were see-through and some highlights were missing.

## [0.9.3] - 2026-10-21

### Changed

- The View › Theme menu is wider with the names centred, and each theme shows a small
  swatch of its window and accent colours.

## [0.9.2] - 2026-10-21

### Fixed

- The AppImage follows the theme picked in View › Theme (and the desktop's theme)
  again; 0.9.1 was always drawn in plain Adwaita.

### Changed

- Every built AppImage is checked automatically before release: GTK's add-ons are
  inside, and nothing forces the theme or the display backend.

## [0.9.1] - 2026-10-21

### Fixed

- The AppImage includes GTK's add-ons again: SVG images load (0.9.0 showed a fallback
  arrow on the ".." row), drawing uses the graphics card instead of falling back to
  software, and input methods (accents, Asian scripts) work.

### Changed

- Every change now builds the AppImage in CI too, so packaging problems show before a
  release.

## [0.9.0] - 2026-10-21

The first public release: a public beta. Feedback and bug reports are welcome on
[GitHub Issues](https://github.com/dsalvado/shuttlescp/issues).

### Added

- Connections over SFTP and SCP (SSH), and FTP with plain, explicit or implicit TLS
  (FTPS), in passive or active mode.
- SSH login with a private key file (OpenSSH, or PuTTY `.ppk` brought over from WinSCP)
  or the keys of the desktop's SSH agent, tried before the password as `ssh` does. A
  protected key asks for its passphrase, which can be saved in the keyring.
- Saved sites, with passwords kept in the desktop keyring (GNOME Keyring, KWallet), and
  export and import of sites with passwords encrypted under a passphrase.
- Two file panes, this computer and the server, sortable by name, size or date, with
  the desktop's file icons.
- Upload, download, move, rename, delete and new folder, from the right-click menu, the
  keyboard (Delete, F2) or drag and drop (between the panes, or onto a folder in the
  same pane). Dragging with the right mouse button selects a range of rows.
- Several connections at once, each in its own tab and colour, with its own transfer
  lists (Queue, Completed, Failed).
- Transfers that run side by side, show progress, speed and time left, ask before
  replacing a file, and continue where they stopped after an interruption.
- Files being written by a transfer are shown in red until they are complete.
- A log of every session and transfer, in the app and in a file, with selectable detail.
- Light and dark themes, following the desktop's GTK theme or one picked in View › Theme.
- A Linux AppImage that runs on 64-bit systems from 2024 onwards (Ubuntu 24.04,
  Fedora 40, Debian 13 and the like).
- Update checks (Help › Check for Updates, and daily at startup, which can be turned
  off). Updates are installed only when signed with the ShuttleSCP release key.

[Unreleased]: https://github.com/dsalvado/shuttlescp/compare/v0.33.0...HEAD
[0.33.0]: https://github.com/dsalvado/shuttlescp/compare/v0.32.0...v0.33.0
[0.32.0]: https://github.com/dsalvado/shuttlescp/compare/v0.31.6...v0.32.0
[0.31.6]: https://github.com/dsalvado/shuttlescp/compare/v0.31.5...v0.31.6
[0.31.5]: https://github.com/dsalvado/shuttlescp/compare/v0.31.4...v0.31.5
[0.31.4]: https://github.com/dsalvado/shuttlescp/compare/v0.31.3...v0.31.4
[0.31.3]: https://github.com/dsalvado/shuttlescp/compare/v0.31.2...v0.31.3
[0.31.2]: https://github.com/dsalvado/shuttlescp/compare/v0.31.1...v0.31.2
[0.31.1]: https://github.com/dsalvado/shuttlescp/compare/v0.31.0...v0.31.1
[0.31.0]: https://github.com/dsalvado/shuttlescp/compare/v0.30.0...v0.31.0
[0.30.0]: https://github.com/dsalvado/shuttlescp/compare/v0.29.0...v0.30.0
[0.29.0]: https://github.com/dsalvado/shuttlescp/compare/v0.28.1...v0.29.0
[0.28.1]: https://github.com/dsalvado/shuttlescp/compare/v0.28.0...v0.28.1
[0.28.0]: https://github.com/dsalvado/shuttlescp/compare/v0.27.3...v0.28.0
[0.27.3]: https://github.com/dsalvado/shuttlescp/compare/v0.27.2...v0.27.3
[0.27.2]: https://github.com/dsalvado/shuttlescp/compare/v0.27.1...v0.27.2
[0.27.1]: https://github.com/dsalvado/shuttlescp/compare/v0.27.0...v0.27.1
[0.27.0]: https://github.com/dsalvado/shuttlescp/compare/v0.26.0...v0.27.0
[0.26.0]: https://github.com/dsalvado/shuttlescp/compare/v0.25.0...v0.26.0
[0.25.0]: https://github.com/dsalvado/shuttlescp/compare/v0.24.0...v0.25.0
[0.24.0]: https://github.com/dsalvado/shuttlescp/compare/v0.23.4...v0.24.0
[0.23.4]: https://github.com/dsalvado/shuttlescp/compare/v0.23.3...v0.23.4
[0.23.3]: https://github.com/dsalvado/shuttlescp/compare/v0.23.2...v0.23.3
[0.23.2]: https://github.com/dsalvado/shuttlescp/compare/v0.23.1...v0.23.2
[0.23.1]: https://github.com/dsalvado/shuttlescp/compare/v0.23.0...v0.23.1
[0.23.0]: https://github.com/dsalvado/shuttlescp/compare/v0.22.2...v0.23.0
[0.22.2]: https://github.com/dsalvado/shuttlescp/compare/v0.22.1...v0.22.2
[0.22.1]: https://github.com/dsalvado/shuttlescp/compare/v0.22.0...v0.22.1
[0.22.0]: https://github.com/dsalvado/shuttlescp/compare/v0.21.5...v0.22.0
[0.21.5]: https://github.com/dsalvado/shuttlescp/compare/v0.21.4...v0.21.5
[0.21.4]: https://github.com/dsalvado/shuttlescp/compare/v0.21.3...v0.21.4
[0.21.3]: https://github.com/dsalvado/shuttlescp/compare/v0.21.2...v0.21.3
[0.21.2]: https://github.com/dsalvado/shuttlescp/compare/v0.21.1...v0.21.2
[0.21.1]: https://github.com/dsalvado/shuttlescp/compare/v0.21.0...v0.21.1
[0.21.0]: https://github.com/dsalvado/shuttlescp/compare/v0.20.0...v0.21.0
[0.20.0]: https://github.com/dsalvado/shuttlescp/compare/v0.19.2...v0.20.0
[0.19.2]: https://github.com/dsalvado/shuttlescp/compare/v0.19.1...v0.19.2
[0.19.1]: https://github.com/dsalvado/shuttlescp/compare/v0.19.0...v0.19.1
[0.19.0]: https://github.com/dsalvado/shuttlescp/compare/v0.18.0...v0.19.0
[0.18.0]: https://github.com/dsalvado/shuttlescp/compare/v0.17.2...v0.18.0
[0.17.2]: https://github.com/dsalvado/shuttlescp/compare/v0.17.1...v0.17.2
[0.17.1]: https://github.com/dsalvado/shuttlescp/compare/v0.17.0...v0.17.1
[0.17.0]: https://github.com/dsalvado/shuttlescp/compare/v0.16.1...v0.17.0
[0.16.1]: https://github.com/dsalvado/shuttlescp/compare/v0.16.0...v0.16.1
[0.16.0]: https://github.com/dsalvado/shuttlescp/compare/v0.15.1...v0.16.0
[0.15.1]: https://github.com/dsalvado/shuttlescp/compare/v0.15.0...v0.15.1
[0.15.0]: https://github.com/dsalvado/shuttlescp/compare/v0.14.0...v0.15.0
[0.14.0]: https://github.com/dsalvado/shuttlescp/compare/v0.13.0...v0.14.0
[0.13.0]: https://github.com/dsalvado/shuttlescp/compare/v0.12.0...v0.13.0
[0.12.0]: https://github.com/dsalvado/shuttlescp/compare/v0.11.0...v0.12.0
[0.11.0]: https://github.com/dsalvado/shuttlescp/compare/v0.10.0...v0.11.0
[0.10.0]: https://github.com/dsalvado/shuttlescp/compare/v0.9.3...v0.10.0
[0.9.3]: https://github.com/dsalvado/shuttlescp/compare/v0.9.2...v0.9.3
[0.9.2]: https://github.com/dsalvado/shuttlescp/compare/v0.9.1...v0.9.2
[0.9.1]: https://github.com/dsalvado/shuttlescp/compare/v0.9.0...v0.9.1
[0.9.0]: https://github.com/dsalvado/shuttlescp/releases/tag/v0.9.0
