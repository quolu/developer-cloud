# P1 OsTransparentGate adapters

Contract: `devcloud_core::gate::OsTransparentGate` (install_stub / remove_stub_and_activate_local / is_stub).

## Linux (crates/gate-linux)
Rootless FUSE mount only over *evicted* folders. Root getattr answers without hydrating (parent `ls` is free); first lookup/readdir/read blocks while the core hydrates into staging on the same filesystem. Requests are then served via a dirfd on the staged dir, the mount is lazily detached (`fusermount3 -uz`), and the staged dir is renamed into place: native ext4 afterwards. Scanner comms get EAGAIN. Verify with scripts/poc-linux.sh (needs /dev/fuse).

## macOS (to validate on a real host)
No bind mounts, no kernel hook without entitlements. Candidates, in order: loopback `mount_webdav`/NFS userspace stub mounted by the user over the evicted dir (same lazy-detach swap), then autofs direct map. Checks: realpath, symlinks, .app/.xcresult after swap, Spotlight (.metadata_never_index on stubs).

## Windows (Cloud Filter API)
Sync root on Developer; evicted folder = dehydrated placeholder; FETCH_PLACEHOLDERS from non-scanner pid blocks, core hydrates, CfRevertPlaceholder then native NTFS. Scanner pids (SearchIndexer, SearchProtocolHost, MsMpEng) get ERROR_CLOUD_FILE_NOT_IN_SYNC-style failure instead of triggering a restore. Behavior reference: nextcloud/desktop cfapi (study only, clean-room, MIT).
