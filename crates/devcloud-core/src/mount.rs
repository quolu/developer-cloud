//! Remounts the share when remote_root is unreachable (reboot, off-LAN period). Credentials come from the OS store, never from config.
use crate::{config::MountConfig, Error, Result};
use std::process::Command;

type PasswordFn = Box<dyn Fn(&str, &str) -> Option<String> + Send + Sync>;
static PASSWORDS: std::sync::OnceLock<PasswordFn> = std::sync::OnceLock::new();

/// The desktop app registers its OS-secret-store reader here (server, user) -> password; core itself never stores or logs secrets.
pub fn set_password_provider(f: PasswordFn) { let _ = PASSWORDS.set(f); }

/// `smb://user@host/share` -> (user, host)
#[cfg(target_os = "linux")]
fn smb_user_host(url: &str) -> Option<(String, String)> {
    let r = url.strip_prefix("smb://")?;
    let (u, rest) = r.split_once('@')?;
    Some((u.to_string(), rest.split('/').next()?.to_string()))
}

/// Is the share itself mounted? Decided by the mount (macOS: the mountpoint is on another device than its parent; Linux: the gvfs `smb-share:` folder on the way to remote_root exists), never by whether the archive subfolder exists (RC13 F1).
pub fn is_mounted(m: &MountConfig, remote_root: &std::path::Path) -> bool {
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::fs::MetadataExt;
        let _ = remote_root;
        let Some(mp) = m.mountpoint.as_ref() else { return false };
        return match (std::fs::metadata(mp), mp.parent().map(std::fs::metadata)) { (Ok(a), Some(Ok(b))) => a.dev() != b.dev(), _ => false };
    }
    #[cfg(target_os = "linux")]
    {
        let _ = m;
        return remote_root.ancestors().any(|a| a.file_name().is_some_and(|n| n.to_string_lossy().starts_with("smb-share:")) && a.is_dir());
    }
    #[cfg(windows)]
    { let _ = (m, remote_root); return true; } // UNC path: there is nothing to mount
}

/// Mounts the share only when remote_root is missing AND the share is not mounted already; a missing subfolder on a live mount is left for the caller to report (ArchiveMissing).
pub fn ensure_remote(m: &MountConfig, remote_root: &std::path::Path) -> Result<()> {
    if remote_root.is_dir() || is_mounted(m, remote_root) { return Ok(()); }
    ensure(m)
}

/// What to type for the prompt gio printed (the text after the last newline): the user name, an empty domain (gio then uses its default), the password.
/// gio asks only for what the URL leaves open: `smb://user@host/share` gets Domain then Password, a URL without a user gets User, Domain, Password.
#[cfg(target_os = "linux")]
fn gio_answer(prompt: &str, user: &str, pw: &str) -> Option<String> {
    let p = prompt.trim_start();
    if !p.trim_end().ends_with(':') { return None; }
    if p.starts_with("User") { Some(user.into()) } else if p.starts_with("Domain") { Some(String::new()) } else if p.starts_with("Password") { Some(pw.into()) } else { None }
}

/// Runs `gio mount` and answers its prompts one by one as they appear (English, so they are recognisable). The password goes through stdin only, never argv.
/// An unknown prompt gets EOF, so gio fails at once instead of waiting for ever.
#[cfg(target_os = "linux")]
fn answer_gio(share_url: &str, user: &str, pw: &str) -> Result<()> {
    use std::io::{Read, Write};
    let mut c = Command::new("gio").arg("mount").arg(share_url).env("LC_ALL", "C").env("LANGUAGE", "C")
        .stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()).spawn()?;
    let (mut stdin, mut out, mut err) = (c.stdin.take(), c.stdout.take().unwrap(), c.stderr.take().unwrap());
    let errs = std::thread::spawn(move || { let mut s = String::new(); let _ = err.read_to_string(&mut s); s });
    let (mut buf, mut chunk) = (String::new(), [0u8; 512]);
    loop {
        let n = out.read(&mut chunk)?;
        if n == 0 { break; }
        buf.push_str(&String::from_utf8_lossy(&chunk[..n]));
        let tail = buf.rsplit('\n').next().unwrap_or("").to_string(); // a prompt has no newline after it
        if tail.trim().is_empty() || !tail.trim_end().ends_with(':') { continue; }
        match (gio_answer(&tail, user, pw), stdin.as_mut()) {
            (Some(a), Some(i)) => { let _ = writeln!(i, "{a}"); let _ = i.flush(); buf.clear(); }
            _ => { stdin = None; buf.clear(); } // unknown prompt: EOF
        }
    }
    drop(stdin);
    let st = c.wait()?;
    let e = errs.join().unwrap_or_default();
    if st.success() { Ok(()) } else { Err(Error::RemoteUnreachable(e.trim().to_string())) }
}

pub fn ensure(m: &MountConfig) -> Result<()> {
    #[cfg_attr(target_os = "macos", allow(unused_variables))]
    let run = |c: &mut Command| -> Result<()> {
        let o = c.output()?;
        if o.status.success() { Ok(()) } else { Err(Error::RemoteUnreachable(String::from_utf8_lossy(&o.stderr).trim().to_string())) }
    };
    #[cfg(target_os = "linux")]
    {
        // Rootless GVFS. With a provider (the app) the password is piped to gio's prompts (never argv); without one gio uses its own libsecret entry.
        let pw = smb_user_host(&m.share_url).and_then(|(u, h)| PASSWORDS.get().and_then(|f| f(&h, &u)));
        let Some(pw) = pw else { return run(Command::new("gio").arg("mount").arg(&m.share_url)) };
        let user = smb_user_host(&m.share_url).map(|x| x.0).unwrap_or_default();
        return answer_gio(&m.share_url, &user, &pw);
    }
    #[cfg(target_os = "macos")]
    {
        let mp = m.mountpoint.as_ref().ok_or_else(|| Error::Invalid(crate::Problem::MountpointRequired))?;
        std::fs::create_dir_all(mp)?;
        return mount_smbfs(&m.share_url, mp);
    }
    #[cfg(windows)]
    { let _ = (m, run); return Ok(()); } // UNC path + Credential Manager: nothing to mount
}

/// The Keychain password through the `security` tool (generic item of the app, else the v1 internet password), trailing newline included. None = not found.
#[cfg(target_os = "macos")]
fn keychain_tool_password(user: &str, host: &str) -> Option<Vec<u8>> {
    let mut pw = Command::new("security").args(["find-generic-password", "-w", "-a", user, "-s", &format!("devcloud-smb:{host}")]).output().ok()?;
    if !pw.status.success() { pw = Command::new("security").args(["find-internet-password", "-w", "-a", user, "-s", host, "-r", "smb "]).output().ok()?; }
    pw.status.success().then(|| { let mut v = pw.stdout; while v.last() == Some(&b'\n') { v.pop(); } v })
}

/// mount_smbfs has no Keychain lookup: it prompts on a controlling tty. Feed it the login-Keychain password over a pty
/// (`script`), so no plaintext file or argv ever holds the password. Needs the unlocked GUI-session Keychain (run as a LaunchAgent).
#[cfg(target_os = "macos")]
fn mount_smbfs(url: &str, mp: &std::path::Path) -> Result<()> {
    use std::{io::Write, process::Stdio};
    let unc = url.replacen("smb:", "", 1);
    let (user, host) = unc.trim_start_matches('/').split_once('@').and_then(|(u, r)| Some((u, r.split('/').next()?))).ok_or_else(|| Error::Invalid(crate::Problem::ShareUrlInvalid))?;
    // The desktop app registers an in-process reader of its own secret-store item (its ACL trusts the app, so no dialog). The `security` tool is not on that ACL:
    // asking it makes macOS stop on a login-keychain dialog. It stays only as the fallback when no provider is set (v1 installs, the CLI daemon).
    let pw = match PASSWORDS.get() {
        Some(f) => f(host, user).map(String::into_bytes),
        None => keychain_tool_password(user, host),
    };
    let Some(pw) = pw else {
        // no stored password: still try (guest / Kerberos / password-less share), the server's own answer decides; -N = never prompt
        let o = Command::new("mount_smbfs").args(["-N", "-o", "nobrowse"]).arg(&unc).arg(mp).output()?;
        return if o.status.success() && mp.read_dir().is_ok() { Ok(()) } else { Err(smb_failure(&String::from_utf8_lossy(&o.stderr), false, "")) };
    };
    let mut c = Command::new("script").args(["-q", "/dev/null", "mount_smbfs", "-o", "nobrowse"]).arg(&unc).arg(mp)
        .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    let mut i = c.stdin.take().unwrap();
    std::thread::sleep(std::time::Duration::from_secs(1)); // wait for the Password prompt; shortcut: fixed delay, upgrade to reading the pty if flaky
    // A closed pipe means mount_smbfs already exited without asking for a password (it could not connect, e.g. while the Local Network prompt is pending): its own output tells why.
    let gone = i.write_all(&pw).and_then(|_| i.write_all(b"\n")).err().is_some_and(|e| e.kind() == std::io::ErrorKind::BrokenPipe); // keep stdin open until it exits, else script sends EOF and eats the line
    let o = c.wait_with_output()?;
    if o.status.success() && mp.read_dir().is_ok() { Ok(()) } else { Err(smb_failure(&format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)), gone, &String::from_utf8_lossy(&pw))) }
}

/// Why a mount_smbfs run failed. While the app's Local Network permission is pending or denied macOS answers LAN sockets with "No route to host" / "Operation not permitted" and the child
/// exits before asking for the password. A wrong address or a sleeping NAS gives the same signs, so the error (code local_network) carries the tool's own text and the app words both causes.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn smb_failure(output: &str, pipe_closed: bool, secret: &str) -> Error {
    // The child runs on a pty: written before its prompt turned echo off, the password comes back in the output. It never goes into an error text; the prompt line goes too.
    let clean = if secret.is_empty() { output.to_string() } else { output.replace(secret, "") };
    let output = clean.lines().filter(|l| !l.to_ascii_lowercase().contains("password for")).collect::<Vec<_>>().join("\n");
    let o = output.to_ascii_lowercase();
    if pipe_closed || o.contains("no route to host") || o.contains("operation not permitted") { Error::LocalNetwork(output.trim().to_string()) } else { Error::RemoteUnreachable(output.trim().to_string()) }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn local_network_signs_name_the_permission_and_other_failures_keep_their_text() {
        for (out, closed) in [("", true), ("mount_smbfs: server connection failed: No route to host", false), ("Operation not permitted", false)] {
            let e = smb_failure(out, closed, "");
            assert_eq!((e.code(), e.detail()), ("local_network", out.trim().to_string()), "{out}");
        }
        let e = smb_failure("mount_smbfs: Unknown host\n", true, "");
        assert_eq!((e.code(), e.detail().as_str()), ("local_network", "mount_smbfs: Unknown host"));
        let e = smb_failure("mount_smbfs: authentication error\n", false, "");
        assert_eq!((e.code(), e.detail().as_str()), ("remote_unreachable", "mount_smbfs: authentication error"));
    }

    /// An echoed password (written before the prompt turned echo off) and the prompt line never reach the error text, in either branch.
    #[test]
    fn echoed_password_and_prompt_line_are_dropped() {
        let out = "Password for nas:secret123\r\nmount_smbfs: server connection failed: No route to host";
        let other = "Password for nas:secret123\r\nmount_smbfs: authentication error";
        for (o, code) in [(out, "local_network"), (other, "remote_unreachable")] {
            let e = smb_failure(o, false, "secret123");
            let d = e.detail();
            assert_eq!(e.code(), code);
            assert!(!d.contains("secret123") && !d.to_lowercase().contains("password"), "{d}");
            assert!(d.starts_with("mount_smbfs:"), "{d}");
        }
    }
}
