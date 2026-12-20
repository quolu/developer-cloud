# Security policy

## Reporting
Please report vulnerabilities privately through GitHub: **Security → Report a vulnerability** on this repository. Do not open a public issue for a security problem. You will get an answer within a few days.

## What matters most here
- **Data loss**: any path where a local folder is deleted or overwritten without a verified archive, or an archive overwritten by an empty folder.
- **Secret exposure**: passwords for network shares must only ever be in the OS secret store, never in config files, `state.sqlite`, command lines or logs.
- **Local privilege boundaries**: the control socket (`<state_dir>/control.sock`, mode 0600; on Windows loopback TCP guarded by a random token in a user-private file) and the macOS loopback WebDAV listener (`127.0.0.1:<random port>`, guarded by a per-run 32-byte HTTP Basic secret passed to `mount_webdav -S -i` over a pty — never in argv, URL, mount table, or keychain — with path traversal rejected with 404 before any restore) must be reachable only by the same OS user.

## Known limits
- **Archive folder trust**: the archive folder (`remote_root`, e.g. SMB share or external drive) is treated as trusted storage owned by the user. Every restore verifies the archive SHA-256 against its `.meta.json` and logs an `archive_changed` notice if it differs from the SHA-256 recorded locally at the last mirror, while still completing the restore so updates from another machine or user recovery are never blocked.
- The Windows control channel uses a token file instead of a named pipe with a user-SID ACL.
- Windows in-use detection does not see handles opened with `FILE_SHARE_DELETE`.

Supported: the latest release.
