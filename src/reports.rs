//! Completion reports (`adash tell --report`): when the target's turn after the message ends
//! (done, asking, error), its last answer goes back to the sender once, as
//! `[report from TARGET] …`. Pending reports live in `<state>/reports.json`.

use crate::collect::{Agent, Snapshot};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Characters of the answer carried back (the session path follows for the rest).
pub const REPORT_MAX: usize = 1500;
/// A report nobody could deliver within a day is dropped.
const KEEP_MS: i64 = 86_400_000;

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Pending {
    /// target's identity (stable across names) and name when sent
    pub identity: String,
    pub target: String,
    /// sender's name
    pub to: String,
    pub sent_at: i64,
    /// the target has been seen working since the send
    #[serde(default)]
    pub seen_working: bool,
    /// hash of the target's last answer when the message was sent: that answer is never the report
    #[serde(default)]
    pub baseline: u64,
    /// session record (omp / Claude Code JSONL) and its size when the message was sent: the
    /// report is the final answer recorded after the message's user record
    #[serde(default)]
    pub session: Option<String>,
    #[serde(default)]
    pub offset: u64,
}

/// The final answer of the turn a message started, read from the session record after `offset`:
/// the first user record, then an assistant record that ends the turn (omp stopReason
/// stop / length / error, an `ask` tool call; Claude Code stop_reason end_turn). (record id,
/// text, how it ended) — None while the turn runs.
pub fn turn_answer(jsonl: &str) -> Option<(String, String, &'static str)> {
    let mut seen_user = false;
    let mut last: Option<(String, String, &'static str)> = None;
    for l in jsonl.lines() {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(l) else { continue };
        let m = &v["message"];
        let role = m["role"].as_str().or(v["type"].as_str().filter(|t| *t == "user" || *t == "assistant")).unwrap_or("");
        if role == "user" {
            // a tool result is a user record in Claude Code: not the message
            let tool_result = m["content"].as_array().is_some_and(|c| c.iter().any(|x| x["type"] == "tool_result"));
            if !tool_result {
                if seen_user && last.is_some() {
                    break;
                }
                seen_user = true;
            }
            continue;
        }
        if role != "assistant" || !seen_user {
            continue;
        }
        let parts = m["content"].as_array().cloned().unwrap_or_default();
        let text: String = parts.iter().filter(|x| x["type"] == "text").filter_map(|x| x["text"].as_str()).collect::<Vec<_>>().join("\n");
        let ask = parts.iter().any(|x| (x["type"] == "toolCall" || x["type"] == "tool_use") && x["name"] == "ask");
        let stop = m["stopReason"].as_str().or(m["stop_reason"].as_str()).unwrap_or("");
        let end = if ask {
            "asking"
        } else {
            match stop {
                "stop" | "length" | "end_turn" | "max_tokens" => "done",
                "error" => "error",
                _ => continue,
            }
        };
        let id = v["id"].as_str().or(v["uuid"].as_str()).unwrap_or("").to_string();
        last = Some((id, text.trim().to_string(), end));
        if end != "done" {
            break;
        }
    }
    last
}

fn sent_path() -> PathBuf {
    path().with_file_name(if cfg!(test) { format!("adash-test-reports-sent-{}.json", std::process::id()) } else { "reports_sent.json".into() })
}

/// Record ids already reported (one answer is never reported twice).
fn sent_ids() -> Vec<String> {
    std::fs::read_to_string(sent_path()).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

fn mark_sent(id: &str) {
    let mut v = sent_ids();
    v.push(id.to_string());
    let n = v.len();
    let _ = crate::util::atomic_write(&sent_path(), serde_json::to_string(&v[n.saturating_sub(300)..]).unwrap_or_default().as_bytes());
}

pub fn answer_hash(text: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    text.trim().hash(&mut h);
    h.finish()
}

fn path() -> PathBuf {
    if cfg!(test) {
        return std::env::temp_dir().join(format!("adash-test-reports-{}.json", std::process::id()));
    }
    crate::util::state_dir().join("reports.json")
}

pub fn load() -> Vec<Pending> {
    std::fs::read_to_string(path()).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

fn save(v: &[Pending]) {
    let _ = crate::util::atomic_write(&path(), serde_json::to_string_pretty(v).unwrap_or_default().as_bytes());
}

pub fn add(p: Pending) {
    let mut v = load();
    v.push(p);
    save(&v);
}

/// The report text: the answer cut to `REPORT_MAX` characters, the session path when cut or
/// when there is no answer.
pub fn text(a: &Agent) -> String {
    let body = a.last_message.trim();
    let state = match a.state.as_str() {
        "asking" => " (asking)",
        "error" => " (error)",
        _ => "",
    };
    let cut = body.chars().count() > REPORT_MAX;
    let mut t = format!("[report from {}{state}] {}", a.name, crate::util::truncate(body, REPORT_MAX));
    if cut || body.is_empty() {
        if let Some(p) = &a.session_path {
            t.push_str(&format!("\n(full answer: {})", p.display()));
        }
    }
    t
}

/// What to do with one pending report given the target now: `Some(true)` deliver, `Some(false)`
/// drop (gone or expired), None wait. Updates `seen_working`.
pub fn due(p: &mut Pending, target: Option<&Agent>, now: i64) -> Option<bool> {
    if now - p.sent_at > KEEP_MS {
        return Some(false);
    }
    let a = target?;
    if a.state == "working" {
        p.seen_working = true;
        return None;
    }
    // only the turn the message started: the target worked after the send and has stopped since,
    // with an answer other than the one it had when the message was sent (2026-12-09: the old
    // answer went back as "(asking)" before the message was read)
    let ended = matches!(a.state.as_str(), "done" | "idle" | "asking" | "error") && a.state_since > p.sent_at && p.seen_working;
    let new_answer = answer_hash(&a.last_message) != p.baseline || a.state != "done" && a.state != "idle";
    (ended && new_answer).then_some(true)
}

/// One pass (background round): deliver the reports whose turn ended. `send` delivers a text
/// to the sender and says whether it arrived (held: tried again next round).
pub fn tick(snap: &Snapshot, now: i64, mut send: impl FnMut(&str, &str) -> bool) {
    let mut v = load();
    if v.is_empty() {
        return;
    }
    let before = v.clone();
    v.retain_mut(|p| {
        let target = snap.agents.iter().find(|a| a.identity == p.identity);
        // a session record: only the answer recorded after the message counts, once per record
        if let Some(sess) = &p.session {
            if now - p.sent_at > KEEP_MS {
                return false;
            }
            let Ok(bytes) = std::fs::read(sess) else { return true };
            let tail = String::from_utf8_lossy(&bytes[(p.offset as usize).min(bytes.len())..]).into_owned();
            let Some((id, body, end)) = turn_answer(&tail) else { return true };
            if !id.is_empty() && sent_ids().contains(&id) {
                return false;
            }
            let Some(t) = target else { return true };
            let mut a = t.clone();
            a.last_message = body;
            a.state = end.into();
            if !send(&p.to, &text(&a)) {
                return true;
            }
            if !id.is_empty() {
                mark_sent(&id);
            }
            return false;
        }
        match due(p, target, now) {
            Some(false) => false,
            Some(true) => !send(&p.to, &text(target.unwrap())),
            None => true,
        }
    });
    if v != before {
        save(&v);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agent(state: &str, since: i64, msg: &str) -> Agent {
        Agent { name: "WORKER".into(), identity: "/s/w".into(), state: state.into(), state_since: since, last_message: msg.into(), ..Default::default() }
    }

    #[test]
    fn the_report_waits_for_the_turn_the_message_started() {
        let mut p = Pending {
            identity: "/s/w".into(),
            target: "WORKER".into(),
            to: "LEAD".into(),
            sent_at: 1000,
            seen_working: false,
            baseline: answer_hash("old"),
            session: None,
            offset: 0,
        };
        // still showing the old answer: wait
        assert_eq!(due(&mut p, Some(&agent("done", 500, "old")), 2000), None);
        assert_eq!(due(&mut p, Some(&agent("working", 1500, "")), 2000), None);
        assert!(p.seen_working);
        assert_eq!(due(&mut p, Some(&agent("done", 3000, "new")), 4000), Some(true));
        // a question or an error after work also ends it
        let mut q = Pending { seen_working: false, ..p.clone() };
        assert_eq!(due(&mut q, Some(&agent("working", 1100, "")), 1150), None);
        assert_eq!(due(&mut q, Some(&agent("asking", 1200, "")), 2000), Some(true));
        // target gone: wait; a day later: drop
        assert_eq!(due(&mut q, None, 2000), None);
        assert_eq!(due(&mut q, None, 1000 + KEEP_MS + 1), Some(false));
    }

    // 2026-12-09: the target showed "asking" right after the send, before reading the message;
    // its previous answer went back as the report
    #[test]
    fn the_answer_before_the_message_is_never_reported() {
        let mut p = Pending {
            identity: "/s/w".into(),
            target: "WORKER".into(),
            to: "LEAD".into(),
            sent_at: 1000,
            seen_working: false,
            baseline: answer_hash("feature 4 done"),
            session: None,
            offset: 0,
        };
        assert_eq!(due(&mut p, Some(&agent("asking", 1100, "feature 4 done")), 1200), None, "no work seen since the send");
        assert_eq!(due(&mut p, Some(&agent("done", 1300, "feature 4 done")), 1400), None);
        assert_eq!(due(&mut p, Some(&agent("working", 1500, "")), 1600), None);
        assert_eq!(due(&mut p, Some(&agent("done", 1700, "feature 4 done")), 1800), None, "same answer as before the send");
        assert_eq!(due(&mut p, Some(&agent("done", 1900, "features 5-7 done")), 2000), Some(true));
    }

    // 2026-12-11: the report went out while the target had just started (read as asking/done
    // from the screen) with the previous answer; the record after the message is the only source
    #[test]
    fn the_report_is_the_answer_recorded_after_the_message() {
        let user = r#"{"type":"message","id":"u1","message":{"role":"user","content":[{"type":"text","text":"do the UI"}]}}"#;
        let tool = r#"{"type":"message","id":"a1","message":{"role":"assistant","content":[{"type":"toolCall","name":"bash"}],"stopReason":"toolUse"}}"#;
        let done = r#"{"type":"message","id":"a2","message":{"role":"assistant","content":[{"type":"text","text":"UI done"}],"stopReason":"stop"}}"#;
        // nothing after the message yet, or only tool calls: still running
        assert_eq!(turn_answer(""), None);
        assert_eq!(turn_answer(&format!("{user}\n{tool}")), None);
        assert_eq!(turn_answer(&format!("{user}\n{tool}\n{done}")), Some(("a2".into(), "UI done".into(), "done")));
        // an answer recorded before the message (before the offset) is never seen; one before
        // the user record is ignored
        assert_eq!(turn_answer(&format!("{done}\n{user}\n{tool}")), None);
        let ask = r#"{"type":"message","id":"a3","message":{"role":"assistant","content":[{"type":"text","text":"which?"},{"type":"toolCall","name":"ask"}],"stopReason":"toolUse"}}"#;
        assert_eq!(turn_answer(&format!("{user}\n{ask}")).map(|x| x.2), Some("asking"));
        // Claude Code: tool results are user records, end_turn ends it
        let cu = r#"{"type":"user","uuid":"c0","message":{"role":"user","content":"go"}}"#;
        let ct = r#"{"type":"user","uuid":"c1","message":{"role":"user","content":[{"type":"tool_result"}]}}"#;
        let ce = r#"{"type":"assistant","uuid":"c2","message":{"role":"assistant","content":[{"type":"text","text":"ok"}],"stop_reason":"end_turn"}}"#;
        assert_eq!(turn_answer(&format!("{cu}\n{ct}\n{ce}")).map(|x| x.0), Some("c2".into()));
    }

    #[test]
    fn long_answers_are_cut_with_the_session_path() {
        let mut a = agent("done", 1, &"가".repeat(REPORT_MAX + 10));
        a.session_path = Some("/s/w.jsonl".into());
        let t = text(&a);
        assert!(t.starts_with("[report from WORKER] "));
        assert!(t.ends_with("(full answer: /s/w.jsonl)"));
        assert_eq!(text(&agent("error", 1, "429")), "[report from WORKER (error)] 429");
    }
}
