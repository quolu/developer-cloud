//! Bookkeeping of the cfapi callbacks (FETCH_DATA, delete, rename) that wait for a project's restore.
//!
//! Why: CfRevertPlaceholder (the last step of a restore) blocks until every callback of that folder has been completed.
//! A callback that waits for the restore's per-project lock therefore deadlocks it (RC4 W1). So: every waiting callback is
//! kept (many per project), all are released when the folder is filled (`activate`), and callbacks arriving after that are
//! answered at once (`enter` returns None) until the folder is plain NTFS (`settled`).
use std::collections::HashMap;
use std::sync::Mutex;

struct Slot<T> { activated: bool, next: u64, waiting: Vec<(u64, T)> }
impl<T> Default for Slot<T> { fn default() -> Self { Self { activated: false, next: 0, waiting: Vec::new() } } }

pub struct Waiters<T> { m: Mutex<HashMap<String, Slot<T>>> }
impl<T> Default for Waiters<T> { fn default() -> Self { Self { m: Mutex::new(HashMap::new()) } } }

impl<T> Waiters<T> {
    /// Registers a waiting callback; None = the folder is already filled, complete the callback now.
    pub fn enter(&self, project: &str, t: T) -> Option<u64> {
        let mut m = self.m.lock().unwrap();
        let s = m.entry(project.to_string()).or_default();
        if s.activated { return None; }
        s.next += 1;
        s.waiting.push((s.next, t));
        Some(s.next)
    }
    /// The folder is filled: hand back every waiting callback and answer later ones at once.
    pub fn activate(&self, project: &str) -> Vec<T> {
        let mut m = self.m.lock().unwrap();
        let s = m.entry(project.to_string()).or_default();
        s.activated = true;
        std::mem::take(&mut s.waiting).into_iter().map(|(_, t)| t).collect()
    }
    /// True from `activate` until `settled`: the folder is being (or has been) filled.
    pub fn is_activated(&self, project: &str) -> bool { self.m.lock().unwrap().get(project).is_some_and(|s| s.activated) }
    /// Takes back one's own entry; None = it was released by `activate` already.
    pub fn take(&self, project: &str, id: u64) -> Option<T> {
        let mut m = self.m.lock().unwrap();
        let s = m.get_mut(project)?;
        let i = s.waiting.iter().position(|(n, _)| *n == id)?;
        Some(s.waiting.remove(i).1)
    }
    /// The folder is plain NTFS (or a fresh stub again): callbacks wait for a restore again.
    pub fn settled(&self, project: &str) {
        let mut m = self.m.lock().unwrap();
        if let Some(s) = m.get_mut(project) { s.activated = false; if s.waiting.is_empty() { m.remove(project); } }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_waiter_is_kept_and_released_and_late_ones_are_answered_at_once() {
        let w = Waiters::<&str>::default();
        let (a, b, c) = (w.enter("p", "a").unwrap(), w.enter("p", "b").unwrap(), w.enter("p", "c").unwrap());
        assert!(a != b && b != c);
        assert_eq!(w.take("p", b), Some("b")); // an own entry that failed to restore is taken back
        assert_eq!(w.activate("p"), vec!["a", "c"]); // none is overwritten or lost
        assert_eq!(w.take("p", a), None); // released: its callback must not complete twice
        assert!(w.enter("p", "late").is_none()); // arrives while CfRevertPlaceholder waits: must not wait for the restore
        w.settled("p");
        assert!(w.enter("p", "next").is_some());
        assert!(w.enter("other", "x").is_some() && w.activate("other") == vec!["x"]);
    }
}
