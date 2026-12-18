//! EventBus: structured events for the tray/dashboard (live push) plus a redacted ring buffer for the diagnostics log.
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Mutex;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type")]
pub enum Event {
    ProjectStateChanged { project: String, state: String },
    Error { project: String, message: String },
    StatsUpdated,
    ConfigUpdated,
    PausedChanged { paused: bool },
    ShowDashboard,
}

const LOG_LINES: usize = 500;

#[derive(Default)]
struct Inner { subs: Vec<Sender<Event>>, logs: VecDeque<String> }

#[derive(Default)]
pub struct EventBus(Mutex<Inner>);

/// Drops secrets from a log line: `scheme://user:pass@` credentials and `password=...` pairs.
pub fn redact(s: &str) -> String {
    let mut out = String::new();
    for (i, w) in s.split(' ').enumerate() {
        if i > 0 { out.push(' '); }
        let lw = w.to_ascii_lowercase();
        if let (Some(a), Some(at)) = (w.find("://"), w.find('@')) {
            if at > a && w[a + 3..at].contains(':') { out.push_str(&format!("{}://***@{}", &w[..a], &w[at + 1..])); continue; }
        }
        if let Some(k) = ["password=", "passwd=", "pwd=", "secret=", "token="].iter().find(|k| lw.starts_with(*k)) { out.push_str(k); out.push_str("***"); continue; }
        out.push_str(w);
    }
    out
}

impl EventBus {
    pub fn emit(&self, e: Event) {
        let mut g = self.0.lock().unwrap();
        if !matches!(e, Event::StatsUpdated) {
            if g.logs.len() == LOG_LINES { g.logs.pop_front(); }
            g.logs.push_back(redact(&format!("{} {}", crate::core::now(), serde_json::to_string(&e).unwrap_or_default())));
        }
        g.subs.retain(|s| s.send(e.clone()).is_ok());
    }
    pub fn subscribe(&self) -> Receiver<Event> { let (tx, rx) = channel(); self.0.lock().unwrap().subs.push(tx); rx }
    /// Redacted recent lines, oldest first.
    pub fn logs(&self) -> Vec<String> { self.0.lock().unwrap().logs.iter().cloned().collect() }
}
