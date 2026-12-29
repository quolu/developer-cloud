<p align="center">
  <img src="https://raw.githubusercontent.com/quolu/developer-cloud/main/.github/og.png" width="1280" alt="Developer Cloud — Two Eurasian red squirrels tending a spacious timber workbench linked by a wooden footbridge to a cliffside stone vault">
</p>
<p align="center"><em>A spacious timber workbench and a cliffside granite vault sealed with amber wax — keep only active work on local SSD while idle projects rest intact on your own NAS.</em></p>

# Developer Cloud

[![CI](https://github.com/quolu/developer-cloud/actions/workflows/ci.yml/badge.svg)](https://github.com/quolu/developer-cloud/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/quolu/developer-cloud)](https://github.com/quolu/developer-cloud/releases/tag/v2.1.2)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)
[![Platforms](https://img.shields.io/badge/platforms-macOS%20%7C%20Windows%20%7C%20Linux-informational)](#quick-start)
[![Languages](https://img.shields.io/badge/languages-43-success)](#languages)

**English** · [日本語](README.ja.md)

[Product Site](https://kitepon.dev/en/products/developer-cloud/) · [Download v2.1.2](https://github.com/quolu/developer-cloud/releases/tag/v2.1.2) · [SHA256SUMS](https://github.com/quolu/developer-cloud/releases/download/v2.1.2/SHA256SUMS) · [How It Works](#how-it-works) · [macOS Notes](#macos-permissions-honestly) · [CHANGELOG](CHANGELOG.md) · [SECURITY](SECURITY.md) · [CONTRIBUTING](CONTRIBUTING.md) · [kitepon.dev](https://kitepon.dev/en/)

> **Free your SSD without breaking a single project path.**
> Offload idle project directories to a single SHA-256 read-back verified `.tar.zst` archive on your own NAS or external drive. Browse directories cold via the local tree manifest; open any file and the whole native folder restores in place — zero cloud, zero account, zero telemetry.

Created by [Quo](https://x.com/QLyun35332) at [kitepon.dev](https://kitepon.dev/en/).

---

**Free up local disk space without changing how you work.** Developer Cloud watches your projects folder. A project you have not touched for a day is packed into one archive on storage you choose (a NAS share, an external drive, any mounted folder) and removed from your disk. The moment anything opens it (your editor, a terminal, an AI agent) it is restored whole, as a normal native folder, and you carry on.

- **Active folders are plain folders.** APFS / NTFS / ext4, with symlinks, executable bits, `.app` bundles and git state exactly as they were. No placeholder files, no sync client in the way.
- **Only the latest copy exists.** One `<project>.tar.zst` (+ a small `.meta.json`) per project. No history, no backups, no trash copy. It is written to a temp file, read back and checked by SHA-256, then renamed over the old one. Your local folder is deleted only after that.
- **Nothing is sent anywhere.** No account, no telemetry, no cloud service. Passwords for network shares live in the system's own secret store (Keychain, Credential Manager, Secret Service), never in a file or a log.
- **Safe by default.** A folder is never moved while a program has files open or its working directory inside, while it is the base of a live `git worktree`, or while pinned.

| | Linux | macOS | Windows |
|---|---|---|---|
| Desktop app (tray / menu bar) | yes | yes | yes |
| How evicted folders are intercepted | rootless FUSE mount | loopback WebDAV mount | Cloud Filter API |
| Needs | `fuse3` | nothing extra | nothing extra |

## Quick start

1. Download the package for your system from the [releases page](https://github.com/quolu/developer-cloud/releases) (or build it, see below).
2. Start **Developer Cloud**:
   - **Linux** (Debian 12 / Ubuntu 22.04 or newer, glibc 2.35 or newer): unpack the tarball, run `./install.sh`, then start *Developer Cloud* from your menu. The tray icon needs a StatusNotifier host (KDE; GNOME with the AppIndicator extension).
   - **macOS** (12 or newer, Apple silicon and Intel): unzip, drag `Developer Cloud.app` to Applications and open it. It lives in the menu bar. The zip also holds the `devcloud` command; copy it to `/usr/local/bin` if you want it. The release is signed with a Developer ID and notarized, so it opens without a Gatekeeper warning.
   - **Windows**: unzip and run `DeveloperCloud.exe`. It lives in the notification area.
3. The setup wizard asks for your projects folder, where idle folders should go (a folder, or an SMB share with a *Test connection* button) and how long "idle" is. About two minutes.
4. Leave it running. The dashboard shows how much space was freed and lets you pin, evict or restore a project by hand, or pause eviction. Pausing only stops background eviction: opening an evicted folder still restores it.

The headless `devcloud` command (servers, scripts) shares the same config and talks to the running app:

```
devcloud [config.toml] status | mirror <p> | evict <p> | hydrate <p> | pin <p> | unpin <p> | pause | resume | stop
devcloud [config.toml] serve [--evict-now <project>...]   # daemon without the window
```

The config lives in your per-user config folder (`~/.config/devcloud`, `~/Library/Application Support/devcloud`, `%APPDATA%\devcloud`); see `examples/config.toml` for every setting.

## Languages

The desktop app speaks 43 languages (ja, en, zh-Hans, zh-Hant, ko, es, es-419, fr, fr-CA, de, it, pt-BR, pt-PT, nl, ru, uk, pl, tr, vi, th, id, ms, hi, bn, ta, te, mr, gu, kn, ml, pa, ca, cs, da, el, fi, hr, hu, nb, ro, sk, sl, sv) and follows the system language (English when your system language has no catalog). Pick another in Settings (or in the wizard); it applies at once, tray included. Text is drawn with fonts installed on your OS, with egui's small built-in fallback fonts bundled under their own licences (see [third-party notices](packaging/notices/THIRD_PARTY_NOTICES.txt)). To add or fix a translation, edit `crates/devcloud-app/i18n/<id>.json` and run `python3 scripts/check-i18n.py`.

## macOS permissions, honestly

macOS treats the local mount that stands in for an evicted folder as a *network volume*. The first time each app (Terminal, Xcode, an editor, an AI tool) opens an evicted folder, macOS asks once whether that app may access network volumes. Choose Allow; macOS remembers it per app. The release build keeps one stable Developer ID signature across updates, so it is not asked again after an upgrade (a build you make yourself is ad-hoc signed and is asked again after every rebuild).

- A background helper (a launchd job, a script run by another service) gets no prompt and is refused. Allow it under System Settings > Privacy & Security (Network Volumes, or Full Disk Access).
- A Finder window that shows an evicted folder closes (or jumps to the parent folder) when the folder is restored, because the network volume it shows is replaced by the real folder; reopen it.
- A file opened while the folder is still a network volume shows "Locked" in its title until you save once; macOS may also show its version-history notice. Your edits are saved.

## How it works

```
tray / menu bar + on-demand window (devcloud-app)  ─┐
devcloud CLI ───────────────────────────────────────┼─ local control socket (0600) ─ devcloud-core
                                                    │      activity DB · safety guard · archive engine
OS gate: FUSE | WebDAV | Cloud Filter ──────────────┘             │
                                                          your archive folder / share
```

Idle time comes from Developer Cloud's own activity database plus the newest file time in the tree, not from OS access times; a busy folder restarts its idle clock. The design notes are in `docs/` (start with `docs/architecture.md`).

## Build and test

Rust 1.89 or newer. No GTK/WebKit/AppIndicator development packages are needed on Linux.

```
cargo test --workspace                                              # Linux
cargo test -p devcloud-core -p gate-macos -p devcloud -p devcloud-app          # macOS
cargo test -p devcloud-core -p gate-windows -p devcloud -p devcloud-app        # Windows
sh packaging/linux/package.sh | sh packaging/macos/build-app.sh | packaging\windows\build.ps1
```

`scripts/e2e-*` run real end-to-end checks in temp folders (they never touch your projects). `scripts/check-licenses.py` and `scripts/check-leaks.sh` are the CI hygiene gates.

## Notes and limits

- macOS: the real caller is hidden behind `webdavfs_agent`, so there is no per-process scanner filter there; `nobrowse` and the `.metadata_never_index` stub keep Spotlight/Finder away, and reading `.git` restores only while a process has its working directory in the project (shielding evicted repos from background Xcode/IDE Git scanners; opening any other file restores as before).
- Windows: handles opened with `FILE_SHARE_DELETE` are not seen by the in-use probe.
- Known limitations in upstream libraries: on Linux, disabled buttons are still reported as enabled to screen readers (`accesskit_atspi_common` 0.18.1 drops the "enabled" state only for read-only text fields); on Linux text fields expose no AT-SPI EditableText, so a set-value request (voice control) works only on number fields; on macOS the tray icon has no accessible name (`tray-icon` 0.28 has no API for it; the tooltip is set).
- After a restore, anything written while it ran is kept: in the project, or in `<state folder's staging>/recovered/` when the name was taken. A `...-evict` folder there is a project folder that changed after it was archived and was kept instead of deleted. A `...-leftover` folder there is only a cut-off restore copy (delete it when the project folder is complete); other folders hold your files.
- Clean-room implementation under the MIT license; other projects (e.g. nextcloud/desktop cfapi) were read for behavior only.

License: [MIT](LICENSE) (bundled font notices: [packaging/notices/THIRD_PARTY_NOTICES.txt](packaging/notices/THIRD_PARTY_NOTICES.txt)). Contributions: [CONTRIBUTING.md](CONTRIBUTING.md). Security reports: [SECURITY.md](SECURITY.md). History: [CHANGELOG.md](CHANGELOG.md).
