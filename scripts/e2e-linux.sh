#!/bin/sh
# Real Core + LinuxGate end to end on a Linux host with /dev/fuse (rootless, temp dir). DEVCLOUD_BIN=<devcloud binary>
set -eu
OK=0 # the checks below that passed; the script fails unless all 5 did, so CI cannot read a printed FAIL as green
BIN=${DEVCLOUD_BIN:?}; CLI=$BIN
T=$(mktemp -d); # each cleanup step may fail (the daemon already gone, p no longer mounted): under set -e that would turn a passing run into exit 1
trap 'kill $PID 2>/dev/null || true; fusermount3 -uz "$T/Developer/p" 2>/dev/null || true; rm -rf "$T" || true' EXIT
PFS=$(stat -f -c %T "$T"); NATIVE_OF() { [ "$(stat -f -c %T "$1")" = "$PFS" ]; } # "native" = the host's own filesystem type (ext4, overlayfs, ...), i.e. what the temp dir sits on, never a fixed list and never the FUSE stub
mkdir -p "$T/Developer/c/sub"; echo c > "$T/Developer/c/sub/f.txt"; git -C "$T/Developer/c" init -q
mkdir -p "$T/Developer/p/sub" "$T/Developer/q/d" "$T/share" "$T/state"; echo old > "$T/Developer/q/d/old.txt"
echo hello > "$T/Developer/p/sub/a.txt"; ln -s sub/a.txt "$T/Developer/p/link"; printf '#!/bin/sh\n' > "$T/Developer/p/run.sh"; chmod 755 "$T/Developer/p/run.sh"; git -C "$T/Developer/p" init -q
printf 'developer_root="%s/Developer"\nremote_root="%s/share"\nstate_dir="%s/state"\nidle_secs=0\n' "$T" "$T" "$T" > "$T/config.toml"
DEVCLOUD_TRACE=1 "$BIN" "$T/config.toml" serve --evict-now p q c >"$T/out.log" 2>"$T/err.log" & PID=$!
i=0; while ! grep -q ready "$T/out.log" 2>/dev/null && [ $i -lt 100 ]; do sleep 0.2; i=$((i+1)); done
echo "[0] evicted + stub mounted: $(grep -c 'evicted p: Ok(true)' "$T/out.log") fs=$(stat -f -c %T "$T/Developer/p"); archive files: $(ls "$T/share" | tr '\n' ' ')"
ls -l "$T/Developer" >/dev/null; echo "[1] parent ls: staging dirs=$(ls -A "$T/Developer/.devcloud-staging" 2>/dev/null | wc -l) (expect 0)"
find "$T/Developer/p" >/dev/null; stat "$T/Developer/p/sub/a.txt" >/dev/null
[ "$(readlink "$T/Developer/p/link")" = sub/a.txt ] && [ "$(stat -c %s "$T/Developer/p/sub/a.txt")" = 6 ] && ! NATIVE_OF "$T/Developer/p" && [ -z "$(ls -A "$T/Developer/.devcloud-staging" 2>/dev/null)" ] && { echo "[8] list/stat/readlink restore nothing PASS"; OK=$((OK+1)); }
S=$(date +%s); [ "$(cat "$T/Developer/p/sub/a.txt")" = hello ] && { echo "[2] child read PASS ($(( $(date +%s)-S ))s)"; OK=$((OK+1)); }
sleep 1
echo "[3] fs after: $(stat -f -c %T "$T/Developer/p")"
[ "$(readlink "$T/Developer/p/link")" = sub/a.txt ] && [ -x "$T/Developer/p/run.sh" ] && git -C "$T/Developer/p" status --porcelain >/dev/null && NATIVE_OF "$T/Developer/p" && { echo "[4] symlink/exec/git PASS"; OK=$((OK+1)); }
# [7] a shell whose cwd is inside the evicted stub: restore, then git works and getcwd stays valid (no lazy detach), and the folder ends native once the shell leaves
[ "$(stat -f -c %T "$T/Developer/c")" != "$PFS" ] || echo "[7] c was not evicted"
CWD_OK=$(cd "$T/Developer/c" && ls >/dev/null && git status --porcelain >/dev/null 2>&1 && git rev-parse --show-toplevel >/dev/null 2>&1 && pwd >/dev/null 2>&1 && echo yes || echo no)
sleep 2
[ "$CWD_OK" = yes ] && NATIVE_OF "$T/Developer/c" && { echo "[7] cd <evicted> && git status PASS native=$(stat -f -c %T "$T/Developer/c")"; OK=$((OK+1)); } || echo "[7] FAIL cwd_ok=$CWD_OK"
echo "[6] first access is a WRITE (project q):"; echo data > "$T/Developer/q/new.txt" && mkdir "$T/Developer/q/nd" && mv "$T/Developer/q/d/old.txt" "$T/Developer/q/nd/moved.txt" && ln -s nd "$T/Developer/q/lnk" && sleep 1 && [ "$(cat "$T/Developer/q/new.txt")" = data ] && [ "$(cat "$T/Developer/q/nd/moved.txt")" = old ] && [ "$(readlink "$T/Developer/q/lnk")" = nd ] && NATIVE_OF "$T/Developer/q" && { echo "PASS native=$(stat -f -c %T "$T/Developer/q")"; OK=$((OK+1)); } || echo FAIL
[ -z "$CLI" ] || { echo "[5] state:"; "$CLI" "$T/config.toml" status; }
echo "=== trace ==="; cat "$T/err.log"
[ "$OK" = 5 ] || { echo "e2e-linux: $OK of 5 checks passed" >&2; exit 1; }
