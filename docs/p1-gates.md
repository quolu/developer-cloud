# P1 OsTransparentGate adapters

Contract: `devcloud_core::gate::OsTransparentGate`, see architecture.md (port P1 and the project state table).

## Linux (crates/gate-linux)
Rootless FUSE mount only over *evicted* folders. Root getattr answers without hydrating (parent `ls` is free); first lookup/readdir/read blocks while the core hydrates into staging on the same filesystem. Requests are then served via a dirfd on the staged dir, the mount is lazily detached (`fusermount3 -uz`), and the staged dir is renamed into place: native ext4 afterwards. Scanner comms get EAGAIN. End-to-end check: scripts/e2e-linux.sh (needs /dev/fuse; CI runs it).

## macOS (crates/gate-macos)
An evicted folder is an empty dir with a rootless read-only loopback WebDAV mount on it (`mount_webdav -S -o nobrowse,rdonly`), served by one in-process HTTP server on 127.0.0.1. Parent-level stat/listing answers without restoring; the first real child access restores on a worker thread while request threads wait, then the staged folder is swapped in with `renamex_np(RENAME_SWAP)` and the mount is unmounted (bounded: 5 s plain, 10 s forced). Symlinks and .app/.xcresult bundles stay intact (plain APFS afterwards). Listener boundary (per-run secret, path normalisation): see architecture.md "P1 on macOS". Other apps reading an evicted folder get macOS's one-time Network Volumes prompt per app.

## Windows (Cloud Filter API)
Sync root on Developer; evicted folder = dehydrated placeholder; FETCH_PLACEHOLDERS from non-scanner pid blocks, core hydrates.

Restore ordering (RC4 W1): `CfRevertPlaceholder` waits for every in-flight FETCH_PLACEHOLDERS callback of the folder, so no callback may wait for the project lock that the restore holds.

| step | owner | what |
|---|---|---|
| callback arrives | `waiters.enter` | kept (many per project); `None` once the folder is filled = completed at once |
| fill | `remove_stub_and_activate_local` | rename staged folder into the placeholder, then `waiters.activate` releases ALL kept callbacks |
| row | `Core::hydrate` | state LOCAL is written before `settle` (data is in the folder) |
| native | `settle` | `CfRevertPlaceholder`, then `waiters.settled` |
| crash in settle | `recover` / next `hydrate` | LOCAL row + folder still a stub = retry `settle`, never EVICTED |

State x event: HYDRATING --fill ok--> LOCAL (placeholder) --settle ok--> LOCAL (native); HYDRATING --extract fail--> EVICTED (the placeholder may already hold part or all of the tree: the next restore MERGES into it, never replaces, and keeps a differing file's archive copy in recovered/; a folder that is not a stub and not what was archived is completed, never adopted as LOCAL); a caller that waited on the project lock during a failed restore gets that failure, only a new access retries; a staging .tmp left by any build is a pure archive extract on Windows and is deleted; LOCAL (placeholder) --crash--> LOCAL (placeholder) --recover/hydrate--> LOCAL (native). Scanner pids (SearchIndexer, SearchProtocolHost, MsMpEng) get ERROR_CLOUD_FILE_NOT_IN_SYNC-style failure instead of triggering a restore. Behavior reference: nextcloud/desktop cfapi (study only, clean-room, MIT).
