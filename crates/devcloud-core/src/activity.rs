//! ActivityTracker: own SQLite DB, independent of OS atime.
use crate::Result;
use rusqlite::{params, Connection, OptionalExtension};
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State { Local, Mirroring, Evicting, Evicted, Hydrating }
impl State {
    pub fn as_str(self) -> &'static str { self.s() }
    fn s(self) -> &'static str { match self { State::Local => "LOCAL", State::Mirroring => "MIRRORING", State::Evicting => "EVICTING", State::Evicted => "EVICTED", State::Hydrating => "HYDRATING" } }
    fn p(s: &str) -> State { match s { "MIRRORING" => State::Mirroring, "EVICTING" => State::Evicting, "EVICTED" => State::Evicted, "HYDRATING" => State::Hydrating, _ => State::Local } }
}

#[derive(Debug, Clone)]
pub struct Row { pub name: String, pub state: State, pub last_active: u64, pub pinned: bool, pub fingerprint: String, pub remote_sha: String, /** archive bytes on the share and bytes it frees locally; 0 = not recorded yet */ pub remote_size: u64, pub uncompressed_bytes: u64 }

pub struct Activity(Connection);

const SELECT: &str = "SELECT name,state,last_active,pinned,fingerprint,remote_sha,remote_size,uncompressed_bytes FROM projects";
fn row(r: &rusqlite::Row) -> rusqlite::Result<Row> {
    Ok(Row { name: r.get(0)?, state: State::p(&r.get::<_, String>(1)?), last_active: r.get::<_, i64>(2)? as u64, pinned: r.get::<_, i64>(3)? != 0, fingerprint: r.get(4)?, remote_sha: r.get(5)?, remote_size: r.get::<_, i64>(6)? as u64, uncompressed_bytes: r.get::<_, i64>(7)? as u64 })
}

impl Activity {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(d) = path.parent() { std::fs::create_dir_all(d)?; }
        let c = Connection::open(path)?;
        c.execute_batch("CREATE TABLE IF NOT EXISTS projects(name TEXT PRIMARY KEY, state TEXT NOT NULL, last_active INTEGER NOT NULL, pinned INTEGER NOT NULL DEFAULT 0, fingerprint TEXT NOT NULL DEFAULT '', remote_sha TEXT NOT NULL DEFAULT '');
            CREATE TABLE IF NOT EXISTS meta(k TEXT PRIMARY KEY, v TEXT NOT NULL);")?;
        // older databases lack the size columns; the daemon cycle fills them from the archive meta (Core::backfill_sizes)
        for col in ["remote_size", "uncompressed_bytes"] { let _ = c.execute(&format!("ALTER TABLE projects ADD COLUMN {col} INTEGER NOT NULL DEFAULT 0"), []); }
        Ok(Self(c))
    }
    pub fn get(&self, n: &str) -> Result<Option<Row>> {
        Ok(self.0.query_row(&format!("{SELECT} WHERE name=?1"), [n], row).optional()?)
    }
    pub fn list(&self) -> Result<Vec<Row>> {
        let mut st = self.0.prepare(&format!("{SELECT} ORDER BY name"))?;
        let rows = st.query_map([], row)?.collect::<std::result::Result<_, _>>()?;
        Ok(rows)
    }
    /// Insert as LOCAL (first seen = active now) if unknown.
    pub fn ensure(&self, n: &str, now: u64) -> Result<Row> {
        self.0.execute("INSERT OR IGNORE INTO projects(name,state,last_active) VALUES(?1,'LOCAL',?2)", params![n, now as i64])?;
        Ok(self.get(n)?.unwrap())
    }
    pub fn touch(&self, n: &str, now: u64) -> Result<()> {
        self.ensure(n, now)?;
        self.0.execute("UPDATE projects SET last_active=?2 WHERE name=?1", params![n, now as i64])?;
        Ok(())
    }
    /// Forgets a project whose folder is gone (renamed or deleted); its archive, if any, is not touched.
    pub fn forget(&self, n: &str) -> Result<()> { self.0.execute("DELETE FROM projects WHERE name=?1", params![n])?; Ok(()) }
    pub fn set_state(&self, n: &str, s: State) -> Result<()> { self.0.execute("UPDATE projects SET state=?2 WHERE name=?1", params![n, s.s()])?; Ok(()) }
    pub fn set_mirror(&self, n: &str, fp: &str, m: &crate::archive::Meta) -> Result<()> {
        self.0.execute("UPDATE projects SET fingerprint=?2, remote_sha=?3, remote_size=?4, uncompressed_bytes=?5 WHERE name=?1", params![n, fp, m.sha256, m.size as i64, m.uncompressed_bytes as i64])?; Ok(())
    }
    pub fn set_sizes(&self, n: &str, m: &crate::archive::Meta) -> Result<()> { self.0.execute("UPDATE projects SET remote_size=?2, uncompressed_bytes=?3 WHERE name=?1", params![n, m.size as i64, m.uncompressed_bytes as i64])?; Ok(()) }
    pub fn set_pinned(&self, n: &str, on: bool, now: u64) -> Result<()> { self.ensure(n, now)?; self.0.execute("UPDATE projects SET pinned=?2 WHERE name=?1", params![n, on as i64])?; Ok(()) }
    /// User preference that survives restarts (e.g. `paused`).
    pub fn meta(&self, k: &str) -> Result<Option<String>> { Ok(self.0.query_row("SELECT v FROM meta WHERE k=?1", [k], |r| r.get(0)).optional()?) }
    pub fn set_meta(&self, k: &str, v: &str) -> Result<()> { self.0.execute("INSERT INTO meta(k,v) VALUES(?1,?2) ON CONFLICT(k) DO UPDATE SET v=?2", params![k, v])?; Ok(()) }
}
