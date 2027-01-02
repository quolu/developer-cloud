# Developer Cloud architecture: ports and state machines

This is the canonical contract of the workspace. Every crate talks to another only through the ports below. Change this file in the same PR as any change to a port, a state, or a transition.

## Modules and ports

### Module graph

```mermaid
flowchart LR
  APP["devcloud-app"] -->|P2, P5| CORE["devcloud-core"]
  APP -->|"P6"| DESK["desktop session"]
  CLI["devcloud (CLI)"] -->|P2, P5| CORE
  CORE -->|P1| GATE["gate-linux / gate-macos / gate-windows"]
  GATE -->|"callbacks: hydrate, tree, queue_info_fill (macOS)"| CORE
  CORE -->|P3| REM["remote_root archives"]
  CORE -->|"P4 read"| CRED["OS secret store"]
  APP -->|"P4 write"| CRED
```

### Modules

| Module (crate) | Owns | Provides | Uses |
|---|---|---|---|
| `devcloud-core` | project rows (`<state_dir>/state.sqlite`), local tree manifests (`<state_dir>/trees/<project>~<8-hex-sha256(project)>.json`), per-project locks, archives in `remote_root`, event bus | P2, P5 server | P1, P3, P4 (read) |
| `gate-linux`, `gate-macos`, `gate-windows` | the stub over an evicted folder (FUSE mount / loopback WebDAV mount / cfapi placeholder) | P1 | P2 `hydrate`, `tree` & (macOS) `queue_info_fill` callbacks |
| `devcloud` (CLI) | nothing persistent | `devcloud serve` (headless daemon) | P2, P5 client |
| `devcloud-app` | window, tray, setup wizard, autostart entry, SMB password entries | P6 | P2, P4, P5 |

| Port | Provider -> consumer | Interface | State owner | Failure and self-exit |
|---|---|---|---|---|
| P1 OsTransparentGate | gate crate -> `devcloud-core` | `install_stub(dir)`, `remove_stub_and_activate_local(dir, staged)` (Ok = swap committed or, on Linux with holders, staged dir served live through FUSE until plain `fusermount3 -u` completes the swap; on Windows, satisfies active `FETCH_DATA` via `TRANSFER_DATA`, removes unmodified dehydrated child placeholders before moving staged files in (a file record corrupted by an earlier version is superseded first; a folder holding a corrupted directory record, which can be neither removed nor renamed, is moved to `.devcloud-staging/recovered/`, made again, and given back everything healthy), puts the removed placeholders back if the restore fails, gives every listed child placeholder one fixed 2-byte `FileIdentity` (cldflt.sys corrupts batch records after an identity of 134 bytes or more), and `settle(dir)` runs `CfRevertPlaceholder` recursively), `activation_pending(dir)`, `is_stub(dir)` (Windows: Cloud Filter reparse-tag / `CfGetPlaceholderStateFromAttributeTag` placeholder state, never `OFFLINE` alone), `is_attached(dir)`, `settle(dir)`, `fills_in_place()`; macOS answers a `GET` of a bundle's `Info.plist` (`tree::is_bundle_info`) from the bytes kept in the tree manifest, with no hydration and no wait, also while the folder is being restored (a manifest without those bytes: `503`, and callback `queue_info_fill(project)` reads them from the archive in the background, one archive at a time); metadata/listing queries (macOS `PROPFIND` `Depth: 0`/`1` & `HEAD`, Linux `getattr`/`lookup`/`readdir`/`readlink` with daemon `uid`/`gid` & `0o755`/`0o644` fallback, Windows `FETCH_PLACEHOLDERS` populating child placeholders) are answered via P2 `tree(project)` callback (`Arc<IndexedTree>` cached in RAM, never reading `state_dir`/`remote_root` directly) with zero hydration (`404`/`ENOENT` for absent paths); callback `hydrate(project, trigger)` (passing triggering op/rel/caller) runs only on real file-byte reads (macOS `GET` of existing non-probe files, subject to the passive `.git` scanner shield, Linux `open`, Windows `FETCH_DATA`) or Linux/Windows tree mutations (`NOTIFY_DELETE`/`NOTIFY_RENAME` on Windows; macOS WebDAV stubs are `rdonly` / `EROFS` until hydrated by `GET` or `HydrateNow`) from non-scanner, non-self callers (Linux: the request carries a thread id, so any thread under `/proc/self/task` is self and gets `EAGAIN` until the folder is restored; Windows: `ProcessId != std::process::id()`; Windows scanner matching unions `DEFAULT_SCANNERS` including ESET/Everything with `cfg.scanner_images` and strips `.exe` case-insensitively on both sides) | the OS stub at `<developer_root>/<project>` | Remote unreachable (including missing manifest while offline): metadata queries fail closed (`503` / `EHOSTUNREACH` / `STATUS_CLOUD_FILE_NETWORK_UNAVAILABLE` with `FLAG_NONE`, never falling back to `hydrate()`), and content access fails at once with an OS error; the next access retries. Stale mounts under `developer_root` are swept at gate start. `MarkerGate` (marker file `.devcloud-stub`) is a test double only: no shipped binary constructs it. |
| P2 DevCloudCore | `devcloud-core` -> app, `devcloud serve`, CLI | `Core::new` (daemon: `recover()`), `Core::offline` (no gate, no `recover()`), `restore_stubs`, `scan`/`status`, `pin`/`unpin`, `mirror_if_dirty`, `evict_at`, `hydrate` / `hydrate_with_trigger` (records sanitized `trigger` in `Event::ProjectStateChanged` on `EVICTED -> HYDRATING`), `tree`, `cycle`, `set_paused`, `reload_config`, `snapshot`, local tree manifest (`<state_dir>/trees/<project>~<8-hex-sha256(project)>.json` written atomically on mirror/evict, invalidated on `remote_sha` mismatch, deleted on `forget`, lazily backfilled from `.tar.zst` tar headers if missing, cached in RAM while evicted; it keeps the bytes of bundle `Info.plist` files up to 1 MiB each, and `queue_info_fill` adds them to a manifest written without them) | `state.sqlite` + `trees/*.json` + `locks/*.lock` | Per-project single flight. A local body is deleted only after the archive read-back matches. A folder is LOCAL only when it holds user data (see "Project states"). `SafetyGuard::external_worktree` resolves relative `gitdir`, strips `/.git`, and checks `symlink_metadata(wt_root)` AND `!gate.is_stub(wt_root)` so `devcloud-core` never self-hydrates evicted linked worktrees or blocks base repos whose linked worktrees are already evicted. `archive` uses an explicit walk handling Unix symlinks and Windows name-surrogate reparse links (`IO_REPARSE_TAG_SYMLINK`/`IO_REPARSE_TAG_MOUNT_POINT`, never WOF/Dedup/cfapi; failing closed on `FILE_ATTRIBUTE_OFFLINE`; skipping FIFOs/sockets; preserving empty dirs) via `tar::Builder::append_link` (GNU LongLink >100B, normalizing `\\?\`/`\??\`) and Windows `extract_verified` symlink/junction fallback without admin rights. `cycle()` backs off local mirror/evict I/O errors per `(project, fingerprint)` with a capped ceiling (`5m -> 15m -> 60m`, logging `Event::Error` once per `(project, fingerprint)` and excluding `RemoteUnreachable`/`LocalNetwork`/`Unsafe`/`Changed`), clearing immediately on fingerprint change, manual `EvictNow`/`mirror`, or `reload_config`. |
| P3 RemoteArchiveStorage | any mounted directory or SMB share -> `devcloud-core` | read/write/rename/delete of `<project>.tar.zst` and `<project>.meta.json` in `remote_root`; `test_remote` writes, reads back and deletes `.devcloud-probe-<nonce>`; optional `[mount]` re-mount (macOS `mount_smbfs` over a pty, Linux `gio mount`, Windows UNC); read-only SMB share discovery `mount::list_shares(server, user, password_override)` (validates trimmed `server`/`user`, bounded 15–20 s timeout; macOS `smbutil view` over a pty / `-N`, Linux `gio mount` + `gio list`, Windows non-interactive `WNetAddConnection2W` + `NetShareEnum` disconnecting `IPC$` only if newly connected, filtering to non-`$` Disk shares) and pre-save share-root mount `mount::mount_share_for_browse(...)` (reuses macOS `mountpoint` only when `statfs` `f_mntfromname` matches `user@server/share`, else mounts `rdonly` on an ephemeral temp dir cleaned up after pick; passwords come from `password_override` or P4 without writing P4, never argv, config, or logs) | the share owns availability; the core owns its objects | Unreachable (5 s probe) or share-list/browse timeout/auth failure: mirror/evict abort with local body untouched and next cycle retries; share discovery/browse returns `LocalNetwork`/`RemoteUnreachable`/`ShareUrlInvalid` (password stripped from output) while direct `share/folder` text entry stays usable. One latest copy, no history. |
| P4 HostCredentialStore | OS secret store -> `devcloud-app` (write) and `devcloud-core::mount` (read) | entry service `devcloud-smb:<host>`, account `<user>`; `store`/`has`/`get`/`delete`. `<host>` and `<user>` are always trimmed by the one key function every caller uses. | the user's login keychain / Credential Manager / Secret Service | Missing or locked store: the mount reports `credentials needed`; local folders stay untouched. Never in config.toml, state.sqlite, argv or logs. |
| P5 AppControlPort | running daemon (app or `devcloud serve`) -> app window, CLI | JSON lines over `<state_dir>/control.sock` (0600, Unix) or `127.0.0.1:<port>` + per-user token file (Windows: the token line is read with 5 s between reads and capped at 256 bytes, compared in constant time, else the connection is dropped; request lines are capped at 1 MiB; at most 64 connection threads). Ops: Ping, ShowDashboard, GetSnapshot, SubscribeEvents, Pin, Unpin, EvictNow, HydrateNow, SetPaused, GetConfig, TestRemote, SaveConfig, RestoreAllAndSave, SetAutostart, GetLogs, Shutdown. `Ping` and `ShowDashboard` answer whether the daemon has a window. | the running daemon | No daemon: the CLI runs `status`, `pin`, `unpin`, `mirror`, `pause`, `resume` on `Core::offline`; `evict` and `hydrate` exit with a usage error that says they need the app or `devcloud serve`. |
| P6 OsDesktopIntegration | `devcloud-app` platform modules -> UI | tray status, folder picker, open in file manager, autostart on/off (also cleans up any v1 headless service/agent/task on Linux, macOS, and Windows), P4 writes, explicit SMB labeling in Wizard & Settings (`Server -> User -> Password -> Share & folder -> macOS Mount folder`), non-blocking SMB share-list fetch (via P3 `mount::list_shares`) and two-phase native subfolder picker (background P3 `mount::mount_share_for_browse` -> main-thread `rfd` folder picker at the resolved share root -> ephemeral mount cleanup; rejects paths outside the share root with an inline error, maps in-share selection to `<share>/<subpath>` while keeping direct text edit available and never writing P4 during browse) | desktop session, autostart entry | No tray host: the app keeps running with window + IPC. Share-list or subfolder-picker failure reports an inline error and leaves the text field editable. |

### P1 on macOS: the loopback WebDAV listener

```mermaid
flowchart TD
  R["Reader (user app, tccd, Finder)"] --> K["webdavfs + webdavfs_agent"] --> L["gate-macos listener"]
  L -->|"bad secret or path"| X["401 / 404"]
  L -->|"folder already restored (Ready)"| S["bytes from the staged folder"]
  L -->|"listing, metadata"| T["P2 tree(project): local manifest"]
  L -->|"GET bundle Info.plist"| T
  T -->|"Info.plist bytes kept"| B["200 at once, no restore"]
  T -->|"older manifest, no bytes"| U["503 at once"] --> Q["P2 queue_info_fill: one archive at a time"] --> P3["P3 archive"]
  Q -->|"bytes"| T
  L -->|"GET any other existing file"| W["wait_ready"] --> H["P2 hydrate"] --> P3
  H -->|"staged folder"| S
```

- One in-process HTTP server on `127.0.0.1:<random port>`, mounted per evicted folder with `mount_webdav -S -o nobrowse,rdonly`; restore swaps with `renamex_np(RENAME_SWAP)`.
- Secret path: the per-run secret is 32 random bytes from the OS, kept in this process only. It reaches `mount_webdav -S -i` as the HTTP Basic password over a pty (`script`), written only when the tool prints its user-name / password prompt, so it is never in argv, the URL, the mount table or the keychain. `mount_webdav` is bounded (30 s); on a failure the whole tool, including the `webdavfs_agent` it started, is killed, the path is `umount -f`ed, and the project takes the EVICTING failure edge (aside restored).
- Boundary: the listener serves only the mounts this daemon made. A request must carry a per-run secret that is not visible to other users (not in the mount table, argv or the URL); anything else gets 401 (with `Connection: close`) and never starts a restore. Before the secret is proven a peer gets 5 s between reads, 8 KiB per line, 64 headers and no body read or allocated; after it a body over 64 KiB gets 413. At most 64 connection threads: more are closed at accept. Every response carries `Connection: close` (one request per connection), so idle mounts never hold a connection slot.
- Paths: the request path is percent-decoded once, split into `<project>/<rel>`, and `rel` is accepted only if every component is a normal name (no `..`, no root, no prefix). The served file must resolve inside the staged folder of that project; otherwise 404 and no restore.
- Spotlight opt-out & metadata-only browsing: `.metadata_never_index` and `.metadata_never_index_unless_rootfs` are served as existing 0-byte virtual files across all four paths until the folder is restored (`Phase::Stub | Working | Failed`) (`PROPFIND Depth: 0`, included in root `PROPFIND /<project>/` `Depth: 1` so `webdavfs.kext` never caches `ENOENT`, `HEAD` `200 OK`, and `GET` `200 OK` empty body with zero hydration), so Spotlight (`mds`) opts out of indexing evicted stub volumes. `PROPFIND` (`Depth: 0`/`1`, with `Depth: infinity` capped to `1`) and `HEAD` answer from P2 `tree(project)` with zero hydration (resolving in-tree relative symlinks with bounded hops); `GET` of missing paths or directories returns `404` with zero hydration; only `GET` of an existing file that is neither a probe nor a bundle's `Info.plist` triggers `wait_ready()` -> `Core::hydrate()`.
- Passive `.git` scanner shield (named protection: prevent background IDE/Xcode `WorkingCopyScanner` crawlers from silently hydrating evicted `.git` repos and destroying reclaimed disk space): on `GET` of `.git` or `.git/**` (exact component boundary, ASCII case-insensitive, excluding `.git/worktrees/**` so a linked worktree can hydrate its base repo; checking both raw `rel` and symlink-resolved `e.rel_path`, while leaving `.gitignore`/`.gitattributes`/`.gitmodules`/`.github/**` unshielded) during `Phase::Stub | Phase::Failed` (bypassed when `Phase::Working`), `MacGate` caps blocking `GET`s at `48` of `64` (`503` on overflow so `>= 16` slots remain free for re-entrant `PROPFIND`/`HEAD`/`OPTIONS`) and checks same-UID process `cwd` (`cdir` via serialized `safety::has_cwd_in`, zero negative caching, failing open on PID-list error, never holding `projects`/`phase` locks) against the precomputed canonical `<developer_root>/<project>` (component-wise `Path::starts_with`, never `canonicalize`/stat on the live WebDAV mount). If no process has `cwd` at or inside `<project>`, `MacGate` returns `404 Not Found` with zero hydration. Self-exit: entering `<project>` (`cd <proj> && git ...`, `git -C <proj> ...`), opening any non-`.git` project file (`README.md`, `Package.swift`, `*.xcodeproj`), or `HydrateNow` hydrates immediately (external non-`chdir` invocations like `git --git-dir=<proj>/.git` or local `git clone <proj> <dst>` from outside self-exit via `git -C`, `cd`, or `devcloud hydrate`).
- Trigger observability: all 3 OS gates pass the triggering operation/relative path (and caller basename on Linux/Windows) into `HydrateFn(project, trigger)` -> `Core::hydrate_with_trigger` (P5 `HydrateNow`/`RestoreAllAndSave` pass their op name), which records a sanitized (`redact()`, single-line, `<= 256` chars) optional `trigger` on `Event::ProjectStateChanged` (broadcast to `entries`, `logs`, and `SubscribeEvents`, and shown in the desktop Logs tab across all 43 locales).

### P1 on Windows: listing and restore

```mermaid
flowchart TD
  L[A program lists an evicted folder] --> FP[FETCH_PLACEHOLDERS]
  FP --> T[P2 tree: names, sizes, times]
  T --> C["Child placeholders, each with the same 2-byte FileIdentity"]
  R[A program reads a file, or HydrateNow] --> X[P2 extracts the archive into .devcloud-staging]
  X --> W[Waiting readers get their bytes]
  W --> D[Remove placeholders that have no local bytes]
  D -->|file record corrupt: error 363| S[Rewrite the record with SUPERSEDE, then remove it]
  D -->|folder record corrupt| A["Move the parent folder to .devcloud-staging/recovered, make it again, move healthy entries back"]
  S --> M
  A --> M
  D --> M[Move the extracted files in]
  M -->|ok| N[settle: placeholders become plain NTFS, project LOCAL]
  M -->|error| B[Put the removed placeholders back, project EVICTED]
```

## Project states (persisted in `state.sqlite`)

| State | Event | Condition | Next | Action / invariant |
|---|---|---|---|---|
| (new dir) | scan | top-level non-dot directory | LOCAL | `last_active = max_mtime(tree)` |
| LOCAL | pin / unpin | user | LOCAL | `pinned` flag; a pinned project is never evicted |
| LOCAL | evict eligible | not paused, idle >= `idle_secs`, safety guard OK, remote up | MIRRORING | single flight; write `.tar.zst.tmp`, read back SHA-256 |
| MIRRORING | verified | SHA-256 + atomic rename + post-check OK | EVICTING | move body aside to `.devcloud-staging/<p>.evict.tmp` |
| MIRRORING | failed / changed / restart | | LOCAL | sweep remote `*.tar.zst.tmp` / `*.meta.json.tmp` files only; body untouched |
| EVICTING | stub installed | aside fingerprint == row | EVICTED | delete aside |
| EVICTING | stub installed | aside changed after the archive | EVICTED | move aside to `recovered/`, never delete |
| EVICTING | stub failed | | LOCAL | rename aside back |
| EVICTING | restart | aside exists, dir missing, empty, or marker-only | LOCAL | remove any leftover `.devcloud-stub` marker and empty dir, restore aside before any `.tmp` sweep |
| EVICTING | restart | no aside, dir stub, missing, empty, or marker-only | EVICTED | remove any leftover `.devcloud-stub` marker, re-install stub |
| EVICTED | file-byte read / mutation / Restore | non-scanner, non-self caller (`GET` / `open` / `FETCH_DATA` / Linux or Windows mutation) or user `HydrateNow` | HYDRATING | single flight, remote up, extract to `<p>.tmp` with SHA-256 |
| EVICTED | metadata / listing / scanner probe | `PROPFIND` / `HEAD` / `getattr` / `lookup` / `readdir` / `readlink` / `FETCH_PLACEHOLDERS`, Spotlight virtual files, macOS external `.git` `GET` without in-project `cwd`, macOS `GET` of a bundle's `Info.plist`, or scanner/self-PID caller | EVICTED | answered from P2 `tree(project)` manifest (or `404`/refused for passive `.git` / scanners / self) without restore |
| EVICTED | daemon start (`restore_stubs`) | folder is a gate stub | EVICTED | nothing |
| EVICTED | daemon start | folder missing, empty, or holding only the `.devcloud-stub` marker | EVICTED | remove the marker, install the gate stub; never LOCAL |
| EVICTED | daemon start | folder holds files matching `row.fingerprint` | LOCAL | the folder is the live copy (restored by hand) |
| EVICTED | daemon start | folder holds stray files not matching `row.fingerprint` (e.g. written after reboot before stub mount) | EVICTED | move stray files to `.devcloud-staging/recovered/` (reported in Logs) and install the gate stub; never flip to LOCAL or overwrite the archive |
| HYDRATING | activated | swap committed (or Linux `activation_pending` live passthrough) | LOCAL | fingerprint recorded; writes in the old stub moved in or to `recovered/`; while `activation_pending` is true, `hydrate` treats the row as already active and `evict` returns `Error::Unsafe` |
| HYDRATING | activated | extracted archive SHA-256 differs from `row.remote_sha` | LOCAL | restore completes; `archive_changed` error event tells the user the newer archive came back |
| HYDRATING | failed | off-LAN / bad SHA / unmount error | EVICTED | sweep staging, stub stays, error returned at once |
| LOCAL / HYDRATING | restart | finished `.devcloud-staging/<p>.tmp` (no `.extracting` marker) and `dir` missing/empty (or stray-only) | LOCAL | complete the unfinished swap (`staged` -> `dir`, moving any post-unmount stray files in `dir` to `recovered/`) before `keep_leftover` / `.tmp` sweep; never leave `dir` empty in LOCAL |
| HYDRATING | restart | no finished `staged`, dir stub/missing/empty/marker-only | EVICTED | remove any leftover `.devcloud-stub` marker, re-install stub |
| HYDRATING | restart | no finished `staged`, dir holds files matching `row.fingerprint` | LOCAL | swap had completed |
| HYDRATING | restart | no finished `staged`, dir holds stray files not matching `row.fingerprint` | EVICTED | move stray files to `.devcloud-staging/recovered/` (logged) and re-install stub |

Offline CLI (no daemon) never changes a row to MIRRORING/EVICTING/EVICTED/HYDRATING except through `mirror` (LOCAL -> MIRRORING -> LOCAL).

## Daemon lifecycle (app and `devcloud serve`)

| State | Event | Condition | Next | Action |
|---|---|---|---|---|
| (launch) | lock held | peer answers with a window | (exit 0) | peer shows its window |
| (launch) | lock held | peer is headless (`devcloud serve`) | (exit 0) | the app tells the user, in its own dialog, that Developer Cloud runs as a background service and says to run `devcloud stop` (the shipped Linux/macOS service files restart only after a failure, and the Windows task only after a failed run, so a clean stop stays stopped) |
| (launch) | lock acquired, no config | | UNCONFIGURED | tray "Setup needed", wizard |
| (launch) | lock acquired, config | | STARTING | gate start, `recover()`, `restore_stubs()` |
| UNCONFIGURED | setup completed | config saved | STARTING | |
| STARTING | save settings | engine not up yet | STARTING | the request waits and is applied as SaveConfig once the engine is up; never a second engine |
| STARTING | started | remote up / down / paused | ONLINE / OFFLINE / PAUSED | 60 s lifecycle loop starts (one per process) |
| STARTING | start failed | no save queued | START_FAILED | error banner, config kept |
| STARTING | start failed | save queued during `STARTING` | STARTING | take the queued save and run `resave` (writes config, starts the engine once, always emits the `save` notice so the Save button never hangs) |
| START_FAILED | save settings | valid | STARTING | save config, start the engine once |
| ONLINE / OFFLINE / PAUSED | cycle failed | e.g. `developer_root` briefly unreadable | same | log line + Error event; next tick (60 s) retries; the loop never ends on an error |
| ONLINE | remote lost | | OFFLINE | in-flight mirror aborted, body untouched; background eviction walks skipped while offline (manual `EvictNow` still returns `RemoteUnreachable`) |
| OFFLINE | remote back | | ONLINE (PAUSED if paused) | |
| ONLINE / OFFLINE | pause / resume | | PAUSED / previous | restore stays active while paused |
| any running | save settings | `developer_root` unchanged | same | hot reload |
| any running | save settings | `developer_root` changed, 0 evicted | same | saved; "Restart now" |
| any running | save settings | `developer_root` changed, N evicted | same | refused; offer "Restore all, then switch" |
| any | quit / Shutdown | | (exit 0) | drain in-flight work, close IPC, release lock |
| any (app) | ShowDashboard event | | same | window shown; no event may drop a pending ShowDashboard |

## Release artifacts

| OS | Artifact | Contents | Requirement |
|---|---|---|---|
| Linux x86_64 | tar.gz, name carries the version | `devcloud-app`, `devcloud`, install.sh, .desktop, service unit, LICENSE, third-party notices | glibc baseline enforced by `scripts/check-glibc.sh` equals the README promise |
| macOS universal (arm64 + x86_64) | zip, name carries the version | `Developer Cloud.app` (LICENSE + notices in Resources), `devcloud` | Developer ID signed (hardened runtime) and notarized + stapled; the release job fails instead of uploading an ad-hoc build |
| Windows x86_64 | zip, name carries the version | `DeveloperCloud.exe`, `devcloud.exe`, LICENSE, third-party notices | |

Every Release carries `SHA256SUMS` for its artifacts.
