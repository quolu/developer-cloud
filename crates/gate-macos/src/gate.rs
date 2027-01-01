use crate::{guard, meta};
use devcloud_core::{control::ConnLimit, gate::OsTransparentGate, tree::{is_bundle_info, TreeFn}, Error, Result};
use std::collections::HashMap;
use std::ffi::CString;
use std::io::{BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::Duration;

#[cfg(target_os = "macos")]
use devcloud_core::safety::has_cwd_in;
#[cfg(not(target_os = "macos"))] // test builds of the server on Linux
fn has_cwd_in(_: &Path) -> bool { false }

/// Core::hydrate_by(project, what triggered it).
pub type HydrateFn = Arc<dyn Fn(&str, &str) -> Result<bool> + Send + Sync>;

/// Core::queue_info_fill(project).
pub type FillFn = Arc<dyn Fn(&str) + Send + Sync>;

#[derive(Clone, PartialEq)]
enum Phase { Stub, Working, Ready(PathBuf), Failed }

/// `canon_dir`: the folder's real path, resolved before anything was mounted on it.
struct Project { dir: PathBuf, canon_dir: PathBuf, phase: Mutex<Phase>, cv: Condvar, last: Mutex<std::time::Instant> }
/// `secret`: this run's HTTP Basic password (guard::new_secret); a request without it gets 401 before anything is looked up or restored.
struct Shared { projects: Mutex<HashMap<String, Arc<Project>>>, hydrate: OnceLock<HydrateFn>, tree: OnceLock<TreeFn>, fill: OnceLock<FillFn>, secret: String, gets: ConnLimit }

pub struct MacGate { shared: Arc<Shared>, port: u16, root: Option<PathBuf> }

/// GETs that may block (process scan, restore) at once: the other connections stay free for the PROPFIND/HEAD a scan or restore can set off itself.
const MAX_GETS: usize = 48;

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
        let canon = std::fs::canonicalize(root).ok(); // once, before any stub is mounted
        let secret = guard::new_secret().map_err(io)?; // kept in this process only: it reaches mount_webdav over a pty, see install_stub
        let l = TcpListener::bind("127.0.0.1:0").map_err(io)?;
        let port = l.local_addr().map_err(io)?.port();
        trace(format!("http server on 127.0.0.1:{port}"));
        let shared = Arc::new(Shared { projects: Mutex::new(HashMap::new()), hydrate: OnceLock::new(), tree: OnceLock::new(), fill: OnceLock::new(), secret, gets: ConnLimit::default() });
        let s = shared.clone();
        let limit = ConnLimit::default();
        std::thread::spawn(move || for c in l.incoming().flatten() {
            let Some(slot) = limit.try_acquire(guard::MAX_CONNS) else { continue }; // over the cap: `c` drops, the peer sees a closed connection
            let s = s.clone();
            std::thread::spawn(move || { let _slot = slot; serve_conn(c, s) });
        });
        Ok(Arc::new(Self { shared, port, root: canon }))
    }
    pub fn bind(&self, f: HydrateFn, t: TreeFn, i: FillFn) { let _ = self.shared.hydrate.set(f); let _ = self.shared.tree.set(t); let _ = self.shared.fill.set(i); }
}

/// Mount point `mp` lies at or under `root` (by path components: "/Users/x/Developer" is not under "/Users/x/Dev").
fn is_under(mp: &str, root: &str) -> bool { Path::new(mp).starts_with(root) }

/// How long mount_webdav may take in all. It returns within a second or two when the server answers; a hang means a dead server or a prompt we do not recognise.
const MOUNT_LIMIT: Duration = Duration::from_secs(30);

/// Kills mount_webdav, its `script` wrapper and the webdavfs_agent it started for this mount (they live in other sessions, so a process-group kill would miss them).
fn kill_webdav(url: &str, dir: &Path) {
    let Ok(o) = Command::new("ps").args(["-axww", "-o", "pid=,command="]).output() else { return };
    let d = dir.to_string_lossy();
    for l in String::from_utf8_lossy(&o.stdout).lines() {
        let Some((pid, cmd)) = l.trim().split_once(' ') else { continue };
        if (cmd.contains("mount_webdav") || cmd.contains("webdavfs_agent")) && (cmd.contains(url) || cmd.contains(&*d)) {
            if let Ok(p) = pid.parse::<i32>() { unsafe { libc::kill(p, libc::SIGKILL); } }
        }
    }
}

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
        // the parent is never a stub, so this resolves nothing that is mounted
        let parent = self.root.clone().or_else(|| dir.parent()?.canonicalize().ok()).unwrap_or_else(|| dir.parent().unwrap_or(Path::new("/")).to_path_buf());
        let p = Arc::new(Project { dir: dir.to_path_buf(), canon_dir: parent.join(&name), phase: Mutex::new(Phase::Stub), cv: Condvar::new(), last: Mutex::new(std::time::Instant::now()) });
        self.shared.projects.lock().unwrap().insert(name.clone(), p);
        let url = format!("http://127.0.0.1:{}/{}/", self.port, pct(&name));
        // mount_webdav -i asks for the user name and password on its tty: they go in over a pty (`script`), each only at its prompt, so the secret is never in argv, the URL,
        // the mount table or the keychain. -S keeps every dialog away. Bounded: on a failure the whole tool (mount_webdav and the webdavfs_agent it started) is killed.
        let mut c = Command::new("script");
        c.args(["-q", "/dev/null", "mount_webdav", "-S", "-i", "-o", "nobrowse,rdonly", &url]).arg(dir);
        let fail = |why: String| { kill_webdav(&url, dir); umount(dir, true, 5); self.shared.projects.lock().unwrap().remove(&name); Error::State(format!("mount_webdav: {}", why.replace(&self.shared.secret, "").trim())) }; // a half-made mount must not stay under the project path
        match devcloud_core::mount::run_with_credentials(c, guard::USER.as_bytes(), self.shared.secret.as_bytes(), Duration::from_secs(20), MOUNT_LIMIT) {
            Ok(r) if r.ok => Ok(()),
            Ok(r) => Err(fail(r.output)),
            Err(e) => Err(fail(e.detail())),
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
        #[cfg(target_os = "macos")]
        let swapped = unsafe { libc::renamex_np(a.as_ptr(), b.as_ptr(), libc::RENAME_SWAP) } == 0;
        #[cfg(not(target_os = "macos"))] // test builds of the server on Linux
        let swapped = { let _ = (a, b); false };
        if !swapped { return Err(io(std::io::Error::last_os_error())); }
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

fn send(w: &mut TcpStream, code: u16, reason: &str, ctype: &str, extra: &[(&str, String)], body: &[u8], head: bool) -> std::io::Result<()> {
    // One request per connection: webdavfs_agent pools keep-alive sockets per mount, and idle ones used up MAX_CONNS past ~20 mounts.
    write!(w, "HTTP/1.1 {code} {reason}\r\nConnection: close\r\nContent-Length: {}\r\nContent-Type: {ctype}\r\n", body.len())?;
    for (k, v) in extra { write!(w, "{k}: {v}\r\n")?; }
    w.write_all(b"\r\n")?;
    if !head { w.write_all(body)?; }
    w.flush()
}

fn serve_conn(c: TcpStream, sh: Arc<Shared>) {
    let (mut w, t) = match (c.try_clone(), c.try_clone()) { (Ok(w), Ok(t)) => (w, t), _ => return };
    let mut r = BufReader::new(c);
    let refuse = |w: &mut TcpStream, code: u16, reason: &str| { let _ = send(w, code, reason, "text/plain", &[], b"", false); };
    // Nothing is read for long, allocated or looked up before the secret is proven: a peer without it gets a few seconds and one 401.
    let _ = t.set_read_timeout(Some(guard::PRE_AUTH_TIMEOUT));
    let head = match guard::read_head(&mut r) {
        Ok(h) => h,
        Err(guard::HeadError::TooLarge(431)) => return refuse(&mut w, 431, "Request Header Fields Too Large"),
        Err(guard::HeadError::TooLarge(code)) => return refuse(&mut w, code, "Bad Request"),
        Err(_) => return,
    };
    if !guard::authorized(head.auth.as_deref(), &sh.secret) {
        let _ = send(&mut w, 401, "Unauthorized", "text/plain", &[("WWW-Authenticate", "Basic realm=\"devcloud\"".into())], b"", head.method == "HEAD");
        return;
    }
    let _ = t.set_read_timeout(Some(Duration::from_secs(600)));
    if head.len > guard::MAX_BODY { return refuse(&mut w, 413, "Payload Too Large"); }
    let mut body = vec![0u8; head.len as usize];
    if r.read_exact(&mut body).is_err() { return; }
    let (method, depth, len) = (head.method, head.depth, head.len);
    let path = guard::unpct(head.target.split('?').next().unwrap_or("/"));
    let mut parts = path.trim_start_matches('/').splitn(2, '/');
    let (name, rel) = (parts.next().unwrap_or("").to_string(), parts.next().unwrap_or("").trim_end_matches('/').to_string());
    let safe = guard::safe_rel(&rel);
    let proj = sh.projects.lock().unwrap().get(&name).cloned();
    trace(format!("req {method} {path} depth={depth} len={len}"));
    let _ = (|| -> std::io::Result<()> {
        if method == "OPTIONS" { return send(&mut w, 200, "OK", "text/plain", &[("DAV", "1".into()), ("Allow", "OPTIONS, PROPFIND, GET, HEAD".into())], b"", false); }
        let Some(p) = proj.clone() else { return send(&mut w, 404, "Not Found", "text/plain", &[], b"", method == "HEAD"); };
        *p.last.lock().unwrap() = std::time::Instant::now();
        if !["PROPFIND", "GET", "HEAD"].contains(&method.as_str()) { return send(&mut w, 405, "Method Not Allowed", "text/plain", &[], b"", false); }
        // a bad path is refused before anything can start a restore
        let Some(safe) = safe else { return send(&mut w, 404, "Not Found", "text/plain", &[], b"", method == "HEAD"); };
        let ready = p.phase.lock().unwrap().clone();
        let _get = if method == "GET" && !matches!(ready, Phase::Ready(_)) && !meta::OPT_OUT.contains(&rel.as_str()) && !is_bundle_info(&rel) {
            let Some(slot) = sh.gets.try_acquire(MAX_GETS) else { return send(&mut w, 503, "Service Unavailable", "text/plain", &[], b"busy", false) };
            Some(slot)
        } else { None };
        // Until the folder is restored, listing and metadata come from the tree manifest; only reading a file's bytes restores.
        if !matches!(ready, Phase::Ready(_)) {
            let tree = || sh.tree.get().ok_or_else(|| Error::State("no tree bound".into())).and_then(|t| t(&name));
            // a restore already under way takes every reader
            let has_cwd = || ready == Phase::Working || has_cwd_in(&p.canon_dir);
            match meta::answer(&method, &depth, &safe.to_string_lossy(), tree, has_cwd) {
                meta::Answer::Restore => {}
                meta::Answer::Info(bytes, mtime) => return send(&mut w, 200, "OK", "application/octet-stream", &[("Last-Modified", http_date(mtime as i64))], &bytes, false),
                meta::Answer::Unfilled => {
                    if let Some(fill) = sh.fill.get() { fill(&name); }
                    return send(&mut w, 503, "Service Unavailable", "text/plain", &[], b"", false);
                }
                meta::Answer::Root => return propfind(&mut w, &[stat_res(path.clone(), std::fs::metadata(p.dir.parent().unwrap_or(Path::new("/"))).ok().as_ref(), true)]),
                meta::Answer::List(items) => {
                    let list: Vec<Res> = items.into_iter().map(|i| Res { href: match &i.name { Some(n) => format!("{}/{n}", path.trim_end_matches('/')), None => path.clone() }, mtime: i.mtime as i64, ctime: i.mtime as i64, size: i.size, dir: i.dir }).collect();
                    return propfind(&mut w, &list);
                }
                meta::Answer::Head(i) => {
                    write!(w, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nContent-Type: application/octet-stream\r\nLast-Modified: {}\r\nConnection: close\r\n\r\n", i.size, http_date(i.mtime as i64))?;
                    return w.flush();
                }
                meta::Answer::Empty => return send(&mut w, 200, "OK", "application/octet-stream", &[], b"", method == "HEAD"),
                meta::Answer::NotFound => return send(&mut w, 404, "Not Found", "text/plain", &[], b"", method == "HEAD"),
                meta::Answer::Unavailable => return send(&mut w, 503, "Service Unavailable", "text/plain", &[], b"", method == "HEAD"),
            }
        }
        let staged = match wait_ready(&sh, &name, &p, &format!("{method} {}", safe.to_string_lossy())) { Some(s) => s, None => return send(&mut w, 503, "Service Unavailable", "text/plain", &[], b"restore failed", method == "HEAD") };
        let real = staged.join(&safe);
        trace(format!("serving {}", real.display()));
        let Ok(m) = std::fs::symlink_metadata(&real) else { return send(&mut w, 404, "Not Found", "text/plain", &[], b"", method == "HEAD"); };
        if method == "PROPFIND" {
            let mut ents = vec![stat_res(path.clone(), Some(&m), m.is_dir())];
            if depth != "0" && m.is_dir() {
                let mut v: Vec<_> = std::fs::read_dir(&real)?.flatten().collect();
                v.sort_by_key(|e| e.file_name());
                for e in v { if let Ok(em) = std::fs::symlink_metadata(e.path()) { let isd = em.is_dir(); ents.push(stat_res(format!("{}/{}", path.trim_end_matches('/'), e.file_name().to_string_lossy()), Some(&em), isd)); } }
            }
            return propfind(&mut w, &ents);
        }
        if !guard::inside(&staged, &real) { return send(&mut w, 404, "Not Found", "text/plain", &[], b"", method == "HEAD"); }
        // streamed from the opened file (checked by `inside` above): a large file is never held in memory whole
        let Some((mut f, len)) = std::fs::File::open(&real).ok().and_then(|f| { let md = f.metadata().ok()?; md.is_file().then(|| (f, md.len())) }) else { return send(&mut w, 404, "Not Found", "text/plain", &[], b"", method == "HEAD"); };
        write!(w, "HTTP/1.1 200 OK\r\nContent-Length: {len}\r\nContent-Type: application/octet-stream\r\nLast-Modified: {}\r\nConnection: close\r\n\r\n", http_date(m.mtime()))?;
        let r = if method == "HEAD" { w.flush() } else { std::io::copy(&mut (&mut f).take(len), &mut w).and_then(|_| w.flush()) };
        *p.last.lock().unwrap() = std::time::Instant::now();
        r
    })();
}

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
fn wait_ready(sh: &Arc<Shared>, name: &str, p: &Arc<Project>, why: &str) -> Option<PathBuf> {
    let mut g = p.phase.lock().unwrap();
    if *g == Phase::Stub || *g == Phase::Failed {
        *g = Phase::Working;
        let (sh2, p2, n, why) = (sh.clone(), p.clone(), name.to_string(), why.to_string());
        std::thread::spawn(move || {
            trace(format!("restore start {n} ({why})"));
            let r = sh2.hydrate.get().map(|h| h(&n, &why));
            // Ok: activate() already published Ready. Err: back to a retryable stub.
            if !matches!(r, Some(Ok(_))) { trace(format!("restore failed {n}: {:?}", r.map(|x| x.err().map(|e| e.to_string())))); *p2.phase.lock().unwrap() = Phase::Failed; p2.cv.notify_all(); }
        });
    }
    loop {
        match &*g { Phase::Ready(s) => return Some(s.clone()), Phase::Failed => return None, _ => {} }
        g = p.cv.wait(g).unwrap();
    }
}

struct Res { href: String, mtime: i64, ctime: i64, size: u64, dir: bool }
fn stat_res(href: String, m: Option<&std::fs::Metadata>, dir: bool) -> Res { let (mtime, ctime, size) = m.map_or((0, 0, 0), |m| (m.mtime(), m.ctime(), m.len())); Res { href, mtime, ctime, size, dir } }

fn propfind(w: &mut TcpStream, ents: &[Res]) -> std::io::Result<()> {
    let mut o = String::from("<?xml version=\"1.0\" encoding=\"utf-8\"?><D:multistatus xmlns:D=\"DAV:\">");
    for Res { href, mtime: mt, ctime: ct, size: sz, dir: d } in ents {
        let href: String = href.split('/').map(|s| pct(s)).collect::<Vec<_>>().join("/");
        o += &format!("<D:response><D:href>{}</D:href><D:propstat><D:prop><D:resourcetype>{}</D:resourcetype><D:getcontentlength>{}</D:getcontentlength><D:getlastmodified>{}</D:getlastmodified><D:creationdate>{}</D:creationdate></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response>", xml(&href), if *d { "<D:collection/>" } else { "" }, if *d { 0 } else { *sz }, http_date(*mt), iso(*ct));
    }
    o += "</D:multistatus>";
    send(w, 207, "Multi-Status", "text/xml; charset=utf-8", &[], o.as_bytes(), false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use devcloud_core::tree::{Entry, IndexedTree, Kind};

    fn get(sh: &Arc<Shared>, path: &str) -> String {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut c = TcpStream::connect(l.local_addr().unwrap()).unwrap();
        c.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let s = sh.clone();
        let server = l.accept().unwrap().0;
        std::thread::spawn(move || serve_conn(server, s));
        // "devcloud:s"
        write!(c, "GET {path} HTTP/1.1\r\nAuthorization: Basic ZGV2Y2xvdWQ6cw==\r\n\r\n").unwrap();
        let mut out = String::new();
        c.read_to_string(&mut out).expect("answered without waiting for the restore");
        out
    }

    #[test]
    fn bundle_info_is_answered_while_a_restore_is_running() {
        let filled = Arc::new(Mutex::new(Vec::new()));
        let sh = Arc::new(Shared { projects: Mutex::new(HashMap::new()), hydrate: OnceLock::new(), tree: OnceLock::new(), fill: OnceLock::new(), secret: "s".into(), gets: ConnLimit::default() });
        let _ = sh.tree.set(Arc::new(|_: &str| {
            let file = |p: &str| Entry { rel_path: p.into(), kind: Kind::File, size: 2, mtime: 0, mode: 0, target: None };
            Ok(Arc::new(IndexedTree::new(vec![file("X.app/Contents/Info.plist"), file("Old.app/Contents/Info.plist")]).with_info([("X.app/Contents/Info.plist".to_string(), "6869".to_string())].into())))
        }));
        let f = filled.clone();
        let _ = sh.fill.set(Arc::new(move |p: &str| f.lock().unwrap().push(p.to_string())));
        sh.projects.lock().unwrap().insert("p".into(), Arc::new(Project { dir: "/nonexistent/p".into(), canon_dir: "/nonexistent/p".into(), phase: Mutex::new(Phase::Working), cv: Condvar::new(), last: Mutex::new(std::time::Instant::now()) }));
        // every GET slot taken by readers waiting for the restore
        let _held: Vec<_> = (0..MAX_GETS).map(|_| sh.gets.try_acquire(MAX_GETS).unwrap()).collect();
        let r = get(&sh, "/p/X.app/Contents/Info.plist");
        assert!(r.starts_with("HTTP/1.1 200") && r.ends_with("\r\n\r\nhi"), "{r}");
        let r = get(&sh, "/p/Old.app/Contents/Info.plist");
        assert!(r.starts_with("HTTP/1.1 503"), "{r}");
        assert_eq!(*filled.lock().unwrap(), ["p"]);
    }

    #[test]
    fn stale_sweep_compares_path_components() {
        assert!(super::is_under("/Users/x/Dev/app", "/Users/x/Dev"));
        assert!(super::is_under("/Users/x/Dev", "/Users/x/Dev"));
        assert!(!super::is_under("/Users/x/Developer/app", "/Users/x/Dev"));
    }
}
