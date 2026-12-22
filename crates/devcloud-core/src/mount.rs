//! Remounts the share when remote_root is unreachable (reboot, off-LAN period). Credentials come from the OS store, never from config.
use crate::{config::MountConfig, Error, Result};
use std::process::Command;

mod browse;
pub use browse::{list_shares, mount_share_for_browse, BrowseMount};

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
    if p.starts_with("User") { Some(user.into()) } else if p.starts_with("Domain") { Some(String::new()) } else if p.starts_with("Password") && !pw.is_empty() { Some(pw.into()) } else { None }
}

/// Runs `gio mount` (`c`) and answers its prompts one by one as they appear (English, so they are recognisable). The password goes through stdin only, never argv,
/// and never into the error. An unknown prompt (or a password prompt without a password) gets EOF; the whole run is bounded and the child killed.
#[cfg(target_os = "linux")]
fn answer_gio(mut c: Command, user: &str, pw: &str, limit: std::time::Duration) -> Result<()> {
    use std::{io::Write, process::Stdio, sync::mpsc::{self, RecvTimeoutError}, time::Instant};
    let mut ch = c.env("LC_ALL", "C").env("LANGUAGE", "C").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    let (tx, rx) = mpsc::channel();
    read_chunks(ch.stdout.take().unwrap(), true, tx.clone());
    read_chunks(ch.stderr.take().unwrap(), false, tx);
    let mut stdin = ch.stdin.take();
    let (start, mut buf, mut err) = (Instant::now(), String::new(), String::new());
    loop {
        match limit.checked_sub(start.elapsed()).map(|left| rx.recv_timeout(left)) {
            Some(Ok((true, b))) => {
                buf.push_str(&String::from_utf8_lossy(&b));
                let tail = buf.rsplit('\n').next().unwrap_or("").to_string(); // a prompt has no newline after it
                if tail.trim().is_empty() || !tail.trim_end().ends_with(':') { continue; }
                match (gio_answer(&tail, user, pw), stdin.as_mut()) {
                    (Some(a), Some(i)) => { let _ = writeln!(i, "{a}"); let _ = i.flush(); }
                    _ => stdin = None, // unknown prompt: EOF
                }
                buf.clear();
            }
            Some(Ok((false, b))) => err.push_str(&String::from_utf8_lossy(&b)),
            Some(Err(RecvTimeoutError::Disconnected)) => break,
            Some(Err(RecvTimeoutError::Timeout)) | None => {
                let _ = ch.kill();
                let _ = ch.wait();
                return Err(Error::RemoteUnreachable("the server did not answer in time".into()));
            }
        }
    }
    drop(stdin);
    if ch.wait()?.success() || err.contains("Location is already mounted") { Ok(()) } else { Err(Error::RemoteUnreachable(scrub(err.trim(), pw))) }
}

#[cfg(target_os = "linux")]
fn scrub(text: &str, secret: &str) -> String { if secret.is_empty() { text.to_string() } else { text.replace(secret, "") } }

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
        let mut c = Command::new("gio");
        c.arg("mount").arg(&m.share_url);
        return answer_gio(c, &user, &pw, BROWSE_LIMIT);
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
    let unc = url.replacen("smb:", "", 1);
    let (user, host) = unc.trim_start_matches('/').split_once('@').and_then(|(u, r)| Some((u, r.split('/').next()?))).ok_or_else(|| Error::Invalid(crate::Problem::ShareUrlInvalid))?;
    // The desktop app registers an in-process reader of its own secret-store item (its ACL trusts the app, so no dialog). The `security` tool is not on that ACL:
    // asking it makes macOS stop on a login-keychain dialog. It stays only as the fallback when no provider is set (v1 installs, the CLI daemon).
    let pw = match PASSWORDS.get() {
        Some(f) => f(host, user).map(String::into_bytes),
        None => keychain_tool_password(user, host),
    };
    mount_smbfs_at(&unc.replace(' ', "%20"), mp, "nobrowse", pw, PROMPT_WAIT)
}

#[cfg(target_os = "macos")]
fn mount_smbfs_at(unc: &str, mp: &std::path::Path, opts: &str, pw: Option<Vec<u8>>, wait: std::time::Duration) -> Result<()> {
    let Some(pw) = pw else {
        // no stored password: still try (guest / Kerberos / password-less share), the server's own answer decides; -N = never prompt
        let mut c = Command::new("mount_smbfs");
        c.args(["-N", "-o", opts]).arg(unc).arg(mp);
        let r = run_with_password(c, b"", wait, wait)?;
        return if r.ok && mp.read_dir().is_ok() { Ok(()) } else { Err(smb_failure(&r.output, false, "")) };
    };
    let mut c = Command::new("script");
    c.args(["-q", "/dev/null", "mount_smbfs", "-o", opts]).arg(unc).arg(mp);
    let r = run_with_password(c, &pw, wait, if wait < PROMPT_WAIT { wait } else { RUN_LIMIT })?;
    if r.ok && mp.read_dir().is_ok() { Ok(()) } else { Err(smb_failure(&r.output, r.early, &String::from_utf8_lossy(&pw))) }
}

/// How long mount_smbfs may take to print its Password prompt (the SMB connect comes first), and to finish after the password.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
const PROMPT_WAIT: std::time::Duration = std::time::Duration::from_secs(30);
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
const RUN_LIMIT: std::time::Duration = std::time::Duration::from_secs(60);
#[cfg(target_os = "linux")]
const BROWSE_LIMIT: std::time::Duration = std::time::Duration::from_secs(20);

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub struct Run { pub ok: bool, pub output: String, /** stdout alone */ pub stdout: String, /** it ended without taking the password (exited before its prompt, or the pipe was already closed) */ pub early: bool }

fn read_chunks<R: std::io::Read + Send + 'static>(mut r: R, out: bool, tx: std::sync::mpsc::Sender<(bool, Vec<u8>)>) {
    std::thread::spawn(move || { let mut b = [0u8; 4096]; while let Ok(n) = r.read(&mut b) { if n == 0 || tx.send((out, b[..n].to_vec())).is_err() { break; } } });
}

/// Runs `c` and writes the password line only once its output shows "Password for": the tty input is flushed when the prompt starts, so an earlier line is lost (z10).
/// The prompt wait and the whole run are bounded; on a timeout the child is killed (its pty closes, which ends mount_smbfs) and the error says the server did not answer in time.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn run_with_password(mut c: Command, pw: &[u8], prompt_wait: std::time::Duration, limit: std::time::Duration) -> Result<Run> {
    use std::{io::Write, process::Stdio, sync::mpsc::{self, RecvTimeoutError}, time::Instant};
    let mut ch = c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    let (tx, rx) = mpsc::channel();
    read_chunks(ch.stdout.take().unwrap(), true, tx.clone());
    read_chunks(ch.stderr.take().unwrap(), false, tx);
    let mut stdin = ch.stdin.take(); // kept open until the child ends, else script sends EOF and eats the line
    let (start, mut text, mut sent, mut gone) = (Instant::now(), [String::new(), String::new()], false, false);
    let timed_out = loop {
        let Some(left) = (if sent { limit } else { prompt_wait.min(limit) }).checked_sub(start.elapsed()) else { break true };
        match rx.recv_timeout(left) {
            Ok((out, b)) => {
                text[usize::from(!out)].push_str(&String::from_utf8_lossy(&b));
                if !sent && text[0].to_ascii_lowercase().contains("password for") {
                    sent = true;
                    if let Some(i) = stdin.as_mut() { gone = i.write_all(pw).and_then(|_| i.write_all(b"\n")).and_then(|_| i.flush()).is_err(); }
                }
            }
            Err(RecvTimeoutError::Timeout) => break true,
            Err(RecvTimeoutError::Disconnected) => break false,
        }
    };
    if timed_out {
        let _ = ch.kill();
        let _ = ch.wait();
        return Err(Error::RemoteUnreachable("the server did not answer in time".into()));
    }
    let st = ch.wait()?;
    Ok(Run { ok: st.success(), output: format!("{}{}", text[0], text[1]), early: !sent || gone, stdout: std::mem::take(&mut text[0]) })
}

/// Like `run_with_password` for a tool that asks for a user name and a password on its tty (macOS `mount_webdav -i`). Each answer is written only when the tool's
/// current (unfinished) output line is that prompt: lines printed before it, which may mention both words, never trigger an answer. Same bounds as `run_with_password`
/// (the child is killed on a timeout; a tool that spawned helpers must have them killed by its caller).
pub fn run_with_credentials(mut c: Command, user: &[u8], pw: &[u8], prompt_wait: std::time::Duration, limit: std::time::Duration) -> Result<Run> {
    use std::{io::Write, process::Stdio, sync::mpsc::{self, RecvTimeoutError}, time::Instant};
    let mut ch = c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    let (tx, rx) = mpsc::channel();
    read_chunks(ch.stdout.take().unwrap(), true, tx.clone());
    read_chunks(ch.stderr.take().unwrap(), false, tx);
    let mut stdin = ch.stdin.take();
    let (start, mut text, mut tail, mut user_sent, mut pw_sent, mut gone) = (Instant::now(), [String::new(), String::new()], String::new(), false, false, false);
    let timed_out = loop {
        let Some(left) = (if user_sent || pw_sent { limit } else { prompt_wait.min(limit) }).checked_sub(start.elapsed()) else { break true };
        match rx.recv_timeout(left) {
            Ok((out, b)) => {
                let s = String::from_utf8_lossy(&b);
                text[usize::from(!out)].push_str(&s);
                if !out { continue; }
                tail.push_str(&s);
                if let Some(i) = tail.rfind(['\n', '\r']) { tail = tail[i + 1..].to_string(); }
                let t = tail.to_ascii_lowercase();
                let answer = if !pw_sent && t.contains("pass") { pw_sent = true; Some(pw) } else if !user_sent && !pw_sent && (t.contains("user") || t.contains("name")) { user_sent = true; Some(user) } else { None };
                if let (Some(a), Some(i)) = (answer, stdin.as_mut()) { tail.clear(); gone |= i.write_all(a).and_then(|_| i.write_all(b"\n")).and_then(|_| i.flush()).is_err(); }
            }
            Err(RecvTimeoutError::Timeout) => break true,
            Err(RecvTimeoutError::Disconnected) => break false,
        }
    };
    if timed_out {
        let _ = ch.kill();
        let _ = ch.wait();
        return Err(Error::RemoteUnreachable("the server did not answer in time".into()));
    }
    let st = ch.wait()?;
    Ok(Run { ok: st.success(), output: format!("{}{}", text[0], text[1]), early: !pw_sent || gone, stdout: std::mem::take(&mut text[0]) })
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
    #[cfg(unix)]
    fn sh(script: &str) -> Command { let mut c = Command::new("sh"); c.args(["-c", script]); c }
    const SEC: std::time::Duration = std::time::Duration::from_secs(1);

    /// DC21-03: gio's run is bounded and its error never carries the password.
    #[cfg(target_os = "linux")]
    #[test]
    fn gio_run_is_bounded_and_scrubbed() {
        let e = answer_gio(sh("printf 'Password: '; IFS= read -r p; echo \"bad $p\" >&2; exit 1"), "kim", "s3cr3t", SEC * 10).err().unwrap();
        assert_eq!(e.detail(), "bad ");
        let e = answer_gio(sh("exec sleep 30"), "kim", "x", SEC).err().unwrap();
        assert_eq!(e.detail(), "the server did not answer in time");
        assert!(answer_gio(sh("echo 'gio: smb://nas/: Location is already mounted' >&2; exit 2"), "", "", SEC * 10).is_ok());
    }

    /// z10: the password goes in after the prompt, however late it comes (here after 2 s).
    #[cfg(unix)]
    #[test]
    fn password_is_written_only_after_the_prompt() {
        let r = run_with_password(sh("sleep 2; printf 'Password for nas: '; IFS= read -r p; [ \"$p\" = secret123 ] && echo mounted"), b"secret123", SEC * 10, SEC * 20).unwrap();
        assert!(r.ok && !r.early && r.output.contains("mounted"), "{}", r.output);
    }

    /// mount_webdav -i: user name, then password, each only at its own prompt; a banner line naming both words triggers nothing.
    #[cfg(unix)]
    #[test]
    fn credentials_are_written_at_their_own_prompts() {
        let script = "echo 'Authentication required: user name and password for host'; sleep 1; printf 'Username: '; IFS= read -r u; printf 'Password: '; IFS= read -r p; [ \"$u:$p\" = devcloud:s3cr3t ] && echo mounted";
        let r = run_with_credentials(sh(script), b"devcloud", b"s3cr3t", SEC * 10, SEC * 20).unwrap();
        assert!(r.ok && !r.early && r.output.contains("mounted"), "{}", r.output);
    }

    #[cfg(unix)]
    #[test]
    fn credentials_run_is_bounded_when_no_prompt_comes() {
        let t = std::time::Instant::now();
        let e = run_with_credentials(sh("exec sleep 30"), b"u", b"p", SEC, SEC * 5).err().unwrap();
        assert!(t.elapsed() < SEC * 4 && e.detail() == "the server did not answer in time");
    }

    /// z10: a child that never prompts is killed within the bound, with a detail (never empty).
    #[cfg(unix)]
    #[test]
    fn no_prompt_is_bounded_and_says_the_server_did_not_answer() {
        let t = std::time::Instant::now();
        let e = run_with_password(sh("exec sleep 30"), b"x", SEC, SEC * 5).err().unwrap();
        assert!(t.elapsed() < SEC * 4, "{:?}", t.elapsed());
        assert_eq!((e.code(), e.detail().as_str()), ("remote_unreachable", "the server did not answer in time"));
    }

    /// z10: a prompt that is answered but a run that never ends is bounded too.
    #[cfg(unix)]
    #[test]
    fn a_run_that_never_ends_after_the_password_is_bounded() {
        let e = run_with_password(sh("printf 'Password for nas: '; IFS= read -r p; exec sleep 30"), b"x", SEC, SEC * 2).err().unwrap();
        assert_eq!(e.detail(), "the server did not answer in time");
    }

    /// z10 + z9: a child that exits before any prompt is the local_network sign with its own text.
    #[cfg(unix)]
    #[test]
    fn exit_before_the_prompt_is_local_network_with_its_text() {
        let r = run_with_password(sh("echo 'mount_smbfs: server connection failed: No route to host'; exit 1"), b"secret123", SEC * 10, SEC * 20).unwrap();
        assert!(!r.ok && r.early);
        let e = smb_failure(&r.output, r.early, "secret123");
        assert_eq!((e.code(), e.detail().as_str()), ("local_network", "mount_smbfs: server connection failed: No route to host"));
    }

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
