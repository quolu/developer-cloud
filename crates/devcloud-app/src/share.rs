//! Where an SMB share shows up as a folder on this machine (the archive's remote_root), per OS. Pure so every OS is unit-tested everywhere.
use std::path::PathBuf;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Os { Linux, Mac, Windows }

impl Os {
    pub fn current() -> Os { if cfg!(target_os = "macos") { Os::Mac } else if cfg!(windows) { Os::Windows } else { Os::Linux } }
}

/// "share/sub/dir" -> ("share", "sub/dir")
pub fn split_share(share_path: &str) -> (String, String) {
    let p = share_path.trim().trim_matches(['/', '\\']).replace('\\', "/");
    match p.split_once('/') { Some((s, sub)) => (s.to_string(), sub.trim_matches('/').to_string()), None => (p, String::new()) }
}

/// What `gio mount` / mount_smbfs are given: the share only (a sub folder is part of remote_root, not of the address).
pub fn share_url(user: &str, host: &str, share: &str) -> String {
    if user.trim().is_empty() { format!("smb://{}/{}", host.trim(), share) } else { format!("smb://{}@{}/{}", user.trim(), host.trim(), share) }
}

/// Linux: GVFS names the folder after what gio mounted; `runtime` is $XDG_RUNTIME_DIR or /run/user/<uid>.
pub fn remote_root(os: Os, host: &str, share_path: &str, user: &str, mount_point: &str, runtime: &str) -> PathBuf {
    let (share, sub) = split_share(share_path);
    let host = host.trim();
    let base = match os {
        Os::Linux => {
            let user = if user.trim().is_empty() { String::new() } else { format!(",user={}", user.trim()) };
            PathBuf::from(runtime).join("gvfs").join(format!("smb-share:server={host},share={share}{user}"))
        }
        Os::Mac => PathBuf::from(mount_point.trim()),
        Os::Windows => return PathBuf::from(format!("\\\\{host}\\{share}{}", if sub.is_empty() { String::new() } else { format!("\\{}", sub.replace('/', "\\")) })),
    };
    if sub.is_empty() { base } else { base.join(sub) }
}

/// The sub folder a saved remote_root holds beyond the share itself (inverse of remote_root; "" when it is the share root).
pub fn sub_of(os: Os, host: &str, share: &str, user: &str, mount_point: &str, runtime: &str, saved: &std::path::Path) -> String {
    let base = remote_root(os, host, share, user, mount_point, runtime).display().to_string();
    let s = saved.display().to_string();
    s.strip_prefix(&base).map(|r| r.trim_matches(['/', '\\']).replace('\\', "/")).unwrap_or_default()
}

/// `picked` as a sub folder of the share root `root` ("" = the root itself); None = outside it.
pub fn inside(root: &std::path::Path, picked: &std::path::Path) -> Option<String> {
    let real = |p: &std::path::Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let rest = real(picked).strip_prefix(real(root)).ok()?.to_path_buf();
    rest.components().map(|c| match c { std::path::Component::Normal(s) => s.to_str().map(String::from), _ => None }).collect::<Option<Vec<_>>>().map(|v| v.join("/"))
}

/// $XDG_RUNTIME_DIR, else /run/user/<uid>.
pub fn runtime_dir() -> String {
    if let Some(d) = std::env::var_os("XDG_RUNTIME_DIR").filter(|d| !d.is_empty()) { return d.to_string_lossy().into_owned(); }
    #[cfg(unix)]
    { return format!("/run/user/{}", unsafe { libc::getuid() }); }
    #[cfg(not(unix))]
    String::new()
}

/// The default macOS mount folder.
pub fn default_mount_point() -> String {
    std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(|h| PathBuf::from(h).join(".devcloud").join("share").display().to_string()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn remote_root_per_os() {
        assert_eq!(remote_root(Os::Linux, "nas", "backup/dev/old", "kim", "", "/run/user/1000"), Path::new("/run/user/1000/gvfs/smb-share:server=nas,share=backup,user=kim/dev/old"));
        assert_eq!(remote_root(Os::Linux, "nas", "backup", "", "", "/run/user/1000"), Path::new("/run/user/1000/gvfs/smb-share:server=nas,share=backup"));
        assert_eq!(remote_root(Os::Mac, "nas", "backup/dev", "kim", "/Users/k/.devcloud/share", ""), Path::new("/Users/k/.devcloud/share/dev"));
        assert_eq!(remote_root(Os::Mac, "nas", "backup", "kim", "/Users/k/.devcloud/share", ""), Path::new("/Users/k/.devcloud/share"));
        assert_eq!(remote_root(Os::Windows, "nas", "/backup/dev/old/", "kim", "", "").display().to_string(), "\\\\nas\\backup\\dev\\old");
        assert_eq!(share_url("kim", "nas", "backup"), "smb://kim@nas/backup");
        assert_eq!(split_share("\\backup\\a/b"), ("backup".into(), "a/b".into()));
    }

    #[test]
    fn a_picked_folder_outside_the_share_is_refused() {
        let root = Path::new("/nowhere/share");
        assert_eq!(inside(root, root).as_deref(), Some(""));
        assert_eq!(inside(root, Path::new("/nowhere/share/a/b")).as_deref(), Some("a/b"));
        for out in ["/nowhere/share2", "/nowhere", "/elsewhere/a", "/nowhere/share/../x"] { assert_eq!(inside(root, Path::new(out)), None, "{out}"); }
    }

    #[test]
    fn sub_of_inverts_remote_root() {
        for os in [Os::Linux, Os::Mac, Os::Windows] {
            let saved = remote_root(os, "nas", "backup/dev/old", "kim", "/m", "/run/user/1");
            assert_eq!(sub_of(os, "nas", "backup", "kim", "/m", "/run/user/1", &saved), "dev/old", "{os:?}");
            let root = remote_root(os, "nas", "backup", "kim", "/m", "/run/user/1");
            assert_eq!(sub_of(os, "nas", "backup", "kim", "/m", "/run/user/1", &root), "", "{os:?}");
        }
    }
}
