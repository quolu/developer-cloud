//! ArchiveEngine: streaming tar+zstd, SHA-256 on the fly, read-back verify, atomic rename, single latest copy.
use crate::{Error, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Meta {
    pub project: String,
    pub sha256: String,
    pub size: u64,
    pub files: u64,
    pub uncompressed_bytes: u64,
    pub fingerprint: String,
}

/// The file-name stem of a project's archive on the remote. It is the project name, except when another project already owns that name case-insensitively
/// (the share, an APFS or NTFS volume treats `Kikoeru` and `kikoeru` as one file): then `<name>~<8 hex of SHA-256(name)>`, stable and unique per exact name.
/// Existing archives keep their name (the owner of a plain name is whoever its meta says). RC13 live deploy: both names shared one slot and the empty one overwrote the 6.7 GB one.
/// shortcut: ownership is read from the meta file, so an archive whose meta is missing (crash between the two renames) is not seen; the next mirror of its owner repairs it.
fn slot(remote: &Path, project: &str) -> String {
    match fs::read(remote.join(format!("{project}.meta.json"))).ok().and_then(|b| serde_json::from_slice::<Meta>(&b).ok()) {
        Some(m) if m.project != project => format!("{project}~{}", hex::encode(&Sha256::digest(project.as_bytes())[..4])),
        _ => project.to_string(),
    }
}
pub fn archive_path(remote: &Path, project: &str) -> PathBuf { remote.join(format!("{}.tar.zst", slot(remote, project))) }
pub fn meta_path(remote: &Path, project: &str) -> PathBuf { remote.join(format!("{}.meta.json", slot(remote, project))) }
fn tmp_of(p: &Path) -> PathBuf { let mut s = p.as_os_str().to_owned(); s.push(".tmp"); s.into() }

struct HashWriter<W> { inner: W, h: Sha256, n: u64 }
impl<W: Write> Write for HashWriter<W> {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        let k = self.inner.write(b)?;
        self.h.update(&b[..k]);
        self.n += k as u64;
        Ok(k)
    }
    fn flush(&mut self) -> io::Result<()> { self.inner.flush() }
}

struct HashReader<R> { inner: R, h: Sha256, n: u64 }
impl<R: Read> Read for HashReader<R> {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        let k = self.inner.read(b)?;
        self.h.update(&b[..k]);
        self.n += k as u64;
        Ok(k)
    }
}

fn hash_file(p: &Path) -> io::Result<(String, u64)> {
    let mut r = HashReader { inner: File::open(p)?, h: Sha256::new(), n: 0 };
    io::copy(&mut r, &mut io::sink())?;
    Ok((hex::encode(r.h.finalize()), r.n))
}

/// Remove the interrupted archive writes of `write_archive` (`*.tar.zst.tmp`, `*.meta.json.tmp`) under the remote host dir. Only regular files: a directory or any other `*.tmp` on the share is not ours.
pub fn sweep_tmp(dir: &Path) -> Result<usize> {
    let mut n = 0;
    let rd = match fs::read_dir(dir) { Ok(r) => r, Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(0), Err(e) => return Err(e.into()) };
    for e in rd {
        let e = e?;
        let name = e.file_name().to_string_lossy().into_owned();
        if (name.ends_with(".tar.zst.tmp") || name.ends_with(".meta.json.tmp")) && e.file_type()?.is_file() { fs::remove_file(e.path())?; n += 1; }
    }
    Ok(n)
}

#[cfg(unix)]
fn mode(m: &fs::Metadata) -> u32 { std::os::unix::fs::MetadataExt::mode(m) }
#[cfg(not(unix))]
fn mode(_: &fs::Metadata) -> u32 { 0 }
fn mtime_secs(m: &fs::Metadata) -> u64 {
    m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs())
}

/// Newest mtime (seconds) of any entry in the tree, directories included so deletions count.
pub fn max_mtime(dir: &Path) -> Result<u64> {
    let mut t = 0;
    for e in fs::read_dir(dir)? {
        let p = e?.path();
        let m = fs::symlink_metadata(&p)?;
        t = t.max(mtime_secs(&m));
        if m.is_dir() { t = t.max(max_mtime(&p)?); }
    }
    Ok(t)
}

/// Cheap change detector: hash of (path, kind, size, mtime seconds, mode) for files and symlinks; (path, mode) for dirs.
/// Own detector (not OS atime) so the local copy equals the mirrored one after restore.
pub fn fingerprint(dir: &Path) -> Result<(String, u64, u64)> {
    let mut h = Sha256::new();
    let (mut files, mut bytes) = (0u64, 0u64);
    fn walk(base: &Path, d: &Path, h: &mut Sha256, files: &mut u64, bytes: &mut u64) -> io::Result<()> {
        let mut v: Vec<_> = fs::read_dir(d)?.collect::<io::Result<_>>()?;
        v.sort_by_key(|e| e.file_name());
        for e in v {
            let p = e.path();
            let m = fs::symlink_metadata(&p)?;
            let rel = p.strip_prefix(base).unwrap().to_string_lossy().into_owned();
            if m.is_dir() {
                h.update(format!("d {rel} {:o}\n", mode(&m) & 0o7777));
                walk(base, &p, h, files, bytes)?;
            } else {
                h.update(format!("f {rel} {} {} {:o}\n", m.len(), mtime_secs(&m), mode(&m)));
                *files += 1;
                *bytes += m.len();
            }
        }
        Ok(())
    }
    walk(dir, dir, &mut h, &mut files, &mut bytes)?;
    Ok((hex::encode(h.finalize()), files, bytes))
}

pub fn read_meta(remote: &Path, project: &str) -> Result<Option<Meta>> {
    match fs::read(meta_path(remote, project)) {
        // another project's meta is never this project's (a case-insensitive remote answers for both names)
        Ok(b) => Ok(Some(serde_json::from_slice::<Meta>(&b)?).filter(|m| m.project == project)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// Write the single latest archive. `still_unchanged` is called just before the rename; false aborts and drops the .tmp.
pub fn write_archive(src: &Path, remote: &Path, project: &str, level: i32, still_unchanged: &dyn Fn() -> Result<bool>) -> Result<Option<Meta>> {
    write_archive_with(src, remote, project, level, fingerprint(src)?, still_unchanged)
}

/// Same, for a caller that already fingerprinted `src` (fp, files, bytes): the tree is not walked a second time.
pub fn write_archive_with(src: &Path, remote: &Path, project: &str, level: i32, (fp, files, bytes): (String, u64, u64), still_unchanged: &dyn Fn() -> Result<bool>) -> Result<Option<Meta>> {
    sweep_tmp(remote)?;
    let (ap, mp) = (archive_path(remote, project), meta_path(remote, project));
    let (atmp, mtmp) = (tmp_of(&ap), tmp_of(&mp));
    let res = (|| -> Result<Option<Meta>> {
        let f = File::create(&atmp)?;
        let hw = HashWriter { inner: io::BufWriter::new(f), h: Sha256::new(), n: 0 };
        let mut enc = zstd::Encoder::new(hw, level)?;
        let mut tb = tar::Builder::new(&mut enc);
        tb.follow_symlinks(false);
        // shortcut: xattrs/ACLs are not stored by tar-rs append; add a PAX xattr pass if a host needs them.
        tb.append_dir_all(".", src)?;
        tb.finish()?;
        drop(tb);
        let mut hw = enc.finish()?;
        hw.flush()?;
        let (sha, size) = (hex::encode(hw.h.clone().finalize()), hw.n);
        hw.inner.into_inner().map_err(|e| e.into_error())?.sync_all()?;
        let (rsha, rsize) = hash_file(&atmp)?;
        if rsha != sha || rsize != size { return Err(Error::Checksum(format!("{project} read-back"))); }
        if !still_unchanged()? { return Ok(None); }
        let meta = Meta { project: project.into(), sha256: sha, size, files, uncompressed_bytes: bytes, fingerprint: fp };
        fs::write(&mtmp, serde_json::to_vec_pretty(&meta)?)?;
        // Archive first, then meta; eviction only happens after both, so a crash in between is repaired by the next mirror.
        fs::rename(&atmp, &ap)?;
        fs::rename(&mtmp, &mp)?;
        Ok(Some(meta))
    })();
    if !matches!(res, Ok(Some(_))) { let _ = fs::remove_file(&atmp); let _ = fs::remove_file(&mtmp); }
    res
}

/// Extract the archive into `dest` (must not exist), verifying SHA-256 over the whole compressed stream.
/// On any failure dest is removed so no partial folder is ever activated.
pub fn extract_verified(remote: &Path, project: &str, dest: &Path) -> Result<Meta> {
    let meta = read_meta(remote, project)?.ok_or_else(|| Error::State(format!("no archive for {project}")))?;
    let res = (|| -> Result<()> {
        fs::create_dir_all(dest)?;
        let mut hr = HashReader { inner: io::BufReader::new(File::open(archive_path(remote, project))?), h: Sha256::new(), n: 0 };
        {
            let dec = zstd::Decoder::new(&mut hr)?;
            let mut ar = tar::Archive::new(dec);
            ar.set_preserve_permissions(true);
            ar.set_unpack_xattrs(false);
            ar.unpack(dest)?;
        }
        io::copy(&mut hr, &mut io::sink())?; // drain trailing bytes so the hash covers the full file
        if hex::encode(hr.h.finalize()) != meta.sha256 || hr.n != meta.size { return Err(Error::Checksum(project.into())); }
        Ok(())
    })();
    if res.is_err() { let _ = fs::remove_dir_all(dest); }
    res.map(|_| meta)
}

#[cfg(test)]
mod tests {
    #[test]
    fn sweep_tmp_removes_only_archive_write_files() {
        let t = tempfile::tempdir().unwrap();
        let d = t.path();
        for f in ["a.tar.zst.tmp", "a.meta.json.tmp", "other.tmp", "a.tar.zst"] { std::fs::write(d.join(f), "x").unwrap(); }
        for sub in ["keep.tmp", "x.tar.zst.tmp", "y.meta.json.tmp"] { std::fs::create_dir(d.join(sub)).unwrap(); std::fs::write(d.join(sub).join("f"), "x").unwrap(); }
        assert_eq!(super::sweep_tmp(d).unwrap(), 2);
        let mut left: Vec<_> = std::fs::read_dir(d).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        left.sort();
        assert_eq!(left, ["a.tar.zst", "keep.tmp", "other.tmp", "x.tar.zst.tmp", "y.meta.json.tmp"]);
        assert!(d.join("x.tar.zst.tmp/f").exists());
    }
}
