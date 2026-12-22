#!/bin/sh
# Fails if a tracked file contains something that must never be public: private LAN addresses, bot/agent ids, key material, inline passwords.
# Maintainers can add site-specific words (private host or user names) without publishing them: set LEAK_PATTERNS to an extended regex (CI reads it from a repository variable).
set -eu
cd "$(dirname "$0")/.."
GENERIC='(^|[^0-9.])(192\.168\.[0-9]+\.[0-9]+|10\.[0-9]+\.[0-9]+\.[0-9]+|172\.(1[6-9]|2[0-9]|3[01])\.[0-9]+\.[0-9]+)([^0-9]|$)|bot-[0-9a-f]{8}|-----BEGIN [A-Z ]*PRIVATE KEY-----|(password|passwd|secret|token)[[:space:]]*=[[:space:]]*"[A-Za-z0-9_/+.-]{6,}"'
fail=0
if git grep -nIE -e "$GENERIC" -- . ':!scripts/check-leaks.sh' ':!*.lock'; then fail=1; fi
if [ -n "${LEAK_PATTERNS:-}" ] && git grep -nIiE -e "$LEAK_PATTERNS" -- . ':!scripts/check-leaks.sh' | sed -E 's#https?://kitepon\.dev[^[:space:])"]*##g; s#kitepon\.dev##g' | grep -iE "$LEAK_PATTERNS"; then fail=1; fi
[ "$fail" = 0 ] && echo "leak check: clean" || { echo "leak check: FOUND the lines above" >&2; exit 1; }
