# P1 OsTransparentGate adapters

Contract: `devcloud_core::gate::OsTransparentGate` (install_stub / remove_stub_and_activate_local / is_stub).

## Linux (crates/gate-linux)
Rootless FUSE mount only over *evicted* folders. Root getattr answers without hydrating (parent `ls` is free); first lookup/readdir/read blocks while the core hydrates into staging on the same filesystem. Requests are then served via a dirfd on the staged dir, the mount is lazily detached (`fusermount3 -uz`), and the staged dir is renamed into place: native ext4 afterwards. Scanner comms get EAGAIN. Verify with scripts/poc-linux.sh (needs /dev/fuse).

## macOS (to validate on a real host)
No bind mounts, no kernel hook without entitlements. Candidates, in order: loopback `mount_webdav`/NFS userspace stub mounted by the user over the evicted dir (same lazy-detach swap), then autofs direct map. Checks: realpath, symlinks, .app/.xcresult after swap, Spotlight (.metadata_never_index on stubs).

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
