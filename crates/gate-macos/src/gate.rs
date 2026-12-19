use crate::guard;
use devcloud_core::{gate::OsTransparentGate, Error, Result};
use std::collections::HashMap;
use std::ffi::CString;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::Duration;

pub type HydrateFn = Arc<dyn Fn(&str) -> Result<bool> + Send + Sync>;

#[derive(Clone, PartialEq)]
enum Phase { Stub, Working, Ready(PathBuf), Failed }

struct Project { dir: PathBuf, phase: Mutex<Phase>, cv: Condvar, last: Mutex<std::time::Instant> }
/// `secret`: this run's HTTP Basic password (guard::new_secret); a request without it gets 401 before anything is looked up or restored.
struct Shared { projects: Mutex<HashMap<String, Arc<Project>>>, hydrate: OnceLock<HydrateFn>, secret: String }

pub struct MacGate { shared: Arc<Shared>, port: u16 }

fn trace(s: String) { if std::env::var_os("DEVCLOUD_TRACE").is_some() { let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap(); eprintln!("[trace {}.{:03}] {s}", t.as_secs() % 1000, t.subsec_millis()); } }
fn io(e: std::io::Error) -> Error { Error::Io(e) }
fn dev(p: &Path) -> Option<u64> { std::fs::metadata(p).ok().map(|m| m.dev()) }

impl MacGate {
    /// Raises the fd limit, force-unmounts stale devcloud stubs under `root` (a dead server leaves hung mounts), starts the HTTP server.
    pub fn start(root: &Path) -> Result<Arc<Self>> {
        unsafe {
            let mut r = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
            if libc::getrlimit(libc::RLIMIT_NOFILE, &mut r) == 0 { r.rlim_cur = r.rlim_max.min(10240); libc::setrlimit(libc::RLIMIT_NOFILE, &r); }
        }
        sweep_stale_mounts(root);
        keychain_forget_all(); // entries of dead runs
        let secret = guard::new_secret().map_err(io)?;
        let l = TcpListener::bind("127.0.0.1:0").map_err(io)?;
        let port = l.local_addr().map_err(io)?.port();
        trace(format!("http server on 127.0.0.1:{port}"));
        let shared = Arc::new(Shared { projects: Mutex::new(HashMap::new()), hydrate: OnceLock::new(), secret });
        let s = shared.clone();
        std::thread::spawn(move || for c in l.incoming().flatten() { let s = s.clone(); std::thread::spawn(move || serve_conn(c, s)); });
        keychain_remember(port, &shared.secret)?;
        Ok(Arc::new(Self { shared, port }))
    }
    pub fn bind(&self, f: HydrateFn) { let _ = self.shared.hydrate.set(f); }
}

/// Mount point `mp` lies at or under `root` (by path components: "/Users/x/Developer" is not under "/Users/x/Dev").
fn is_under(mp: &str, root: &str) -> bool { Path::new(mp).starts_with(root) }

/// The programs that look the credential up when mounting (and `security` itself, which deletes the item).
const TRUSTED_READERS: [&str; 3] = ["/usr/bin/security", "/System/Library/Filesystems/webdav.fs/Support/webdavfs_agent", "/sbin/mount_webdav"];

/// How long mount_webdav may take. It returns within a second or two when the credential is readable; a hang means a dialog or a dead server.
const MOUNT_LIMIT: Duration = Duration::from_secs(30);

/// Runs `c` for at most `limit`; a command that is still running then is killed and reported as an error (its stderr so far included).
fn run_bounded(mut c: Command, limit: Duration) -> std::io::Result<std::process::Output> {
    let mut ch = c.stdout(std::process::Stdio::null()).stderr(std::process::Stdio::piped()).spawn()?;
    let t = std::time::Instant::now();
    loop {
        if ch.try_wait()?.is_some() { return ch.wait_with_output(); }
        if t.elapsed() >= limit { let _ = ch.kill(); let _ = ch.wait(); return Err(std::io::Error::new(std::io::ErrorKind::TimedOut, format!("did not finish within {} s (a Keychain dialog may be waiting)", limit.as_secs()))); }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// mount_webdav (-S: no dialog) finds its credentials in the login keychain. The secret goes in over `security -i`'s stdin, never argv, the URL or the mount table.
fn keychain_remember(port: u16, secret: &str) -> Result<()> {
    let mut c = Command::new("security").arg("-i").stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::piped()).spawn().map_err(io)?;
    // -T: the apps that may read the item without asking the user. A bare `security -i` item trusts only /usr/bin/security, and webdavfs_agent would then block on a Keychain dialog.
    let trusted: String = TRUSTED_READERS.iter().filter(|p| Path::new(p).exists()).map(|p| format!(" -T {p}")).collect();
    writeln!(c.stdin.take().unwrap(), "add-internet-password -U -a {} -s 127.0.0.1 -r http -P {port}{trusted} -w {secret}", guard::USER).map_err(io)?;
    let o = c.wait_with_output().map_err(io)?;
    if o.status.success() { Ok(()) } else { Err(Error::State(format!("keychain: {}", String::from_utf8_lossy(&o.stderr).trim()))) }
}

fn keychain_forget_all() { while Command::new("security").args(["delete-internet-password", "-a", guard::USER, "-s", "127.0.0.1"]).output().map_or(false, |o| o.status.success()) {} }

impl Drop for MacGate { fn drop(&mut self) { keychain_forget_all(); } }

fn sweep_stale_mounts(root: &Path) {
    let Ok(o) = Command::new("mount").output() else { return };
    let root = root.to_string_lossy().into_owned();
    for l in String::from_utf8_lossy(&o.stdout).lines() {
        if !l.contains("(webdav") { continue; }
        if let Some(mp) = l.split(" on ").nth(1).and_then(|r| r.split(" (").next()) {
            if is_under(mp, &root) { trace(format!("stale stub mount {mp}: {:?}", Command::new("umount").arg("-f").arg(mp).status())); }
        }
    }
}

impl OsTransparentGate for MacGate {
    fn install_stub(&self, dir: &Path) -> Result<()> {
        std::fs::create_dir_all(dir).map_err(io)?;
        let name = dir.file_name().unwrap().to_string_lossy().into_owned();
        let p = Arc::new(Project { dir: dir.to_path_buf(), phase: Mutex::new(Phase::Stub), cv: Condvar::new(), last: Mutex::new(std::time::Instant::now()) });
        self.shared.projects.lock().unwrap().insert(name.clone(), p);
        let url = format!("http://127.0.0.1:{}/{}/", self.port, pct(&name));
        let mut c = Command::new("mount_webdav");
        c.args(["-S", "-o", "nobrowse,rdonly", &url]).arg(dir);
        let fail = |why: String| { self.shared.projects.lock().unwrap().remove(&name); umount(dir, true, 5); Error::State(format!("mount_webdav: {why}")) }; // a half-made mount must not stay under the project path
        match run_bounded(c, MOUNT_LIMIT) {
            Ok(st) if st.status.success() => Ok(()),
            Ok(st) => Err(fail(String::from_utf8_lossy(&st.stderr).into_owned())),
            Err(e) => Err(fail(e.to_string())),
        }
    }

    fn remove_stub_and_activate_local(&self, dir: &Path, staged: &Path) -> Result<()> {
        let name = dir.file_name().unwrap().to_string_lossy().into_owned();
        // Keep the route registered until the unmount: requests arriving while it drains must still be served from the staged folder.
        let proj = self.shared.projects.lock().unwrap().get(&name).cloned();
        if let Some(p) = &proj {
            // Release waiting requests: they are now served from the staged folder.
            *p.phase.lock().unwrap() = Phase::Ready(staged.to_path_buf());
            p.cv.notify_all();
            // Plain umount succeeds once in-flight requests have drained; -f only as the last resort. Never stat the mount path here.
            let mut done = false;
            for _ in 0..200 {
                // A caller may be between two syscalls of one open(): unmount only after the mount has been quiet for a moment.
                if p.last.lock().unwrap().elapsed() < Duration::from_millis(500) { std::thread::sleep(Duration::from_millis(50)); continue; }
                if umount(dir, false, 5) { done = true; break; }
                std::thread::sleep(Duration::from_millis(100));
            }
            trace(format!("umount plain done={done}"));
            self.shared.projects.lock().unwrap().remove(&name);
            if !done && !umount(dir, true, 10) { return Err(Error::State("umount of stub failed".into())); }
        }
        // Atomic exchange: the project path is never missing.
        let (a, b) = (CString::new(staged.as_os_str().as_bytes()).unwrap(), CString::new(dir.as_os_str().as_bytes()).unwrap());
        trace("swap".into());
        if unsafe { libc::renamex_np(a.as_ptr(), b.as_ptr(), libc::RENAME_SWAP) } != 0 { return Err(io(std::io::Error::last_os_error())); }
        // Committed. `staged` is now the old stub dir; Core::hydrate keeps whatever was written into it (a failed rmdir here must not undo the restore).
        Ok(())
    }

    fn is_attached(&self, dir: &Path) -> Option<bool> {
        let name = dir.file_name()?.to_string_lossy().into_owned();
        self.shared.projects.lock().unwrap().contains_key(&name).then_some(true)
    }

    fn is_stub(&self, dir: &Path) -> bool {
        match (dev(dir), dir.parent().and_then(dev)) { (Some(a), Some(b)) => a != b, _ => false }
    }
}

// ---- minimal read-only WebDAV (OPTIONS, PROPFIND, GET, HEAD) ----

fn pct(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-._~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}
fn unpct(s: &str) -> String {
    let b = s.as_bytes();
    let mut o = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() { if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) { o.push(v); i += 3; continue; } }
        o.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&o).into_owned()
}
fn xml(s: &str) -> String { s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;") }

fn civil(secs: i64) -> (i64, u32, u32, u32, u32, u32, u32) {
    let (days, rem) = (secs.div_euclid(86400), secs.rem_euclid(86400));
    let z = days + 719468; let era = z.div_euclid(146097); let doe = z.rem_euclid(146097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32; let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    (y, m, d, (rem / 3600) as u32, (rem % 3600 / 60) as u32, (rem % 60) as u32, ((days + 4).rem_euclid(7)) as u32)
}
fn http_date(s: i64) -> String {
    let (y, m, d, h, mi, se, wd) = civil(s);
    format!("{}, {d:02} {} {y} {h:02}:{mi:02}:{se:02} GMT", ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"][wd as usize], ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"][m as usize - 1])
}
fn iso(s: i64) -> String { let (y, m, d, h, mi, se, _) = civil(s); format!("{y}-{m:02}-{d:02}T{h:02}:{mi:02}:{se:02}Z") }

/// Names Finder, Spotlight (mds probes every new volume with .metadata_never_index_unless_rootfs and friends) and webdavfs ask for
/// right after a mount; answering them 404 keeps an untouched stub unrestored (seen on a real ~/Developer, never under /tmp).
fn is_probe(n: &str) -> bool {
    n.starts_with("._") || n.starts_with(".metadata_") || n.starts_with(".Trash") || n.starts_with(".com.apple.")
        || matches!(n, ".hidden" | ".DS_Store" | ".localized" | "Contents" | ".Spotlight-V100" | ".fseventsd" | ".TemporaryItems" | ".VolumeIcon.icns" | ".disk_label")
}

fn send(w: &mut TcpStream, code: u16, reason: &str, ctype: &str, extra: &[(&str, String)], body: &[u8], head: bool) -> std::io::Result<()> {
    write!(w, "HTTP/1.1 {code} {reason}\r\nContent-Length: {}\r\nContent-Type: {ctype}\r\n", body.len())?;
    for (k, v) in extra { write!(w, "{k}: {v}\r\n")?; }
    w.write_all(b"\r\n")?;
    if !head { w.write_all(body)?; }
    w.flush()
}

fn serve_conn(c: TcpStream, sh: Arc<Shared>) {
    let _ = c.set_read_timeout(Some(Duration::from_secs(600)));
    let mut w = match c.try_clone() { Ok(w) => w, Err(_) => return };
    let mut r = BufReader::new(c);
    loop {
        let mut line = String::new();
        if r.read_line(&mut line).unwrap_or(0) == 0 { return; }
        let mut it = line.split_whitespace();
        let (method, target) = (it.next().unwrap_or("").to_string(), it.next().unwrap_or("/").to_string());
        let (mut len, mut depth, mut auth) = (0usize, "1".to_string(), None::<String>);
        loop {
            let mut h = String::new();
            if r.read_line(&mut h).unwrap_or(0) == 0 { return; }
            let h = h.trim_end();
            if h.is_empty() { break; }
            if let Some((k, v)) = h.split_once(':') { match k.to_ascii_lowercase().as_str() { "content-length" => len = v.trim().parse().unwrap_or(0), "depth" => depth = v.trim().to_string(), "authorization" => auth = Some(v.trim().to_string()), _ => {} } }
        }
        let mut body = vec![0u8; len];
        if r.read_exact(&mut body).is_err() { return; }
        let path = unpct(target.split('?').next().unwrap_or("/"));
        let mut parts = path.trim_start_matches('/').splitn(2, '/');
        let (name, rel) = (parts.next().unwrap_or("").to_string(), parts.next().unwrap_or("").trim_end_matches('/').to_string());
        let safe = guard::safe_rel(&rel);
        let authed = guard::authorized(auth.as_deref(), &sh.secret);
        let proj = if authed { sh.projects.lock().unwrap().get(&name).cloned() } else { None };
        trace(format!("req {method} {path} depth={depth} len={len}"));
        let res = (|| -> std::io::Result<()> {
            if !authed { return send(&mut w, 401, "Unauthorized", "text/plain", &[("WWW-Authenticate", "Basic realm=\"devcloud\"".into())], b"", method == "HEAD"); }
            if method == "OPTIONS" { return send(&mut w, 200, "OK", "text/plain", &[("DAV", "1".into()), ("Allow", "OPTIONS, PROPFIND, GET, HEAD".into())], b"", false); }
            let Some(p) = proj.clone() else { return send(&mut w, 404, "Not Found", "text/plain", &[], b"", method == "HEAD"); };
            *p.last.lock().unwrap() = std::time::Instant::now();
            if !["PROPFIND", "GET", "HEAD"].contains(&method.as_str()) { return send(&mut w, 405, "Method Not Allowed", "text/plain", &[], b"", false); }
            let ready = p.phase.lock().unwrap().clone();
            // Stub root metadata, volume probes: answered without restoring.
            if matches!(ready, Phase::Stub | Phase::Failed) {
                if method == "PROPFIND" && rel.is_empty() && depth == "0" { return propfind(&mut w, &path, &[(path.clone(), std::fs::metadata(p.dir.parent().unwrap_or(Path::new("/"))).ok(), true)], false); }
                if rel.split('/').next().map_or(false, is_probe) { return send(&mut w, 404, "Not Found", "text/plain", &[], b"", method == "HEAD"); }
            }
            let staged = match wait_ready(&sh, &name, &p) { Some(s) => s, None => return send(&mut w, 503, "Service Unavailable", "text/plain", &[], b"restore failed", method == "HEAD") };
            let Some(safe) = safe else { return send(&mut w, 404, "Not Found", "text/plain", &[], b"", method == "HEAD"); };
            let real = staged.join(&safe);
            trace(format!("serving {}", real.display()));
            let Ok(m) = std::fs::symlink_metadata(&real) else { return send(&mut w, 404, "Not Found", "text/plain", &[], b"", method == "HEAD"); };
            if method == "PROPFIND" {
                let mut ents = vec![(path.clone(), Some(m.clone()), m.is_dir())];
                if depth != "0" && m.is_dir() {
                    let mut v: Vec<_> = std::fs::read_dir(&real)?.flatten().collect();
                    v.sort_by_key(|e| e.file_name());
                    for e in v { if let Ok(em) = std::fs::symlink_metadata(e.path()) { let isd = em.is_dir(); ents.push((format!("{}/{}", path.trim_end_matches('/'), e.file_name().to_string_lossy()), Some(em), isd)); } }
                }
                return propfind(&mut w, &path, &ents, true);
            }
            if !guard::inside(&staged, &real) { return send(&mut w, 404, "Not Found", "text/plain", &[], b"", method == "HEAD"); }
            let data = std::fs::read(&real).unwrap_or_default();
            let r = send(&mut w, 200, "OK", "application/octet-stream", &[("Last-Modified", http_date(m.mtime())), ("Connection", "close".into())], &data, method == "HEAD");
            *p.last.lock().unwrap() = std::time::Instant::now();
            r
        })();
        // Past this point every answer came from the staged folder (phase Ready) and carried Connection: close: a kept-alive socket would keep the mount busy and stall its unmount.
        if res.is_err() || proj.as_ref().map_or(false, |p| matches!(*p.phase.lock().unwrap(), Phase::Ready(_))) { return; }
    }
}

fn close_hdr(close: bool) -> Vec<(&'static str, String)> { if close { vec![("Connection", "close".into())] } else { vec![] } }

/// umount that cannot wedge the caller: a mount stuck in a dead server is killed after `secs` instead of hanging this thread in U state.
fn umount(dir: &Path, force: bool, secs: u64) -> bool {
    let mut c = Command::new("umount");
    if force { c.arg("-f"); }
    let Ok(mut ch) = c.arg(dir).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn() else { return false };
    let t = std::time::Instant::now();
    loop {
        match ch.try_wait() { Ok(Some(st)) => return st.success(), Ok(None) if t.elapsed() < Duration::from_secs(secs) => std::thread::sleep(Duration::from_millis(50)), _ => { let _ = ch.kill(); let _ = ch.wait(); return false; } }
    }
}

/// First real access: start the restore on a worker (once), then wait for the staged folder. None = restore failed (stub stays).
fn wait_ready(sh: &Arc<Shared>, name: &str, p: &Arc<Project>) -> Option<PathBuf> {
    let mut g = p.phase.lock().unwrap();
    if *g == Phase::Stub || *g == Phase::Failed {
        *g = Phase::Working;
        let (sh2, p2, n) = (sh.clone(), p.clone(), name.to_string());
        std::thread::spawn(move || {
            trace(format!("restore start {n}"));
            let r = sh2.hydrate.get().map(|h| h(&n));
            // Ok: activate() already published Ready. Err: back to a retryable stub.
            if !matches!(r, Some(Ok(_))) { trace(format!("restore failed {n}: {:?}", r.map(|x| x.err().map(|e| e.to_string())))); *p2.phase.lock().unwrap() = Phase::Failed; p2.cv.notify_all(); }
        });
    }
    loop {
        match &*g { Phase::Ready(s) => return Some(s.clone()), Phase::Failed => return None, _ => {} }
        g = p.cv.wait(g).unwrap();
    }
}

fn propfind(w: &mut TcpStream, _path: &str, ents: &[(String, Option<std::fs::Metadata>, bool)], close: bool) -> std::io::Result<()> {
    let mut o = String::from("<?xml version=\"1.0\" encoding=\"utf-8\"?><D:multistatus xmlns:D=\"DAV:\">");
    for (href, m, d) in ents {
        let (mt, ct, sz) = m.as_ref().map_or((0, 0, 0), |m| (m.mtime(), m.ctime(), m.len()));
        let href: String = href.split('/').map(|s| pct(s)).collect::<Vec<_>>().join("/");
        o += &format!("<D:response><D:href>{}</D:href><D:propstat><D:prop><D:resourcetype>{}</D:resourcetype><D:getcontentlength>{}</D:getcontentlength><D:getlastmodified>{}</D:getlastmodified><D:creationdate>{}</D:creationdate></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response>", xml(&href), if *d { "<D:collection/>" } else { "" }, if *d { 0 } else { sz }, http_date(mt), iso(ct));
    }
    o += "</D:multistatus>";
    send(w, 207, "Multi-Status", "text/xml; charset=utf-8", &close_hdr(close), o.as_bytes(), false)
}

#[cfg(test)]
mod tests {
    #[test]
    fn stale_sweep_compares_path_components() {
        assert!(super::is_under("/Users/x/Dev/app", "/Users/x/Dev"));
        assert!(super::is_under("/Users/x/Dev", "/Users/x/Dev"));
        assert!(!super::is_under("/Users/x/Developer/app", "/Users/x/Dev"));
    }
}
