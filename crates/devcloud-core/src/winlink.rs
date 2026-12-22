//! Restoring links on Windows without Developer Mode: a symlink when allowed, else (for folders) an NTFS directory junction.
use crate::Result;
use std::io::Read;
use std::os::windows::{ffi::OsStrExt, fs::OpenOptionsExt, io::AsRawHandle};
use std::path::{Component, Path, PathBuf};
use windows_sys::Win32::System::IO::DeviceIoControl;

/// Everything but links first, then the links: nothing is ever written through one, and their targets already exist.
pub(crate) fn unpack(ar: &mut tar::Archive<&mut dyn Read>, dest: &Path, final_dir: &Path) -> Result<()> {
    let mut links = vec![];
    for e in ar.entries()? {
        let mut e = e?;
        if e.header().entry_type().is_symlink() {
            let rel = e.path()?.into_owned();
            let target = e.link_name()?.map(|t| PathBuf::from(t.to_string_lossy().replace('/', "\\")));
            if let Some(t) = target { if rel.components().all(|c| matches!(c, Component::Normal(_) | Component::CurDir)) { links.push((rel, t)); } }
        } else {
            e.unpack_in(dest)?;
        }
    }
    for (rel, target) in links { link(dest, final_dir, &rel, &target)?; }
    Ok(())
}

fn lexical(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() { match c { Component::CurDir => {} Component::ParentDir => { out.pop(); } c => out.push(c) } }
    out
}

fn link(dest: &Path, final_dir: &Path, rel: &Path, target: &Path) -> Result<()> {
    let at = dest.join(rel);
    let parent = rel.parent().unwrap_or(Path::new(""));
    // where the link will point once the folder is at its place, and where that target is right now
    let absolute = lexical(&final_dir.join(parent).join(target));
    let now = absolute.strip_prefix(final_dir).map(|r| dest.join(r)).unwrap_or_else(|_| absolute.clone());
    if now.is_file() { return Ok(std::os::windows::fs::symlink_file(target, &at)?); }
    if std::os::windows::fs::symlink_dir(target, &at).is_ok() { return Ok(()); }
    Ok(junction(&at, &absolute)?)
}

fn junction(at: &Path, target: &Path) -> std::io::Result<()> {
    const FSCTL_SET_REPARSE_POINT: u32 = 0x0009_00A4;
    let print: Vec<u16> = target.as_os_str().encode_wide().collect();
    let sub: Vec<u16> = r"\??\".encode_utf16().chain(print.iter().copied()).collect();
    let (sl, pl) = (sub.len() * 2, print.len() * 2);
    let mut b = Vec::new();
    b.extend_from_slice(&0xA000_0003u32.to_le_bytes());
    for v in [8 + sl + 2 + pl + 2, 0, 0, sl, sl + 2, pl] { b.extend_from_slice(&(v as u16).to_le_bytes()); }
    for w in sub.iter().chain([&0]).chain(&print).chain([&0]) { b.extend_from_slice(&w.to_le_bytes()); }
    std::fs::create_dir(at)?;
    // BACKUP_SEMANTICS opens a folder, OPEN_REPARSE_POINT the folder itself
    let f = std::fs::OpenOptions::new().write(true).custom_flags(0x0200_0000 | 0x0020_0000).open(at)?;
    let mut got = 0u32;
    let ok = unsafe { DeviceIoControl(f.as_raw_handle() as _, FSCTL_SET_REPARSE_POINT, b.as_ptr().cast(), b.len() as u32, std::ptr::null_mut(), 0, &mut got, std::ptr::null_mut()) };
    if ok == 0 { Err(std::io::Error::last_os_error()) } else { Ok(()) }
}
