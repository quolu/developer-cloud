#!/bin/sh
# Real Core + MacGate end to end on macOS (rootless, temp dir). DEVCLOUD_BIN=<devcloud binary>
set -eu
BIN=${DEVCLOUD_BIN:?}; CLI=$BIN
T=$(mktemp -d); N=$(basename "$T")/Developer # mount counts: this run's folders only, not the user's own stubs
 trap 'kill $PID 2>/dev/null; umount -f "$T/Developer/p" 2>/dev/null; umount -f "$T/Developer/g" 2>/dev/null; rm -rf "$T"' EXIT
mkdir -p "$T/Developer/p/sub" "$T/share" "$T/state"
echo hello > "$T/Developer/p/sub/a.txt"; ln -s sub/a.txt "$T/Developer/p/link"; printf '#!/bin/sh\n' > "$T/Developer/p/run.sh"; chmod 755 "$T/Developer/p/run.sh"; git -C "$T/Developer/p" init -q
mkdir -p "$T/Developer/p/X.app/Contents/MacOS"; printf '<?xml version="1.0"?><plist version="1.0"><dict><key>CFBundleIdentifier</key><string>dev.devcloud.e2e</string></dict></plist>' > "$T/Developer/p/X.app/Contents/Info.plist"; printf '#!/bin/sh\n' > "$T/Developer/p/X.app/Contents/MacOS/X"
mkdir -p "$T/Developer/g"; git -C "$T/Developer/g" init -q
printf 'developer_root="%s/Developer"\nremote_root="%s/share"\nstate_dir="%s/state"\nidle_secs=0\n' "$T" "$T" "$T" > "$T/config.toml"
# A project created seconds ago still has fresh FS events that watchers (mds, git UIs) act on by stat-ing it, which restores a just-mounted
# stub. Real evictions follow >=24h of inactivity, so age the project first.
sleep ${AGE:-30}
DEVCLOUD_TRACE=1 "$BIN" "$T/config.toml" serve --evict-now p g >"$T/out.log" 2>"$T/err.log" & PID=$!
i=0; while ! grep -q ready "$T/out.log" 2>/dev/null && [ $i -lt 100 ]; do sleep 0.2; i=$((i+1)); done
TS(){ python3 -c "import time;t=time.time();print('%d.%03d'%(t%1000,(t*1000)%1000))"; }
echo "script t0=$(TS)"
echo "[0] evicted + stub mounted: $(grep -c 'evicted: Ok(true)' "$T/out.log") stub mounts=$(mount | grep -c "$N/p "); archive files: $(ls "$T/share" | tr '\n' ' ')"
echo "ls start $(TS)"; ls -l "$T/Developer" >/dev/null; echo "ls end $(TS)"; echo "[1] parent ls: staging dirs=$(ls -A "$T/Developer/.devcloud-staging" 2>/dev/null | wc -l) (expect 0)"
ls -lR "$T/Developer/p" >/dev/null; stat "$T/Developer/p/sub/a.txt" >/dev/null; cat "$T/Developer/p/.metadata_never_index"
[ "$(mount | grep -c "$N/p ")" = 1 ] && [ -z "$(ls -A "$T/Developer/.devcloud-staging" 2>/dev/null)" ] && echo "[1b] listing/stat/Spotlight opt-out restore nothing PASS" || { echo "[1b] FAIL" >&2; cat "$T/err.log"; exit 1; }
# tccd and LaunchServices read a bundle's Info.plist by themselves: served at once, never a restore
[ "$(plutil -extract CFBundleIdentifier raw "$T/Developer/p/X.app/Contents/Info.plist")" = dev.devcloud.e2e ] && [ "$(mount | grep -c "$N/p ")" = 1 ] && ! grep -q "restore start p" "$T/err.log" && echo "[1c] bundle Info.plist without a restore PASS" || { echo "[1c] FAIL" >&2; cat "$T/err.log"; exit 1; }
S=$(date +%s); echo "cat at $(date +%S).$(python3 -c "import time;print(int(time.time()*1000)%1000)")" ; [ "$(cat "$T/Developer/p/sub/a.txt")" = hello ] && echo "[2] child read PASS ($(( $(date +%s)-S ))s)"
sleep 1
echo "[3] webdav mounts after (expect 0): $(mount | grep -c "$N/p ")"
[ "$(readlink "$T/Developer/p/link")" = sub/a.txt ] && [ -x "$T/Developer/p/run.sh" ] && git -C "$T/Developer/p" status --porcelain >/dev/null && echo "[4] symlink/exec/git PASS"
# .git shield: a reader working elsewhere gets nothing and restores nothing; one working inside restores (also proves no cached 404)
if (cd "$T" && cat "$T/Developer/g/.git/HEAD") >/dev/null 2>&1 || [ "$(mount | grep -c "$N/g ")" != 1 ]; then echo "[6] FAIL: scanner read was served" >&2; cat "$T/err.log"; exit 1; fi
if (cd "$T/Developer/g" && git status --porcelain >/dev/null); then grep -q "restore start g (GET .git" "$T/err.log" && echo "[6] .git shield + trigger PASS" || { echo "[6] FAIL: trigger not logged" >&2; cat "$T/err.log"; exit 1; }; else echo "[6] FAIL: git in the repo" >&2; cat "$T/err.log"; exit 1; fi
[ -z "$CLI" ] || { echo "[5] state:"; "$CLI" "$T/config.toml" status; }
echo "=== trace ==="; cat "$T/err.log"
