//! EventBus: structured events for the tray/dashboard (live push) plus a redacted ring buffer for the diagnostics log.
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Mutex;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type")]
pub enum Event {
    ProjectStateChanged { project: String, state: String },
    /// `code` is Error::code(); the app localizes by it and keeps `message` as the detail.
    Error { project: String, message: String, #[serde(default)] code: String },
    StatsUpdated,
    ConfigUpdated,
    PausedChanged { paused: bool },
    ShowDashboard,
}

const LOG_LINES: usize = 500;

/// One diagnostics entry: when (Unix seconds) and what. Secrets are removed from message text.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LogEntry { pub ts: u64, pub event: Event }

#[derive(Default)]
struct Inner { subs: Vec<Sender<Event>>, logs: VecDeque<String>, entries: VecDeque<LogEntry> }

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
            if g.entries.len() == LOG_LINES { g.entries.pop_front(); }
            let clean = match &e { Event::Error { project, message, code } => Event::Error { project: project.clone(), message: redact(message), code: code.clone() }, other => other.clone() };
            g.entries.push_back(LogEntry { ts: crate::core::now(), event: clean });
            g.logs.push_back(redact(&format!("{} {}", crate::core::now(), serde_json::to_string(&e).unwrap_or_default())));
        }
        g.subs.retain(|s| s.send(e.clone()).is_ok());
    }
    pub fn subscribe(&self) -> Receiver<Event> { let (tx, rx) = channel(); self.0.lock().unwrap().subs.push(tx); rx }
    /// Structured recent entries, oldest first.
    pub fn entries(&self) -> Vec<LogEntry> { self.0.lock().unwrap().entries.iter().cloned().collect() }
    /// Redacted recent lines, oldest first.
    pub fn logs(&self) -> Vec<String> { self.0.lock().unwrap().logs.iter().cloned().collect() }
}
