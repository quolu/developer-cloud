#!/bin/sh
# usage: packaging/macos/zip.sh <out.zip> [dir with "Developer Cloud.app" and devcloud, default dist]
# One zip with the app and the CLI side by side; ditto keeps the signature, symlinks and the stapled ticket.
set -eu
OUT=$1; SRC=${2:-dist}
S=$(mktemp -d); trap 'rm -rf "$S"' EXIT
ditto --norsrc --noextattr "$SRC/Developer Cloud.app" "$S/Developer Cloud.app"
cp "$SRC/devcloud" "$S/devcloud"
rm -f "$OUT"; ditto -c -k --norsrc --noextattr "$S" "$OUT" && echo "built $OUT"
