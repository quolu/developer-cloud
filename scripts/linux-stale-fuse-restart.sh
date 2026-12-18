#!/bin/sh
# Live check (needs /dev/fuse + fusermount3): evict a project in a TEMP dir, kill -9 the daemon, restart it,
# expect: no EEXIST crash, stub remounted, transparent hydration still works. Usage: linux-stale-fuse-restart.sh /path/to/devcloud
set -eu
BIN=$(readlink -f "$1"); T=$(mktemp -d /tmp/dc-stale-fuse.XXXXXX); P=$T/dev/p1
mkdir -p "$T/dev/p1/src" "$T/remote" "$T/state"; echo hello > "$P/src/a.txt"
cat > "$T/config.toml" <<EOF
developer_root = "$T/dev"
remote_root = "$T/remote"
state_dir = "$T/state"
idle_secs = 86400
EOF
cleanup() { kill -9 $D 2>/dev/null || true; fusermount3 -uz "$P" 2>/dev/null || true; rm -rf "$T"; }; trap cleanup EXIT
"$BIN" "$T/config.toml" serve --evict-now p1 > "$T/d1.log" 2>&1 & D=$!
for i in $(seq 100); do mountpoint -q "$P" 2>/dev/null && break; sleep 0.1; done
mountpoint -q "$P" || { echo "FAIL: stub not mounted"; cat "$T/d1.log"; exit 1; }
kill -9 $D; sleep 0.5
stat "$P" 2>&1 | grep -q "not connected" && echo "dead mount reproduced (ENOTCONN)" || echo "note: mount did not go dead"
"$BIN" "$T/config.toml" serve > "$T/d2.log" 2>&1 & D=$!
for i in $(seq 100); do mountpoint -q "$P" 2>/dev/null && break; sleep 0.1; done
kill -0 $D || { echo "FAIL: daemon exited"; cat "$T/d2.log"; exit 1; }
grep -q "File exists" "$T/d2.log" && { echo "FAIL: EEXIST"; exit 1; }
mountpoint -q "$P" || { echo "FAIL: stub not remounted"; exit 1; }
[ "$(cat "$P/src/a.txt")" = hello ] || { echo "FAIL: hydration"; exit 1; }
echo PASS
