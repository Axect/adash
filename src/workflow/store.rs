//! Durable workflow storage: one SQLite file (`workflow.db` in the data dir) holding the
//! current JSON document of every run plus an append-only event log.
//!
//! Every change goes through [`Store::update`], which reads, mutates and writes a run inside
//! one `BEGIN IMMEDIATE` transaction, so concurrent writers (threads sharing a `Store`, or
//! separate processes opening the same file) serialize and never lose an update. A mutation
//! that errors or leaves the document unchanged writes nothing. The scheduler finds work
//! after a restart through [`Store::active`], which reads the indexed `active` column that
//! each write derives from the run status.

use crate::util::{now_ms, Res};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Mutex, MutexGuard};

mod feedback;
mod layout;

const SCHEMA_VERSION: i64 = 1;

const SCHEMA_V1: &str = "
CREATE TABLE runs (
    id TEXT PRIMARY KEY,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    revision INTEGER NOT NULL,
    status TEXT NOT NULL,
    active INTEGER NOT NULL,
    unfinished INTEGER NOT NULL,
    doc TEXT NOT NULL
);
CREATE INDEX runs_recent ON runs(created_at DESC, id DESC);
CREATE INDEX runs_active ON runs(active, created_at);
CREATE INDEX runs_unfinished ON runs(unfinished, created_at);
CREATE TABLE events (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    run_id TEXT NOT NULL REFERENCES runs(id) ON DELETE CASCADE,
    at INTEGER NOT NULL,
    revision INTEGER NOT NULL,
    event TEXT NOT NULL,
    from_status TEXT,
    to_status TEXT NOT NULL,
    steps TEXT NOT NULL
);
CREATE INDEX events_run ON events(run_id, seq);
";

/// Newest runs returned by [`Store::list`].
pub const LIST_LIMIT: usize = 100;
/// Newest events returned by [`Store::events`] for one run.
pub const EVENT_LIMIT: usize = 1000;

/// Final run statuses: nothing in flight can still hold resources.
const FINISHED: [&str; 6] = ["succeeded", "failed", "cancelled", "completed", "rejected", "changes_requested"];
/// Outcome strings longer than this are payload, not a verdict, and stay out of events.
const OUTCOME_MAX: usize = 48;

/// The scheduler advances this run (not finished, not paused).
fn is_active(status: &str) -> bool {
    status != "paused" && is_unfinished(status)
}

/// In-flight work may still exist (paused runs included).
fn is_unfinished(status: &str) -> bool {
    !FINISHED.contains(&status)
}

fn db_err(e: rusqlite::Error) -> String {
    format!("workflow.db: {e}")
}

pub struct Store {
    conn: Mutex<Connection>,
    layout: Mutex<layout::Index>,
}

impl Store {
    /// Open (creating and migrating) `workflow.db` in the user data directory.
    pub fn open() -> Res<Self> {
        Self::open_at(&crate::platform::data_dir().join("workflow.db"))
    }

    pub fn open_at(path: &Path) -> Res<Self> {
        if let Some(d) = path.parent() {
            std::fs::create_dir_all(d).map_err(|e| format!("mkdir {}: {e}", d.display()))?;
        }
        use std::os::unix::fs::OpenOptionsExt;
        // A run can contain private briefs, paths and reviews, not just status data.
        std::fs::OpenOptions::new().create(true).append(true).mode(0o600).open(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let mut conn = Connection::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
        conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL; PRAGMA foreign_keys=ON; PRAGMA busy_timeout=10000;").map_err(db_err)?;
        migrate(&mut conn)?;
        Ok(Store { conn: Mutex::new(conn), layout: Mutex::default() })
    }

    /// A private in-memory store for tests.
    #[cfg(test)]
    pub fn memory() -> Res<Self> {
        let mut conn = Connection::open_in_memory().map_err(db_err)?;
        conn.execute_batch("PRAGMA foreign_keys=ON;").map_err(db_err)?;
        migrate(&mut conn)?;
        Ok(Store { conn: Mutex::new(conn), layout: Mutex::default() })
    }

    /// A panic inside an update closure drops its transaction (rolled back), so the
    /// connection behind a poisoned lock is still consistent.
    fn lock(&self) -> MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Insert a new run. Fills `createdAt`/`updatedAt` when missing and sets `revision` to 1.
    /// Fails when the id exists or the document is malformed, and with
    /// `duplicate suggestion: <id>` when `automatic.key` is already reserved by run `<id>`.
    pub fn create(&self, run: &Value) -> Res<()> {
        let mut doc = run.clone();
        let id = run_id(&doc)?.to_string();
        let status = validate(&doc)?.to_string();
        let now = now_ms();
        let obj = doc.as_object_mut().ok_or("run must be an object")?;
        let created = match obj.get("createdAt").and_then(Value::as_i64) {
            Some(c) => c,
            None => {
                obj.insert("createdAt".into(), json!(now));
                now
            }
        };
        obj.insert("updatedAt".into(), json!(now.max(created)));
        obj.insert("revision".into(), json!(1));
        let key = feedback::identity(&doc)?;
        let steps = step_changes(None, &doc);
        let text = serde_json::to_string(&doc).map_err(|e| e.to_string())?;
        let mut conn = self.lock();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(db_err)?;
        // Reserved with the insert: a suggestion is proposed once, even across restarts.
        if let Some(key) = &key {
            feedback::reserve(&tx, key, &id, now)?;
        }
        let exists: bool = tx.query_row("SELECT 1 FROM runs WHERE id = ?1", [&id], |_| Ok(true)).optional().map_err(db_err)?.unwrap_or(false);
        if exists {
            return Err(format!("workflow run {id} already exists"));
        }
        tx.execute(
            "INSERT INTO runs(id, created_at, updated_at, revision, status, active, unfinished, doc) VALUES (?1, ?2, ?3, 1, ?4, ?5, ?6, ?7)",
            params![id, created, now.max(created), status, is_active(&status), is_unfinished(&status), text],
        )
        .map_err(db_err)?;
        insert_event(&tx, &id, now, 1, "created", None, &status, &steps)?;
        tx.commit().map_err(db_err)
    }

    pub fn get(&self, id: &str) -> Res<Value> {
        let conn = self.lock();
        let text: Option<String> = conn.query_row("SELECT doc FROM runs WHERE id = ?1", [id], |r| r.get(0)).optional().map_err(db_err)?;
        let text = text.ok_or_else(|| format!("workflow run {id} not found"))?;
        serde_json::from_str(&text).map_err(|e| format!("workflow run {id}: {e}"))
    }

    /// Only small indexed metadata goes into /api/state, not prompts or job results.
    pub fn board(&self) -> Res<Value> {
        let conn = self.lock();
        let version = self.sync_layout(&conn)?;
        let mut st = conn
            .prepare_cached(
                "SELECT id, status, revision,
            CASE WHEN status='approval' AND EXISTS (SELECT 1 FROM suggestion_keys WHERE run_id=runs.id)
            THEN json_extract(doc,'$.automatic.originHandle','$.automatic.originTurnAt','$.proposal.approved') END
            FROM runs WHERE active = 1 ORDER BY created_at, id",
            )
            .map_err(db_err)?;
        let mut chats = Vec::new();
        let mut rows = st.query([]).map_err(db_err)?;
        let (mut approvals, mut blocked) = (0, 0);
        let mut next = None;
        while let Some(row) = rows.next().map_err(db_err)? {
            let status: String = row.get(1).map_err(db_err)?;
            match status.as_str() {
                "approval" => {
                    approvals += 1;
                    if let Some(raw) = row.get::<_, Option<String>>(3).map_err(db_err)? {
                        let meta: Value = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
                        if meta[2] != true && meta[0].is_string() && meta[1].is_i64() {
                            chats.push(json!({"id":row.get::<_,String>(0).map_err(db_err)?,"revision":row.get::<_,i64>(2).map_err(db_err)?,"handle":meta[0],"turnAt":meta[1]}));
                        }
                    }
                }
                "blocked" => blocked += 1,
                _ => continue,
            }
            if next.is_none() || (status == "approval" && approvals == 1) {
                next = Some(row.get::<_, String>(0).map_err(db_err)?);
            }
        }
        Ok(json!({"version": version, "approvals": approvals, "blocked": blocked, "next": next, "chats": chats}))
    }

    /// Keep active work reachable even after a burst of newer completed runs.
    pub fn list(&self) -> Res<Vec<Value>> {
        let conn = self.lock();
        let mut st = conn
            .prepare_cached(
                "SELECT id, doc FROM runs WHERE active = 1 OR id IN
            (SELECT id FROM runs ORDER BY created_at DESC, id DESC LIMIT ?1) ORDER BY created_at DESC, id DESC",
            )
            .map_err(db_err)?;
        let rows = st.query_map([LIST_LIMIT as i64], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))).map_err(db_err)?;
        let mut out = Vec::new();
        for row in rows {
            let (id, text) = row.map_err(db_err)?;
            // The board needs relationships, not every brief, transcript and archived round.
            let mut run: Value = serde_json::from_str(&text).map_err(|e| format!("workflow run {id}: {e}"))?;
            if let Some(o) = run.as_object_mut() {
                o.remove("inputs");
                o.remove("proposal");
                // Continued runs carry another run's results and the user's question as data.
                o.remove("sourceInputs");
            }
            if let Some(auto) = run.get_mut("automatic").and_then(Value::as_object_mut) {
                auto.retain(|k, _| matches!(k.as_str(), "key" | "bucket" | "originHandle" | "metrics" | "reasons" | "learn" | "edited"));
            }
            if let Some(source) = run.get_mut("source").and_then(Value::as_object_mut) {
                source.remove("discussion");
            }
            if let Some(review) = run.get_mut("review").and_then(Value::as_object_mut) {
                review.retain(|k, _| matches!(k.as_str(), "round" | "file"));
            }
            for step in run.get_mut("steps").and_then(Value::as_array_mut).into_iter().flatten().filter_map(Value::as_object_mut) {
                step.retain(|k, _| matches!(k.as_str(), "id" | "type" | "needs" | "status" | "agent" | "handle" | "startedAt"));
            }
            out.push(run);
        }
        Ok(out)
    }

    /// Ids of every run the scheduler should advance (not terminal, not paused), oldest first.
    pub fn active(&self) -> Res<Vec<String>> {
        let conn = self.lock();
        let mut st = conn.prepare_cached("SELECT id FROM runs WHERE active = 1 ORDER BY created_at, id").map_err(db_err)?;
        let rows = st.query_map([], |r| r.get::<_, String>(0)).map_err(db_err)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(db_err)
    }

    /// Ids of every run whose work may still be in flight (active or paused), oldest first:
    /// their agents and resources stay reserved until the run finishes.
    pub fn unfinished(&self) -> Res<Vec<String>> {
        let conn = self.lock();
        let mut st = conn.prepare_cached("SELECT id FROM runs WHERE unfinished = 1 ORDER BY created_at, id").map_err(db_err)?;
        let rows = st.query_map([], |r| r.get::<_, String>(0)).map_err(db_err)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(db_err)
    }

    /// Atomically mutate run `id` and record `event`.
    ///
    /// `f` runs while the store lock and a write transaction are held: it must only compute on
    /// the document (no dispatch, network or file side effects). When `f` errors, or leaves the
    /// document unchanged, nothing is written. Otherwise `revision` is incremented, `updatedAt`
    /// is set and an event with the status transition and the changed step ids is appended.
    /// `f` cannot change `id`, `createdAt`, `revision` or `updatedAt`.
    pub fn update<T>(&self, id: &str, event: &str, f: impl FnOnce(&mut Value) -> Res<T>) -> Res<T> {
        if event.trim().is_empty() {
            return Err("workflow event name is empty".into());
        }
        let mut conn = self.lock();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(db_err)?;
        let row = load(&tx, id)?;
        let mut doc = row.doc.clone();
        let out = f(&mut doc)?;
        save(&tx, id, event, &row, doc)?;
        tx.commit().map_err(db_err)?;
        Ok(out)
    }

    /// [`Store::update`] for two different runs in one transaction: either both documents
    /// are written (each with its own revision and event) or neither is. An unchanged
    /// document writes nothing for that run.
    pub fn update_pair<T>(&self, first: (&str, &str), second: (&str, &str), f: impl FnOnce(&mut Value, &mut Value) -> Res<T>) -> Res<T> {
        if first.0 == second.0 {
            return Err("workflow pair update needs two different runs".into());
        }
        if first.1.trim().is_empty() || second.1.trim().is_empty() {
            return Err("workflow event name is empty".into());
        }
        let mut conn = self.lock();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(db_err)?;
        let (a, b) = (load(&tx, first.0)?, load(&tx, second.0)?);
        let (mut da, mut db) = (a.doc.clone(), b.doc.clone());
        let out = f(&mut da, &mut db)?;
        save(&tx, first.0, first.1, &a, da)?;
        save(&tx, second.0, second.1, &b, db)?;
        tx.commit().map_err(db_err)?;
        Ok(out)
    }

    /// Run `id` together with whether step `step` is unchanged since revision `since`:
    /// `since` is a revision the run reached and no later event touched that step.
    /// Both are read from one snapshot of the database.
    pub fn get_since(&self, id: &str, step: &str, since: i64) -> Res<(Value, bool)> {
        let mut conn = self.lock();
        let tx = conn.transaction().map_err(db_err)?;
        let row = load(&tx, id)?;
        if since < 1 || since > row.revision {
            return Ok((row.doc, false));
        }
        let mut st = tx.prepare_cached("SELECT steps FROM events WHERE run_id = ?1 AND revision > ?2").map_err(db_err)?;
        let rows = st.query_map(params![id, since], |r| r.get::<_, String>(0)).map_err(db_err)?;
        for text in rows {
            let changes: Value = serde_json::from_str(&text.map_err(db_err)?).map_err(|e| format!("workflow run {id} event: {e}"))?;
            if changes.as_array().into_iter().flatten().any(|c| c["id"] == step) {
                return Ok((row.doc, false));
            }
        }
        Ok((row.doc, true))
    }

    /// Event history of run `id`, oldest first (at most the newest [`EVENT_LIMIT`]):
    /// `{seq, runId, at, revision, event, from, to, steps:[{id, from?, to?, attempt?, outcome?, removed?}]}`.
    /// Only ids, statuses, attempts and short outcome words are recorded, never step payloads.
    pub fn events(&self, id: &str) -> Res<Vec<Value>> {
        let conn = self.lock();
        let exists: bool = conn.query_row("SELECT 1 FROM runs WHERE id = ?1", [id], |_| Ok(true)).optional().map_err(db_err)?.unwrap_or(false);
        if !exists {
            return Err(format!("workflow run {id} not found"));
        }
        let mut st = conn
            .prepare_cached(
                "SELECT seq, at, revision, event, from_status, to_status, steps FROM
                 (SELECT * FROM events WHERE run_id = ?1 ORDER BY seq DESC LIMIT ?2) ORDER BY seq",
            )
            .map_err(db_err)?;
        let rows = st
            .query_map(params![id, EVENT_LIMIT as i64], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, Option<String>>(4)?,
                    r.get::<_, String>(5)?,
                    r.get::<_, String>(6)?,
                ))
            })
            .map_err(db_err)?;
        let mut out = Vec::new();
        for row in rows {
            let (seq, at, revision, event, from, to, steps) = row.map_err(db_err)?;
            let steps: Value = serde_json::from_str(&steps).map_err(|e| format!("workflow event {seq}: {e}"))?;
            out.push(json!({"seq": seq, "runId": id, "at": at, "revision": revision, "event": event, "from": from, "to": to, "steps": steps}));
        }
        Ok(out)
    }
}

fn migrate(conn: &mut Connection) -> Res<()> {
    let v: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0)).map_err(db_err)?;
    if v > SCHEMA_VERSION {
        return Err(format!("workflow.db schema v{v} is newer than this adash (v{SCHEMA_VERSION})"));
    }
    if v < 1 {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(db_err)?;
        // another process may have migrated between the version read and the lock
        let v: i64 = tx.query_row("PRAGMA user_version", [], |r| r.get(0)).map_err(db_err)?;
        if v < 1 {
            tx.execute_batch(&format!("{SCHEMA_V1} PRAGMA user_version = 1;")).map_err(|e| format!("workflow.db migration v1: {e}"))?;
        }
        tx.commit().map_err(db_err)?;
    }
    // Additive tables only: an older adash with the same user_version still opens the file.
    conn.execute_batch(feedback::SCHEMA).map_err(|e| format!("workflow.db suggestion tables: {e}"))?;
    conn.execute_batch(layout::SCHEMA).map_err(db_err)?;
    Ok(())
}

struct Row {
    doc: Value,
    revision: i64,
    updated: i64,
    status: String,
}

fn load(tx: &rusqlite::Transaction, id: &str) -> Res<Row> {
    let row: Option<(String, i64, i64, String)> = tx
        .query_row("SELECT doc, revision, updated_at, status FROM runs WHERE id = ?1", [id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
        .optional()
        .map_err(db_err)?;
    let (text, revision, updated, status) = row.ok_or_else(|| format!("workflow run {id} not found"))?;
    let doc = serde_json::from_str(&text).map_err(|e| format!("workflow run {id}: {e}"))?;
    Ok(Row { doc, revision, updated, status })
}

/// Write `doc` over the loaded `row` with the next revision and an event, unless it is unchanged.
fn save(tx: &rusqlite::Transaction, id: &str, event: &str, row: &Row, mut doc: Value) -> Res<()> {
    let before = &row.doc;
    {
        let obj = doc.as_object_mut().ok_or("run must stay an object")?;
        for key in ["id", "createdAt", "revision", "updatedAt"] {
            restore(obj, before, key);
        }
        feedback::preserve(obj, before);
    }
    if doc == *before {
        return Ok(());
    }
    let status = validate(&doc)?.to_string();
    let now = now_ms().max(row.updated);
    let revision = row.revision + 1;
    let obj = doc.as_object_mut().ok_or("run must stay an object")?;
    obj.insert("revision".into(), json!(revision));
    obj.insert("updatedAt".into(), json!(now));
    let steps = step_changes(Some(before), &doc);
    let text = serde_json::to_string(&doc).map_err(|e| e.to_string())?;
    tx.execute(
        "UPDATE runs SET updated_at = ?2, revision = ?3, status = ?4, active = ?5, unfinished = ?6, doc = ?7 WHERE id = ?1",
        params![id, now, revision, status, is_active(&status), is_unfinished(&status), text],
    )
    .map_err(db_err)?;
    feedback::observe(tx, id, before, &doc, now)?;
    insert_event(tx, id, now, revision, event, Some(&row.status), &status, &steps)
}

fn restore(obj: &mut Map<String, Value>, before: &Value, key: &str) {
    match before.get(key) {
        Some(v) => {
            obj.insert(key.into(), v.clone());
        }
        None => {
            obj.remove(key);
        }
    }
}

fn run_id(doc: &Value) -> Res<&str> {
    match doc.get("id").and_then(Value::as_str) {
        Some(id) if !id.trim().is_empty() => Ok(id),
        _ => Err("workflow run needs a non-empty string id".into()),
    }
}

/// Check the fields the store relies on and return the run status.
fn validate(doc: &Value) -> Res<&str> {
    run_id(doc)?;
    let status = status_of(doc, "run")?;
    let steps = match doc.get("steps") {
        None => return Ok(status),
        Some(Value::Array(s)) => s,
        Some(_) => return Err("workflow run steps must be an array".into()),
    };
    let mut seen = std::collections::HashSet::new();
    for step in steps {
        let id = step.get("id").and_then(Value::as_str).filter(|s| !s.is_empty()).ok_or("workflow step needs a non-empty string id")?;
        if !seen.insert(id) {
            return Err(format!("duplicate workflow step id {id}"));
        }
        status_of(step, id)?;
    }
    Ok(status)
}

fn status_of<'a>(v: &'a Value, what: &str) -> Res<&'a str> {
    match v.get("status").and_then(Value::as_str) {
        Some(s) if !s.is_empty() && s.chars().all(|c| c.is_ascii_lowercase() || c == '_' || c == '-') => Ok(s),
        Some(s) => Err(format!("{what}: status {s:?} must be a lower-case word")),
        None => Err(format!("{what}: status must be a string")),
    }
}

fn steps_of(doc: &Value) -> Vec<&Value> {
    doc.get("steps").and_then(Value::as_array).map(|s| s.iter().collect()).unwrap_or_default()
}

fn step_id(step: &Value) -> &str {
    step.get("id").and_then(Value::as_str).unwrap_or("")
}

/// Changed steps between two documents: ids with their status transition and attempt.
fn step_changes(before: Option<&Value>, after: &Value) -> Vec<Value> {
    let old: HashMap<&str, &Value> = before.map(steps_of).unwrap_or_default().into_iter().map(|s| (step_id(s), s)).collect();
    let mut out = Vec::new();
    for step in steps_of(after) {
        let id = step_id(step);
        let prev = old.get(id).copied();
        if prev == Some(step) {
            continue;
        }
        let mut c = Map::new();
        c.insert("id".into(), json!(id));
        let from = prev.and_then(|p| p.get("status")).cloned().unwrap_or(Value::Null);
        let to = step.get("status").cloned().unwrap_or(Value::Null);
        if from != to {
            c.insert("from".into(), from);
            c.insert("to".into(), to);
        }
        if let Some(a) = step.get("attempt").filter(|a| prev.and_then(|p| p.get("attempt")) != Some(*a)) {
            c.insert("attempt".into(), a.clone());
        }
        let outcome = step.get("outcome").filter(|o| prev.and_then(|p| p.get("outcome")) != Some(*o));
        if let Some(o) = outcome.and_then(Value::as_str).filter(|o| !o.is_empty() && o.len() <= OUTCOME_MAX) {
            c.insert("outcome".into(), json!(o));
        }
        out.push(Value::Object(c));
    }
    let new: std::collections::HashSet<&str> = steps_of(after).into_iter().map(step_id).collect();
    for step in before.map(steps_of).unwrap_or_default() {
        if !new.contains(step_id(step)) {
            out.push(json!({"id": step_id(step), "from": step.get("status"), "removed": true}));
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn insert_event(tx: &rusqlite::Transaction, id: &str, at: i64, revision: i64, event: &str, from: Option<&str>, to: &str, steps: &[Value]) -> Res<()> {
    let steps = serde_json::to_string(steps).map_err(|e| e.to_string())?;
    tx.execute(
        "INSERT INTO events(run_id, at, revision, event, from_status, to_status, steps) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![id, at, revision, event, from, to, steps],
    )
    .map_err(db_err)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::Arc;

    fn db(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("adash-wf-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d.join("workflow.db")
    }

    fn run(id: &str, status: &str) -> Value {
        json!({"id": id, "status": status, "steps": [
            {"id": "draft", "status": "pending", "attempt": 0, "prompt": "secret payload"},
            {"id": "review", "status": "pending", "attempt": 0}
        ]})
    }

    fn step_mut<'a>(v: &'a mut Value, id: &str) -> &'a mut Value {
        v["steps"].as_array_mut().unwrap().iter_mut().find(|s| s["id"] == id).unwrap()
    }

    #[test]
    fn update_records_transitions_without_payload() {
        let s = Store::open_at(&db("events")).unwrap();
        s.create(&run("r1", "running")).unwrap();
        let got = s.get("r1").unwrap();
        assert_eq!(got["revision"], 1);
        assert!(got["createdAt"].as_i64().unwrap() > 0);
        s.update("r1", "step.start", |v| {
            let st = step_mut(v, "draft");
            st["status"] = json!("running");
            st["attempt"] = json!(1);
            st["output"] = json!("long secret answer");
            Ok(())
        })
        .unwrap();
        s.update("r1", "step.done", |v| {
            let st = step_mut(v, "draft");
            st["status"] = json!("succeeded");
            st["outcome"] = json!("accept");
            step_mut(v, "review")["outcome"] = json!("secret ".repeat(20));
            Ok(())
        })
        .unwrap();
        s.update("r1", "pause", |v| {
            v["status"] = json!("paused");
            Ok(())
        })
        .unwrap();
        let ev = s.events("r1").unwrap();
        assert_eq!(ev.len(), 4);
        assert_eq!(ev[0]["event"], "created");
        assert_eq!(ev[1]["steps"], json!([{"id": "draft", "from": "pending", "to": "running", "attempt": 1}]));
        assert_eq!(ev[2]["steps"], json!([{"id": "draft", "from": "running", "to": "succeeded", "outcome": "accept"}, {"id": "review"}]));
        assert_eq!((ev[3]["from"].as_str(), ev[3]["to"].as_str()), (Some("running"), Some("paused")));
        assert_eq!(ev[3]["steps"], json!([]));
        let text = serde_json::to_string(&ev).unwrap();
        assert!(!text.contains("secret"));
        assert_eq!(s.get("r1").unwrap()["revision"], 4);
    }

    #[test]
    fn unchanged_or_failed_update_writes_nothing() {
        let s = Store::open_at(&db("noop")).unwrap();
        s.create(&run("r1", "running")).unwrap();
        let before = s.get("r1").unwrap();
        // touching only store-owned fields is not a change
        assert_eq!(
            s.update("r1", "noop", |v| {
                v["revision"] = json!(99);
                v["id"] = json!("other");
                Ok(7)
            })
            .unwrap(),
            7
        );
        let err = s.update("r1", "boom", |v| {
            v["status"] = json!("failed");
            Err::<(), _>("dispatch plan invalid".into())
        });
        assert_eq!(err.unwrap_err(), "dispatch plan invalid");
        assert!(s
            .update("r1", "bad", |v| {
                v["status"] = json!("Running");
                Ok(())
            })
            .is_err());
        assert!(s
            .update("r1", "dup", |v| {
                v["steps"][1]["id"] = json!("draft");
                Ok(())
            })
            .is_err());
        assert_eq!(s.get("r1").unwrap(), before);
        assert_eq!(s.events("r1").unwrap().len(), 1);
        assert!(s.update("missing", "x", |_| Ok(())).is_err());
        assert!(s.create(&run("r1", "running")).is_err());
    }

    #[test]
    fn panic_in_update_rolls_back_and_store_stays_usable() {
        let s = Arc::new(Store::open_at(&db("panic")).unwrap());
        s.create(&run("r1", "running")).unwrap();
        let s2 = s.clone();
        let joined = std::thread::spawn(move || {
            s2.update("r1", "panic", |v: &mut Value| -> Res<()> {
                v["status"] = json!("failed");
                panic!("closure bug")
            })
        })
        .join();
        assert!(joined.is_err());
        assert_eq!(s.get("r1").unwrap()["status"], "running");
        s.update("r1", "ok", |v| {
            v["status"] = json!("succeeded");
            Ok(())
        })
        .unwrap();
        assert_eq!(s.get("r1").unwrap()["revision"], 2);
    }

    #[test]
    fn concurrent_updates_do_not_lose_writes() {
        let path = db("concurrent");
        let a = Arc::new(Store::open_at(&path).unwrap());
        // a second connection to the same file stands in for another process
        let b = Arc::new(Store::open_at(&path).unwrap());
        a.create(&json!({"id": "r1", "status": "running", "count": 0, "steps": []})).unwrap();
        let mut threads = Vec::new();
        for i in 0..8 {
            let s = if i % 2 == 0 { a.clone() } else { b.clone() };
            threads.push(std::thread::spawn(move || {
                for _ in 0..25 {
                    s.update("r1", "tick", |v| {
                        v["count"] = json!(v["count"].as_i64().unwrap() + 1);
                        Ok(())
                    })
                    .unwrap();
                }
            }));
        }
        for t in threads {
            t.join().unwrap();
        }
        let got = b.get("r1").unwrap();
        assert_eq!(got["count"], 200);
        assert_eq!(got["revision"], 201);
        let ev = a.events("r1").unwrap();
        assert_eq!(ev.len(), 201);
        let revs: Vec<i64> = ev.iter().map(|e| e["revision"].as_i64().unwrap()).collect();
        assert_eq!(revs, (1..=201).collect::<Vec<_>>());
    }

    #[test]
    fn active_survives_restart() {
        let path = db("restart");
        {
            let s = Store::open_at(&path).unwrap();
            for (id, st) in [("a", "running"), ("b", "paused"), ("c", "succeeded"), ("d", "waiting"), ("e", "pending"), ("f", "changes_requested")] {
                s.create(&run(id, st)).unwrap();
            }
            s.update("e", "cancel", |v| {
                v["status"] = json!("cancelled");
                Ok(())
            })
            .unwrap();
        }
        let s = Store::open_at(&path).unwrap();
        assert_eq!(s.active().unwrap(), vec!["a".to_string(), "d".to_string()]);
        assert_eq!(s.unfinished().unwrap(), vec!["a", "b", "d"]);
        s.update("b", "resume", |v| {
            v["status"] = json!("running");
            Ok(())
        })
        .unwrap();
        let mut act = s.active().unwrap();
        act.sort();
        assert_eq!(act, vec!["a", "b", "d"]);
        assert_eq!(s.get("e").unwrap()["revision"], 2);
    }

    #[test]
    fn memory_store_is_private() {
        let a = Store::memory().unwrap();
        let b = Store::memory().unwrap();
        a.create(&run("r1", "pending")).unwrap();
        assert_eq!(a.get("r1").unwrap()["revision"], 1);
        assert!(b.get("r1").is_err());
        assert_eq!(a.unfinished().unwrap(), vec!["r1"]);
    }

    #[test]
    fn board_tracks_pending_runs_even_outside_recent_history() {
        let db = Store::memory().unwrap();
        db.create(&run("blocked", "blocked")).unwrap();
        db.create(&run("gate", "approval")).unwrap();
        for n in 0..LIST_LIMIT {
            let mut r = run(&format!("closed-{n}"), "succeeded");
            r["createdAt"] = json!(now_ms() + 1000);
            db.create(&r).unwrap();
        }
        let board = db.board().unwrap();
        assert_eq!(board["next"], "gate");
        assert_eq!(board["blocked"], 1);
        assert_eq!(board["approvals"], 1);
        assert!(db.list().unwrap().iter().any(|r| r["id"] == "gate"));
        db.update("gate", "approve", |r| {
            r["status"] = json!("succeeded");
            Ok(())
        })
        .unwrap();
        let after = db.board().unwrap();
        assert_eq!(after["next"], "blocked");
        assert_eq!(after["version"].as_i64().unwrap(), board["version"].as_i64().unwrap() + 1);
        db.update("blocked", "pause", |r| {
            r["status"] = json!("paused");
            Ok(())
        })
        .unwrap();
        assert_eq!(db.board().unwrap()["next"], Value::Null);
    }

    #[test]
    fn pair_update_is_atomic_and_since_tracks_step_changes() {
        let s = Store::memory().unwrap();
        s.create(&run("a", "paused")).unwrap();
        s.create(&run("b", "approval")).unwrap();
        let err = s.update_pair(("a", "superseded"), ("b", "plan_approved"), |a, b| {
            a["status"] = json!("cancelled");
            b["status"] = json!("Bad");
            Ok(())
        });
        assert!(err.is_err());
        assert_eq!(s.get("a").unwrap()["revision"], 1);
        s.update_pair(("a", "superseded"), ("b", "noop"), |a, _| {
            a["status"] = json!("cancelled");
            Ok(())
        })
        .unwrap();
        assert_eq!((s.get("a").unwrap()["revision"].as_i64(), s.get("b").unwrap()["revision"].as_i64()), (Some(2), Some(1)));
        assert_eq!(s.events("a").unwrap().last().unwrap()["event"], "superseded");
        assert!(s.update_pair(("a", "x"), ("a", "y"), |_, _| Ok(())).is_err());
        s.update("b", "note", |v| {
            v["note"] = json!(1);
            Ok(())
        })
        .unwrap();
        assert!(s.get_since("b", "draft", 1).unwrap().1);
        s.update("b", "draft", |v| {
            step_mut(v, "draft")["status"] = json!("succeeded");
            Ok(())
        })
        .unwrap();
        assert!(!s.get_since("b", "draft", 2).unwrap().1);
        assert!(s.get_since("b", "draft", 3).unwrap().1);
        assert!(s.get_since("b", "review", 1).unwrap().1);
        assert!(!s.get_since("b", "review", 4).unwrap().1);
        assert!(!s.get_since("b", "review", 0).unwrap().1);
    }

    #[test]
    fn list_hides_continuation_payloads() {
        let s = Store::memory().unwrap();
        let mut r = run("c", "running");
        r["source"] = json!({"run":"a","step":"draft","revision":2,"mode":"branch","discussion":"private question"});
        r["sourceInputs"] = json!([{"id":"draft","status":"succeeded","result":{"answer":"private"}}]);
        s.create(&r).unwrap();
        let listed = &s.list().unwrap()[0];
        assert!(listed.get("sourceInputs").is_none());
        assert_eq!(listed["source"], json!({"run":"a","step":"draft","revision":2,"mode":"branch"}));
        assert!(!serde_json::to_string(listed).unwrap().contains("private"));
    }

    #[test]
    fn list_keeps_suggestion_identity_and_hides_its_evidence() {
        let s = Store::memory().unwrap();
        let mut r = run("w", "approval");
        r["automatic"] = json!({"key": "k1", "bucket": "review:small", "originHandle": "t_origin", "metrics": {"score": 3}, "reasons": ["idle"], "evidence": "private session text"});
        s.create(&r).unwrap();
        let listed = &s.list().unwrap()[0];
        assert_eq!(
            listed["automatic"],
            json!({"key": "k1", "bucket": "review:small", "originHandle": "t_origin", "metrics": {"score": 3}, "reasons": ["idle"]})
        );
        assert_eq!(s.get("w").unwrap()["automatic"]["evidence"], "private session text");
    }

    #[test]
    fn list_and_events_are_bounded() {
        let s = Store::open_at(&db("bounded")).unwrap();
        for i in 0..(LIST_LIMIT + 20) {
            let mut r = run(&format!("r{i:03}"), "succeeded");
            r["createdAt"] = json!(1_000 + i as i64);
            s.create(&r).unwrap();
        }
        let l = s.list().unwrap();
        assert_eq!(l.len(), LIST_LIMIT);
        assert_eq!(l[0]["id"], format!("r{:03}", LIST_LIMIT + 19));
        assert_eq!(l[LIST_LIMIT - 1]["id"], "r020");
        assert!(s.active().unwrap().is_empty());
        for n in 0..(EVENT_LIMIT + 5) {
            s.update("r000", "tick", |v| {
                v["n"] = json!(n);
                Ok(())
            })
            .unwrap();
        }
        let ev = s.events("r000").unwrap();
        assert_eq!(ev.len(), EVENT_LIMIT);
        assert_eq!(ev.last().unwrap()["revision"], (EVENT_LIMIT + 6) as i64);
        assert!(s.events("nope").is_err());
    }
}
