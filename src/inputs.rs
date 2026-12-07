//! What you typed to agents (dashboard chat, broadcast, a shell's `adash tell`), in full, for the
//! composer's ↑/↓ recall. Messages agents send each other and harness notes are not recorded.
//! `<state>/inputs.jsonl`: `{"ts", "identity", "text"}`, the newest `KEEP` lines kept.

use serde_json::{json, Value};
use std::io::Write;
use std::path::{Path, PathBuf};

const KEEP: usize = 1000;
/// Entries returned per list.
const RECALL: usize = 100;

fn path() -> PathBuf {
    crate::util::state_dir().join("inputs.jsonl")
}

pub fn append(ts: i64, identity: &str, text: &str) {
    append_in(&path(), ts, identity, text);
}

fn append_in(p: &Path, ts: i64, identity: &str, text: &str) {
    let text = text.trim_end();
    if text.trim().is_empty() || cfg!(test) && !p.starts_with(std::env::temp_dir()) {
        return;
    }
    if let Some(d) = p.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(p) {
        let _ = writeln!(f, "{}", json!({"ts": ts, "identity": identity, "text": text}));
    }
    // compact now and then
    let body = std::fs::read_to_string(p).unwrap_or_default();
    let n = body.lines().count();
    if n > KEEP + KEEP / 5 {
        let kept: Vec<&str> = body.lines().skip(n - KEEP).collect();
        let _ = crate::util::atomic_write(p, (kept.join("\n") + "\n").as_bytes());
    }
}

/// `{agent: [...], all: [...]}`, oldest first, the same text once (its latest use).
pub fn recall(identity: &str) -> Value {
    recall_in(&path(), identity)
}

fn recall_in(p: &Path, identity: &str) -> Value {
    let rows: Vec<Value> = std::fs::read_to_string(p).unwrap_or_default().lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
    let pick = |mine: bool| {
        let mut out: Vec<String> = Vec::new();
        for r in rows.iter().rev().filter(|r| !mine || r["identity"] == identity) {
            let t = r["text"].as_str().unwrap_or("").to_string();
            if !t.is_empty() && !out.contains(&t) {
                out.push(t);
            }
            if out.len() >= RECALL {
                break;
            }
        }
        out.reverse();
        out
    };
    json!({"agent": if identity.is_empty() { vec![] } else { pick(true) }, "all": pick(false)})
}

#[cfg(test)]
mod tests {
    #[test]
    fn recall_is_per_agent_and_deduplicated() {
        let d = std::env::temp_dir().join(format!("adash-inputs-{}", std::process::id()));
        let p = d.join("inputs.jsonl");
        super::append_in(&p, 1, "a", "first");
        super::append_in(&p, 2, "b", "other");
        super::append_in(&p, 3, "a", "second\nline");
        super::append_in(&p, 4, "a", "first");
        super::append_in(&p, 5, "a", "   ");
        let v = super::recall_in(&p, "a");
        assert_eq!(v["agent"], serde_json::json!(["second\nline", "first"]));
        assert_eq!(v["all"], serde_json::json!(["other", "second\nline", "first"]));
        assert_eq!(super::recall_in(&p, "zz")["agent"], serde_json::json!([]));
        let _ = std::fs::remove_dir_all(&d);
    }
}
