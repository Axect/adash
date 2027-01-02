//! Workflow presentation is independent of run execution. Changing a group must not
//! touch results, invalidate an approval, reset the idle clock, or wake a worker.
use super::{db_err, is_unfinished, Store};
use crate::collect::Snapshot;
use crate::util::{now_ms, LockExt, Res};
use crate::workflow::{steps, text};
use rusqlite::{params, Connection, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

#[cfg(test)]
mod tests;

pub(super) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS workflow_layout (
    run_id TEXT PRIMARY KEY REFERENCES runs(id) ON DELETE CASCADE,
    version INTEGER NOT NULL,
    prefs TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS workflow_layout_version ON workflow_layout(version);
";
const DAY: i64 = 86_400_000;

#[derive(Default, Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Prefs {
    grouped: BTreeSet<String>,
    promoted: BTreeSet<String>,
    archive: Option<bool>,
    recovery_id: Option<String>,
    original_id: Option<String>,
}

struct Member {
    name: String,
    project: String,
    harness: String,
    model: String,
    step: String,
    owned: bool,
    attempt: String,
    retained_handle: Option<String>,
}

// Temporary board membership is not ownership. It includes borrowed workers
// before dispatch and planned profile slots before they have a session.
struct Slot {
    identity: String,
    handle: String,
    name: String,
    step: String,
    status: String,
    harness: String,
    model: String,
    effort: String,
}

impl Slot {
    fn roster(doc: &Value) -> Vec<Self> {
        if !is_unfinished(text(doc, "status")) || (doc["proposal"].is_object() && doc["proposal"]["approved"] != true) {
            return vec![];
        }
        let mut slots: Vec<Self> = vec![];
        let mut positions = HashMap::new();
        let rank = |status: &str| match status {
            "running" | "dispatching" | "blocked" | "uncertain" => 0,
            "ready" => 1,
            "waiting" => 2,
            _ => 3,
        };
        for s in steps(doc).iter().filter(|s| matches!(text(s, "type"), "agent" | "observe")) {
            let identity = text(s, "identity");
            let handle = text(s, "handle");
            let profile = &s["profile"];
            let bound = !identity.is_empty() && !handle.is_empty() && identity != handle;
            if !bound && (!profile.is_object() || rank(text(s, "status")) == 3) {
                continue;
            }
            let field = |key| s.get(key).and_then(Value::as_str).filter(|v| !v.is_empty()).unwrap_or_else(|| text(profile, key));
            let slot = Self {
                identity: if bound { identity.into() } else { String::new() },
                handle: handle.into(),
                name: [text(s, "agentName"), text(profile, "name"), text(s, "agent"), text(s, "id")]
                    .into_iter()
                    .find(|x| !x.is_empty())
                    .unwrap_or_default()
                    .into(),
                step: text(s, "id").into(),
                status: text(s, "status").into(),
                harness: field("harness").into(),
                model: field("model").into(),
                effort: field("effort").into(),
            };
            if bound {
                let idx = *positions.entry(identity).or_insert(slots.len());
                if idx < slots.len() {
                    if rank(&slot.status) < rank(&slots[idx].status) {
                        slots[idx] = slot;
                    }
                    continue;
                }
            }
            slots.push(slot);
        }
        slots
    }
}

struct Run {
    name: String,
    cwd: String,
    status: String,
    created: i64,
    updated: i64,
    revision: i64,
    done: usize,
    total: usize,
    members: BTreeMap<String, Member>,
    roster: Vec<Slot>,
    prefs: Prefs,
    version: i64,
}

impl Run {
    fn from_doc(doc: &Value, prefs: Prefs, version: i64) -> Self {
        let mut r = Self {
            name: text(doc, "name").into(),
            cwd: text(doc, "cwd").into(),
            status: text(doc, "status").into(),
            created: doc["createdAt"].as_i64().unwrap_or_default(),
            updated: doc["updatedAt"].as_i64().unwrap_or_default(),
            revision: doc["revision"].as_i64().unwrap_or_default(),
            done: steps(doc).iter().filter(|s| s["status"] == "succeeded").count(),
            total: steps(doc).len(),
            members: BTreeMap::new(),
            roster: Slot::roster(doc),
            prefs,
            version,
        };
        // Keep the team together between runs, including reviewers still waiting
        // at cancellation. A proposal or an abandoned pre-dispatch gate has no team.
        let retain = !is_unfinished(&r.status)
            && (!doc["proposal"].is_object() || doc["proposal"]["approved"] == true)
            && steps(doc).iter().any(|s| s["type"] == "agent" && !text(s, "attempt").is_empty());
        // Previous rounds and retired attempts can own distinct terminals. Never
        // associate one with a replacement by name, model, or a stale pane handle.
        for round in doc["review"]["history"].as_array().into_iter().flatten().chain(std::iter::once(doc)) {
            for s in steps(round).iter().filter(|s| matches!(text(s, "type"), "agent" | "observe")) {
                for attempt in s["history"].as_array().into_iter().flatten().chain(std::iter::once(s)) {
                    let identity = text(attempt, "identity");
                    if identity.is_empty() || text(attempt, "handle").is_empty() || identity == text(attempt, "handle") {
                        continue;
                    }
                    let o = &attempt["observation"];
                    let trusted = o["axes"]["binding"] == "trusted" && o["identity"] == identity && o["handle"] == attempt["handle"];
                    let obs = if trusted { o } else { &Value::Null };
                    let p = &s["profile"];
                    let field = |key, other| [text(obs, key), text(s, other), text(p, key)].into_iter().find(|s| !s.is_empty()).unwrap_or_default().to_owned();
                    let owned = p.is_object() && attempt["dedicated"] == true && attempt["confirmed"] == true && !text(attempt, "attempt").is_empty();
                    let mut member = Member {
                        name: field("name", "agentName"),
                        project: text(obs, "project").into(),
                        harness: field("harness", "harness"),
                        model: field("model", "model"),
                        step: text(s, "id").into(),
                        owned,
                        attempt: text(attempt, "attempt").into(),
                        retained_handle: None,
                    };
                    if let Some(prev) = r.members.get(identity) {
                        member.owned |= prev.owned;
                        if member.project.is_empty() {
                            member.project.clone_from(&prev.project);
                        }
                    }
                    r.members.insert(identity.into(), member);
                }
            }
        }
        if retain {
            for s in steps(doc).iter().filter(|s| s["type"] == "agent") {
                if let Some(m) = r.members.get_mut(text(s, "identity")) {
                    let handle = text(s, "handle");
                    if !handle.is_empty() && handle != text(s, "identity") {
                        m.retained_handle = Some(handle.into());
                    }
                }
            }
        }
        r
    }

    fn archived(&self, now: i64) -> bool {
        !is_unfinished(&self.status) && self.prefs.archive.unwrap_or_else(|| self.status == "succeeded" && now.saturating_sub(self.updated) >= DAY)
    }
}

/// Only parse runs changed since the previous event cursor. Do not keep
/// full run documents, briefs or result payloads in the board's long-lived cache.
#[derive(Default)]
pub(super) struct Index {
    events: i64,
    layout: i64,
    runs: BTreeMap<String, Run>,
    assignment: HashMap<String, String>,
    // Display fallback only. Never used by worker_sleep or worker_prompt.
    retained: HashMap<String, String>,
    in_use: HashSet<String>,
    active: Vec<String>,
    promoted: HashSet<String>,
    sleep: HashMap<String, i64>,
}

impl Index {
    fn refresh(&mut self, conn: &Connection) -> Res<i64> {
        let (events, layout): (i64, i64) = conn
            .query_row("SELECT IFNULL((SELECT MAX(seq) FROM events),0), IFNULL((SELECT MAX(version) FROM workflow_layout),0)", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .map_err(db_err)?;
        if events == self.events && layout == self.layout {
            return Ok(events + layout);
        }
        let mut stmt = conn.prepare_cached("SELECT r.id,r.doc,COALESCE(l.version,0),COALESCE(l.prefs,'{}') FROM runs r LEFT JOIN workflow_layout l ON l.run_id=r.id WHERE r.id IN (SELECT run_id FROM events WHERE seq>?1 UNION SELECT run_id FROM workflow_layout WHERE version>?2)").map_err(db_err)?;
        let mut rows = stmt.query(params![self.events, self.layout]).map_err(db_err)?;
        while let Some(row) = rows.next().map_err(db_err)? {
            let id: String = row.get(0).map_err(db_err)?;
            let doc: Value = serde_json::from_str(row.get_ref(1).map_err(db_err)?.as_str().map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
            let prefs: Prefs = serde_json::from_str(row.get_ref(3).map_err(db_err)?.as_str().map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
            self.runs.insert(id, Run::from_doc(&doc, prefs, row.get(2).map_err(db_err)?));
        }
        self.events = events;
        self.layout = layout;
        self.reindex();
        Ok(events + layout)
    }

    fn reindex(&mut self) {
        self.assignment.clear();
        self.retained.clear();
        self.in_use.clear();
        self.active.clear();
        self.promoted.clear();
        self.sleep.clear();
        let mut seen = HashSet::new();
        for (id, r) in &self.runs {
            if !r.roster.is_empty() {
                self.active.push(id.clone());
                self.in_use.extend(r.roster.iter().filter(|s| !s.identity.is_empty()).map(|s| s.identity.clone()));
            }
            self.promoted.extend(r.prefs.promoted.iter().cloned());
            for (identity, m) in &r.members {
                // A second workflow borrowing this session invalidates early sleep.
                let shared = !seen.insert(identity);
                if shared && self.sleep.get(identity).is_some_and(|at| *at > 0) {
                    self.sleep.remove(identity);
                }
                let grouped = !r.prefs.promoted.contains(identity) && (m.owned || r.prefs.grouped.contains(identity));
                if grouped {
                    self.assignment.insert(identity.clone(), id.clone());
                }
                if m.retained_handle.is_some() && self.retained.get(identity).is_none_or(|old| self.runs[old].created <= r.created) {
                    self.retained.insert(identity.clone(), id.clone());
                }
                if is_unfinished(&r.status) || (grouped && m.owned && r.status != "succeeded") {
                    self.sleep.insert(identity.clone(), 0);
                } else if grouped && m.owned && !shared {
                    self.sleep.insert(identity.clone(), r.updated);
                }
            }
        }
    }

    fn retained_run(&self, a: &crate::collect::Agent) -> Option<&String> {
        let id = self.retained.get(&a.identity)?;
        let r = &self.runs[id];
        if !a.mapping_exact
            || a.hidden
            || self.in_use.contains(&a.identity)
            || self.promoted.contains(&a.identity)
            || a.handle != r.members[&a.identity].retained_handle
        {
            return None;
        }
        // A normal conversation after completion takes the row back. Job prompts
        // can arrive late when a worker was already busy at cancellation.
        if a.last_human_at.is_some_and(|at| at > r.updated) && crate::runtime::job_marker(&a.prompt).is_empty() {
            return None;
        }
        Some(id)
    }

    fn info(&self, id: &str, r: &Run, now: i64) -> Value {
        let recovery = r.prefs.recovery_id.as_ref().and_then(|k| self.runs.get(k));
        json!({"id":id,"name":r.name,"status":r.status,"revision":r.revision,"layoutRevision":r.version,
            "updatedAt":r.updated,"done":r.done,"total":r.total,"archived":r.archived(now),"manualArchive":r.prefs.archive,
            "needsAttention":matches!(r.status.as_str(),"approval"|"blocked"|"failed"|"changes_requested"),
            "recoveryId":r.prefs.recovery_id,"recoveryName":recovery.map(|x|&x.name),"recoveryStatus":recovery.map(|x|&x.status),
            "originalId":r.prefs.original_id})
    }
}

// Only exact, unique local sessions or their saved sleepers may be organized.
struct Sessions<'a> {
    live: HashMap<&'a str, &'a crate::collect::Agent>,
    ambiguous: HashSet<&'a str>,
}
impl<'a> Sessions<'a> {
    fn new(snap: &'a Snapshot) -> Self {
        let mut live = HashMap::new();
        let mut ambiguous = HashSet::new();
        for a in &snap.agents {
            if live.insert(a.identity.as_str(), a).is_some() || !a.mapping_exact || a.hidden {
                ambiguous.insert(a.identity.as_str());
            }
        }
        Self { live, ambiguous }
    }
    fn available(&self, identity: &str, sleep: &crate::sleep::Store) -> bool {
        !self.ambiguous.contains(identity) && (self.live.contains_key(identity) || sleep.asleep.contains_key(identity))
    }
}

impl Store {
    pub(super) fn sync_layout(&self, conn: &Connection) -> Res<i64> {
        self.layout.plock().refresh(conn)
    }

    pub(in crate::workflow) fn worker_sleep(&self, identity: &str) -> Option<i64> {
        self.layout.plock().sleep.get(identity).copied()
    }

    pub(in crate::workflow) fn worker_prompt(&self, identity: &str, prompt: &str) -> bool {
        let index = self.layout.plock();
        let Some(m) = index.assignment.get(identity).and_then(|id| index.runs.get(id)).and_then(|r| r.members.get(identity)) else { return false };
        m.owned && !m.attempt.is_empty() && crate::runtime::job_marker(prompt) == format!("[adash job {}]", m.attempt)
    }

    pub(in crate::workflow) fn add_groups(&self, board: &mut Value, snap: &Snapshot, sleep: &Value, meta: &crate::meta::Meta) {
        let index = self.layout.plock();
        if index.active.is_empty() && index.assignment.is_empty() && index.retained.is_empty() && index.promoted.is_empty() {
            board["groups"] = json!([]);
            board["promoted"] = json!([]);
            return;
        }
        let now = now_ms();
        let pinned = sleep["pinned"].as_array().into_iter().flatten().filter_map(Value::as_str).collect::<HashSet<_>>();
        let mut by_run: BTreeMap<&str, Vec<Value>> = BTreeMap::new();
        let mut promoted = Vec::new();
        let sessions = Sessions::new(snap);
        let mut include = |identity: &str, name: &str, project: &str| {
            if pinned.contains(identity) || sessions.ambiguous.contains(identity) {
                return;
            }
            let assigned = index.assignment.get(identity);
            let Some(id) = assigned.or_else(|| index.retained_run(sessions.live.get(identity)?)) else {
                if index.promoted.contains(identity) {
                    promoted.push(json!(identity));
                }
                return;
            };
            if !index.runs[id].roster.is_empty() {
                return;
            }
            let m = &index.runs[id].members[identity];
            by_run
                .entry(id)
                .or_default()
                .push(json!({"identity":identity,"name":name,"project":project,"step":m.step,"owned":m.owned,"retained":assigned.is_none()}));
        };
        for a in &snap.agents {
            include(&a.identity, &a.name, &a.project);
        }
        for a in sleep["asleep"].as_array().into_iter().flatten() {
            let identity = text(a, "identity");
            if !sessions.live.contains_key(identity) {
                include(identity, text(a, "name"), text(a, "project"));
            }
        }
        let mut groups = Vec::with_capacity(by_run.len() + index.active.len());
        for id in &index.active {
            let r = &index.runs[id];
            let default_project = meta.project_for_path(&r.cwd).unwrap_or_else(|| crate::collect::project_name("", &r.cwd));
            let mut members = Vec::with_capacity(r.roster.len());
            for slot in &r.roster {
                let identity = slot.identity.as_str();
                if r.prefs.promoted.contains(identity) || sessions.ambiguous.contains(identity) {
                    continue;
                }
                let live = sessions.live.get(identity).filter(|a| !identity.is_empty() && a.handle.as_deref() == Some(slot.handle.as_str()));
                let project = live.map_or(default_project.as_str(), |a| a.project.as_str());
                if project.is_empty() || meta.projects.get(project).is_some_and(|p| p.is_hidden(now) || p.archived) {
                    continue;
                }
                let mut member = json!({"project":project,"step":slot.step,"status":slot.status,"name":live.map_or(slot.name.as_str(),|a|a.name.as_str()),
                    "owned":r.members.get(identity).is_some_and(|m|m.owned)});
                if live.is_some() && !pinned.contains(identity) {
                    member["identity"] = json!(identity);
                } else {
                    member["reference"] = json!(if live.is_some() {
                        "pinned"
                    } else if identity.is_empty() {
                        "planned"
                    } else {
                        "offline"
                    });
                    member["harness"] = json!(slot.harness);
                    member["model"] = json!(slot.model);
                    member["effort"] = json!(slot.effort);
                }
                members.push(member);
            }
            if !members.is_empty() {
                let mut g = index.info(id, r, now);
                g["active"] = json!(true);
                g["createdAt"] = json!(r.created);
                g["members"] = Value::Array(members);
                groups.push(g);
            }
        }
        for (id, members) in by_run {
            let mut g = index.info(id, &index.runs[id], now);
            g["members"] = Value::Array(members);
            groups.push(g);
        }
        board["groups"] = Value::Array(groups);
        board["promoted"] = Value::Array(promoted);
    }

    pub(in crate::workflow) fn decorate(&self, runs: &mut [Value]) {
        let index = self.layout.plock();
        let now = now_ms();
        for doc in runs {
            let id = text(doc, "id");
            if let Some(r) = index.runs.get(id).filter(|r| r.version > 0 || r.members.values().any(|m| m.owned)) {
                doc["organization"] = index.info(id, r, now);
            }
        }
    }

    pub(in crate::workflow) fn organizations(&self, id: Option<&str>, project: Option<&str>, snap: &Snapshot, sleep: &crate::sleep::Store) -> Res<Value> {
        let sessions = Sessions::new(snap);
        let index = self.layout.plock();
        let now = now_ms();
        let mut runs = Vec::new();
        for (key, r) in &index.runs {
            if id.is_some_and(|i| key != i) {
                continue;
            }
            let mut candidates = Vec::new();
            for (identity, m) in &r.members {
                let a = sessions.live.get(identity.as_str());
                let z = sleep.asleep.get(identity);
                let label = a.map(|x| x.project.as_str()).or_else(|| z.map(|x| text(x, "project"))).unwrap_or(&m.project);
                if project.is_some_and(|p| !p.is_empty() && p != label) {
                    continue;
                }
                let manual = index.assignment.get(identity);
                let available = sessions.available(identity, sleep);
                let assigned = manual.or_else(|| if available && !sleep.pinned.contains(identity) { index.retained_run(a?) } else { None });
                let name = a.map(|x| x.name.as_str()).or_else(|| z.map(|x| text(x, "name"))).unwrap_or(&m.name);
                candidates.push(json!({"identity":identity,"name":name,"step":m.step,"project":label,"harness":m.harness,"model":m.model,
                    "owned":m.owned,"grouped":assigned==Some(key),"retained":manual.is_none() && assigned==Some(key),
                    "promoted":r.prefs.promoted.contains(identity),"pinned":sleep.pinned.contains(identity),
                    "otherRun":manual.filter(|v|*v!=key),"available":available}));
            }
            if id.is_none() && candidates.is_empty() {
                continue;
            }
            let mut info = index.info(key, r, now);
            info["candidates"] = Value::Array(candidates);
            if id.is_some() {
                return Ok(info);
            }
            runs.push(info);
        }
        if id.is_some() {
            return Err("unknown workflow".into());
        }
        runs.sort_by_key(|r| std::cmp::Reverse(r["updatedAt"].as_i64()));
        Ok(Value::Array(runs))
    }

    pub(in crate::workflow) fn organize(&self, id: &str, j: &Value, snap: &Snapshot, sleep: &crate::sleep::Store) -> Res<()> {
        let sessions = Sessions::new(snap);
        self.edit_layout(|index| {
            let r = index.runs.get(id).ok_or("unknown workflow")?;
            if j["revision"].as_i64() != Some(r.revision) || j["layoutRevision"].as_i64() != Some(r.version) {
                return Err("revision conflict: refresh the workflow before organizing".into());
            }
            let mut prefs = r.prefs.clone();
            let mut changes = Vec::new();
            match text(j, "action") {
                "group" | "promote" => {
                    let group = j["action"] == "group";
                    let identities = j["identities"].as_array().filter(|a| !a.is_empty() && a.len() <= r.members.len()).ok_or("select workflow sessions")?;
                    for raw in identities {
                        let k = raw.as_str().ok_or("invalid session")?;
                        if !r.members.contains_key(k) || index.assignment.get(k).is_some_and(|owner| owner != id) {
                            return Err("session is not available for this workflow".into());
                        }
                        if group {
                            if !sessions.available(k, sleep) || sleep.pinned.contains(k) {
                                return Err("session missing, ambiguous or pinned".into());
                            }
                            prefs.grouped.insert(k.into());
                            prefs.promoted.remove(k);
                        } else {
                            if !index.assignment.contains_key(k) && sessions.live.get(k).and_then(|a| index.retained_run(a)).map(String::as_str) != Some(id) {
                                return Err("session is not grouped".into());
                            }
                            prefs.grouped.remove(k);
                            prefs.promoted.insert(k.into());
                        }
                    }
                }
                "archive" | "restore" => {
                    if is_unfinished(&r.status) {
                        return Err("cannot archive an unfinished workflow".into());
                    }
                    prefs.archive = Some(j["action"] == "archive");
                }
                "link" | "unlink" => {
                    let link = j["action"] == "link";
                    let key = if link { text(j, "recoveryId") } else { r.prefs.recovery_id.as_deref().ok_or("no recovery link")? };
                    let other = index.runs.get(key).ok_or("unknown recovery workflow")?;
                    let mut pair = other.prefs.clone();
                    if link {
                        if id == key
                            || r.status != "failed"
                            || r.cwd.is_empty()
                            || r.cwd != other.cwd
                            || other.created < r.created
                            || prefs.original_id.is_some()
                            || prefs.recovery_id.is_some()
                            || pair.original_id.is_some()
                            || pair.recovery_id.is_some()
                        {
                            return Err("choose an unlinked, newer recovery in the same folder".into());
                        }
                        prefs.recovery_id = Some(key.to_owned());
                        pair.original_id = Some(id.to_owned());
                    } else {
                        if pair.original_id.as_deref() != Some(id) {
                            return Err("recovery link changed".into());
                        }
                        pair.original_id = None;
                    }
                    changes.push((key.to_owned(), pair));
                    if !link {
                        prefs.recovery_id = None;
                    }
                }
                _ => return Err("unknown workflow organization action".into()),
            }
            changes.push((id.to_owned(), prefs));
            Ok(changes)
        })
    }

    pub(in crate::workflow) fn promote_pinned(&self, identity: &str) -> Res<bool> {
        if !self.layout.plock().assignment.contains_key(identity) {
            return Ok(false);
        }
        self.edit_layout(|idx| {
            let Some(owner) = idx.assignment.get(identity) else { return Ok(vec![]) };
            let mut prefs = idx.runs[owner].prefs.clone();
            prefs.grouped.remove(identity);
            prefs.promoted.insert(identity.to_owned());
            Ok(vec![(owner.clone(), prefs)])
        })?;
        Ok(true)
    }

    fn edit_layout(&self, edit: impl FnOnce(&Index) -> Res<Vec<(String, Prefs)>>) -> Res<()> {
        let mut conn = self.lock();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(db_err)?;
        let mut index = self.layout.plock();
        index.refresh(&tx)?;
        let version = index.layout + 1;
        for (id, prefs) in edit(&index)? {
            tx.execute("INSERT INTO workflow_layout(run_id,version,prefs) VALUES (?1,?2,?3) ON CONFLICT(run_id) DO UPDATE SET version=excluded.version,prefs=excluded.prefs",params![id,version,serde_json::to_string(&prefs).map_err(|e|e.to_string())?]).map_err(db_err)?;
        }
        tx.commit().map_err(db_err)?;
        index.refresh(&conn)?;
        Ok(())
    }
}
