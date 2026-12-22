//! P3 read-only SMB share discovery and the pre-save share-root mount for the folder picker. Nothing here writes P4, config or a live daemon's mount.
//! Passwords come from the caller (memory only) or P4, go to the OS tool over a pty / stdin / Win32, and are stripped from every error text.
use crate::{Error, Problem, Result};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Upper bound of one discovery or browse-mount tool run.
const LIMIT: Duration = Duration::from_secs(20);

/// The share root the folder picker starts at. Dropping it removes a mount made only for this pick.
pub struct BrowseMount { pub root: PathBuf, cleanup: Option<Box<dyn FnOnce() + Send>> }

impl BrowseMount {
    /// A share root that needs no cleanup.
    pub fn kept(root: PathBuf) -> Self { Self { root, cleanup: None } }
}

impl Drop for BrowseMount {
    fn drop(&mut self) { if let Some(f) = self.cleanup.take() { f() } }
}

impl std::fmt::Debug for BrowseMount {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { write!(f, "BrowseMount({})", self.root.display()) }
}

/// Trimmed (server, user). They go into URLs and tool arguments, so nothing that could change their meaning passes; an empty user is a guest.
fn validate<'a>(server: &'a str, user: &'a str) -> Result<(&'a str, &'a str)> {
    let (server, user) = (server.trim(), user.trim());
    let bad_server = server.is_empty() || server.starts_with('-') || server.chars().any(|c| matches!(c, '/' | '\\' | '@') || c.is_whitespace() || c.is_control());
    let bad_user = user.chars().any(|c| matches!(c, '/' | '@') || c.is_control());
    if bad_server || bad_user { return Err(Error::Invalid(Problem::ShareUrlInvalid)); }
    Ok((server, user))
}

fn validate_share(share: &str) -> Result<&str> {
    let share = share.trim();
    if share.is_empty() || share == "." || share == ".." || share.chars().any(|c| matches!(c, '/' | '\\') || c.is_control()) { return Err(Error::Invalid(Problem::ShareUrlInvalid)); }
    Ok(share)
}

/// The typed password, else the one P4 holds; None = try without (guest / password-less / SSO).
fn password(server: &str, user: &str, typed: Option<&str>) -> Option<String> {
    let stored = || match super::PASSWORDS.get() {
        Some(f) => f(server, user),
        #[cfg(target_os = "macos")]
        None => super::keychain_tool_password(user, server).map(|v| String::from_utf8_lossy(&v).into_owned()),
        #[cfg(not(target_os = "macos"))]
        None => None,
    };
    typed.filter(|p| !p.is_empty()).map(String::from).or_else(stored).filter(|p| !p.is_empty())
}

/// Names of the server's disk shares (no hidden `$` shares).
pub fn list_shares(server: &str, user: &str, password_override: Option<&str>) -> Result<Vec<String>> {
    let (server, user) = validate(server, user)?;
    let pw = password(server, user, password_override);
    let mut v = os::list(server, user, pw.as_deref())?;
    v.sort_by_key(|s| s.to_lowercase());
    v.dedup();
    Ok(v)
}

/// Makes `share` readable so a folder inside it can be picked. `mountpoint` is the configured macOS mount folder: reused only when it already holds this very share.
pub fn mount_share_for_browse(server: &str, user: &str, share: &str, password_override: Option<&str>, mountpoint: Option<&Path>) -> Result<BrowseMount> {
    let (server, user) = validate(server, user)?;
    let share = validate_share(share)?;
    let pw = password(server, user, password_override);
    os::mount(server, user, share, pw.as_deref(), mountpoint)
}

/// Percent-encodes what a URL path segment or host part cannot carry literally.
#[cfg_attr(windows, allow(dead_code))]
pub(super) fn encode(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-._~$".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

#[cfg_attr(windows, allow(dead_code))]
fn decode(s: &str) -> String {
    let b = s.as_bytes();
    let hex = |c: u8| (c as char).to_digit(16);
    let (mut out, mut i) = (Vec::with_capacity(b.len()), 0);
    while i < b.len() {
        match (b[i], b.get(i + 1).copied().and_then(hex), b.get(i + 2).copied().and_then(hex)) {
            (b'%', Some(h), Some(l)) => { out.push((h * 16 + l) as u8); i += 3; }
            (c, ..) => { out.push(c); i += 1; }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// `smbutil view`: the rows under the dashed line whose type column is Disk; share names may hold spaces.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn parse_smbutil(out: &str) -> Vec<String> {
    // where the type column starts: the first type word after `sep`, so a word in the comment is never taken for it
    let column = |l: &str, sep: &str| ["Disk", "Pipe", "Printer", "Comm", "Device"].iter().filter_map(|t| {
        let m = format!("{sep}{t}");
        l.match_indices(&m).find(|(i, _)| l[i + m.len()..].chars().next().is_none_or(char::is_whitespace)).map(|(i, _)| (i, *t))
    }).min_by_key(|(i, _)| *i);
    out.lines().skip_while(|l| !l.starts_with("---")).skip(1).filter_map(|l| {
        let l = l.trim_end();
        // the name column is padded; a name long enough to fill it leaves one space
        let (at, kind) = column(l, "  ").or_else(|| column(l, " "))?;
        let name = l[..at].trim_end();
        (kind == "Disk" && !name.is_empty() && !name.ends_with('$')).then(|| name.to_string())
    }).collect()
}

/// `gio list smb://host/`: one share per line (GVFS reports them as mountable, not as directories).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn parse_gio_list(out: &str) -> Vec<String> {
    out.lines().map(|l| l.trim().trim_end_matches('/')).filter(|n| !n.is_empty() && !n.ends_with('$')).map(String::from).collect()
}

/// Is the GVFS folder name `smb-share:server=..,share=..[,user=..]` this share? GVFS lower-cases names, so case is ignored; 2 = the user matches too.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn gvfs_score(name: &str, server: &str, user: &str, share: &str) -> u8 {
    let Some(attrs) = name.strip_prefix("smb-share:") else { return 0 };
    let get = |k: &str| attrs.split(',').find_map(|kv| kv.split_once('=').filter(|(n, _)| *n == k).map(|(_, v)| decode(v).to_lowercase()));
    if get("server") != Some(server.to_lowercase()) || get("share") != Some(share.to_lowercase()) { return 0; }
    if get("user").unwrap_or_default() == user.to_lowercase() { 2 } else { 1 }
}

/// Does a macOS mount's `f_mntfromname` (`//user@server/share`, percent-encoded) name exactly this user and share?
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn mntfrom_matches(from: &str, server: &str, user: &str, share: &str) -> bool {
    let Some((auth, path)) = from.strip_prefix("//").and_then(|r| r.split_once('/')) else { return false };
    let (u, h) = auth.rsplit_once('@').unwrap_or(("", auth));
    let same = |a: &str, b: &str| decode(a).to_lowercase() == b.to_lowercase();
    same(u, user) && same(h, server) && same(path.trim_end_matches('/'), share)
}

#[cfg(target_os = "macos")]
mod os {
    use super::*;
    use std::process::Command;

    pub fn list(server: &str, user: &str, pw: Option<&str>) -> Result<Vec<String>> {
        let unc = if user.is_empty() { format!("//{server}") } else { format!("//{}@{server}", encode(user)) };
        let r = match pw {
            Some(pw) => {
                let mut c = Command::new("script");
                c.args(["-q", "/dev/null", "smbutil", "view"]).arg(&unc);
                super::super::run_with_password(c, pw.as_bytes(), LIMIT, LIMIT)?
            }
            None => {
                let mut c = Command::new("smbutil");
                c.args(["view", "-N"]).arg(if user.is_empty() { format!("//guest@{server}") } else { unc });
                super::super::run_with_password(c, b"", LIMIT, LIMIT)?
            }
        };
        if !r.ok { return Err(super::super::smb_failure(&r.output, pw.is_some() && r.early, pw.unwrap_or(""))); }
        Ok(parse_smbutil(&r.output))
    }

    /// The share a path is mounted from.
    fn mounted_from(p: &Path) -> Option<String> {
        use std::os::unix::ffi::OsStrExt;
        let c = std::ffi::CString::new(p.as_os_str().as_bytes()).ok()?;
        let mut s: libc::statfs = unsafe { std::mem::zeroed() };
        if unsafe { libc::statfs(c.as_ptr(), &mut s) } != 0 { return None; }
        Some(unsafe { std::ffi::CStr::from_ptr(s.f_mntfromname.as_ptr()) }.to_string_lossy().into_owned())
    }

    pub fn mount(server: &str, user: &str, share: &str, pw: Option<&str>, mountpoint: Option<&Path>) -> Result<BrowseMount> {
        if let Some(mp) = mountpoint.filter(|mp| mounted_from(mp).is_some_and(|f| mntfrom_matches(&f, server, user, share))) { return Ok(BrowseMount::kept(mp.to_path_buf())); }
        use std::os::unix::fs::DirBuilderExt;
        let n = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!("devcloud-browse-{}-{n}", std::process::id()));
        std::fs::DirBuilder::new().mode(0o700).create(&dir)?;
        let unc = if user.is_empty() { format!("//guest@{server}/{}", encode(share)) } else { format!("//{}@{server}/{}", encode(user), encode(share)) };
        if let Err(e) = super::super::mount_smbfs_at(&unc, &dir, "nobrowse,rdonly", pw.map(|p| p.as_bytes().to_vec()), LIMIT) { let _ = std::fs::remove_dir(&dir); return Err(e); }
        let m = dir.clone();
        // off the UI thread: the closing file panel can keep the volume busy for a moment
        let cleanup = move || { std::thread::spawn(move || {
            for i in 0..20 {
                if Command::new("umount").arg(&m).status().is_ok_and(|s| s.success()) || (i == 19 && Command::new("umount").arg("-f").arg(&m).status().is_ok_and(|s| s.success())) { break; }
                std::thread::sleep(Duration::from_millis(500));
            }
            let _ = std::fs::remove_dir(&m); // only an empty (unmounted) folder goes
        }); };
        Ok(BrowseMount { root: dir, cleanup: Some(Box::new(cleanup)) })
    }
}

#[cfg(target_os = "linux")]
mod os {
    use super::*;
    use std::process::Command;

    fn url(server: &str, user: &str, share: &str) -> String {
        let user = if user.is_empty() { String::new() } else { format!("{}@", encode(user).replace("%3B", ";")) };
        format!("smb://{user}{server}/{}", encode(share))
    }

    fn gio_mount(u: &str, user: &str, pw: Option<&str>) -> Result<()> {
        let mut c = Command::new("gio");
        c.arg("mount").arg(u);
        super::super::answer_gio(c, user, pw.unwrap_or(""), LIMIT)
    }

    pub fn list(server: &str, user: &str, pw: Option<&str>) -> Result<Vec<String>> {
        let u = url(server, user, "");
        gio_mount(&u, user, pw)?;
        let mut c = Command::new("gio");
        c.arg("list").arg(&u).env("LC_ALL", "C");
        let r = super::super::run_with_password(c, b"", LIMIT, LIMIT)?;
        if !r.ok { return Err(Error::RemoteUnreachable(super::super::scrub(r.output.trim(), pw.unwrap_or("")))); }
        Ok(parse_gio_list(&r.stdout))
    }

    pub fn mount(server: &str, user: &str, share: &str, pw: Option<&str>, _mountpoint: Option<&Path>) -> Result<BrowseMount> {
        gio_mount(&url(server, user, share), user, pw)?;
        use std::os::unix::fs::MetadataExt;
        let runtime = std::env::var_os("XDG_RUNTIME_DIR").filter(|d| !d.is_empty()).map(PathBuf::from).unwrap_or_else(|| PathBuf::from(format!("/run/user/{}", std::fs::metadata("/proc/self").map_or(0, |m| m.uid()))));
        let found = std::fs::read_dir(runtime.join("gvfs"))?.flatten()
            .map(|e| (gvfs_score(&e.file_name().to_string_lossy(), server, user, share), e.path()))
            .filter(|(s, _)| *s > 0).max_by_key(|(s, _)| *s);
        // the same rootless GVFS mount the engine uses: it stays
        found.map(|(_, p)| BrowseMount::kept(p)).ok_or_else(|| Error::Invalid(Problem::ArchiveMissing))
    }
}

#[cfg(windows)]
mod os {
    use super::*;
    use windows_sys::Win32::NetworkManagement::NetManagement::{NetApiBufferFree, MAX_PREFERRED_LENGTH};
    use windows_sys::Win32::NetworkManagement::WNet::{WNetAddConnection2W, WNetCancelConnection2W, WNetGetUserW, NETRESOURCEW, RESOURCETYPE_ANY};
    use windows_sys::Win32::Storage::FileSystem::{NetShareEnum, SHARE_INFO_1, STYPE_DISKTREE};

    const NO_ERROR: u32 = 0;
    const ERROR_MORE_DATA: u32 = 234;

    fn wide(s: &str) -> Vec<u16> { s.encode_utf16().chain(std::iter::once(0)).collect() }
    fn failed(code: u32) -> Error { Error::RemoteUnreachable(std::io::Error::from_raw_os_error(code as i32).to_string()) }

    /// A non-persistent, never interactive connection that is dropped again only if this call made it.
    struct Connection { name: Vec<u16>, ours: bool }
    impl Connection {
        fn open(remote: &str, user: &str, pw: Option<&str>) -> Result<Self> {
            let mut name = wide(remote);
            let (mut who, mut len) = ([0u16; 512], 512u32);
            // an existing connection has a user (or one too long for the buffer); none answers ERROR_NOT_CONNECTED
            let had = matches!(unsafe { WNetGetUserW(name.as_ptr(), who.as_mut_ptr(), &mut len) }, NO_ERROR | ERROR_MORE_DATA);
            let mut r: NETRESOURCEW = unsafe { std::mem::zeroed() };
            r.dwType = RESOURCETYPE_ANY;
            r.lpRemoteName = name.as_mut_ptr();
            let (u, mut p) = (wide(user), wide(pw.unwrap_or("")));
            let code = unsafe { WNetAddConnection2W(&r, if pw.is_some() { p.as_ptr() } else { std::ptr::null() }, if user.is_empty() { std::ptr::null() } else { u.as_ptr() }, 0) };
            p.iter_mut().for_each(|c| *c = 0);
            if code != NO_ERROR { return Err(failed(code)); }
            Ok(Self { name, ours: !had })
        }
    }
    impl Drop for Connection {
        fn drop(&mut self) { if self.ours { unsafe { WNetCancelConnection2W(self.name.as_ptr(), 0, 0) }; } }
    }

    /// WNet has no timeout of its own: the caller gets an answer within LIMIT either way.
    fn bounded<T: Send + 'static>(f: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || { let _ = tx.send(f()); });
        rx.recv_timeout(LIMIT).unwrap_or_else(|_| Err(Error::RemoteUnreachable("the server did not answer in time".into())))
    }

    pub fn list(server: &str, user: &str, pw: Option<&str>) -> Result<Vec<String>> {
        let (server, user, pw) = (server.to_string(), user.to_string(), pw.map(String::from));
        bounded(move || {
            let _ipc = Connection::open(&format!("\\\\{server}\\IPC$"), &user, pw.as_deref())?;
            let host = wide(&format!("\\\\{server}"));
            let (mut out, mut resume) = (Vec::new(), 0u32);
            loop {
                let (mut buf, mut read, mut total) = (std::ptr::null_mut::<u8>(), 0u32, 0u32);
                let code = unsafe { NetShareEnum(host.as_ptr(), 1, &mut buf, MAX_PREFERRED_LENGTH, &mut read, &mut total, &mut resume) };
                if code == NO_ERROR || code == ERROR_MORE_DATA {
                    for s in unsafe { std::slice::from_raw_parts(buf as *const SHARE_INFO_1, if buf.is_null() { 0 } else { read as usize }) } {
                        let name = unsafe { let mut n = 0; while *s.shi1_netname.add(n) != 0 { n += 1; } String::from_utf16_lossy(std::slice::from_raw_parts(s.shi1_netname, n)) };
                        if s.shi1_type & 0xFF == STYPE_DISKTREE && !name.ends_with('$') { out.push(name); }
                    }
                }
                if !buf.is_null() { unsafe { NetApiBufferFree(buf as *const _) }; }
                match code { NO_ERROR => return Ok(out), ERROR_MORE_DATA => {} _ => return Err(failed(code)) }
            }
        })
    }

    pub fn mount(server: &str, user: &str, share: &str, pw: Option<&str>, _mountpoint: Option<&Path>) -> Result<BrowseMount> {
        let (root, user, pw) = (format!("\\\\{server}\\{share}"), user.to_string(), pw.map(String::from));
        bounded(move || {
            let c = Connection::open(&root, &user, pw.as_deref())?;
            Ok(BrowseMount { root: PathBuf::from(root), cleanup: Some(Box::new(move || drop(c))) })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_user_and_share_are_validated() {
        assert_eq!(validate(" nas.local ", " kim ").unwrap(), ("nas.local", "kim"));
        assert!(validate("nas", "").is_ok() && validate("nas", "DOM\\kim").is_ok());
        for (s, u) in [("", "u"), ("-N", "u"), ("a/b", "u"), ("a\\b", "u"), ("a@b", "u"), ("a b", "u"), ("a\nb", "u"), ("nas", "a/b"), ("nas", "a@b"), ("nas", "a\tb")] {
            assert!(matches!(validate(s, u), Err(Error::Invalid(Problem::ShareUrlInvalid))), "{s:?} {u:?}");
        }
        assert!(validate_share("My Share").is_ok());
        for s in ["", "..", "a/b", "a\\b"] { assert!(validate_share(s).is_err(), "{s:?}"); }
        // refused before any tool is spawned
        assert!(list_shares("-x", "u", Some("pw")).is_err() && mount_share_for_browse("nas", "u", "a/b", None, None).is_err());
    }

    #[test]
    fn smbutil_table_keeps_spaced_disk_shares_only() {
        let out = "Password for nas:\r\nShare                                           Type    Comments\r\n-------------------------------\r\nbackup                                          Disk    \r\nMy Disk Stuff                                   Disk    old Disk\r\nIPC$                                            Pipe    IPC Service\r\nC$                                              Disk\r\nprinter                                         Printer A Disk\r\n\r\n5 shares listed\r\n";
        assert_eq!(parse_smbutil(out), ["backup", "My Disk Stuff"]);
    }

    #[test]
    fn gio_list_lines_are_share_names() {
        assert_eq!(parse_gio_list("backup/\nMy Share\nprint$\n\nhome\n"), ["backup", "My Share", "home"]);
    }

    #[test]
    fn gvfs_folder_and_mount_source_match_the_share_ignoring_case() {
        assert_eq!(gvfs_score("smb-share:server=nas,share=my%20share,user=kim", "NAS", "Kim", "My Share"), 2);
        assert_eq!(gvfs_score("smb-share:server=nas,share=backup", "nas", "kim", "Backup"), 1);
        assert_eq!(gvfs_score("smb-share:server=nas,share=backup2", "nas", "", "backup"), 0);
        assert!(mntfrom_matches("//kim@NAS/My%20Share", "nas", "Kim", "My Share"));
        assert!(!mntfrom_matches("//kim@nas/other", "nas", "kim", "backup"));
        assert!(!mntfrom_matches("//lee@nas/backup", "nas", "kim", "backup"));
        assert!(!mntfrom_matches("/dev/disk3s1", "nas", "kim", "backup"));
    }
}
