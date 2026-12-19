#!/bin/sh
# Fails when a packaged Linux binary needs a GLIBC symbol newer than the build baseline (Ubuntu 22.04 = glibc 2.35; the build runs on Debian 12, glibc 2.36).
set -eu
MAX=${GLIBC_MAX:-2.35}
for f in "$@"; do
  objdump -T "$f" >/dev/null # a missing or unreadable binary must fail, not pass as "none"
  v=$(objdump -T "$f" | grep -o 'GLIBC_[0-9][0-9.]*' | sed 's/GLIBC_//' | sort -Vu | tail -1)
  echo "$f needs GLIBC_${v:-none} (max allowed $MAX)"
  [ -z "$v" ] || [ "$(printf '%s\n%s\n' "$v" "$MAX" | sort -V | tail -1)" = "$MAX" ] || { echo "error: $f needs glibc $v > $MAX" >&2; exit 1; }
done
