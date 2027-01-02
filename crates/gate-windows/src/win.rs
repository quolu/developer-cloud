//! Windows P1 adapter (Cloud Filter API). The managed Developer root is a sync root; an evicted project is a directory placeholder.
//! Listing it (FETCH_PLACEHOLDERS) creates child placeholders from the tree manifest and restores nothing. Reading a file's bytes
//! (FETCH_DATA), deleting or renaming inside it blocks in the callback while Core::hydrate stages the verified folder;
//! `remove_stub_and_activate_local` hands the waiting readers their bytes and moves the folder into the placeholder, then
//! CfRevertPlaceholder turns everything into plain NTFS. Scanner processes are refused as "offline" instead of triggering a restore.
//! Clean-room: written from Microsoft's cfapi documentation; nextcloud/desktop was only read for behavior.
use devcloud_core::{gate::OsTransparentGate, tree::{Kind, TreeFn}, Error, Result};
use std::collections::HashSet;
use std::ffi::c_void;
use std::io::Read;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use crate::scan::{is_scanner, scanner_set};
use crate::waiters::Waiters;
use windows::{core::*, Win32::Foundation::{CloseHandle, HANDLE, NTSTATUS, STATUS_CLOUD_FILE_NETWORK_UNAVAILABLE, STATUS_CLOUD_FILE_UNSUCCESSFUL}, Win32::Storage::CloudFilters::*, Win32::Storage::FileSystem::*};

/// Core::hydrate_by(project, what triggered it).
pub type HydrateFn = Arc<dyn Fn(&str, &str) -> Result<bool> + Send + Sync>;

/// Every listed child gets this one short identity; the gate never reads it. cldflt.sys corrupts the records that follow an identity of
/// 134 bytes or more in the same batch (error 363), so a file name must not be used.
static IDENTITY: [u8; 2] = *b"dc";

/// ERROR_CLOUD_FILE_METADATA_CORRUPT
const CORRUPT: i32 = 363;

/// OFFLINE | RECALL_ON_DATA_ACCESS: the file has no local bytes. Reading attributes does not trigger a fetch.
const DEHYDRATED: u32 = 0x0040_1000;

#[derive(Clone, Copy)]
struct Request { conn: CF_CONNECTION_KEY, transfer: i64, request: i64 }
enum What { Data { rel: String, size: i64, offset: i64, length: i64 }, Delete, Rename }
struct Pending { req: Request, what: What }
struct Shared { root: PathBuf, root_norm: String, scanners: HashSet<String>, hydrate: OnceLock<HydrateFn>, tree: OnceLock<TreeFn>, waiters: Waiters<Pending> }
/// The callbacks reach the current gate's state through this. A new start (the engine restarts after Settings > Save) replaces it (RC8 D-RC8-3).
static SHARED: Mutex<Option<Arc<Shared>>> = Mutex::new(None);
fn current() -> Option<Arc<Shared>> { SHARED.lock().unwrap().clone() }

pub struct WindowsGate { root: PathBuf, shared: Arc<Shared>, key: Mutex<Option<CF_CONNECTION_KEY>> }

fn wide(p: &Path) -> Vec<u16> { p.as_os_str().encode_wide().chain(Some(0)).collect() }
fn werr(e: windows::core::Error) -> Error { Error::State(format!("cfapi: {e}")) }
fn trace(s: String) { if std::env::var_os("DEVCLOUD_TRACE").is_some() { eprintln!("[trace] {s}"); } }

impl WindowsGate {
    /// Registers (idempotent) and connects `root` as the sync root. `scanners` adds to DEFAULT_SCANNERS.
    pub fn start(root: &Path, scanners: &[String]) -> Result<Arc<Self>> {
        // volume-relative, as CF_CALLBACK_INFO.NormalizedPath; long names, links followed (the configured spelling may differ, e.g. RUNNER~1)
        let real = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf()).to_string_lossy().trim_start_matches(r"\\?\").to_string();
        let root_norm = real.get(2..).unwrap_or(&real).trim_end_matches('\\').to_ascii_lowercase();
        let shared = Arc::new(Shared { root: root.to_path_buf(), root_norm, scanners: scanner_set(scanners), hydrate: OnceLock::new(), tree: OnceLock::new(), waiters: Waiters::default() });
        *SHARED.lock().unwrap() = Some(shared.clone());
        let w = wide(root);
        let (name, ver): (Vec<u16>, Vec<u16>) = ("DeveloperCloud\0".encode_utf16().collect(), concat!(env!("CARGO_PKG_VERSION"), "\0").encode_utf16().collect());
        unsafe {
            let reg = CF_SYNC_REGISTRATION { StructSize: std::mem::size_of::<CF_SYNC_REGISTRATION>() as u32, ProviderName: PCWSTR(name.as_ptr()), ProviderVersion: PCWSTR(ver.as_ptr()), ..Default::default() };
            let mut pol = CF_SYNC_POLICIES { StructSize: std::mem::size_of::<CF_SYNC_POLICIES>() as u32, ..Default::default() };
            pol.Hydration.Primary = CF_HYDRATION_POLICY_FULL;
            pol.Population.Primary = CF_POPULATION_POLICY_FULL;
            CfRegisterSyncRoot(PCWSTR(w.as_ptr()), &reg, &pol, CF_REGISTER_FLAG_UPDATE).map_err(werr)?;
            let cb = |t, f: unsafe extern "system" fn(*const CF_CALLBACK_INFO, *const CF_CALLBACK_PARAMETERS)| CF_CALLBACK_REGISTRATION { Type: t, Callback: Some(f) };
            let table = [
                cb(CF_CALLBACK_TYPE_FETCH_PLACEHOLDERS, on_fetch_placeholders),
                cb(CF_CALLBACK_TYPE_FETCH_DATA, on_fetch_data),
                cb(CF_CALLBACK_TYPE_NOTIFY_DELETE, on_delete),
                cb(CF_CALLBACK_TYPE_NOTIFY_RENAME, on_rename),
                CF_CALLBACK_REGISTRATION { Type: CF_CALLBACK_TYPE_NONE, Callback: None },
            ];
            let key = CfConnectSyncRoot(PCWSTR(w.as_ptr()), table.as_ptr(), None::<*const c_void>, CF_CONNECT_FLAG_REQUIRE_PROCESS_INFO | CF_CONNECT_FLAG_REQUIRE_FULL_FILE_PATH).map_err(werr)?;
            Ok(Arc::new(Self { root: root.to_path_buf(), shared, key: Mutex::new(Some(key)) }))
        }
    }
    pub fn bind(&self, f: HydrateFn, t: TreeFn) { let _ = self.shared.hydrate.set(f); let _ = self.shared.tree.set(t); }
    /// Remove the sync root registration (uninstall). Placeholders must be hydrated or deleted first.
    pub fn unregister(root: &Path) -> Result<()> { unsafe { CfUnregisterSyncRoot(PCWSTR(wide(root).as_ptr())).map_err(werr) } }
}

impl Drop for WindowsGate { fn drop(&mut self) { if let Some(k) = self.key.lock().unwrap().take() { unsafe { let _ = CfDisconnectSyncRoot(k); } } } }

/// (project, '/'-separated path inside it) of a volume-relative path below the sync root; None = the root or outside it.
fn split(norm: &str, root_norm: &str) -> Option<(String, String)> {
    let n = norm.to_ascii_lowercase();
    let rest = n.strip_prefix(root_norm)?.strip_prefix('\\')?;
    // keep the original casing
    let orig = norm.get(norm.len() - rest.len()..)?;
    let (p, rel) = orig.split_once('\\').unwrap_or((orig, ""));
    (!p.is_empty()).then(|| (p.to_string(), rel.replace('\\', "/")))
}

fn base_name(image: &str) -> &str { image.rsplit('\\').next().unwrap_or(image) }

/// Who is calling: (is this process itself, image path).
unsafe fn caller(i: &CF_CALLBACK_INFO) -> (bool, String) {
    if i.ProcessInfo.is_null() { return (false, String::new()); }
    ((*i.ProcessInfo).ProcessId == std::process::id(), (*i.ProcessInfo).ImagePath.to_string().unwrap_or_default())
}
/// NormalizedPath with long names. It keeps 8.3 names as the caller spelled them, which matched neither the root nor the tree: the folder was
/// then listed as empty for good. Expanding reads only listings of folders that are already populated.
unsafe fn long_path(i: &CF_CALLBACK_INFO) -> String {
    let norm = i.NormalizedPath.to_string().unwrap_or_default();
    if !norm.contains('~') { return norm; }
    let drive = format!(r"\\?\{}", i.VolumeDosName.to_string().unwrap_or_default());
    let short = wide(Path::new(&format!("{drive}{norm}")));
    let mut long = vec![0u16; 32768];
    let n = GetLongPathNameW(PCWSTR(short.as_ptr()), Some(&mut long)) as usize;
    String::from_utf16_lossy(&long[..n]).get(drive.len()..).filter(|s| !s.is_empty()).map_or(norm, str::to_string)
}
fn request(i: &CF_CALLBACK_INFO) -> Request { Request { conn: i.ConnectionKey, transfer: i.TransferKey, request: i.RequestKey } }

unsafe fn execute(r: Request, kind: CF_OPERATION_TYPE, a: CF_OPERATION_PARAMETERS_0) -> windows::core::Result<()> {
    let op = CF_OPERATION_INFO { StructSize: std::mem::size_of::<CF_OPERATION_INFO>() as u32, Type: kind, ConnectionKey: r.conn, TransferKey: r.transfer, RequestKey: r.request, ..Default::default() };
    let mut par = CF_OPERATION_PARAMETERS { ParamSize: std::mem::size_of::<CF_OPERATION_PARAMETERS>() as u32, Anonymous: a };
    CfExecute(&op, &mut par)
}

fn placeholders(r: Request, status: NTSTATUS, flags: CF_OPERATION_TRANSFER_PLACEHOLDERS_FLAGS, list: &mut [CF_PLACEHOLDER_CREATE_INFO]) {
    let n = list.len();
    let a = CF_OPERATION_PARAMETERS_0 { TransferPlaceholders: CF_OPERATION_PARAMETERS_0_4 { Flags: flags, CompletionStatus: status, PlaceholderTotalCount: n as i64, PlaceholderArray: if n == 0 { std::ptr::null_mut() } else { list.as_mut_ptr() }, PlaceholderCount: n as u32, EntriesProcessed: 0 } };
    if let Err(e) = unsafe { execute(r, CF_OPERATION_TYPE_TRANSFER_PLACEHOLDERS, a) } { trace(format!("transfer placeholders: {e}")); }
}

fn data(r: Request, status: NTSTATUS, buf: *const c_void, offset: i64, length: i64) -> windows::core::Result<()> {
    let a = CF_OPERATION_PARAMETERS_0 { TransferData: CF_OPERATION_PARAMETERS_0_0 { Flags: CF_OPERATION_TRANSFER_DATA_FLAG_NONE, CompletionStatus: status, Buffer: buf, Offset: offset, Length: length } };
    unsafe { execute(r, CF_OPERATION_TYPE_TRANSFER_DATA, a) }
}

/// Answers a waiting read with the whole file (hydration policy FULL), so the placeholder ends up with all its bytes.
fn send_file(r: Request, from: &Path, size: i64, offset: i64, length: i64) {
    let res = (|| -> std::io::Result<()> {
        let mut f = std::fs::File::open(from)?;
        if f.metadata()?.len() as i64 != size { return Err(std::io::Error::other("the archived file differs from its placeholder")); }
        let mut buf = vec![0u8; 1 << 20]; // a multiple of 4 KiB, as cfapi requires for all but the last chunk
        let mut at = 0i64;
        while at < size {
            let n = (size - at).min(buf.len() as i64) as usize;
            f.read_exact(&mut buf[..n])?;
            data(r, NTSTATUS(0), buf.as_ptr().cast(), at, n as i64).map_err(std::io::Error::other)?;
            at += n as i64;
        }
        Ok(())
    })();
    if let Err(e) = res { trace(format!("fetch_data {}: {e}", from.display())); let _ = data(r, STATUS_CLOUD_FILE_UNSUCCESSFUL, std::ptr::null(), offset, length); }
}

fn ack(r: Request, what: &What, status: NTSTATUS) {
    let res = unsafe {
        match what {
            What::Delete => execute(r, CF_OPERATION_TYPE_ACK_DELETE, CF_OPERATION_PARAMETERS_0 { AckDelete: CF_OPERATION_PARAMETERS_0_7 { Flags: CF_OPERATION_ACK_DELETE_FLAG_NONE, CompletionStatus: status } }),
            What::Rename => execute(r, CF_OPERATION_TYPE_ACK_RENAME, CF_OPERATION_PARAMETERS_0 { AckRename: CF_OPERATION_PARAMETERS_0_6 { Flags: CF_OPERATION_ACK_RENAME_FLAG_NONE, CompletionStatus: status } }),
            What::Data { offset, length, .. } => data(r, status, std::ptr::null(), *offset, *length),
        }
    };
    if let Err(e) = res { trace(format!("ack: {e}")); }
}

fn failure(r: &Result<bool>) -> NTSTATUS {
    match r { Ok(_) => STATUS_CLOUD_FILE_UNSUCCESSFUL, Err(Error::RemoteUnreachable(_)) => STATUS_CLOUD_FILE_NETWORK_UNAVAILABLE, Err(_) => STATUS_CLOUD_FILE_UNSUCCESSFUL }
}

/// Unix seconds as FILETIME (100 ns since 1601).
fn filetime(secs: u64) -> i64 { (secs as i64 + 11_644_473_600) * 10_000_000 }

/// `name` (NUL-terminated) must outlive the returned value. `times`: created, accessed, written.
fn placeholder(name: &[u16], flags: CF_PLACEHOLDER_CREATE_FLAGS, dir: bool, [created, accessed, written]: [i64; 3], size: i64) -> CF_PLACEHOLDER_CREATE_INFO {
    CF_PLACEHOLDER_CREATE_INFO {
        RelativeFileName: PCWSTR(name.as_ptr()),
        Flags: flags,
        FsMetadata: CF_FS_METADATA { BasicInfo: FILE_BASIC_INFO { CreationTime: created, LastAccessTime: accessed, LastWriteTime: written, ChangeTime: written, FileAttributes: if dir { 0x10 } else { 0x80 } }, FileSize: size },
        FileIdentity: IDENTITY.as_ptr().cast(),
        FileIdentityLength: IDENTITY.len() as u32,
        ..Default::default()
    }
}

/// Makes the child placeholder `at` again from its listing metadata, alone in its batch. SUPERSEDE rewrites a file's corrupt record in place.
fn create_child(at: &Path, m: &std::fs::Metadata, extra: CF_PLACEHOLDER_CREATE_FLAGS) -> std::io::Result<()> {
    let (Some(parent), Some(name)) = (at.parent(), at.file_name()) else { return Err(std::io::ErrorKind::InvalidInput.into()) };
    let name = wide(Path::new(name));
    let mut flags = CF_PLACEHOLDER_CREATE_FLAG_MARK_IN_SYNC | extra;
    if m.is_dir() { flags |= CF_PLACEHOLDER_CREATE_FLAG_DISABLE_ON_DEMAND_POPULATION; }
    let times = [m.creation_time(), m.last_access_time(), m.last_write_time()].map(|t| t as i64);
    let mut ph = [placeholder(&name, flags, m.is_dir(), times, if m.is_dir() { 0 } else { m.file_size() as i64 })];
    unsafe { CfCreatePlaceholders(PCWSTR(wide(parent).as_ptr()), &mut ph, CF_CREATE_FLAG_NONE, None).map_err(std::io::Error::other)?; }
    ph[0].Result.ok().map_err(std::io::Error::other)
}

/// Removes a dehydrated file; a record listed corrupt by an earlier version is rewritten first (it holds no data of the user's).
fn remove_dehydrated(at: &Path, m: &std::fs::Metadata) -> std::io::Result<()> {
    match std::fs::remove_file(at) {
        Err(e) if e.raw_os_error() == Some(CORRUPT) => { create_child(at, m, CF_PLACEHOLDER_CREATE_FLAG_SUPERSEDE)?; std::fs::remove_file(at) }
        r => r,
    }
}

/// A folder listed corrupt by an earlier version. It could never be opened, so it holds nothing.
fn damaged_folder(at: &Path, m: &std::fs::Metadata) -> bool { m.is_dir() && matches!(std::fs::read_dir(at), Err(e) if e.raw_os_error() == Some(CORRUPT)) }

/// A damaged folder cannot be rewritten, removed or renamed, but the folder around it can: `dir` moves to `attic`, is made again, and gets back
/// everything that is not damaged or dehydrated. What stays behind has no data and cannot be deleted while damaged.
fn set_aside(dir: &Path, attic: &Path, gone: &mut Vec<(PathBuf, std::fs::Metadata)>) -> std::io::Result<()> {
    let m = std::fs::symlink_metadata(dir)?;
    std::fs::create_dir_all(attic)?;
    let mut aside = attic.join("0");
    for n in 1.. { if aside.symlink_metadata().is_err() { break; } aside = attic.join(n.to_string()); }
    std::fs::rename(dir, &aside)?;
    create_child(dir, &m, CF_PLACEHOLDER_CREATE_FLAG_NONE)?;
    let mut failed = Ok(());
    for e in std::fs::read_dir(&aside)? {
        let e = e?;
        let (at, to, m) = (e.path(), dir.join(e.file_name()), e.metadata()?);
        if damaged_folder(&at, &m) || (m.is_file() && m.file_attributes() & DEHYDRATED != 0) { gone.push((to, m)); }
        // keep moving the others back whatever one of them does
        else if let Err(x) = std::fs::rename(&at, &to) { failed = Err(x); }
    }
    failed
}

unsafe extern "system" fn on_fetch_placeholders(info: *const CF_CALLBACK_INFO, _p: *const CF_CALLBACK_PARAMETERS) {
    let i = &*info;
    let Some(sh) = current() else { return };
    let r = request(i);
    let (own, img) = caller(i);
    let none = CF_OPERATION_TRANSFER_PLACEHOLDERS_FLAG_NONE;
    let done = CF_OPERATION_TRANSFER_PLACEHOLDERS_FLAG_DISABLE_ON_DEMAND_POPULATION;
    if !own && is_scanner(&sh.scanners, &img) { return placeholders(r, STATUS_CLOUD_FILE_NETWORK_UNAVAILABLE, none, &mut []); }
    let norm = long_path(i);
    trace(format!("fetch_placeholders path={norm} image={img}"));
    // The sync root itself holds only real directories; a folder that is being filled needs no placeholders.
    let Some((p, rel)) = split(&norm, &sh.root_norm) else { return placeholders(r, NTSTATUS(0), done, &mut []) };
    if sh.waiters.is_activated(&p) { return placeholders(r, NTSTATUS(0), done, &mut []); }
    // Without a tree the listing fails and is asked again later: never "populated, empty", never a restore.
    let tree = match sh.tree.get().map(|t| t(&p)) { Some(Ok(t)) => t, x => { trace(format!("tree {p}: {:?}", x.and_then(|x| x.err().map(|e| e.to_string())))); return placeholders(r, STATUS_CLOUD_FILE_NETWORK_UNAVAILABLE, none, &mut []) } };
    let names: Vec<Vec<u16>> = tree.children(&rel).iter().map(|n| n.encode_utf16().chain(Some(0)).collect()).collect();
    let mut list: Vec<CF_PLACEHOLDER_CREATE_INFO> = tree.children(&rel).iter().zip(&names).map(|(n, w)| {
        let child = if rel.is_empty() { n.clone() } else { format!("{rel}/{n}") };
        // a placeholder cannot be a link: show what it points at (the restore puts the link itself back)
        let (dir, size, mtime) = tree.resolve(&child).map_or((false, 0, 0), |e| (e.kind == Kind::Dir, if e.kind == Kind::File { e.size } else { 0 }, e.mtime));
        placeholder(w, CF_PLACEHOLDER_CREATE_FLAG_MARK_IN_SYNC, dir, [filetime(mtime); 3], size as i64)
    }).collect();
    placeholders(r, NTSTATUS(0), done, &mut list);
}

unsafe extern "system" fn on_fetch_data(info: *const CF_CALLBACK_INFO, params: *const CF_CALLBACK_PARAMETERS) {
    let i = &*info;
    let Some(sh) = current() else { return };
    let f = (*params).Anonymous.FetchData;
    let (req, offset, length) = (request(i), f.RequiredFileOffset, f.RequiredLength);
    let refuse = |status| { let _ = data(req, status, std::ptr::null(), offset, length); };
    let (own, img) = caller(i);
    if own { return refuse(STATUS_CLOUD_FILE_UNSUCCESSFUL); }
    if is_scanner(&sh.scanners, &img) { return refuse(STATUS_CLOUD_FILE_NETWORK_UNAVAILABLE); }
    let norm = long_path(i);
    trace(format!("fetch_data path={norm} image={img}"));
    let (Some((p, rel)), Some(h)) = (split(&norm, &sh.root_norm), sh.hydrate.get()) else { return refuse(STATUS_CLOUD_FILE_UNSUCCESSFUL) };
    let why = format!("FETCH_DATA {rel} ({})", base_name(&img));
    let size = i.FileSize;
    let staged = devcloud_core::gate::staged_path(&sh.root.join(".devcloud-staging"), &p).join(&rel);
    let Some(id) = sh.waiters.enter(&p, Pending { req, what: What::Data { rel, size, offset, length } }) else {
        // the folder is being filled right now
        return send_file(req, &staged, size, offset, length);
    };
    let res = h(&p, &why);
    // The restore's activation answered this reader (and every other waiting one) already.
    if sh.waiters.take(&p, id).is_some() { refuse(failure(&res)); }
}

/// Delete or rename of a placeholder: it takes the real folder, so restore first.
unsafe fn on_change(info: *const CF_CALLBACK_INFO, what: What) {
    let i = &*info;
    let Some(sh) = current() else { return };
    let req = request(i);
    let (own, img) = caller(i);
    if own { return ack(req, &what, NTSTATUS(0)); }
    if is_scanner(&sh.scanners, &img) { return ack(req, &what, STATUS_CLOUD_FILE_NETWORK_UNAVAILABLE); }
    let norm = long_path(i);
    let Some((p, rel)) = split(&norm, &sh.root_norm) else { return ack(req, &what, NTSTATUS(0)) };
    let Some(h) = sh.hydrate.get() else { return ack(req, &what, STATUS_CLOUD_FILE_UNSUCCESSFUL) };
    trace(format!("change path={norm} image={img}"));
    // While the folder is being filled (the staging folder still exists) a change would hit a placeholder about to be replaced: the caller retries.
    // Once filled, the target has its bytes (a settle() that failed must not leave the folder undeletable).
    if sh.waiters.is_activated(&p) {
        let filling = devcloud_core::gate::staged_path(&sh.root.join(".devcloud-staging"), &p).exists();
        return ack(req, &what, if filling { STATUS_CLOUD_FILE_UNSUCCESSFUL } else { NTSTATUS(0) });
    }
    let kind = if matches!(what, What::Delete) { What::Delete } else { What::Rename };
    let why = format!("{} {rel} ({})", if matches!(kind, What::Delete) { "NOTIFY_DELETE" } else { "NOTIFY_RENAME" }, base_name(&img));
    let Some(id) = sh.waiters.enter(&p, Pending { req, what }) else { return ack(req, &kind, STATUS_CLOUD_FILE_UNSUCCESSFUL) };
    let res = h(&p, &why);
    if let Some(w) = sh.waiters.take(&p, id) { ack(req, &w.what, if res.is_ok() { NTSTATUS(0) } else { failure(&res) }); }
}
unsafe extern "system" fn on_delete(info: *const CF_CALLBACK_INFO, _p: *const CF_CALLBACK_PARAMETERS) { on_change(info, What::Delete) }
unsafe extern "system" fn on_rename(info: *const CF_CALLBACK_INFO, _p: *const CF_CALLBACK_PARAMETERS) { on_change(info, What::Rename) }

fn open(p: &Path, access: u32) -> windows::core::Result<HANDLE> {
    let w = wide(p);
    unsafe { CreateFileW(PCWSTR(w.as_ptr()), access, FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE, None, OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT, None) }
}

/// Is `p` a Cloud Filter placeholder (hydrated or not)?
fn is_placeholder(p: &Path) -> bool {
    let Ok(h) = open(p, 0x80 /* FILE_READ_ATTRIBUTES */) else { return false };
    let mut i = FILE_ATTRIBUTE_TAG_INFO::default();
    unsafe {
        let got = GetFileInformationByHandleEx(h, FileAttributeTagInfo, (&mut i as *mut FILE_ATTRIBUTE_TAG_INFO).cast(), std::mem::size_of::<FILE_ATTRIBUTE_TAG_INFO>() as u32);
        let _ = CloseHandle(h);
        if got.is_err() { return false; }
        let s = CfGetPlaceholderStateFromAttributeTag(i.FileAttributes, i.ReparseTag);
        s != CF_PLACEHOLDER_STATE_INVALID && s.0 & CF_PLACEHOLDER_STATE_PLACEHOLDER.0 != 0
    }
}

/// Removes what has no local bytes (nothing of the user's can be in it) before the restored files are moved in: comparing with such a
/// placeholder would read it. `staged` says where a placeholder folder stands for a link. Real files and folders are left alone.
/// `gone` collects what was removed, so a restore that fails can put it back. `attic` takes what is damaged beyond removing.
fn clear_dehydrated(dir: &Path, staged: &Path, attic: &Path, gone: &mut Vec<(PathBuf, std::fs::Metadata)>) -> std::io::Result<()> {
    for e in std::fs::read_dir(dir)? {
        let e = e?;
        if damaged_folder(&e.path(), &e.metadata()?) { set_aside(dir, attic, gone)?; break; }
    }
    for e in std::fs::read_dir(dir)? {
        let e = e?;
        let (at, from) = (e.path(), staged.join(e.file_name()));
        let m = e.metadata()?; // from the listing itself: nothing is opened, so a corrupt entry does not fail here
        if m.file_type().is_symlink() { continue; }
        if m.is_dir() {
            clear_dehydrated(&at, &from, attic, gone)?;
            let is_link = from.symlink_metadata().map(|x| x.file_type().is_symlink()).unwrap_or(false);
            if (is_link || from.symlink_metadata().is_err()) && is_placeholder(&at) && std::fs::read_dir(&at)?.next().is_none() { std::fs::remove_dir(&at)?; gone.push((at, m)); }
        } else if m.file_attributes() & DEHYDRATED != 0 {
            remove_dehydrated(&at, &m)?;
            gone.push((at, m));
        }
    }
    Ok(())
}

/// Strip the placeholder state so `at` is plain NTFS. WRITE_DAC is enough and works on read-only files. Retries briefly: a released caller may still hold it open.
fn revert(at: &Path) -> Result<()> {
    let mut last = String::new();
    for _ in 0..40 {
        match open(at, 0x0004_0000) {
            Ok(h) => unsafe { let r = CfRevertPlaceholder(h, CF_REVERT_FLAG_NONE, None); let _ = CloseHandle(h); match r { Ok(()) => return Ok(()), Err(e) => last = e.to_string() } },
            Err(e) => last = e.to_string(),
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    Err(Error::State(format!("CfRevertPlaceholder {}: {last}", at.display())))
}

/// Children first, the folder itself last: while anything is left to do, `is_stub` of the project stays true and settle() is retried.
fn revert_tree(dir: &Path) -> Result<()> {
    for e in std::fs::read_dir(dir)? {
        let e = e?;
        let m = std::fs::symlink_metadata(e.path())?;
        if m.file_type().is_symlink() { continue; }
        if m.is_dir() { revert_tree(&e.path())?; } else if is_placeholder(&e.path()) { revert(&e.path())?; }
    }
    if is_placeholder(dir) { revert(dir)?; }
    Ok(())
}

impl OsTransparentGate for WindowsGate {
    fn install_stub(&self, dir: &Path) -> Result<()> {
        if self.is_stub(dir) { return Ok(()); }
        self.shared.waiters.settled(&dir.file_name().unwrap().to_string_lossy());
        let (parent, name) = (dir.parent().unwrap_or(&self.root), dir.file_name().unwrap());
        let n: Vec<u16> = name.encode_wide().chain(Some(0)).collect();
        let mut ph = [CF_PLACEHOLDER_CREATE_INFO { RelativeFileName: PCWSTR(n.as_ptr()), Flags: CF_PLACEHOLDER_CREATE_FLAG_NONE, FsMetadata: CF_FS_METADATA { BasicInfo: FILE_BASIC_INFO { FileAttributes: 0x10, ..Default::default() }, FileSize: 0 }, FileIdentity: n.as_ptr() as *const c_void, FileIdentityLength: (n.len() * 2) as u32, ..Default::default() }];
        unsafe { CfCreatePlaceholders(PCWSTR(wide(parent).as_ptr()), &mut ph, CF_CREATE_FLAG_NONE, None).map_err(werr)?; }
        ph[0].Result.ok().map_err(werr)
    }

    fn remove_stub_and_activate_local(&self, dir: &Path, staged: &Path) -> Result<()> {
        let name = dir.file_name().unwrap().to_string_lossy().into_owned();
        let (readers, changes): (Vec<Pending>, Vec<Pending>) = self.shared.waiters.activate(&name).into_iter().partition(|p| matches!(p.what, What::Data { .. }));
        // 1. waiting readers hold their placeholder open: fill those first
        for p in readers { if let What::Data { rel, size, offset, length } = &p.what { send_file(p.req, &staged.join(rel), *size, *offset, *length); } }
        // 2. move the verified folder into the placeholder (same volume: renames only). It may already hold part or all of this tree (an earlier restore was
        // cut off after filling it): merge, never replace, and keep a differing file's staged copy in recovered/
        let mut gone = Vec::new();
        let res = (|| -> Result<()> {
            let rec = staged.parent().unwrap_or(staged).join("recovered").join(format!("{name}-{}-restore", devcloud_core::core::now()));
            let attic = staged.parent().unwrap_or(staged).join("recovered").join(format!("{name}-{}-damaged", devcloud_core::core::now()));
            clear_dehydrated(dir, staged, &attic, &mut gone)?;
            devcloud_core::core::merge_into(staged, dir, &rec)?;
            std::fs::remove_dir(staged)?;
            Ok(())
        })();
        // a failed restore leaves the folder listing what it listed before (parents first: they were removed last)
        if res.is_err() {
            for (at, m) in gone.iter().rev() {
                if at.symlink_metadata().is_err() { if let Err(e) = create_child(at, m, CF_PLACEHOLDER_CREATE_FLAG_NONE) { trace(format!("put back {}: {e}", at.display())); } }
            }
        }
        // 3. only now may a waiting delete or rename go on: its target has its bytes
        for p in changes { ack(p.req, &p.what, if res.is_ok() { NTSTATUS(0) } else { STATUS_CLOUD_FILE_UNSUCCESSFUL }); }
        if res.is_err() { self.shared.waiters.settled(&name); }
        res
    }

    fn settle(&self, dir: &Path) -> Result<()> {
        // placeholders -> native NTFS; CfRevertPlaceholder waits for every in-flight callback of this folder, none of which waits for us now
        revert_tree(dir)?;
        self.shared.waiters.settled(&dir.file_name().unwrap().to_string_lossy());
        Ok(())
    }

    fn fills_in_place(&self) -> bool { true }

    fn is_stub(&self, dir: &Path) -> bool {
        // the placeholder state stays after the folder is populated (OFFLINE is cleared then); the attributes are kept as a second sign
        is_placeholder(dir) || std::fs::symlink_metadata(dir).map(|m| m.file_attributes() & DEHYDRATED != 0).unwrap_or(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use devcloud_core::tree::{Entry, IndexedTree};
    use std::os::windows::fs::OpenOptionsExt;

    // On a driver with the defect, damaged folders made here cannot be deleted afterwards and stay under %TEMP%: point TEMP at a scratch volume.
    struct Root(PathBuf);
    impl Drop for Root { fn drop(&mut self) { let _ = WindowsGate::unregister(&self.0); } }

    fn files() -> [String; 4] { ["a".into(), "b".repeat(70), "c".into(), "d/inner".into()] }
    fn healthy(p: &Path) -> bool { open(p, 0x80).map(|h| unsafe { let _ = CloseHandle(h); }).is_ok() }
    /// Listed by another process, as Explorer would.
    fn list(dir: &Path) { assert!(std::process::Command::new("cmd").args(["/c", "dir", "/s", "/b"]).arg(dir).stdout(std::process::Stdio::null()).status().unwrap().success()); }
    /// What an earlier version listed: identity = name, one batch. The long name damages the file "c" and the folder "d" after it.
    fn old_listing(folder: &Path) {
        let mut entries = ["a".to_string(), "b".repeat(70), "c".to_string(), "d".to_string()];
        let names = entries.each_mut().map(|n| wide(Path::new(n)));
        let mut old = std::array::from_fn::<_, 4, _>(|i| { let (w, dir) = (&names[i], i == 3); CF_PLACEHOLDER_CREATE_INFO { FileIdentity: w.as_ptr().cast(), FileIdentityLength: (w.len() * 2) as u32, ..placeholder(w, CF_PLACEHOLDER_CREATE_FLAG_MARK_IN_SYNC, dir, [filetime(1); 3], if dir { 0 } else { 5 }) } });
        unsafe { CfCreatePlaceholders(PCWSTR(wide(folder).as_ptr()), &mut old, CF_CREATE_FLAG_NONE, None).unwrap(); }
        // only a driver with the defect damages them; elsewhere this is a plain restore
        eprintln!("damaged by the old batch: {:?}", entries.iter().filter(|f| !healthy(&folder.join(f))).collect::<Vec<_>>());
    }
    /// The 8.3 spelling; the same path where the volume makes no short names.
    fn short(p: &Path) -> PathBuf {
        let mut s = vec![0u16; 32768];
        let n = unsafe { GetShortPathNameW(PCWSTR(wide(p).as_ptr()), Some(&mut s)) } as usize;
        assert!(n > 0, "{p:?}");
        PathBuf::from(String::from_utf16_lossy(&s[..n]))
    }
    fn stage(root: &Path, project: &str) -> PathBuf {
        let staged = devcloud_core::gate::staged_path(&root.join(".devcloud-staging"), project);
        let _ = std::fs::remove_dir_all(&staged);
        std::fs::create_dir_all(staged.join("d")).unwrap();
        for f in files() { std::fs::write(staged.join(f), "hello").unwrap(); }
        staged
    }

    #[test]
    fn listed_placeholders_are_healthy_damaged_ones_restore_and_a_failed_restore_keeps_them_all() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().join("Developer");
        std::fs::create_dir_all(&root).unwrap();
        let gate = WindowsGate::start(&root, &[]).unwrap();
        let _root = Root(root.clone());
        gate.bind(Arc::new(|_: &str, _: &str| Err(Error::State("not in this test".into()))), Arc::new(|project: &str| {
            if project.contains('~') { return Err(Error::State(format!("short name {project}"))); }
            Ok(Arc::new(IndexedTree::new(files().map(|f| Entry { rel_path: f, kind: Kind::File, size: 5, mtime: 1, mode: 0, target: None }).into())))
        }));

        // a long name does not corrupt the entries listed after it
        let p = root.join("p");
        gate.install_stub(&p).unwrap();
        list(&p);
        for f in files() { assert!(healthy(&p.join(&f)), "{f}"); }

        // a program that spells the path with 8.3 names (PROJEC~1) gets the same listing
        let v = root.join("a-long-project-name");
        gate.install_stub(&v).unwrap();
        eprintln!("short spelling: {:?}", short(&v));
        list(&short(&v));
        for f in files() { assert!(healthy(&v.join(&f)), "8.3: {f}"); }

        // folders listed by an earlier version restore, at the top of a project ("q") and below it ("s/sub"); the user's own file stays
        for (project, sub) in [("q", ""), ("s", "sub")] {
            let q = root.join(project);
            gate.install_stub(&q).unwrap();
            let folder = q.join(sub);
            let staged = stage(&root, project);
            if !sub.is_empty() {
                std::fs::create_dir(&folder).unwrap();
                let from = stage(&root, "tmp");
                std::fs::rename(from, staged.join(sub)).unwrap();
            }
            old_listing(&folder);
            std::fs::write(folder.join("mine"), "keep").unwrap();
            gate.remove_stub_and_activate_local(&q, &staged).unwrap();
            gate.settle(&q).unwrap();
            for f in files() { assert_eq!(std::fs::read_to_string(folder.join(&f)).unwrap(), "hello", "{project}: {f}"); }
            assert_eq!(std::fs::read_to_string(folder.join("mine")).unwrap(), "keep", "{project}");
        }

        // a restore of a damaged folder that cannot finish lists them all again, now healthy
        let u = root.join("u");
        gate.install_stub(&u).unwrap();
        old_listing(&u);
        let staged = stage(&root, "u");
        let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(staged.join("c")).unwrap();
        assert!(gate.remove_stub_and_activate_local(&u, &staged).is_err());
        for f in ["a".to_string(), "b".repeat(70), "c".to_string(), "d".to_string()] { assert!(healthy(&u.join(&f)), "{f}"); }
        drop(held);
        gate.remove_stub_and_activate_local(&u, &stage(&root, "u")).unwrap();
        gate.settle(&u).unwrap();
        for f in files() { assert_eq!(std::fs::read_to_string(u.join(&f)).unwrap(), "hello", "{f}"); }

        // a restore that cannot finish leaves every entry listed, and the next one completes
        let r = root.join("r");
        gate.install_stub(&r).unwrap();
        list(&r);
        let staged = stage(&root, "r");
        let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(staged.join("c")).unwrap();
        assert!(gate.remove_stub_and_activate_local(&r, &staged).is_err());
        for f in files() { assert!(r.join(&f).symlink_metadata().is_ok() && healthy(&r.join(&f)), "{f}"); }
        drop(held);
        gate.remove_stub_and_activate_local(&r, &stage(&root, "r")).unwrap();
        gate.settle(&r).unwrap();
        for f in files() { assert_eq!(std::fs::read_to_string(r.join(&f)).unwrap(), "hello", "{f}"); }
    }
}
