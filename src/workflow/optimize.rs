//! Read-only advice. The conversational agent identifies independent tasks; the server
//! resolves real recipients and may split a stage, never remove a dependency barrier.
use super::{engine, proposal, review, steps, text};
use crate::{
    collect::Snapshot,
    profiles::{self, Group, Settings},
    util::Res,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum Strategy {
    #[default]
    Balanced,
    Speed,
    Cost,
    Quality,
}

#[derive(Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
struct Policy {
    strategy: Strategy,
    max_parallel: usize,
    allow_new_sessions: bool,
    prefer_existing_sessions: bool,
}
impl Default for Policy {
    fn default() -> Self {
        Self { strategy: Strategy::Balanced, max_parallel: 4, allow_new_sessions: true, prefer_existing_sessions: true }
    }
}

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
struct Request {
    cwd: String,
    project: String,
    group: String,
    requester: String,
    name: String,
    stages: Vec<Vec<Task>>,
    policy: Policy,
}

#[derive(Deserialize, PartialEq, Clone, Copy)]
#[serde(rename_all = "lowercase")]
enum Kind {
    Agent,
    Review,
    Approval,
    Question,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Task {
    #[serde(rename = "type")]
    kind: Kind,
    prompt: String,
    agent: Option<String>,
    profile: Option<String>,
    role: Option<String>,
    model: Option<String>,
    resources: Option<Resources>,
    launch: Option<Value>,
    #[serde(default)]
    verify: bool,
}
impl Task {
    fn review(&self) -> bool {
        self.verify || self.kind == Kind::Review || self.role.as_deref().is_some_and(|r| r.eq_ignore_ascii_case("reviewer"))
    }
    fn human(&self) -> bool {
        matches!(self.kind, Kind::Approval | Kind::Question)
    }
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct Resources {
    #[serde(default)]
    read: Vec<String>,
    // Missing write is unknown. An explicit empty list means no writes.
    write: Option<Vec<String>>,
}

#[derive(Default)]
struct Access {
    read: Vec<PathBuf>,
    write: Vec<PathBuf>,
    unknown_write: bool,
    unknown_read: bool,
}
impl Access {
    fn resolve(root: &Path, task: &Task) -> Res<Self> {
        if task.human() {
            return Ok(Self::default());
        }
        let res = task.resources.as_ref();
        let writes = res.and_then(|r| r.write.as_deref());
        if task.review() && writes.is_some_and(|w| !w.is_empty()) {
            return Err("review tasks must be read-only; put edits in a later agent task".into());
        }
        let files = |paths: &[String]| -> Res<Vec<PathBuf>> {
            if paths.len() > 128 {
                return Err("at most 128 resource paths per list".into());
            }
            paths
                .iter()
                .map(|name| {
                    let raw = root.join(name);
                    if name.trim().is_empty()
                        || name.contains(['*', '?', '['])
                        || raw.components().any(|c| matches!(c, std::path::Component::ParentDir))
                        || !raw.starts_with(root)
                        || crate::paths::denied(&raw)
                    {
                        return Err("declare concrete workspace files, not globs or traversal".into());
                    }
                    let path = if raw.is_symlink() || raw.exists() {
                        raw.canonicalize()
                    } else {
                        raw.parent().ok_or("file needs a parent")?.canonicalize().map(|p| p.join(raw.file_name().unwrap_or_default()))
                    }
                    .map_err(|e| format!("cannot resolve resource {name}: {e}"))?;
                    if !path.starts_with(root) || path.is_dir() || crate::paths::denied(&path) {
                        return Err("resource outside workspace or not a file".into());
                    }
                    Ok(path)
                })
                .collect()
        };
        let read = files(res.map_or(&[], |r| r.read.as_slice()))?;
        Ok(Self {
            unknown_read: read.is_empty() && writes.is_none_or(|w| w.is_empty()),
            unknown_write: writes.is_none() && !task.review(),
            read,
            write: files(writes.unwrap_or_default())?,
        })
    }
    fn conflicts(&self, other: &Self) -> bool {
        let touches = |a: &Self, b: &Self| {
            a.unknown_write || (!a.write.is_empty() && b.unknown_read) || a.write.iter().any(|p| b.write.contains(p) || b.read.contains(p))
        };
        touches(self, other) || touches(other, self)
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Worker<'a> {
    id: &'a str,
    name: &'a str,
    harness: &'a str,
    role: &'a str,
    model: &'a str,
    state: &'a str,
    new_session: bool,
    review_allowed: bool,
    unavailable: Option<&'static str>,
}
struct Roster<'a> {
    workers: Vec<Worker<'a>>,
    group: Option<Group>,
    group_error: Option<String>,
    active: Vec<Access>,
}

fn roster<'a>(
    req: &Request,
    root: &Path,
    snap: &'a Snapshot,
    settings: &'a Settings,
    deny: &[String],
    catalog: &Value,
    enabled: impl Fn(&str) -> bool,
) -> Roster<'a> {
    let mut workers = Vec::new();
    for a in &snap.agents {
        let Some(id) = a.handle.as_deref().filter(|h| !h.is_empty()) else { continue };
        if a.hidden || !a.mapping_exact || a.identity.is_empty() || !proposal::same_folder(&a.worktree_path, root) {
            continue;
        }
        let model = a.model.as_deref().unwrap_or_default();
        let unavailable = if !enabled(&a.agent_type) || !profiles::HARNESSES.contains(&a.agent_type.as_str()) {
            Some("unsupported_or_disabled")
        } else if snap.agents.iter().any(|b| !std::ptr::eq(a, b) && (b.name == id || b.handle.as_deref() == Some(id) || b.identity == a.identity)) {
            Some("ambiguous_session")
        } else if super::owns(Some(id)) {
            Some("reserved")
        } else if a.draft.is_some() || a.queued.is_some() {
            Some("pending_input")
        } else if a.ask.is_some() || a.auth.is_some() || a.needs_human && a.state != "done" || a.interrupted_at.is_some() || a.stalled_since.is_some() {
            Some("needs_human")
        } else if !matches!(a.state.as_str(), "idle" | "done") && !(a.state == "working" && req.requester == id) {
            Some("busy")
        } else if crate::network::agent_held(a) {
            Some("network")
        } else {
            None
        };
        workers.push(Worker {
            id,
            name: &a.name,
            harness: &a.agent_type,
            role: a.role.as_deref().unwrap_or_default(),
            model,
            state: &a.state,
            new_session: false,
            review_allowed: (!model.is_empty() || deny.is_empty()) && profiles::review_exclusion(id, &a.name, model, deny).is_none(),
            unavailable,
        });
    }
    for p in &settings.profiles {
        let unavailable = if !req.policy.allow_new_sessions {
            Some("new_sessions_disabled")
        } else if profiles::check_available(catalog, &enabled, std::slice::from_ref(p)).is_err() {
            Some("unavailable_profile")
        } else if crate::network::held(&p.harness, Some(&p.model)) {
            Some("network")
        } else {
            None
        };
        workers.push(Worker {
            id: &p.id,
            name: &p.name,
            harness: &p.harness,
            role: &p.role,
            model: &p.model,
            state: "new",
            new_session: true,
            review_allowed: (!p.model.is_empty() || deny.is_empty()) && profiles::review_exclusion(&p.id, &p.name, &p.model, deny).is_none(),
            unavailable,
        });
    }
    let mut group_request = json!({"project":req.project});
    if !req.group.is_empty() {
        group_request["group"] = json!(req.group);
    }
    let (group, group_error) = if !req.group.is_empty() || !settings.default_group.is_empty() || settings.projects.contains_key(&req.project) {
        match settings.resolve_with(&group_request, deny) {
            Ok((g, _)) => (Some(g), None),
            Err(e) => (None, Some(e)),
        }
    } else {
        (None, None)
    };
    Roster { workers, group, group_error, active: vec![] }
}

fn reservations(root: &Path) -> Res<Vec<Access>> {
    if !super::ENABLED.load(std::sync::atomic::Ordering::Acquire) {
        return Ok(vec![]);
    }
    let store = super::db()?;
    let mut active = Vec::new();
    for id in store.unfinished()? {
        let run = store.get(&id)?;
        if Path::new(text(&run, "cwd")) != root {
            continue;
        }
        for s in steps(&run).iter().filter(|s| engine::claimed(s)) {
            let files = |k: &str| s["resources"][k].as_array().into_iter().flatten().filter_map(Value::as_str).map(PathBuf::from).collect();
            active.push(Access {
                read: files("read"),
                write: files("write"),
                unknown_write: !s["resources"]["write"].is_array(),
                unknown_read: !s["resources"]["read"].is_array(),
            });
        }
    }
    Ok(active)
}

// Resolve explicitly chosen one-off launches using the same profile catalog as saved
// choices, then return the portable launch object instead of a transient profile id.
fn inline_profiles(req: &mut Request, settings: &mut Settings) -> Res<()> {
    for (i, t) in req.stages.iter_mut().flatten().enumerate() {
        if let Some(launch) = &t.launch {
            if t.agent.is_some() || t.profile.is_some() || t.human() {
                return Err("launch requires an agent task without another target".into());
            }
            let row = json!({"type":"agent","prompt":t.prompt,"launch":launch});
            proposal::validate(&json!({"name":"launch","stages":[[row]]}))?;
            let mut id = format!("inline-{}", i + 1);
            while settings.profiles.iter().any(|p| p.id == id) {
                id.push('_');
            }
            let p = profiles::Profile {
                id: id.clone(),
                name: format!("{}-{}", text(launch, "harness"), i + 1),
                harness: text(launch, "harness").into(),
                model: text(launch, "model").into(),
                effort: launch["effort"].as_str().map(str::to_owned),
                role: t.role.clone().unwrap_or_else(|| if t.review() { "reviewer" } else { "worker" }.into()),
                ..Default::default()
            };
            profiles::check_profile(&p)?;
            settings.profiles.push(p);
            t.profile = Some(id);
        }
    }
    Ok(())
}

fn configured(req: &mut Request, j: &Value, cfg: &crate::config::Suggestion) -> Res<()> {
    let p = &mut req.policy;
    if j["policy"].get("strategy").is_none() {
        p.strategy = Strategy::deserialize(Value::String(cfg.strategy.clone())).map_err(|e| e.to_string())?;
    }
    if j["policy"].get("preferExistingSessions").is_none() {
        p.prefer_existing_sessions = cfg.prefer_existing_sessions;
    }
    p.allow_new_sessions &= cfg.allow_new_sessions;
    p.max_parallel = if j["policy"].get("maxParallel").is_none() { cfg.max_parallel } else { p.max_parallel.min(cfg.max_parallel) };
    Ok(())
}

pub(super) fn advise(op: &str, j: &Value, snap: &Snapshot) -> Res<Value> {
    let mut req = Request::deserialize(j).map_err(|e| e.to_string())?;
    let root = review::workspace(&req.cwd)?;
    if !(1..=32).contains(&req.policy.max_parallel) {
        return Err("maxParallel must be 1..32".into());
    }
    let preferences = crate::config::suggestion()?;
    configured(&mut req, j, &preferences)?;
    if req.project.is_empty() {
        req.project = snap
            .worktrees
            .iter()
            .find(|w| proposal::same_folder(&w.path, &root))
            .map(|w| w.project.clone())
            .or_else(|| snap.agents.iter().find(|a| !a.hidden && proposal::same_folder(&a.worktree_path, &root)).map(|a| a.project.clone()))
            .unwrap_or_else(|| root.file_name().unwrap_or_default().to_string_lossy().into_owned());
    }
    if req.stages.iter().map(Vec::len).sum::<usize>() > 32 {
        return Err("at most 32 tasks".into());
    }
    let mut settings = profiles::load()?;
    inline_profiles(&mut req, &mut settings)?;
    let cfg = crate::config::get();
    let cat = if req.policy.allow_new_sessions && !settings.profiles.is_empty() { crate::launch::catalog() } else { Value::Null };
    let mut pool = roster(&req, &root, snap, &settings, &cfg.review.deny, &cat, |h| cfg.harness_enabled(h));
    pool.active = reservations(&root)?;
    if op == "context" {
        return Ok(json!({"cwd":root,"project":req.project,"workers":pool.workers,"reviewGroup":pool.group,"reviewError":pool.group_error,
            "reviewDeny":cfg.review.deny,"policy":req.policy,"mode":preferences.mode,"learnFromHistory":preferences.learn_from_history,
            "reservations":pool.active.len(),"profilesRevision":settings.revision}));
    }
    compare(&req, &root, &pool, op == "alternatives")
}

struct Work<'a> {
    task: &'a Task,
    choices: Vec<&'a Worker<'a>>,
    access: Access,
}

fn prepare<'a>(req: &'a Request, root: &Path, pool: &'a Roster<'a>) -> Res<Vec<Vec<Work<'a>>>> {
    if req.name.trim().is_empty() || !(1..=16).contains(&req.stages.len()) || req.stages.iter().any(Vec::is_empty) {
        return Err("give the plan a name and 1..16 nonempty stages".into());
    }
    let mut total = 0;
    let mut stages = Vec::new();
    for stage in &req.stages {
        let mut batch = Vec::new();
        for t in stage {
            if t.agent.is_some() && t.profile.is_some() {
                return Err("choose agent or profile, not both".into());
            }
            if t.human() && (t.agent.is_some() || t.profile.is_some() || t.role.is_some() || t.model.is_some() || t.resources.is_some() || t.verify) {
                return Err("human steps take only type and prompt".into());
            }
            if t.prompt.trim().is_empty() || t.prompt.chars().count() > 4000 || t.prompt.contains("$inputs.") {
                return Err("invalid task prompt".into());
            }
            if t.review() {
                if let Some(e) = &pool.group_error {
                    return Err(e.clone());
                }
            }
            let group = pool.group.as_ref().filter(|_| t.review());
            let targets: &[String] = if let Some(g) = group {
                if t.agent.is_some() || t.profile.is_some() {
                    return Err("a group review uses its entire saved roster; omit individual targets".into());
                }
                &g.members
            } else {
                &[]
            };
            total += targets.len().max(1);
            if total > 32 {
                return Err("at most 32 tasks after reviewer expansion".into());
            }
            for member in targets.iter().map(Some).chain(targets.is_empty().then_some(None)) {
                let profile = member.or(t.profile.as_ref());
                let choices = if t.human() {
                    vec![]
                } else {
                    pool.workers
                        .iter()
                        .filter(|w| {
                            w.unavailable.is_none()
                                && t.agent.as_ref().is_none_or(|id| !w.new_session && id == w.id)
                                && (!w.new_session
                                    || !req.stages.iter().flatten().any(|other| other.launch.is_some() && other.profile.as_deref() == Some(w.id))
                                    || t.launch.is_some())
                                && profile.is_none_or(|id| w.new_session && id == w.id)
                                && t.model.as_ref().is_none_or(|m| !m.is_empty() && m == w.model)
                                && t.role.as_ref().is_none_or(|r| !r.is_empty() && r.eq_ignore_ascii_case(w.role))
                                && (!t.review() || (w.review_allowed && (w.new_session || w.id != req.requester)))
                        })
                        .collect()
                };
                batch.push(Work { task: t, choices, access: Access::resolve(root, t)? });
            }
        }
        stages.push(batch);
    }
    Ok(stages)
}

#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct Metrics {
    stages: usize,
    tasks: usize,
    parallel_tasks: usize,
    new_sessions: usize,
    handoffs: usize,
    human_gates: usize,
    reviews: usize,
    review_stages: usize,
}
struct Candidate {
    plan: Value,
    metrics: Metrics,
    reasons: BTreeSet<&'static str>,
}

fn arrange(req: &Request, pool: &Roster, batches: &[Vec<Work>], reuse_first: bool) -> Res<Candidate> {
    let mut stages: Vec<Vec<Value>> = Vec::new();
    let mut m = Metrics::default();
    let mut reasons = BTreeSet::new();
    let mut previous = None;
    let review_limit = pool.group.as_ref().map(|g| g.max_parallel).filter(|n| *n != 0).unwrap_or(req.policy.max_parallel);
    for (si, batch) in batches.iter().enumerate() {
        let mut rows = Vec::new();
        let mut assigned = Vec::new();
        let mut accesses: Vec<&Access> = Vec::new();
        let mut reviews = 0;
        let mut seen_reviewers = BTreeSet::new();
        if batch.iter().any(|w| w.task.review()) {
            m.review_stages += 1;
        }
        for (ti, work) in batch.iter().enumerate() {
            let t = work.task;
            if t.human() {
                m.human_gates += 1;
                rows.push(json!({"type":if t.kind==Kind::Approval{"approval"}else{"question"},"prompt":t.prompt}));
                continue;
            }
            if pool.active.iter().any(|a| a.conflicts(&work.access)) {
                return Err(format!("stage {}, task {}: active workflow has conflicting or unknown file access", si + 1, ti + 1));
            }
            let split = if assigned.len() >= req.policy.max_parallel {
                Some("parallel_limit")
            } else if t.review() && reviews >= review_limit {
                Some("review_group_limit")
            } else if accesses.iter().any(|a| a.conflicts(&work.access)) {
                Some("file_conflict_or_unknown_writes")
            } else {
                None
            };
            // Prefer a free worker to a second assignment on one terminal. The
            // reuse alternative can instead trade a stage for one fewer launch.
            let occupied = |w: &Worker| split.is_none() && !w.new_session && assigned.contains(&w.id);
            let worker = work
                .choices
                .iter()
                .copied()
                .filter(|w| !t.review() || w.new_session || !seen_reviewers.contains(w.id))
                .min_by_key(|w| {
                    let launch = w.new_session;
                    let busy = occupied(w);
                    let specialist = t.review() && !w.role.eq_ignore_ascii_case("reviewer");
                    (
                        if reuse_first { launch } else { busy },
                        if req.policy.strategy == Strategy::Quality { specialist } else { false },
                        if reuse_first { busy } else { launch && req.policy.prefer_existing_sessions },
                        specialist,
                        w.state == "working",
                        w.id,
                    )
                })
                .ok_or_else(|| {
                    format!(
                        "stage {}, task {}: no eligible {} for the requested role, model, session and policy",
                        si + 1,
                        ti + 1,
                        if t.review() { "independent reviewer" } else { "worker" }
                    )
                })?;
            if let Some(reason) = split.or_else(|| occupied(worker).then_some("session_serialized")) {
                reasons.insert(reason);
                stages.push(std::mem::take(&mut rows));
                accesses.clear();
                assigned.clear();
                reviews = 0;
            }
            if t.review() {
                reviews += 1;
                m.reviews += 1;
                if !worker.new_session {
                    seen_reviewers.insert(worker.id);
                }
            }
            if !assigned.is_empty() {
                m.parallel_tasks += 1;
            }
            if worker.new_session {
                m.new_sessions += 1;
            }
            if previous.is_some_and(|p| p != worker.id || worker.new_session) {
                m.handoffs += 1;
            }
            previous = Some(worker.id);
            assigned.push(worker.id);
            accesses.push(&work.access);
            let mut row = json!({"type":"agent","prompt":t.prompt});
            if t.review() {
                row["verify"] = json!(true);
            }
            if let Some(launch) = &t.launch {
                row["launch"] = launch.clone();
            } else {
                row[if worker.new_session { "profile" } else { "agent" }] = json!(worker.id);
            }
            rows.push(row);
        }
        stages.push(rows);
    }
    m.stages = stages.len();
    m.tasks = stages.iter().map(Vec::len).sum();
    let plan = json!({"name":req.name,"stages":stages});
    proposal::validate(&plan)?;
    if m.parallel_tasks > 0 {
        reasons.insert("independent_parallel_work");
    }
    if m.handoffs > 0 {
        reasons.insert("worker_handoff");
    }
    if m.human_gates > 0 {
        reasons.insert("human_checkpoint");
    }
    if m.reviews > 0 {
        reasons.insert("independent_review");
    }
    if m.review_stages > 1 {
        reasons.insert("repeat_review");
    }
    if m.new_sessions > 0 {
        reasons.insert("new_session_overhead");
    }
    Ok(Candidate { plan, metrics: m, reasons })
}

fn compare(req: &Request, root: &Path, pool: &Roster, alternatives: bool) -> Res<Value> {
    let batches = prepare(req, root, pool)?;
    let required = batches.iter().flatten().any(|w| {
        w.task.review()
            || w.task.human()
            || w.task.profile.is_some()
            || w.task.role.is_some()
            || w.task.model.is_some()
            || w.task.agent.as_ref().is_some_and(|a| a != &req.requester)
    });
    let conflict = batches.iter().flatten().any(|w| !w.task.human() && pool.active.iter().any(|a| a.conflicts(&w.access)));
    let direct = json!({"kind":"direct","eligible":!required && !conflict,"reasons":[if conflict{"active_resource_conflict"}else if required{"explicit_recipient_review_or_gate"}else{"avoid_coordination_overhead"}]});
    let mut options = vec![direct];
    let mut selected = 0;
    let mut best = None;
    let mut errors = BTreeSet::new();
    for reuse in [false, true] {
        let c = match arrange(req, pool, &batches, reuse) {
            Ok(c) => c,
            Err(e) => {
                errors.insert(e);
                continue;
            }
        };
        if options.iter().any(|v| v["plan"] == c.plan) {
            continue;
        }
        let m = &c.metrics;
        let cost = m.new_sessions;
        let priority = match req.policy.strategy {
            Strategy::Speed => (m.stages, cost),
            Strategy::Cost => (cost, m.stages),
            Strategy::Balanced | Strategy::Quality => (m.stages + cost * usize::from(req.policy.prefer_existing_sessions), cost),
        };
        // Heuristics compare concrete work counts, not invented token or time estimates.
        let worth_it = required
            || m.handoffs > 0 && m.new_sessions == 0
            || m.parallel_tasks > 0
                && match req.policy.strategy {
                    Strategy::Speed | Strategy::Quality => true,
                    Strategy::Cost => cost == 0,
                    Strategy::Balanced => m.parallel_tasks > cost || !req.policy.prefer_existing_sessions,
                };
        if worth_it && best.is_none_or(|p| priority < p) {
            selected = options.len();
            best = Some(priority);
        }
        options.push(json!({"kind":"workflow","eligible":true,"plan":c.plan,"metrics":m,"reasons":c.reasons}));
    }
    let mut result =
        if selected == 0 && (required || conflict) { json!({"kind":"blocked","eligible":false,"reasons":errors}) } else { options[selected].clone() };
    if !errors.is_empty() {
        result["constraints"] = json!(errors);
    }
    if alternatives {
        result["alternatives"] = Value::Array(options);
    }
    Ok(result)
}

#[cfg(test)]
mod tests;
