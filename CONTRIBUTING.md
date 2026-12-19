# Contributing

Thanks for helping. Developer Cloud moves people's project folders, so changes are judged by one question first: *can this lose or corrupt data?*

## Ground rules
- **One latest copy.** No history, `.bak`, `.old` or trash copies of archives. A local folder is deleted only after the archive was read back and its SHA-256 matched.
- **Every guard names what it protects** and clears by itself when that condition ends (see `docs/`). Do not add a refusal "to be safe" without saying what it protects.
- **Ports and states live in `docs/architecture.md`.** A change to a port, a state or a transition updates that file in the same PR.
- **Pause never blocks hydration.** Opening an evicted folder always restores it.
- **No secrets in files or logs.** Passwords go through the OS secret store only; log lines pass `events::redact`.
- **Permissive dependencies only** (MIT / Apache-2.0 / BSD / ISC / Zlib / Unlicense). `scripts/check-licenses.py` enforces it.
- **No private data in the repo**: real host names, addresses, user names, internal paths. `scripts/check-leaks.sh` enforces the generic cases.
- The product stays standalone: no telemetry, accounts or payment code.

## Workflow
1. Open an issue for anything bigger than a small fix.
2. `cargo test` for the crates of your platform (see README) must pass; add a test for new logic. Crash and recovery paths (state × event → next state) deserve a test each.
3. macOS and Windows code can only be verified on those systems: say in the pull request what you ran and where.
4. Keep the diff small and in the style of the surrounding code.

## Layout
`devcloud-core` (engine, control port, config) · `gate-linux|macos|windows` (one OS gate each) · `devcloud` (CLI + daemon runtime) · `devcloud-app` (tray, window, OS integration) · `packaging/` · `scripts/`.
