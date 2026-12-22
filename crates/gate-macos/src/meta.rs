//! What an evicted stub answers without restoring: listing and metadata from the tree manifest. Portable, so its rules are tested on every OS.
use devcloud_core::{tree::{Entry, IndexedTree, Kind}, Result};
use std::sync::Arc;

/// Served as existing empty files: their presence tells Spotlight (mds) not to index the stub volume (a 404 permits indexing).
pub const OPT_OUT: [&str; 2] = [".metadata_never_index", ".metadata_never_index_unless_rootfs"];

/// Names Finder, Spotlight and webdavfs ask for right after a mount.
fn is_probe(n: &str) -> bool {
    n.starts_with("._") || n.starts_with(".metadata_") || n.starts_with(".Trash") || n.starts_with(".com.apple.")
        || matches!(n, ".hidden" | ".DS_Store" | ".localized" | "Contents" | ".Spotlight-V100" | ".fseventsd" | ".TemporaryItems" | ".VolumeIcon.icns" | ".disk_label")
}

/// A read of this file never restores: a probe name at the top, or Finder's own metadata files anywhere.
fn probe_file(rel: &str) -> bool {
    let name = rel.rsplit('/').next().unwrap_or(rel);
    name == ".DS_Store" || name.starts_with("._") || (!rel.contains('/') && is_probe(rel))
}

/// One resource; `name` None = the requested path itself.
#[derive(Debug, PartialEq)]
pub struct Item { pub name: Option<String>, pub dir: bool, pub size: u64, pub mtime: u64 }

#[derive(Debug, PartialEq)]
pub enum Answer {
    /// PROPFIND of the project folder itself (the caller knows its times).
    Root,
    List(Vec<Item>),
    Head(Item),
    /// 200 with an empty body.
    Empty,
    NotFound,
    /// The tree cannot be had (share away): fail the query, never restore for it.
    Unavailable,
    /// The bytes of an existing file are being read: restore.
    Restore,
}

fn item(name: Option<String>, e: Option<&Entry>) -> Item {
    match e {
        Some(e) => Item { name, dir: e.kind == Kind::Dir, size: if e.kind == Kind::File { e.size } else { 0 }, mtime: e.mtime },
        None => Item { name, dir: false, size: 0, mtime: 0 }, // a link that leads out of the project
    }
}

/// `method` is PROPFIND, HEAD or GET; `rel` is the checked path inside the project ("" = its root). `Depth: infinity` is answered as 1.
pub fn answer(method: &str, depth: &str, rel: &str, tree: impl FnOnce() -> Result<Arc<IndexedTree>>) -> Answer {
    if OPT_OUT.contains(&rel) {
        return if method == "PROPFIND" { Answer::List(vec![item(None, None)]) } else { Answer::Empty };
    }
    if method == "PROPFIND" && rel.is_empty() && depth == "0" { return Answer::Root; }
    let probe = rel.split('/').next().is_some_and(is_probe);
    let Ok(t) = tree() else { return if probe { Answer::NotFound } else { Answer::Unavailable } };
    let Some(e) = t.resolve(rel) else { return Answer::NotFound };
    match method {
        "GET" => if e.kind == Kind::Dir || probe_file(rel) { Answer::NotFound } else { Answer::Restore },
        "HEAD" => Answer::Head(item(None, Some(e))),
        _ => {
            let mut list = vec![item(None, Some(e))];
            if depth != "0" && e.kind == Kind::Dir {
                for n in t.children(&e.rel_path) {
                    if rel.is_empty() && OPT_OUT.contains(&n.as_str()) { continue; }
                    let child = if e.rel_path.is_empty() { n.clone() } else { format!("{}/{n}", e.rel_path) };
                    list.push(item(Some(n.clone()), t.resolve(&child)));
                }
                // listed too: webdavfs answers a later lookup from its cached listing
                if rel.is_empty() { list.extend(OPT_OUT.map(|n| item(Some(n.into()), None))); }
            }
            Answer::List(list)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use devcloud_core::Error;
    fn tree() -> Result<Arc<IndexedTree>> {
        let e = |p: &str, kind, size, target: Option<&str>| Entry { rel_path: p.into(), kind, size, mtime: 9, mode: 0, target: target.map(Into::into) };
        Ok(Arc::new(IndexedTree::new(vec![e("src/a.txt", Kind::File, 5, None), e(".DS_Store", Kind::File, 3, None), e("link", Kind::Symlink, 0, Some("src/a.txt")), e("Contents/x", Kind::File, 1, None)])))
    }
    fn away() -> Result<Arc<IndexedTree>> { Err(Error::RemoteUnreachable("off".into())) }

    #[test]
    fn spotlight_opt_out_exists_on_all_four_paths() {
        for n in OPT_OUT {
            assert!(matches!(answer("PROPFIND", "0", n, away), Answer::List(l) if l[0] == Item { name: None, dir: false, size: 0, mtime: 0 }));
            assert_eq!(answer("HEAD", "0", n, away), Answer::Empty);
            assert_eq!(answer("GET", "0", n, away), Answer::Empty);
            let Answer::List(l) = answer("PROPFIND", "1", "", tree) else { panic!() };
            assert!(l.iter().any(|i| i.name.as_deref() == Some(n) && !i.dir && i.size == 0));
        }
    }

    #[test]
    fn listing_and_metadata_never_restore_only_a_file_read_does() {
        assert_eq!(answer("PROPFIND", "0", "", away), Answer::Root);
        let Answer::List(l) = answer("PROPFIND", "infinity", "", tree) else { panic!() };
        assert_eq!(l.iter().filter_map(|i| i.name.as_deref()).collect::<Vec<_>>(), [".DS_Store", "Contents", "link", "src", OPT_OUT[0], OPT_OUT[1]]);
        assert_eq!(l.iter().find(|i| i.name.as_deref() == Some("link")).unwrap().size, 5);
        assert_eq!(answer("HEAD", "0", "link", tree), Answer::Head(Item { name: None, dir: false, size: 5, mtime: 9 }));
        for missing in ["nope", "src/nope", "._src", ".Spotlight-V100"] { for m in ["PROPFIND", "HEAD", "GET"] { assert_eq!(answer(m, "1", missing, tree), Answer::NotFound, "{m} {missing}"); } }
        for no_bytes in ["", "src", ".DS_Store"] { assert_eq!(answer("GET", "0", no_bytes, tree), Answer::NotFound, "{no_bytes}"); }
        for read in ["src/a.txt", "link", "Contents/x"] { assert_eq!(answer("GET", "0", read, tree), Answer::Restore, "{read}"); }
        assert_eq!(answer("PROPFIND", "1", "src", away), Answer::Unavailable);
        assert_eq!(answer("GET", "0", "src/a.txt", away), Answer::Unavailable);
        assert_eq!(answer("GET", "0", "._x", away), Answer::NotFound);
    }
}
