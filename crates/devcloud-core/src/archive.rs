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
pub(crate) fn mode(m: &fs::Metadata) -> u32 { std::os::unix::fs::MetadataExt::mode(m) }
#[cfg(not(unix))]
pub(crate) fn mode(_: &fs::Metadata) -> u32 { 0 }
pub(crate) fn mtime_secs(m: &fs::Metadata) -> u64 {
    m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs())
}

/// What an entry of a project is. FIFOs, sockets and devices are none of these: they are skipped everywhere.
pub(crate) enum Node { Dir, File, Link(PathBuf) }

/// Depth-first, sorted by name, parents first. A symlink or (Windows) junction is a link and is never descended; other reparse points
/// (cfapi, WOF, Dedup) are no "name surrogates", so std reports them as the file or folder they are.
pub(crate) fn walk(base: &Path, f: &mut dyn FnMut(&Path, &Path, &fs::Metadata, &Node) -> Result<()>) -> Result<()> {
    fn go(base: &Path, d: &Path, f: &mut dyn FnMut(&Path, &Path, &fs::Metadata, &Node) -> Result<()>) -> Result<()> {
        let mut v: Vec<_> = fs::read_dir(d)?.collect::<io::Result<_>>()?;
        v.sort_by_key(|e| e.file_name());
        for e in v {
            let p = e.path();
            let m = fs::symlink_metadata(&p)?;
            let node = if m.file_type().is_symlink() { Node::Link(fs::read_link(&p)?) } else if m.is_dir() { Node::Dir } else if m.is_file() { Node::File } else { continue };
            f(&p, p.strip_prefix(base).unwrap(), &m, &node)?;
            if matches!(node, Node::Dir) { go(base, &p, f)?; }
        }
        Ok(())
    }
    go(base, base, f)
}

/// A link target without the Windows long-path / NT prefixes.
pub(crate) fn plain_target(t: &Path) -> PathBuf {
    if !cfg!(windows) { return t.to_path_buf(); }
    let s = t.to_string_lossy();
    match s.strip_prefix(r"\\?\").or_else(|| s.strip_prefix(r"\??\")) {
        Some(r) if r.starts_with(r"UNC\") => PathBuf::from(format!(r"\\{}", &r[4..])),
        Some(r) if !r.starts_with("Volume{") => PathBuf::from(r),
        _ => t.to_path_buf(),
    }
}

/// Newest mtime (seconds) of any entry in the tree, directories included so deletions count.
pub fn max_mtime(dir: &Path) -> Result<u64> {
    let mut t = 0;
    walk(dir, &mut |_, _, m, _| { t = t.max(mtime_secs(m)); Ok(()) })?;
    Ok(t)
}

/// Cheap change detector: hash of (path, kind, size, mtime seconds, mode) for files, (path, target) for links, (path, mode) for dirs.
/// Own detector (not OS atime) so the local copy equals the mirrored one after restore.
pub fn fingerprint(dir: &Path) -> Result<(String, u64, u64)> {
    let mut h = Sha256::new();
    let (mut files, mut bytes) = (0u64, 0u64);
    walk(dir, &mut |_, rel, m, node| {
        let rel = rel.to_string_lossy();
        match node {
            Node::Dir => h.update(format!("d {rel} {:o}\n", mode(m) & 0o7777)),
            // no mtime or length: a restore recreates the link with its own
            Node::Link(t) => { let t = plain_target(t).to_string_lossy().into_owned(); h.update(format!("l {rel} {}\n", if cfg!(windows) { t.replace('\\', "/") } else { t })); files += 1; }
            Node::File => { h.update(format!("f {rel} {} {} {:o}\n", m.len(), mtime_secs(m), mode(m))); files += 1; bytes += m.len(); }
        }
        Ok(())
    })?;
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
        append_tree(&mut tb, src)?;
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

fn append_tree<W: Write>(tb: &mut tar::Builder<W>, src: &Path) -> Result<()> {
    tb.append_dir(".", src)?;
    walk(src, &mut |p, rel, m, node| {
        match node {
            Node::Dir => tb.append_dir(rel, p)?,
            Node::File => {
                // a dehydrated cloud placeholder (OFFLINE | RECALL_ON_DATA_ACCESS) has no bytes here: archiving it would replace the only good copy
                #[cfg(windows)]
                if std::os::windows::fs::MetadataExt::file_attributes(m) & 0x0040_1000 != 0 { return Err(Error::State(format!("{} is a cloud placeholder with no local data", p.display()))); }
                tb.append_path_with_name(p, rel)?;
            }
            Node::Link(t) => {
                let mut h = tar::Header::new_gnu();
                h.set_metadata(m);
                h.set_entry_type(tar::EntryType::Symlink);
                h.set_size(0);
                tb.append_link(&mut h, rel, plain_target(t))?; // GNU LongLink for targets over 100 bytes
            }
        }
        Ok(())
    })
}

/// Runs `f` over the archive of `project` and verifies SHA-256 and size of the whole compressed stream.
pub(crate) fn read_verified(remote: &Path, project: &str, f: impl FnOnce(&mut tar::Archive<&mut dyn Read>) -> Result<()>) -> Result<Meta> {
    let meta = read_meta(remote, project)?.ok_or_else(|| Error::State(format!("no archive for {project}")))?;
    let mut hr = HashReader { inner: io::BufReader::new(File::open(archive_path(remote, project))?), h: Sha256::new(), n: 0 };
    {
        let mut dec = zstd::Decoder::new(&mut hr)?;
        f(&mut tar::Archive::new(&mut dec as &mut dyn Read))?;
    }
    io::copy(&mut hr, &mut io::sink())?; // drain trailing bytes so the hash covers the full file
    if hex::encode(hr.h.finalize()) != meta.sha256 || hr.n != meta.size { return Err(Error::Checksum(project.into())); }
    Ok(meta)
}

/// Extract the archive into `dest` (must not exist), verifying SHA-256 over the whole compressed stream.
/// On any failure dest is removed so no partial folder is ever activated.
pub fn extract_verified(remote: &Path, project: &str, dest: &Path) -> Result<Meta> {
    let res = read_verified(remote, project, |ar| {
        fs::create_dir_all(dest)?;
        ar.set_preserve_permissions(true);
        ar.set_unpack_xattrs(false);
        #[cfg(unix)]
        ar.unpack(dest)?;
        // the project folder of a staging folder `<developer_root>/.devcloud-staging/<project>.tmp` is `<developer_root>/<project>`
        #[cfg(windows)]
        crate::winlink::unpack(ar, dest, &dest.parent().and_then(Path::parent).unwrap_or(dest).join(project))?;
        Ok(())
    });
    if res.is_err() { let _ = fs::remove_dir_all(dest); }
    res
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
