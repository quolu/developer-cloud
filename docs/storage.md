# Storage backend (Port P3): any SMB3 / mounted share

Developer Cloud never talks SMB itself. `config.toml` points `remote_root` at a directory that is a mounted (or UNC) share; the Core only needs
read/write/rename/delete there. Hostnames, share names, user names and pins are runtime config only (this repo contains none).

Server contract that the Core already satisfies: archives are written to `<name>.tar.zst.tmp` then renamed over the live file
(`std::fs::rename`: `MoveFileExW(MOVEFILE_REPLACE_EXISTING)` on Windows, `rename(2)` elsewhere), so servers that refuse non-replacing renames
(Samba: NT_STATUS_OBJECT_NAME_COLLISION) work. If the server enforces SMB3 encryption, the OS client must negotiate it (per OS below).

## Credentials (port P4)

The app stores the SMB password in the OS secret store as service `devcloud-smb:<host>`, account `<user>` (host and user trimmed), from the setup wizard or Settings. The core reads that entry when it mounts. The per-OS tools below are only for a headless `devcloud serve` without the app.

## Conventions per OS (service account `<user>`, server `<host>`, share `<share>`; values come from the site, never from this repo)

| OS | remote_root | Credential store (never in config.toml, never in the repo) | Client setting |
|---|---|---|---|
| Windows | `\\<host>\<share>\<subdir>` (UNC, no drive letter, no mount step) | Credential Manager, target = `<host>` exactly as written in the UNC, user `<user>`; created per Windows account that runs the daemon (`cmdkey /add:<host> /user:<user> /pass:...` run by the secret-injection tool, not by hand) | Windows negotiates SMB3 encryption by itself when the server requires it |
| macOS | `<mountpoint>/<subdir>`, mountpoint a user-owned dir (e.g. `~/.devcloud/share`) mounted with `mount_smbfs -o nobrowse //<user>@<host>/<share> <mountpoint>`; the helper feeds the Keychain password over a pty (`script`) because `mount_smbfs -N` and `~/.nsmbrc`/`nsmb.conf` do not supply it; run the daemon as a LaunchAgent (unlocked GUI-session Keychain) | login Keychain internet password: server `<host>`, account `<user>`, protocol `smb ` | verified live; an SSH session cannot read the locked login Keychain |
| Linux | `/run/user/<uid>/gvfs/smb-share:server=<host>,share=<share>,user=<user>/<subdir>` after `gio mount smb://<user>@<host>/<share>` (rootless; no cifs-utils/autofs) | libsecret (what GVFS reads): `secret-tool store --label devcloud xdg:schema org.gnome.keyring.NetworkPassword user <user> server <host> protocol smb` | `~/.smb/smb.conf`: `client min protocol = SMB3`, `client smb encrypt = required` |

Mount helpers (so a reboot or off-LAN period heals by itself) are a daemon task: if `remote_root` is unreachable the Core fails fast
(`RemoteUnreachable`, 5 s probe) and never touches the local body; the next cycle retries.
