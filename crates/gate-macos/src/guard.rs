//! The loopback WebDAV listener's boundary (docs/architecture.md, "P1 on macOS"): who may ask, and which paths may be served.
//! Pure functions, so they are tested on every OS.
use std::path::{Component, Path, PathBuf};

/// A request path below a project is served only when every component is a normal name (no `..`, no root, no prefix, no empty part).
pub fn safe_rel(rel: &str) -> Option<PathBuf> {
    if rel.is_empty() { return Some(PathBuf::new()); }
    if rel.contains('\0') { return None; }
    let p = Path::new(rel);
    (!p.has_root() && rel.split('/').all(|c| !c.is_empty() && c != "." && c != "..") && p.components().all(|c| matches!(c, Component::Normal(_)))).then(|| p.to_path_buf())
}

/// A served file must resolve (symlinks followed) inside the staged folder.
pub fn inside(staged: &Path, real: &Path) -> bool {
    match (std::fs::canonicalize(staged), std::fs::canonicalize(real)) { (Ok(s), Ok(r)) => r.starts_with(s), _ => false }
}

/// 32 random bytes from the OS, hex: the per-run secret. It lives in this process and in the pty of one mount_webdav (never argv, URL, mount table or keychain).
pub fn new_secret() -> std::io::Result<String> {
    use std::io::Read;
    let mut b = [0u8; 32];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut b)?;
    Ok(b.iter().map(|x| format!("{x:02x}")).collect())
}

pub const USER: &str = "devcloud";

fn b64(d: &[u8]) -> String {
    const T: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut o = String::new();
    for c in d.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 { if i <= c.len() { o.push(T[(n >> (18 - 6 * i) & 63) as usize] as char); } else { o.push('='); } }
    }
    o
}

/// True when the Authorization header is HTTP Basic with this run's user and secret (compared without early exit).
pub fn authorized(header: Option<&str>, secret: &str) -> bool {
    let want = format!("Basic {}", b64(format!("{USER}:{secret}").as_bytes()));
    let got = header.unwrap_or("").trim();
    got.len() == want.len() && got.bytes().zip(want.bytes()).fold(0u8, |a, (x, y)| a | (x ^ y)) == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rel_never_leaves_the_folder() {
        assert_eq!(safe_rel("a/b.txt"), Some(PathBuf::from("a/b.txt")));
        assert_eq!(safe_rel(""), Some(PathBuf::new()));
        for bad in ["..", "../x", "a/../../x", "/etc/passwd", "a//b", "./a", "a/.", "a\0b"] { assert_eq!(safe_rel(bad), None, "{bad:?}"); }
    }
    #[test]
    fn only_this_runs_secret_passes() {
        let s = "s3cr3t";
        assert!(authorized(Some(&format!("Basic {}", b64(b"devcloud:s3cr3t"))), s));
        assert_eq!(b64(b"Ma"), "TWE=");
        assert_eq!(b64(b"Man"), "TWFu");
        for h in [None, Some(""), Some("Basic Zm9vOmJhcg=="), Some("Bearer s3cr3t")] { assert!(!authorized(h, s)); }
        assert!(!authorized(Some(&format!("Basic {}", b64(b"devcloud:other"))), s));
    }
    #[test]
    fn symlink_out_of_the_staged_folder_is_refused() {
        let t = tempfile::tempdir().unwrap();
        let (st, out) = (t.path().join("staged"), t.path().join("secret.txt"));
        std::fs::create_dir(&st).unwrap();
        std::fs::write(&out, "x").unwrap(); std::fs::write(st.join("ok.txt"), "y").unwrap();
        #[cfg(unix)] std::os::unix::fs::symlink(&out, st.join("link")).unwrap();
        assert!(inside(&st, &st.join("ok.txt")));
        #[cfg(unix)] assert!(!inside(&st, &st.join("link")));
    }
}
