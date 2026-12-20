//! The loopback WebDAV listener's boundary (docs/architecture.md, "P1 on macOS"): who may ask, and which paths may be served.
//! Pure functions, so they are tested on every OS.
use devcloud_core::control::read_line_bounded;
use std::io::BufRead;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

/// Limits of the loopback listener before a peer has proven the secret (SEC-258): connection threads, time, and bytes read and allocated.
pub const MAX_CONNS: usize = devcloud_core::control::MAX_CONNS;
pub const PRE_AUTH_TIMEOUT: Duration = devcloud_core::control::PRE_AUTH_TIMEOUT;
pub const MAX_LINE: usize = 8 * 1024;
pub const MAX_HEADERS: usize = 64;
/// The largest request body served (a PROPFIND XML); the client's body is read only after it authorized.
pub const MAX_BODY: u64 = 64 * 1024;

/// The request line and the headers the server looks at.
#[derive(Debug, PartialEq)]
pub struct Head { pub method: String, pub target: String, pub len: u64, pub depth: String, pub auth: Option<String> }
#[derive(Debug, PartialEq)]
pub enum HeadError { Closed, /** HTTP status to answer before closing: 400 request line too long, 431 header too long or too many */ TooLarge(u16), Io }

fn line(r: &mut impl BufRead, over: u16) -> Result<String, HeadError> {
    match read_line_bounded(r, MAX_LINE) { Ok(Some(l)) => Ok(l), Ok(None) => Err(HeadError::Closed), Err(e) if e.kind() == std::io::ErrorKind::InvalidData => Err(HeadError::TooLarge(over)), Err(_) => Err(HeadError::Io) }
}

/// Reads one request line and its headers, never more than MAX_LINE bytes a line and MAX_HEADERS headers.
pub fn read_head(r: &mut impl BufRead) -> Result<Head, HeadError> {
    let first = line(r, 400)?;
    let mut it = first.split_whitespace();
    let mut h = Head { method: it.next().unwrap_or("").into(), target: it.next().unwrap_or("/").into(), len: 0, depth: "1".into(), auth: None };
    for n in 0.. {
        let l = line(r, 431)?;
        let l = l.trim_end();
        if l.is_empty() { break; }
        if n >= MAX_HEADERS { return Err(HeadError::TooLarge(431)); }
        if let Some((k, v)) = l.split_once(':') { match k.to_ascii_lowercase().as_str() { "content-length" => h.len = v.trim().parse().unwrap_or(0), "depth" => h.depth = v.trim().into(), "authorization" => h.auth = Some(v.trim().into()), _ => {} } }
    }
    Ok(h)
}

/// Percent-decoding of a request path; a `%` not followed by two hex digits stays as it is. Works on bytes: the text after `%` may be multi-byte UTF-8.
pub fn unpct(s: &str) -> String {
    let b = s.as_bytes();
    let hex = |c: u8| (c as char).to_digit(16).map(|v| v as u8);
    let mut o = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() { if let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2])) { o.push(h << 4 | l); i += 3; continue; } }
        o.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&o).into_owned()
}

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
    use std::io::Cursor;
    #[test]
    fn unpct_decodes_and_never_panics_on_multibyte_text() {
        assert_eq!(unpct("a%20b%2Fc"), "a b/c");
        assert_eq!(unpct("%"), "%");
        assert_eq!(unpct("%4"), "%4");
        assert_eq!(unpct("%zz"), "%zz");
        for s in ["%\u{3042}", "%a\u{3042}", "a%\u{3042}b", "%\u{3042}\u{3042}", "x%\u{1F600}"] { assert_eq!(unpct(s), s); }
        assert_eq!(unpct("%E3%81%82"), "\u{3042}");
    }
    #[test]
    fn head_reads_what_the_server_looks_at() {
        let h = read_head(&mut Cursor::new("PROPFIND /p/a HTTP/1.1\r\nDepth: 0\r\nContent-Length: 12\r\nAuthorization: Basic abc\r\nX: y\r\n\r\nBODY")).unwrap();
        assert_eq!(h, Head { method: "PROPFIND".into(), target: "/p/a".into(), len: 12, depth: "0".into(), auth: Some("Basic abc".into()) });
        assert_eq!(read_head(&mut Cursor::new("")), Err(HeadError::Closed));
    }
    #[test]
    fn oversized_request_line_and_headers_are_refused() {
        let big = "a".repeat(MAX_LINE + 1);
        assert_eq!(read_head(&mut Cursor::new(format!("GET /{big} HTTP/1.1\r\n\r\n"))), Err(HeadError::TooLarge(400)));
        assert_eq!(read_head(&mut Cursor::new(format!("GET / HTTP/1.1\r\nX: {big}\r\n\r\n"))), Err(HeadError::TooLarge(431)));
        let many = "X: y\r\n".repeat(MAX_HEADERS + 1);
        assert_eq!(read_head(&mut Cursor::new(format!("GET / HTTP/1.1\r\n{many}\r\n"))), Err(HeadError::TooLarge(431)));
        let ok = "X: y\r\n".repeat(MAX_HEADERS);
        assert!(read_head(&mut Cursor::new(format!("GET / HTTP/1.1\r\n{ok}\r\n"))).is_ok());
    }
    #[test]
    fn a_huge_content_length_is_only_a_number_until_the_caller_decides() {
        let h = read_head(&mut Cursor::new("PROPFIND / HTTP/1.1\r\nContent-Length: 10000000000\r\n\r\n")).unwrap();
        assert_eq!(h.len, 10_000_000_000);
        assert!(h.len > MAX_BODY && h.auth.is_none());
    }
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
