//! Duplicate protection and local feedback for automatic workflow suggestions.
//!
//! A run created from an automatic suggestion carries `automatic: {key, bucket, learn?,
//! edited?, ...}`. [`Store::create`] reserves `key` for that run id in the same transaction
//! as the insert, so the same suggestion is never proposed twice, across restarts and
//! processes. Every later write compares the old and new document and records at most one
//! decision (`accepted`, `edited` or `rejected`) and one outcome after approval
//! (`succeeded`, `failed` or `cancelled`) per run.
//!
//! The feedback table holds only the run id, the coarse `bucket`, the event and its time:
//! never prompts, user text, agent names or session handles. Nothing is recorded when the
//! run sets `automatic.learn = false`, when the suggestion settings cannot be read, or when
//! `learnFromHistory` is off; [`Store::history`] then reports zero counts. The tables are
//! created with `IF NOT EXISTS` and leave `user_version` alone, so an older adash still
//! opens the file.

use super::{db_err, Store};
use crate::util::{now_ms, Res};
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Map, Value};

pub(super) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS suggestion_keys (
    key TEXT PRIMARY KEY,
    run_id TEXT NOT NULL UNIQUE,
    at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS suggestion_feedback (
    run_id TEXT NOT NULL,
    kind TEXT NOT NULL,
    event TEXT NOT NULL,
    bucket TEXT NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY (run_id, kind)
);
CREATE INDEX IF NOT EXISTS suggestion_feedback_bucket ON suggestion_feedback(bucket, at DESC);
";

/// Feedback events in the order [`Store::history`] reports them.
pub const EVENTS: [&str; 6] = ["accepted", "edited", "rejected", "succeeded", "failed", "cancelled"];
/// Similar runs (same bucket, most recent feedback first) counted by [`Store::history`].
pub const HISTORY_RUNS: i64 = 30;
const KEY_MAX: usize = 512;
const BUCKET_MAX: usize = 64;

/// `decision` for the approval verdict, `outcome` for how the approved run ended.
fn kind(event: &str) -> Option<&'static str> {
    match event {
        "accepted" | "edited" | "rejected" => Some("decision"),
        "succeeded" | "failed" | "cancelled" => Some("outcome"),
        _ => None,
    }
}

fn automatic(doc: &Value) -> Option<&Map<String, Value>> {
    doc.get("automatic").and_then(Value::as_object)
}

fn approved(doc: &Value) -> bool {
    doc["proposal"]["approved"] == true
}

fn status(doc: &Value) -> &str {
    doc.get("status").and_then(Value::as_str).unwrap_or("")
}

/// The dedup key of a new run, after checking its `automatic` block. A bucket is a coarse
/// class name, not text: short, ASCII letters, digits and `_-.:/` only.
pub(super) fn identity(doc: &Value) -> Res<Option<String>> {
    let Some(a) = doc.get("automatic") else { return Ok(None) };
    let a = a.as_object().ok_or("automatic must be an object")?;
    let key = a.get("key").and_then(Value::as_str).filter(|k| !k.trim().is_empty() && k.len() <= KEY_MAX).ok_or("automatic.key must be a non-empty string")?;
    bucket_ok(a.get("bucket").and_then(Value::as_str).unwrap_or(""))?;
    if a.get("learn").is_some_and(|l| !l.is_boolean()) {
        return Err("automatic.learn must be a boolean".into());
    }
    Ok(Some(key.to_string()))
}

fn bucket_ok(b: &str) -> Res<()> {
    if b.is_empty() || b.len() > BUCKET_MAX || !b.chars().all(|c| c.is_ascii_alphanumeric() || "_-.:/".contains(c)) {
        return Err("automatic.bucket must be a short class name (letters, digits, _-.:/)".into());
    }
    Ok(())
}

/// Reserve `key` for run `id`; an existing reservation names the run that holds it.
pub(super) fn reserve(tx: &rusqlite::Transaction, key: &str, id: &str, at: i64) -> Res<()> {
    let holder: Option<String> = tx.query_row("SELECT run_id FROM suggestion_keys WHERE key = ?1", [key], |r| r.get(0)).optional().map_err(db_err)?;
    if let Some(holder) = holder {
        return Err(format!("duplicate suggestion: {holder}"));
    }
    tx.execute("INSERT INTO suggestion_keys(key, run_id, at) VALUES (?1, ?2, ?3)", params![key, id, at]).map_err(db_err)?;
    Ok(())
}

/// A write cannot make a run automatic, drop its block, or change its key or bucket.
pub(super) fn preserve(obj: &mut Map<String, Value>, before: &Value) {
    let Some(b) = automatic(before) else {
        obj.remove("automatic");
        return;
    };
    let a = obj.entry("automatic").or_insert_with(|| Value::Object(b.clone()));
    if !a.is_object() {
        *a = Value::Object(b.clone());
    }
    let a = a.as_object_mut().expect("automatic is an object");
    for key in ["key", "bucket"] {
        super::restore(a, before.get("automatic").unwrap_or(&Value::Null), key);
    }
}

/// Learning is on unless this run, or the current suggestion settings, turn it off.
fn learning(doc: &Value, settings: impl FnOnce() -> Res<bool>) -> bool {
    automatic(doc).is_some_and(|a| a.get("learn") != Some(&Value::Bool(false))) && settings().unwrap_or(false)
}

fn settings() -> Res<bool> {
    crate::config::suggestion().map(|s| s.learn_from_history)
}

/// Feedback implied by the change from `before` to `after`.
fn implied(before: &Value, after: &Value) -> Vec<&'static str> {
    let mut out = Vec::new();
    let Some(a) = automatic(after) else { return out };
    if !approved(before) && approved(after) {
        out.push(if a.get("edited") == Some(&Value::Bool(true)) { "edited" } else { "accepted" });
    }
    let to = status(after);
    if to != status(before) {
        match to {
            "rejected" | "cancelled" if !approved(after) => out.push("rejected"),
            "succeeded" if approved(after) => out.push("succeeded"),
            "failed" if approved(after) => out.push("failed"),
            "cancelled" if approved(after) => out.push("cancelled"),
            _ => {}
        }
    }
    out
}

/// Record the feedback a saved write implies. The first decision and the first outcome win.
pub(super) fn observe(tx: &rusqlite::Transaction, id: &str, before: &Value, after: &Value, at: i64) -> Res<()> {
    let events = implied(before, after);
    if events.is_empty() || !learning(after, settings) {
        return Ok(());
    }
    let bucket = automatic(after).and_then(|a| a.get("bucket")).and_then(Value::as_str).unwrap_or("");
    for event in events {
        insert(tx, id, event, bucket, at)?;
    }
    Ok(())
}

/// Insert unless this run already has feedback of the same kind; returns the event kept.
fn insert(tx: &rusqlite::Transaction, id: &str, event: &str, bucket: &str, at: i64) -> Res<String> {
    let kind = kind(event).ok_or_else(|| format!("unknown suggestion feedback {event:?}"))?;
    tx.execute("INSERT OR IGNORE INTO suggestion_feedback(run_id, kind, event, bucket, at) VALUES (?1, ?2, ?3, ?4, ?5)", params![id, kind, event, bucket, at])
        .map_err(db_err)?;
    tx.query_row("SELECT event FROM suggestion_feedback WHERE run_id = ?1 AND kind = ?2", params![id, kind], |r| r.get(0)).map_err(db_err)
}

/// Whether the run's current state supports `event`: a manual record can only repeat what
/// the run already shows, never invent a verdict or a success.
fn compatible(doc: &Value, event: &str) -> bool {
    let edited = automatic(doc).is_some_and(|a| a.get("edited") == Some(&Value::Bool(true)));
    match event {
        "accepted" => approved(doc) && !edited,
        "edited" => approved(doc) && edited,
        "rejected" => !approved(doc) && matches!(status(doc), "rejected" | "cancelled"),
        "succeeded" | "failed" | "cancelled" => approved(doc) && status(doc) == event,
        _ => false,
    }
}

impl Store {
    /// The run holding the reservation for suggestion `key`, if any.
    pub fn suggestion_id(&self, key: &str) -> Res<Option<String>> {
        let conn = self.lock();
        conn.query_row("SELECT run_id FROM suggestion_keys WHERE key = ?1", [key], |r| r.get(0)).optional().map_err(db_err)
    }

    /// Record feedback `event` for automatic run `id` by hand, e.g. for a transition an older
    /// adash wrote. Never changes the run. Idempotent: repeating the recorded event succeeds
    /// with `replayed: true`; a different event of the same kind is refused. Returns
    /// `{runId, event, recorded, replayed}` (`recorded: false` when learning is off).
    pub fn feedback(&self, id: &str, event: &str) -> Res<Value> {
        let kind = kind(event).ok_or_else(|| format!("unknown suggestion feedback {event:?}"))?;
        let mut conn = self.lock();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).map_err(db_err)?;
        let doc = super::load(&tx, id)?.doc;
        let key =
            automatic(&doc).and_then(|a| a.get("key")).and_then(Value::as_str).ok_or_else(|| format!("workflow run {id} is not an automatic suggestion"))?;
        let holder: Option<String> = tx.query_row("SELECT run_id FROM suggestion_keys WHERE key = ?1", [key], |r| r.get(0)).optional().map_err(db_err)?;
        if holder.as_deref() != Some(id) {
            return Err(format!("workflow run {id} is not linked to its suggestion"));
        }
        if !compatible(&doc, event) {
            return Err(format!("workflow run {id} ({}) does not show {event}", status(&doc)));
        }
        if !learning(&doc, settings) {
            return Ok(json!({"runId": id, "event": event, "recorded": false, "replayed": false}));
        }
        let prior: Option<String> = tx
            .query_row("SELECT event FROM suggestion_feedback WHERE run_id = ?1 AND kind = ?2", params![id, kind], |r| r.get(0))
            .optional()
            .map_err(db_err)?;
        match prior {
            Some(p) if p == event => Ok(json!({"runId": id, "event": event, "recorded": true, "replayed": true})),
            Some(p) => Err(format!("workflow run {id} already recorded {p}")),
            None => {
                let bucket = automatic(&doc).and_then(|a| a.get("bucket")).and_then(Value::as_str).unwrap_or("");
                insert(&tx, id, event, bucket, now_ms())?;
                tx.commit().map_err(db_err)?;
                Ok(json!({"runId": id, "event": event, "recorded": true, "replayed": false}))
            }
        }
    }

    /// Flat counts `{accepted, edited, rejected, succeeded, failed, cancelled}` over the
    /// [`HISTORY_RUNS`] most recent runs with feedback in `bucket`; all zero when learning
    /// from history is off.
    pub fn history(&self, bucket: &str) -> Res<Value> {
        bucket_ok(bucket)?;
        let mut out: Map<String, Value> = EVENTS.iter().map(|e| (e.to_string(), json!(0))).collect();
        if !settings().unwrap_or(false) {
            return Ok(Value::Object(out));
        }
        let conn = self.lock();
        let mut st = conn
            .prepare_cached(
                "SELECT event, COUNT(*) FROM suggestion_feedback WHERE bucket = ?1 AND run_id IN
                 (SELECT run_id FROM suggestion_feedback WHERE bucket = ?1 GROUP BY run_id ORDER BY MAX(at) DESC, run_id DESC LIMIT ?2)
                 GROUP BY event",
            )
            .map_err(db_err)?;
        let rows = st.query_map(params![bucket, HISTORY_RUNS], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))).map_err(db_err)?;
        for row in rows {
            let (event, n) = row.map_err(db_err)?;
            if let Some(slot) = out.get_mut(&event) {
                *slot = json!(n);
            }
        }
        Ok(Value::Object(out))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn auto(id: &str, key: &str) -> Value {
        json!({"id": id, "status": "approval", "cwd": "/work", "proposal": {"request": "private brief", "plan": {}},
            "automatic": {"key": key, "bucket": "review:small", "originHandle": "t_origin", "metrics": {"score": 3}, "reasons": ["idle"], "evidence": "private session text"},
            "steps": [{"id": "confirm_plan", "type": "approval", "status": "approval"}]})
    }

    fn approve(s: &Store, id: &str, edited: bool) {
        s.update(id, "approve", |r| {
            r["proposal"]["approved"] = json!(true);
            r["automatic"]["edited"] = json!(edited);
            r["status"] = json!("running");
            Ok(())
        })
        .unwrap();
    }

    fn finish(s: &Store, id: &str, status: &str) {
        s.update(id, "finish", |r| {
            r["status"] = json!(status);
            Ok(())
        })
        .unwrap();
    }

    fn counts(s: &Store) -> Vec<i64> {
        let h = s.history("review:small").unwrap();
        EVENTS.iter().map(|e| h[*e].as_i64().unwrap()).collect()
    }

    #[test]
    fn duplicate_key_is_refused_across_restart_and_key_is_immutable() {
        let d = std::env::temp_dir().join(format!("adash-wf-suggest-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let path = d.join("workflow.db");
        {
            let s = Store::open_at(&path).unwrap();
            s.create(&auto("w1", "k1")).unwrap();
            let err = s.create(&auto("w2", "k1")).unwrap_err();
            assert!(err.starts_with("duplicate suggestion:") && err.contains("w1"), "{err}");
            assert!(s.get("w2").is_err());
            // a failed insert releases nothing it reserved
            assert!(s.create(&json!({"id": "w1", "status": "approval", "automatic": {"key": "k2", "bucket": "review:small"}})).is_err());
            assert_eq!(s.suggestion_id("k2").unwrap(), None);
            s.update("w1", "tamper", |r| {
                r["automatic"]["key"] = json!("k9");
                r["automatic"]["bucket"] = json!("other");
                r["note"] = json!(1);
                Ok(())
            })
            .unwrap();
            s.update("w1", "drop", |r| {
                r.as_object_mut().unwrap().remove("automatic");
                r["note"] = json!(2);
                Ok(())
            })
            .unwrap();
            let got = s.get("w1").unwrap();
            assert_eq!((got["automatic"]["key"].as_str(), got["automatic"]["bucket"].as_str()), (Some("k1"), Some("review:small")));
        }
        let s = Store::open_at(&path).unwrap();
        assert_eq!(s.suggestion_id("k1").unwrap().as_deref(), Some("w1"));
        let err = s.create(&auto("w3", "k1")).unwrap_err();
        assert!(err.starts_with("duplicate suggestion: w1"), "{err}");
        assert!(s.create(&json!({"id": "bad", "status": "approval", "automatic": {"key": "k4", "bucket": "free text with spaces"}})).is_err());
        s.create(&json!({"id": "plain", "status": "running"})).unwrap();
        s.update("plain", "adopt", |r| {
            r["automatic"] = json!({"key": "k5", "bucket": "review:small"});
            r["note"] = json!(1);
            Ok(())
        })
        .unwrap();
        assert!(s.get("plain").unwrap().get("automatic").is_none());
    }

    #[test]
    fn transitions_record_one_decision_and_one_outcome() {
        let s = Store::memory().unwrap();
        for (id, key) in [("a", "ka"), ("b", "kb"), ("c", "kc"), ("d", "kd"), ("e", "ke")] {
            s.create(&auto(id, key)).unwrap();
        }
        approve(&s, "a", false);
        finish(&s, "a", "succeeded");
        // a later review round that fails again keeps the first outcome
        finish(&s, "a", "running");
        finish(&s, "a", "failed");
        approve(&s, "b", true);
        finish(&s, "b", "cancelled");
        finish(&s, "c", "rejected");
        finish(&s, "d", "cancelled");
        approve(&s, "e", false);
        finish(&s, "e", "failed");
        assert_eq!(counts(&s), vec![2, 1, 2, 1, 1, 1]);
        // a non-automatic run leaves no trace
        s.create(&json!({"id": "plain", "status": "running", "proposal": {"approved": true}})).unwrap();
        finish(&s, "plain", "succeeded");
        assert_eq!(counts(&s), vec![2, 1, 2, 1, 1, 1]);
        assert_eq!(s.history("other").unwrap(), json!({"accepted":0,"edited":0,"rejected":0,"succeeded":0,"failed":0,"cancelled":0}));
        assert!(s.history("free text").is_err());
    }

    #[test]
    fn manual_feedback_is_idempotent_and_never_fabricated() {
        let s = Store::memory().unwrap();
        s.create(&auto("w", "kw")).unwrap();
        assert!(s.feedback("w", "succeeded").is_err());
        assert!(s.feedback("w", "accepted").is_err());
        assert!(s.feedback("w", "great").unwrap_err().contains("unknown"));
        assert!(s.feedback("missing", "accepted").is_err());
        s.create(&json!({"id": "plain", "status": "succeeded", "proposal": {"approved": true}})).unwrap();
        assert!(s.feedback("plain", "succeeded").unwrap_err().contains("not an automatic"));
        approve(&s, "w", false);
        let replay = s.feedback("w", "accepted").unwrap();
        assert_eq!((replay["recorded"].as_bool(), replay["replayed"].as_bool()), (Some(true), Some(true)));
        assert!(s.feedback("w", "edited").is_err());
        assert!(s.feedback("w", "rejected").is_err());
        let before = s.get("w").unwrap();
        assert!(s.feedback("w", "succeeded").is_err());
        assert_eq!(s.get("w").unwrap(), before);
        finish(&s, "w", "succeeded");
        assert!(s.feedback("w", "succeeded").unwrap()["replayed"].as_bool().unwrap());
        assert!(s.feedback("w", "failed").is_err());
        assert_eq!(counts(&s), vec![1, 0, 0, 1, 0, 0]);
        assert_eq!(s.events("w").unwrap().len(), 3);
    }

    #[test]
    fn manual_feedback_backfills_unrecorded_transitions_and_rejects_unlinked_runs() {
        let s = Store::memory().unwrap();
        s.create(&auto("w", "kw")).unwrap();
        finish(&s, "w", "cancelled");
        {
            // as if an older adash had cancelled the proposal without recording it
            let conn = s.lock();
            conn.execute("DELETE FROM suggestion_feedback", []).unwrap();
        }
        let got = s.feedback("w", "rejected").unwrap();
        assert_eq!((got["recorded"].as_bool(), got["replayed"].as_bool()), (Some(true), Some(false)));
        assert_eq!(counts(&s), vec![0, 0, 1, 0, 0, 0]);
        {
            let conn = s.lock();
            conn.execute("DELETE FROM suggestion_keys", []).unwrap();
        }
        assert!(s.feedback("w", "rejected").unwrap_err().contains("not linked"));
    }

    #[test]
    fn opt_out_records_nothing() {
        let s = Store::memory().unwrap();
        let mut r = auto("w", "kw");
        r["automatic"]["learn"] = json!(false);
        s.create(&r).unwrap();
        approve(&s, "w", false);
        finish(&s, "w", "succeeded");
        assert_eq!(counts(&s), vec![0; 6]);
        assert_eq!(s.feedback("w", "succeeded").unwrap()["recorded"], false);
        assert_eq!(counts(&s), vec![0; 6]);
        let doc = auto("x", "kx");
        assert!(learning(&doc, || Ok(true)));
        assert!(!learning(&doc, || Ok(false)));
        assert!(!learning(&doc, || Err("config.toml: bad [workflow.suggestion]".into())));
        assert!(!learning(&r, || Ok(true)));
    }

    #[test]
    fn feedback_store_holds_no_payload_and_history_is_bounded() {
        let s = Store::memory().unwrap();
        for n in 0..(HISTORY_RUNS + 5) {
            let id = format!("w{n:02}");
            s.create(&auto(&id, &format!("k{n}"))).unwrap();
            finish(&s, &id, "rejected");
        }
        assert_eq!(counts(&s)[2], HISTORY_RUNS);
        let conn = s.lock();
        let mut st = conn.prepare("SELECT run_id || kind || event || bucket FROM suggestion_feedback").unwrap();
        let text: Vec<String> = st.query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
        let text = text.join(" ");
        for private in ["private", "t_origin", "/work", "idle"] {
            assert!(!text.contains(private), "{private}");
        }
    }
}
