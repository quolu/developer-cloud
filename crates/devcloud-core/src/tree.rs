//! Local tree manifest of a mirrored project (P2): the gates answer listing and metadata of an evicted folder from it, with no restore.
use crate::archive::{self, Node};
use crate::{Error, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Kind { File, Dir, Symlink }

/// `rel_path` is '/'-separated. `mode` 0 = unknown (Windows).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Entry { pub rel_path: String, pub kind: Kind, pub size: u64, pub mtime: u64, pub mode: u32, pub target: Option<String> }

/// `info`: the bytes (hex) of the bundle Info.plist files, by `rel_path`; None = written before they were kept.
#[derive(Debug, Serialize, Deserialize)]
pub struct Manifest { pub project: String, pub fingerprint: String, pub archive_sha256: String, pub entries: Vec<Entry>, #[serde(default)] pub info: Option<Info> }

pub type Info = BTreeMap<String, String>;

/// A larger Info.plist is not kept.
pub const INFO_CAP: u64 = 1 << 20;

/// A bundle's Info.plist: system readers (tccd, LaunchServices) open it with no user action.
pub fn is_bundle_info(rel: &str) -> bool {
    let bundle = |n: &str, kinds: &[&str]| n.rsplit_once('.').is_some_and(|(_, x)| kinds.iter().any(|k| x.eq_ignore_ascii_case(k)));
    let any = ["app", "appex", "framework", "xpc", "bundle"];
    let p: Vec<&str> = rel.split('/').collect();
    let Some((name, dirs)) = p.split_last() else { return false };
    name.eq_ignore_ascii_case("Info.plist") && match dirs {
        [.., b, c] if c.eq_ignore_ascii_case("Contents") => bundle(b, &any),
        // where a macOS framework really keeps it
        [.., b, v, _, r] if v.eq_ignore_ascii_case("Versions") && r.eq_ignore_ascii_case("Resources") => bundle(b, &["framework"]),
        [.., b] => bundle(b, &any),
        [] => false,
    }
}

/// Binds Core::tree into a gate.
pub type TreeFn = Arc<dyn Fn(&str) -> Result<Arc<IndexedTree>> + Send + Sync>;

/// Symlinks followed by one `resolve` call at most (a loop ends here).
const MAX_HOPS: u32 = 16;

pub struct IndexedTree { map: HashMap<String, Entry>, children: HashMap<String, Vec<String>>, info: HashMap<String, Vec<u8>> }

fn parent_of(rel: &str) -> &str { rel.rsplit_once('/').map_or("", |x| x.0) }
fn name_of(rel: &str) -> &str { rel.rsplit_once('/').map_or(rel, |x| x.1) }

impl IndexedTree {
    /// Parents that have no entry of their own are synthesized; of two entries for one path the last wins.
    pub fn new(entries: Vec<Entry>) -> Self {
        let dir = |p: &str| Entry { rel_path: p.into(), kind: Kind::Dir, size: 0, mtime: 0, mode: 0, target: None };
        let mut map: HashMap<String, Entry> = entries.into_iter().map(|e| (e.rel_path.clone(), e)).collect();
        let keys: Vec<String> = map.keys().cloned().collect();
        for k in keys {
            let mut p = parent_of(&k);
            while !p.is_empty() {
                let e = map.entry(p.to_string()).or_insert_with(|| dir(p));
                if e.kind != Kind::Dir { *e = dir(p); }
                p = parent_of(p);
            }
        }
        map.entry(String::new()).or_insert_with(|| dir(""));
        let mut children: HashMap<String, Vec<String>> = HashMap::new();
        for k in map.keys().filter(|k| !k.is_empty()) { children.entry(parent_of(k).to_string()).or_default().push(name_of(k).to_string()); }
        for v in children.values_mut() { v.sort(); }
        Self { map, children, info: HashMap::new() }
    }
    pub fn with_info(mut self, info: Info) -> Self {
        self.info = info.into_iter().filter_map(|(k, v)| Some((k, hex::decode(v).ok()?))).collect();
        self
    }
    /// The kept bytes of the bundle Info.plist at `rel` (a resolved `rel_path`).
    pub fn info(&self, rel: &str) -> Option<&[u8]> { self.info.get(rel).map(|v| v.as_slice()) }
    /// The entry at `rel` ("" = the project folder), symlinks not followed.
    pub fn get(&self, rel: &str) -> Option<&Entry> { self.map.get(rel) }
    /// Names directly inside the folder `rel`.
    pub fn children(&self, rel: &str) -> &[String] { self.children.get(rel).map_or(&[], |v| v) }
    /// Like `get`, following relative symlinks that stay inside the project (bounded).
    pub fn resolve(&self, rel: &str) -> Option<&Entry> {
        let mut todo: VecDeque<String> = rel.split('/').map(String::from).collect();
        let (mut cur, mut hops) = (String::new(), 0);
        while let Some(c) = todo.pop_front() {
            match c.as_str() {
                "" | "." => continue,
                ".." => { if cur.is_empty() { return None; } cur = parent_of(&cur).to_string(); continue }
                _ => {}
            }
            if self.map.get(&cur)?.kind != Kind::Dir { return None; }
            let next = if cur.is_empty() { c } else { format!("{cur}/{c}") };
            let e = self.map.get(&next)?;
            if e.kind == Kind::Symlink {
                hops += 1;
                let t = e.target.as_deref()?;
                if hops > MAX_HOPS || t.starts_with('/') || t.contains(':') { return None; }
                for part in t.split('/').rev() { todo.push_front(part.to_string()); }
                continue;
            }
            cur = next;
        }
        self.map.get(&cur)
    }
}

/// `<state_dir>/trees/<project>~<8 hex of SHA-256(project)>.json`: the hash keeps names that differ only in case apart and never yields a reserved device name.
pub fn manifest_path(state_dir: &Path, project: &str) -> Result<PathBuf> {
    let mut c = Path::new(project).components();
    if !matches!((c.next(), c.next()), (Some(Component::Normal(n)), None) if n == project) || project.contains('\0') { return Err(Error::State(format!("invalid project name {project:?}"))); }
    Ok(state_dir.join("trees").join(format!("{project}~{}.json", hex::encode(&Sha256::digest(project.as_bytes())[..4]))))
}

pub(crate) fn load(path: &Path, project: &str) -> Option<Manifest> {
    serde_json::from_slice::<Manifest>(&fs::read(path).ok()?).ok().filter(|m| m.project == project)
}

pub(crate) fn save(path: &Path, m: &Manifest) -> Result<()> {
    if let Some(d) = path.parent() { fs::create_dir_all(d)?; }
    let tmp = path.with_extension(format!("{}-{:?}.tmp", std::process::id(), std::thread::current().id()));
    fs::write(&tmp, serde_json::to_vec(m)?)?;
    fs::rename(&tmp, path)?;
    Ok(())
}

fn slashed(p: &Path) -> String {
    let s = p.to_string_lossy();
    if cfg!(windows) { s.replace('\\', "/") } else { s.into_owned() }
}

/// Entries of the local folder, the same walk the archive is written with.
pub(crate) fn from_dir(dir: &Path) -> Result<(Vec<Entry>, Info)> {
    let (mut out, mut info) = (vec![], Info::new());
    archive::walk(dir, &mut |p, rel, m, node| {
        let (kind, size, target) = match node {
            Node::Dir => (Kind::Dir, 0, None),
            Node::File => (Kind::File, m.len(), None),
            Node::Link(t) => (Kind::Symlink, 0, Some(slashed(&archive::plain_target(t)))),
        };
        let rel = slashed(rel);
        if kind == Kind::File && size <= INFO_CAP && is_bundle_info(&rel) { info.insert(rel.clone(), hex::encode(fs::read(p)?)); }
        out.push(Entry { rel_path: rel, kind, size, mtime: archive::mtime_secs(m), mode: archive::mode(m) & 0o7777, target });
        Ok(())
    })?;
    Ok((out, info))
}

/// A tar path as a manifest key; None = not a plain path inside the project.
fn safe_rel(p: &Path) -> Option<String> {
    let mut parts = vec![];
    for c in p.components() {
        match c { Component::Normal(n) => parts.push(n.to_str()?.to_string()), Component::CurDir => {} _ => return None }
    }
    let s = parts.join("/");
    (!s.is_empty() && !s.contains('\0')).then_some(s)
}

/// Backfill for an archive mirrored without a manifest: reads the headers of the whole stream and verifies its SHA-256.
pub(crate) fn from_archive(remote: &Path, project: &str) -> Result<Manifest> {
    let (mut entries, mut info) = (BTreeMap::new(), Info::new());
    let meta = archive::read_verified(remote, project, |ar| {
        for e in ar.entries()? {
            let mut e = e?;
            let Some(rel) = safe_rel(&e.path()?) else { continue };
            let t = e.header().entry_type();
            let (kind, size, target) = if t.is_dir() { (Kind::Dir, 0, None) }
                else if t.is_symlink() { (Kind::Symlink, 0, e.link_name()?.map(|l| l.to_string_lossy().into_owned())) }
                else { (Kind::File, e.size(), None) };
            let h = e.header();
            let (mtime, mode) = (h.mtime().unwrap_or(0), h.mode().unwrap_or(0) & 0o7777);
            if kind == Kind::File && size <= INFO_CAP && is_bundle_info(&rel) {
                let mut b = vec![];
                e.read_to_end(&mut b)?;
                info.insert(rel.clone(), hex::encode(b));
            }
            entries.insert(rel.clone(), Entry { rel_path: rel, kind, size, mtime, mode, target });
        }
        Ok(())
    })?;
    Ok(Manifest { project: project.into(), fingerprint: meta.fingerprint, archive_sha256: meta.sha256, entries: entries.into_values().collect(), info: Some(info) })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn e(p: &str, kind: Kind, target: Option<&str>) -> Entry { Entry { rel_path: p.into(), kind, size: 1, mtime: 1, mode: 0, target: target.map(Into::into) } }
    #[test]
    fn index_synthesizes_parents_and_resolves_links_inside_the_tree() {
        let t = IndexedTree::new(vec![e("a/b/f", Kind::File, None), e("l", Kind::Symlink, Some("a/b")), e("out", Kind::Symlink, Some("../x")), e("abs", Kind::Symlink, Some("/etc")), e("loop", Kind::Symlink, Some("loop"))]);
        assert_eq!(t.get("a").unwrap().kind, Kind::Dir);
        assert_eq!(t.children(""), ["a", "abs", "l", "loop", "out"]);
        assert_eq!(t.resolve("l/f").unwrap().rel_path, "a/b/f");
        assert_eq!(t.resolve("l").unwrap().kind, Kind::Dir);
        for bad in ["out", "abs", "loop", "a/b/f/x", "missing"] { assert!(t.resolve(bad).is_none(), "{bad}"); }
    }
    #[test]
    fn manifest_names_are_case_distinct_and_refuse_paths() {
        let s = Path::new("/s");
        assert_ne!(manifest_path(s, "Ab").unwrap().to_string_lossy().to_lowercase(), manifest_path(s, "ab").unwrap().to_string_lossy().to_lowercase());
        for bad in ["", ".", "..", "a/b", "/a"] { assert!(manifest_path(s, bad).is_err(), "{bad:?}"); }
    }
}
