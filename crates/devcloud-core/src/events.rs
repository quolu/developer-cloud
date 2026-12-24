//! EventBus: structured events for the tray/dashboard (live push) plus a redacted ring buffer for the diagnostics log.
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Mutex;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type")]
pub enum Event {
    /// `trigger`: what asked for a restore (e.g. "GET .git/HEAD"); None for every other change.
    ProjectStateChanged { project: String, state: String, #[serde(default, skip_serializing_if = "Option::is_none")] trigger: Option<String> },
    /// `code` is Error::code(); the app localizes by it and keeps `message` as the detail.
    Error { project: String, message: String, #[serde(default)] code: String },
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

/// A trigger names a path and a caller, both chosen by others: one line, no secrets, bounded.
fn clean_trigger(s: &str) -> String {
    redact(&s.replace(|c: char| c.is_control(), " ")).chars().take(256).collect()
}

impl EventBus {
    pub fn emit(&self, e: Event) {
        let mut g = self.0.lock().unwrap();
        {
            if g.logs.len() == LOG_LINES { g.logs.pop_front(); }
            if g.entries.len() == LOG_LINES { g.entries.pop_front(); }
            let clean = match &e {
                Event::Error { project, message, code } => Event::Error { project: project.clone(), message: redact(message), code: code.clone() },
                Event::ProjectStateChanged { project, state, trigger } => Event::ProjectStateChanged { project: project.clone(), state: state.clone(), trigger: trigger.as_deref().map(clean_trigger) },
                other => other.clone(),
            };
            g.logs.push_back(redact(&format!("{} {}", crate::core::now(), serde_json::to_string(&clean).unwrap_or_default())));
            g.entries.push_back(LogEntry { ts: crate::core::now(), event: clean.clone() });
            g.subs.retain(|s| s.send(clean.clone()).is_ok());
        }
    }
    pub fn subscribe(&self) -> Receiver<Event> { let (tx, rx) = channel(); self.0.lock().unwrap().subs.push(tx); rx }
    /// Structured recent entries, oldest first.
    pub fn entries(&self) -> Vec<LogEntry> { self.0.lock().unwrap().entries.iter().cloned().collect() }
    /// Redacted recent lines, oldest first.
    pub fn logs(&self) -> Vec<String> { self.0.lock().unwrap().logs.iter().cloned().collect() }
}

#[cfg(test)]
mod trigger_tests {
    use super::*;
    #[test]
    fn a_trigger_is_sanitized_for_every_reader_and_absent_when_none() {
        let bus = EventBus::default();
        let rx = bus.subscribe();
        let change = |trigger: Option<String>| Event::ProjectStateChanged { project: "p".into(), state: "HYDRATING".into(), trigger };
        bus.emit(change(Some(format!("GET a\r\nb token=abc {}", "x".repeat(400)))));
        let Ok(Event::ProjectStateChanged { trigger: Some(t), .. }) = rx.try_recv() else { panic!() };
        assert!(t.starts_with("GET a  b token=*** x") && t.chars().count() == 256 && !t.contains("abc"), "{t:?}");
        assert!(matches!(&bus.entries()[0].event, Event::ProjectStateChanged { trigger: Some(x), .. } if *x == t));
        assert!(bus.logs()[0].contains("token=***") && !bus.logs()[0].contains("abc"));
        assert!(!serde_json::to_string(&change(None)).unwrap().contains("trigger"));
        let old: Event = serde_json::from_str(r#"{"type":"ProjectStateChanged","project":"p","state":"LOCAL"}"#).unwrap();
        assert!(matches!(old, Event::ProjectStateChanged { trigger: None, .. }));
    }
}
