//! What an evicted stub answers without restoring: listing and metadata from the tree manifest. Portable, so its rules are tested on every OS.
use devcloud_core::{tree::{is_bundle_info, Entry, IndexedTree, Kind}, Result};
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

/// The repository data a background Git scanner reads. `.git/worktrees` is left out: a linked worktree reads it to restore its base repository.
fn is_shielded_git(p: &str) -> bool {
    let mut c = p.split('/');
    c.next().is_some_and(|f| f.eq_ignore_ascii_case(".git")) && !(c.next().is_some_and(|n| n.eq_ignore_ascii_case("worktrees")) && c.next().is_some())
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
    /// A bundle's Info.plist, from the manifest: (bytes, mtime). Never restores.
    Info(Vec<u8>, u64),
    /// A bundle's Info.plist the manifest has no bytes of: fail the read, have them filled, never restore.
    Unfilled,
}

fn item(name: Option<String>, e: Option<&Entry>) -> Item {
    match e {
        Some(e) => Item { name, dir: e.kind == Kind::Dir, size: if e.kind == Kind::File { e.size } else { 0 }, mtime: e.mtime },
        None => Item { name, dir: false, size: 0, mtime: 0 }, // a link that leads out of the project
    }
}

/// `method` is PROPFIND, HEAD or GET; `rel` is the checked path inside the project ("" = its root). `Depth: infinity` is answered as 1.
/// `has_cwd`: some process has its cwd in the project. WebDAV names no caller, so this is what tells `cd repo && git ..` from a background scanner.
pub fn answer(method: &str, depth: &str, rel: &str, tree: impl FnOnce() -> Result<Arc<IndexedTree>>, has_cwd: impl FnOnce() -> bool) -> Answer {
    if OPT_OUT.contains(&rel) {
        return if method == "PROPFIND" { Answer::List(vec![item(None, None)]) } else { Answer::Empty };
    }
    if method == "PROPFIND" && rel.is_empty() && depth == "0" { return Answer::Root; }
    let probe = rel.split('/').next().is_some_and(is_probe);
    let Ok(t) = tree() else { return if probe { Answer::NotFound } else { Answer::Unavailable } };
    let Some(e) = t.resolve(rel) else { return Answer::NotFound };
    match method {
        "GET" => if e.kind == Kind::Dir || probe_file(rel) || ((is_shielded_git(rel) || is_shielded_git(&e.rel_path)) && !has_cwd()) { Answer::NotFound }
            else if is_bundle_info(rel) || is_bundle_info(&e.rel_path) { t.info(&e.rel_path).map_or(Answer::Unfilled, |b| Answer::Info(b.to_vec(), e.mtime)) }
            else { Answer::Restore },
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
    fn idle() -> bool { false }
    fn away() -> Result<Arc<IndexedTree>> { Err(Error::RemoteUnreachable("off".into())) }

    #[test]
    fn spotlight_opt_out_exists_on_all_four_paths() {
        for n in OPT_OUT {
            assert!(matches!(answer("PROPFIND", "0", n, away, idle), Answer::List(l) if l[0] == Item { name: None, dir: false, size: 0, mtime: 0 }));
            assert_eq!(answer("HEAD", "0", n, away, idle), Answer::Empty);
            assert_eq!(answer("GET", "0", n, away, idle), Answer::Empty);
            let Answer::List(l) = answer("PROPFIND", "1", "", tree, idle) else { panic!() };
            assert!(l.iter().any(|i| i.name.as_deref() == Some(n) && !i.dir && i.size == 0));
        }
    }

    #[test]
    fn listing_and_metadata_never_restore_only_a_file_read_does() {
        assert_eq!(answer("PROPFIND", "0", "", away, idle), Answer::Root);
        let Answer::List(l) = answer("PROPFIND", "infinity", "", tree, idle) else { panic!() };
        assert_eq!(l.iter().filter_map(|i| i.name.as_deref()).collect::<Vec<_>>(), [".DS_Store", "Contents", "link", "src", OPT_OUT[0], OPT_OUT[1]]);
        assert_eq!(l.iter().find(|i| i.name.as_deref() == Some("link")).unwrap().size, 5);
        assert_eq!(answer("HEAD", "0", "link", tree, idle), Answer::Head(Item { name: None, dir: false, size: 5, mtime: 9 }));
        for missing in ["nope", "src/nope", "._src", ".Spotlight-V100"] { for m in ["PROPFIND", "HEAD", "GET"] { assert_eq!(answer(m, "1", missing, tree, idle), Answer::NotFound, "{m} {missing}"); } }
        for no_bytes in ["", "src", ".DS_Store"] { assert_eq!(answer("GET", "0", no_bytes, tree, idle), Answer::NotFound, "{no_bytes}"); }
        for read in ["src/a.txt", "link", "Contents/x"] { assert_eq!(answer("GET", "0", read, tree, idle), Answer::Restore, "{read}"); }
        assert_eq!(answer("PROPFIND", "1", "src", away, idle), Answer::Unavailable);
        assert_eq!(answer("GET", "0", "src/a.txt", away, idle), Answer::Unavailable);
        assert_eq!(answer("GET", "0", "._x", away, idle), Answer::NotFound);
    }

    #[test]
    fn a_bundle_info_plist_is_answered_from_the_manifest_and_never_restores() {
        let kept = ["X.app/Contents/Info.plist", "a/b/X.app/Info.plist", "p/E.appex/Contents/Info.plist", "F.framework/Info.plist", "F.framework/Versions/A/Resources/Info.plist", "s/S.xpc/Contents/Info.plist", "R.bundle/Contents/Info.plist"];
        let bare = ["Old.app/Contents/Info.plist"];
        let real = ["X.app/Contents/MacOS/X", "X.app/Contents/Resources/Info.plist", "Info.plist", "src/Info.plist", "X.app/Contents/PkgInfo"];
        let t = || {
            let file = |p: &&str| Entry { rel_path: (*p).into(), kind: Kind::File, size: 2, mtime: 9, mode: 0, target: None };
            let mut all: Vec<Entry> = kept.iter().chain(&bare).chain(&real).map(file).collect();
            all.push(Entry { rel_path: "F.framework/Resources".into(), kind: Kind::Symlink, size: 0, mtime: 1, mode: 0, target: Some("Versions/A/Resources".into()) });
            Ok(Arc::new(IndexedTree::new(all).with_info(kept.iter().map(|p| (p.to_string(), "6869".to_string())).collect())))
        };
        for rel in kept.into_iter().chain(["F.framework/Resources/Info.plist"]) { assert_eq!(answer("GET", "0", rel, t, idle), Answer::Info(b"hi".to_vec(), 9), "{rel}"); }
        for rel in bare { assert_eq!(answer("GET", "0", rel, t, idle), Answer::Unfilled, "{rel}"); }
        for rel in real { assert_eq!(answer("GET", "0", rel, t, idle), Answer::Restore, "{rel}"); }
        assert_eq!(answer("GET", "0", "X.app/Contents/Info.plist", away, idle), Answer::Unavailable);
        assert_eq!(answer("GET", "0", "Y.app/Contents/Info.plist", t, idle), Answer::NotFound);
    }

    #[test]
    fn git_data_is_read_only_by_a_process_working_in_the_project() {
        let repo = || {
            let e = |p: &str| Entry { rel_path: p.into(), kind: Kind::File, size: 1, mtime: 1, mode: 0, target: None };
            Ok(Arc::new(IndexedTree::new(vec![e(".git/HEAD"), e(".git/config"), e(".git/worktrees/w/commondir"), e(".gitignore"), e(".gitattributes"), e(".gitmodules"), e(".github/workflows/ci.yml"), e("README.md"), e("sub/.git"), e(".GIT/config"),
                Entry { rel_path: "head".into(), kind: Kind::Symlink, size: 0, mtime: 1, mode: 0, target: Some(".git/HEAD".into()) }])))
        };
        for rel in [".git/HEAD", ".git/config", ".GIT/config", "head"] {
            assert_eq!(answer("GET", "0", rel, repo, idle), Answer::NotFound, "{rel}");
            assert_eq!(answer("GET", "0", rel, repo, || true), Answer::Restore, "{rel}");
            assert!(matches!(answer("HEAD", "0", rel, repo, idle), Answer::Head(_)), "metadata is not shielded");
        }
        for rel in [".git/worktrees/w/commondir", ".gitignore", ".gitattributes", ".gitmodules", ".github/workflows/ci.yml", "README.md", "sub/.git"] { assert_eq!(answer("GET", "0", rel, repo, idle), Answer::Restore, "{rel}"); }
        // a linked worktree's gitfile
        let linked = || Ok(Arc::new(IndexedTree::new(vec![Entry { rel_path: ".git".into(), kind: Kind::File, size: 74, mtime: 1, mode: 0, target: None }])));
        assert_eq!(answer("GET", "0", ".git", linked, idle), Answer::NotFound);
        assert_eq!(answer("GET", "0", ".git", linked, || true), Answer::Restore);
    }
}
