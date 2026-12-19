//! Windows P1 adapter (Cloud Filter API). The managed Developer root is a sync root; an evicted project is a dehydrated
//! directory placeholder. First real access (FETCH_PLACEHOLDERS) blocks in the callback while Core::hydrate stages the verified
//! folder; `remove_stub_and_activate_local` moves it into the placeholder, releases the caller, then CfRevertPlaceholder
//! turns the directory into plain NTFS. Scanner processes are refused as "offline" instead of triggering a restore.
//! Clean-room: written from Microsoft's cfapi documentation; nextcloud/desktop was only read for behavior.
use devcloud_core::{gate::OsTransparentGate, Error, Result};
use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use crate::waiters::Waiters;
use windows::{core::*, Win32::Foundation::{CloseHandle, NTSTATUS, STATUS_CLOUD_FILE_NETWORK_UNAVAILABLE, STATUS_CLOUD_FILE_UNSUCCESSFUL}, Win32::Storage::CloudFilters::*, Win32::Storage::FileSystem::*};

pub type HydrateFn = Arc<dyn Fn(&str) -> Result<bool> + Send + Sync>;

/// Image base names (lowercase) refused instead of hydrating; overridable from config.toml `scanner_images`.
pub const DEFAULT_SCANNERS: &[&str] = &["searchindexer.exe", "searchprotocolhost.exe", "searchfilterhost.exe", "msmpeng.exe", "nissrv.exe", "svchost.exe"];

struct Pending { conn: CF_CONNECTION_KEY, transfer: i64, request: i64 }
struct Shared { root_norm: String, scanners: Vec<String>, hydrate: OnceLock<HydrateFn>, waiters: Waiters<Pending> }
/// The callbacks reach the current gate's state through this. A new start (the engine restarts after Settings > Save) replaces it (RC8 D-RC8-3).
static SHARED: Mutex<Option<Arc<Shared>>> = Mutex::new(None);
fn current() -> Option<Arc<Shared>> { SHARED.lock().unwrap().clone() }

pub struct WindowsGate { root: PathBuf, shared: Arc<Shared>, key: Mutex<Option<CF_CONNECTION_KEY>> }

fn wide(p: &Path) -> Vec<u16> { p.as_os_str().encode_wide().chain(Some(0)).collect() }
fn werr(e: windows::core::Error) -> Error { Error::State(format!("cfapi: {e}")) }

impl WindowsGate {
    /// Registers (idempotent) and connects `root` as the sync root. `scanners` empty = DEFAULT_SCANNERS.
    pub fn start(root: &Path, scanners: &[String]) -> Result<Arc<Self>> {
        let rs = root.to_string_lossy().into_owned();
        let root_norm = rs.get(2..).unwrap_or(&rs).to_ascii_lowercase(); // volume-relative, as CF_CALLBACK_INFO.NormalizedPath
        let scanners = if scanners.is_empty() { DEFAULT_SCANNERS.iter().map(|s| s.to_string()).collect() } else { scanners.iter().map(|s| s.to_ascii_lowercase()).collect() };
        let shared = Arc::new(Shared { root_norm, scanners, hydrate: OnceLock::new(), waiters: Waiters::default() });
        *SHARED.lock().unwrap() = Some(shared.clone());
        let w = wide(root);
        let (name, ver): (Vec<u16>, Vec<u16>) = ("DeveloperCloud\0".encode_utf16().collect(), concat!(env!("CARGO_PKG_VERSION"), "\0").encode_utf16().collect());
        unsafe {
            let reg = CF_SYNC_REGISTRATION { StructSize: std::mem::size_of::<CF_SYNC_REGISTRATION>() as u32, ProviderName: PCWSTR(name.as_ptr()), ProviderVersion: PCWSTR(ver.as_ptr()), ..Default::default() };
            let mut pol = CF_SYNC_POLICIES { StructSize: std::mem::size_of::<CF_SYNC_POLICIES>() as u32, ..Default::default() };
            pol.Hydration.Primary = CF_HYDRATION_POLICY_FULL;
            pol.Population.Primary = CF_POPULATION_POLICY_FULL;
            CfRegisterSyncRoot(PCWSTR(w.as_ptr()), &reg, &pol, CF_REGISTER_FLAG_UPDATE).map_err(werr)?;
            let table = [CF_CALLBACK_REGISTRATION { Type: CF_CALLBACK_TYPE_FETCH_PLACEHOLDERS, Callback: Some(on_fetch_placeholders) }, CF_CALLBACK_REGISTRATION { Type: CF_CALLBACK_TYPE_NONE, Callback: None }];
            let key = CfConnectSyncRoot(PCWSTR(w.as_ptr()), table.as_ptr(), None::<*const c_void>, CF_CONNECT_FLAG_REQUIRE_PROCESS_INFO | CF_CONNECT_FLAG_REQUIRE_FULL_FILE_PATH).map_err(werr)?;
            Ok(Arc::new(Self { root: root.to_path_buf(), shared, key: Mutex::new(Some(key)) }))
        }
    }
    pub fn bind(&self, f: HydrateFn) { let _ = self.shared.hydrate.set(f); }
    /// Remove the sync root registration (uninstall). Placeholders must be hydrated or deleted first.
    pub fn unregister(root: &Path) -> Result<()> { unsafe { CfUnregisterSyncRoot(PCWSTR(wide(root).as_ptr())).map_err(werr) } }
}

impl Drop for WindowsGate { fn drop(&mut self) { if let Some(k) = self.key.lock().unwrap().take() { unsafe { let _ = CfDisconnectSyncRoot(k); } } } }

fn project_of(norm: &str, root_norm: &str) -> Option<String> {
    let n = norm.to_ascii_lowercase();
    let rest = n.strip_prefix(root_norm)?.trim_start_matches('\\');
    let first = rest.split('\\').next()?;
    if first.is_empty() { return None; }
    // keep original casing of the project name
    let orig = norm.get(norm.len() - rest.len()..)?.split('\\').next()?;
    Some(orig.to_string())
}

fn complete(i: &CF_CALLBACK_INFO, status: NTSTATUS, flags: CF_OPERATION_TRANSFER_PLACEHOLDERS_FLAGS) -> windows::core::Result<()> {
    unsafe { exec(i.ConnectionKey, i.TransferKey, i.RequestKey, status, flags) }
}
unsafe fn exec(conn: CF_CONNECTION_KEY, transfer: i64, request: i64, status: NTSTATUS, flags: CF_OPERATION_TRANSFER_PLACEHOLDERS_FLAGS) -> windows::core::Result<()> {
    let op = CF_OPERATION_INFO { StructSize: std::mem::size_of::<CF_OPERATION_INFO>() as u32, Type: CF_OPERATION_TYPE_TRANSFER_PLACEHOLDERS, ConnectionKey: conn, TransferKey: transfer, RequestKey: request, ..Default::default() };
    let mut par = CF_OPERATION_PARAMETERS { ParamSize: std::mem::size_of::<CF_OPERATION_PARAMETERS>() as u32, ..Default::default() };
    par.Anonymous.TransferPlaceholders = CF_OPERATION_PARAMETERS_0_4 { Flags: flags, CompletionStatus: status, PlaceholderTotalCount: 0, PlaceholderArray: std::ptr::null_mut(), PlaceholderCount: 0, EntriesProcessed: 0 };
    CfExecute(&op, &mut par)
}

unsafe extern "system" fn on_fetch_placeholders(info: *const CF_CALLBACK_INFO, _p: *const CF_CALLBACK_PARAMETERS) {
    let i = &*info;
    let Some(sh) = current() else { return };
    let sh = &sh;
    let img = if i.ProcessInfo.is_null() { String::new() } else { (*i.ProcessInfo).ImagePath.to_string().unwrap_or_default() };
    let base = img.rsplit('\\').next().unwrap_or("").to_ascii_lowercase();
    if sh.scanners.contains(&base) { let _ = complete(i, STATUS_CLOUD_FILE_NETWORK_UNAVAILABLE, CF_OPERATION_TRANSFER_PLACEHOLDERS_FLAG_NONE); return; }
    let norm = i.NormalizedPath.to_string().unwrap_or_default();
    if std::env::var_os("DEVCLOUD_TRACE").is_some() { eprintln!("[trace] fetch_placeholders path={norm} image={img}"); }
    // The sync root itself (or anything that is not a project folder) holds only real directories: report it fully populated, empty.
    if project_of(&norm, &sh.root_norm).is_none() { let _ = complete(i, NTSTATUS(0), CF_OPERATION_TRANSFER_PLACEHOLDERS_FLAG_DISABLE_ON_DEMAND_POPULATION); return; }
    let (Some(p), Some(h)) = (project_of(&norm, &sh.root_norm), sh.hydrate.get()) else { let _ = complete(i, STATUS_CLOUD_FILE_UNSUCCESSFUL, CF_OPERATION_TRANSFER_PLACEHOLDERS_FLAG_NONE); return };
    // The folder is already filled (the restore is only turning it into plain NTFS, which waits for this very callback): answer at once, never wait for the restore.
    let Some(id) = sh.waiters.enter(&p, Pending { conn: i.ConnectionKey, transfer: i.TransferKey, request: i.RequestKey }) else {
        let _ = complete(i, NTSTATUS(0), CF_OPERATION_TRANSFER_PLACEHOLDERS_FLAG_DISABLE_ON_DEMAND_POPULATION);
        return;
    };
    let r = h(&p);
    // The restore's activation released this caller (and every other waiting one) already.
    if sh.waiters.take(&p, id).is_none() { return; }
    let (status, flags) = match r {
        Ok(_) => (NTSTATUS(0), CF_OPERATION_TRANSFER_PLACEHOLDERS_FLAG_DISABLE_ON_DEMAND_POPULATION),
        Err(Error::RemoteUnreachable(_)) => (STATUS_CLOUD_FILE_NETWORK_UNAVAILABLE, CF_OPERATION_TRANSFER_PLACEHOLDERS_FLAG_NONE),
        Err(_) => (STATUS_CLOUD_FILE_UNSUCCESSFUL, CF_OPERATION_TRANSFER_PLACEHOLDERS_FLAG_NONE),
    };
    let _ = complete(i, status, flags);
}

/// Strip the placeholder state so the directory is plain NTFS. Retries briefly: the released caller may still hold it open.
fn revert(dir: &Path) -> Result<()> {
    let w = wide(dir);
    let mut last = String::new();
    for _ in 0..40 {
        unsafe {
            match CreateFileW(PCWSTR(w.as_ptr()), 0xC000_0000, FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE, None, OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS, None) {
                Ok(h) => { let r = CfRevertPlaceholder(h, CF_REVERT_FLAG_NONE, None); let _ = CloseHandle(h); match r { Ok(()) => return Ok(()), Err(e) => last = e.to_string() } }
                Err(e) => last = e.to_string(),
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    Err(Error::State(format!("CfRevertPlaceholder {}: {last}", dir.display())))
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
        // 1. fill the placeholder with the verified folder (same volume: renames only). The placeholder may already hold part or all of this tree (an earlier restore was
        // cut off after filling it): merge, never replace, and keep a differing file's staged copy in recovered/
        let name = dir.file_name().unwrap().to_string_lossy().into_owned();
        let rec = staged.parent().unwrap_or(staged).join("recovered").join(format!("{name}-{}-restore", devcloud_core::core::now()));
        devcloud_core::core::merge_into(staged, dir, &rec)?;
        std::fs::remove_dir(staged)?;
        // 2. release every blocked caller (one per access that listed the folder meanwhile); later ones are answered on arrival until settle()
        for p in self.shared.waiters.activate(&name) {
            // a caller that already gave up is no reason to leave the others blocked or to undo a filled folder
            let _ = unsafe { exec(p.conn, p.transfer, p.request, NTSTATUS(0), CF_OPERATION_TRANSFER_PLACEHOLDERS_FLAG_DISABLE_ON_DEMAND_POPULATION) };
        }
        Ok(())
    }

    fn settle(&self, dir: &Path) -> Result<()> {
        // placeholder -> native NTFS; CfRevertPlaceholder waits for every in-flight callback of this folder, none of which waits for us now
        revert(dir)?;
        self.shared.waiters.settled(&dir.file_name().unwrap().to_string_lossy());
        Ok(())
    }

    fn fills_in_place(&self) -> bool { true }

    fn is_stub(&self, dir: &Path) -> bool {
        // 0x400000 RECALL_ON_DATA_ACCESS | 0x1000 OFFLINE: reading attributes does not trigger a fetch.
        std::fs::symlink_metadata(dir).map(|m| m.file_attributes() & 0x0040_1000 != 0).unwrap_or(false)
    }
}
