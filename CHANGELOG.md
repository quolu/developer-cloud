# Changelog

## 2.0.0
- Screen readers: a control that leaves the screen and returns gets a new accessibility id (ids stay stable while it stays), the wizard test announces only its outcome (not "checking"), and the Test button stays put while a long error scrolls. The focused field scrolls into view when rows above it come or go. Picking a language by keyboard closes the list, the list closes when the page scrolls, and the About link shows a focus ring.
- Every focusable or live widget in the wizard, Settings, dashboard and log has a fixed id (`fixed()` in `ui.rs`), so a row that appears or vanishes above it no longer drops keyboard focus: typing into Settings > Server keeps every character, focus stays on Back / Next / Start across steps, the wizard test result is one stable live label (Orca speaks every result). Tab inside the open language list scrolls the list; focus rings are visible on radios and links; a long test error shows a scrollbar; the macOS tray reason ends in "…" when shortened.
- Windows: *Restore now* can no longer hang when another program lists the folder meanwhile (every waiting listing is kept and released, the folder becomes plain NTFS after its row is LOCAL, and an interrupted restore keeps its data on restart). Renamed or deleted folders leave the list. Keyboard focus follows into any scrolled widget, Next / Back / Start keep focus, tabs and sort expose their selected state, the wizard test result is spoken once and its height is capped, and stored results follow a language switch.
- Usability fixes from the UX audit: SMB setup stores the password before testing and resolves the right share folder per OS (GVFS path on Linux, mount folder on macOS), screen-reader support (AccessKit) and OS clipboard, no wizard flash while the engine starts, readable localized log and error text, AA-contrast badges, a window-size-proof dashboard, About card, `devcloud --version`.
- **43 interface languages** (Japanese source plus 42 left-to-right locales, from `crates/devcloud-app/i18n/`). The language follows the system by default; Settings and the first-run wizard switch it live in every window and the tray, no restart, and store it as `language` in `config.toml` (empty = system). Scripts the UI needs are drawn with fonts already installed on the OS (nothing bundled). `scripts/check-i18n.py` keeps all catalogs in step in CI.
- **Desktop app** for Linux, macOS and Windows: tray / menu bar icon, first-run setup wizard (folder pickers, SMB share with *Test connection*, idle rules), dashboard (freed space, pin / evict now / restore now / open folder, pause), settings with a safe projects-folder switch, redacted activity log. The window exists only while open.
- **Control port**: one local socket for the app and the CLI; `devcloud` now talks to the running daemon and falls back to the files when none runs. New commands `hydrate`, `pause`, `resume`, `stop`.
- **Config**: atomic save, hot reload of idle time, compression level, archive folder, pins; per-user default location (v1 `~/.config/devcloud/config.toml` is still found). Password storage in the OS secret store.
- Pause stops only background eviction; restoring on open is never blocked.
- Single-instance lock; a second launch raises the first window.
- macOS: native process inspection instead of `lsof` (no more stalls on mounted stubs), bounded unmount, `Connection: close` after restore.
- Linux: stale FUSE mounts left by a killed daemon are detached at start.
- Crash recovery never treats an empty folder as a whole project; an interrupted eviction gets its body back.
- Windows: `svchost.exe` joins the default list of background programs that do not trigger a restore.
- First sighting of a project seeds its idle time from the newest file time, so stale projects are evicted right away.

## Before 2.0
- Headless daemon with the three OS gates (FUSE, WebDAV, Cloud Filter), single-latest-copy `tar.zst` archives with SHA-256 verification, safety guard (pins, worktrees, open handles), crash recovery.
