//! Native agent runtime for workflows: one dispatch and one observation path across harnesses.
//!
//! A step reaches an agent in one of three ways:
//! - an existing agent named by the step (name or terminal handle): only a live, trusted,
//!   unambiguous session, through the same gates and send path as a dashboard message;
//! - a dedicated worker started for a profile (`launch::new_session`, no focus, no auto-trust,
//!   the prompt as its first message); its terminal is marked with the profile it serves;
//! - that same dedicated worker again, only when the caller names its handle and the mark, the
//!   folder, the harness, the model and the session binding all still match.
//!
//! Observation reads the dashboard's own snapshot (built from the harness session files and
//! databases) and the session transcript adapters; nothing here keeps a separate store.
use crate::collect::{Agent, Snapshot};
use crate::profiles::Profile;
use crate::transcript::TranscriptCache;
use crate::util::{now_ms, LockExt, Res};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};

/// Pane user option that marks a dedicated workflow worker (JSON [`WorkerMark`]).
pub const WORKER_OPT: &str = "@adash_flow_worker";

/// Harnesses a workflow can drive.
const SUPPORTED: [&str; 4] = ["omp", "claude", "codex", "antigravity"];

/// Launch prompts longer than this go to a file and the command line carries a pointer to it
/// (a tmux command line has a size limit).
const INLINE_PROMPT_MAX: usize = 2000;

/// A marker shorter than this is not unique enough to prove a delivery.
const MIN_MARKER: usize = 8;

/// Start of the pointer line adash types for a multi-line message it saved as a file (the same
/// wording as the dashboard's file-mode send).
const POINTER: &str = "[adash] 사용자 메시지(여러 줄): ";
const POINTER_END: &str = " 를 읽고 그 지시를 따르세요.";

/// First-line job marker written by the workflow engine: `[adash job <attempt>]`.
const JOB_PREFIX: &str = "[adash job ";

#[derive(Debug, Clone, PartialEq)]
pub enum Dispatch {
    /// the prompt was submitted (or passed as the first message of a new worker)
    Sent { handle: String, identity: Option<String> },
    /// not sent; safe to try again later (the agent is busy, asking, has a draft, …)
    Held(String),
    /// not sent and retrying will not help as things are
    Failed(String),
    /// something may have reached the agent; reconcile with [`evidence`] before sending again
    Uncertain(String),
}

/// What a dedicated worker's terminal carries: the profile it was started for, the job marker of
/// its first prompt, the session it is bound to (empty until the session is trusted) and its folder.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct WorkerMark {
    pub fingerprint: String,
    pub job: String,
    pub identity: String,
    pub cwd: String,
}

impl WorkerMark {
    fn encode(&self) -> String {
        json!({"v": 1, "fp": self.fingerprint, "job": self.job, "identity": self.identity, "cwd": self.cwd}).to_string()
    }

    fn decode(raw: &str) -> Option<WorkerMark> {
        let v: Value = serde_json::from_str(raw).ok()?;
        if v["v"] != 1 {
            return None;
        }
        let s = |k: &str| v[k].as_str().map(String::from);
        Some(WorkerMark { fingerprint: s("fp").filter(|f| !f.is_empty())?, job: s("job")?, identity: s("identity")?, cwd: s("cwd")? })
    }
}

fn read_mark(handle: &str) -> Option<WorkerMark> {
    crate::term::pane_opt(handle, WORKER_OPT).as_deref().and_then(WorkerMark::decode)
}

/// Stable fingerprint of everything in a profile that changes how its worker behaves (FNV-1a, so
/// it stays the same across adash builds; the display name and timeout are not part of it).
pub fn fingerprint(p: &Profile) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for part in [p.id.as_str(), p.harness.as_str(), p.model.trim(), p.effort.as_deref().unwrap_or("").trim(), p.role.as_str(), p.instructions.as_str()] {
        for b in part.bytes().chain(std::iter::once(0u8)) {
            h ^= b as u64;
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
    }
    format!("{h:016x}")
}

/// `[adash job <attempt>]` when it opens the prompt's first line, else "".
pub fn job_marker(prompt: &str) -> String {
    let first = prompt.trim_start().lines().next().unwrap_or("").trim();
    match first.strip_prefix(JOB_PREFIX).and_then(|r| r.find(']').map(|i| (r, i))) {
        Some((r, i)) if i > 0 => format!("{JOB_PREFIX}{}]", &r[..i]),
        _ => String::new(),
    }
}

/// One dispatcher at a time per terminal, across validation and sending: two steps can never
/// both see a free worker and type into it.
static DISPATCH_LOCKS: LazyLock<Mutex<HashMap<String, Arc<Mutex<()>>>>> = LazyLock::new(Default::default);

fn dispatch_lock(handle: &str) -> Arc<Mutex<()>> {
    DISPATCH_LOCKS.plock().entry(handle.to_string()).or_default().clone()
}

/// Send `prompt` to an agent for a workflow step.
///
/// `profile` Some: a dedicated worker. Without `reuse_handle` a new one is launched in `cwd`; with
/// it, only the worker this runtime launched for the same profile in the same folder is used.
/// `profile` None: the existing agent named `agent` (a name or a terminal handle; `reuse_handle`
/// pins the terminal).
pub fn dispatch(snap: &Snapshot, cwd: &str, agent: &str, profile: Option<&Profile>, reuse_handle: Option<&str>, prompt: &str) -> Dispatch {
    if prompt.trim().is_empty() {
        return Dispatch::Failed("empty prompt".into());
    }
    match (profile, reuse_handle.map(str::trim).filter(|h| !h.is_empty())) {
        (Some(p), None) => launch_worker(cwd, p, prompt),
        (Some(p), Some(h)) => reuse_worker(snap, cwd, p, h, prompt),
        (None, h) => send_named(snap, agent.trim(), h, prompt),
    }
}

// ---------------------------------------------------------------------------------------------
// dedicated workers

fn inbox_dir() -> PathBuf {
    crate::platform::data_dir().join("inbox")
}

/// Save a long launch prompt under adash's inbox and return the line that points to it (the job
/// marker kept in front, so it is still the first thing the session records).
fn launch_pointer(p: &Profile, text: &str) -> Res<String> {
    let safe: String = p.id.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect();
    let path = inbox_dir().join(format!("flow-{safe}-{}.md", now_ms()));
    crate::util::atomic_write(&path, text.as_bytes())?;
    let job = job_marker(text);
    let lead = if job.is_empty() { String::new() } else { format!("{job} ") };
    Ok(format!("{lead}{POINTER}{}{POINTER_END}", path.display()))
}

fn launch_worker(cwd: &str, p: &Profile, prompt: &str) -> Dispatch {
    if !SUPPORTED.contains(&p.harness.as_str()) {
        return Dispatch::Failed(format!("harness {} cannot run a workflow worker", p.harness));
    }
    let model = Some(p.model.trim()).filter(|m| !m.is_empty());
    let effort = p.effort.as_deref().map(str::trim).filter(|e| !e.is_empty());
    // the exact model and effort the profile names, checked against what the harness offers;
    // never a different model in its place
    if let Err((_, e)) = crate::launch::task_choice(&json!({"harness": p.harness, "model": model, "effort": effort})) {
        return Dispatch::Failed(e);
    }
    // the caller composes the prompt (the profile's role and instructions travel in its brief)
    let text = prompt.trim().to_string();
    let first = if text.len() > INLINE_PROMPT_MAX {
        match launch_pointer(p, &text) {
            Ok(line) => line,
            Err(e) => return Dispatch::Failed(format!("could not save the prompt: {e}")),
        }
    } else {
        text.clone()
    };
    let title = if p.name.trim().is_empty() { p.id.as_str() } else { p.name.trim() };
    let req = json!({
        "agent": p.harness, "path": cwd, "model": model, "effort": effort, "prompt": first,
        "name": title, "focus": false, "autoTrust": false,
    });
    match crate::launch::new_session(&req) {
        Ok(l) => {
            let Some(handle) = l.body["handle"].as_str().map(String::from) else {
                return Dispatch::Uncertain("the launch returned no terminal handle".into());
            };
            let mark = WorkerMark { fingerprint: fingerprint(p), job: job_marker(&text), identity: String::new(), cwd: cwd.to_string() };
            // without the mark the worker is never reused (a later step launches its own); the
            // prompt already went out as the first message, so the launch itself stands
            let _ = crate::term::set_pane_opt(&handle, WORKER_OPT, &mark.encode());
            Dispatch::Sent { handle, identity: None }
        }
        // a terminal may have opened before the failure: look for it by the job marker
        Err((code, e)) if code >= 500 => Dispatch::Uncertain(format!("launch failed: {e}")),
        Err((_, e)) => Dispatch::Failed(e),
    }
}

/// Outcome of checking a marked worker against the profile a step wants: `Ok(Some(identity))`
/// when the session should be bound now, `Ok(None)` when it is already bound to this session.
fn check_worker(a: &Agent, mark: Option<&WorkerMark>, p: &Profile, cwd: &str) -> Result<Option<String>, Dispatch> {
    let h = a.handle.as_deref().unwrap_or("?");
    let Some(mark) = mark else {
        return Err(Dispatch::Failed(format!("terminal {h} is not a dedicated workflow worker")));
    };
    if mark.fingerprint != fingerprint(p) {
        return Err(Dispatch::Failed(format!("worker {h} was started for a different profile")));
    }
    if mark.cwd.trim_end_matches('/') != cwd.trim_end_matches('/') {
        return Err(Dispatch::Failed(format!("worker {h} works in {}, not {cwd}", mark.cwd)));
    }
    if a.agent_type != p.harness {
        return Err(Dispatch::Failed(format!("worker {h} now runs {}, not {}", a.agent_type, p.harness)));
    }
    let want = p.model.trim();
    if !want.is_empty() {
        if let Some(m) = a.model.as_deref() {
            if !crate::model_switch::matches_launch(&p.harness, want, m) {
                return Err(Dispatch::Failed(format!("worker {h} runs model {m}, the profile names {want}")));
            }
        }
    }
    if !a.mapping_exact {
        return Err(Dispatch::Held("worker session not identified yet".into()));
    }
    if mark.identity.is_empty() {
        Ok(Some(a.identity.clone()))
    } else if mark.identity != a.identity {
        Err(Dispatch::Failed(format!("worker {h} is bound to another session now (session changed in the terminal)")))
    } else {
        Ok(None)
    }
}

fn reuse_worker(snap: &Snapshot, cwd: &str, p: &Profile, handle: &str, prompt: &str) -> Dispatch {
    let lk = dispatch_lock(handle);
    let _g = lk.plock();
    let Some(a) = snap.agents.iter().find(|a| a.handle.as_deref() == Some(handle)) else {
        return Dispatch::Failed(format!("worker terminal {handle} is gone"));
    };
    let mut mark = read_mark(handle);
    match check_worker(a, mark.as_ref(), p, cwd) {
        Err(d) => return d,
        Ok(Some(identity)) => {
            let m = mark.as_mut().expect("checked");
            m.identity = identity;
            if let Err(e) = crate::term::set_pane_opt(handle, WORKER_OPT, &m.encode()) {
                return Dispatch::Held(format!("could not bind the worker session: {e}"));
            }
        }
        Ok(None) => {}
    }
    send_checked(snap, a, prompt)
}

// ---------------------------------------------------------------------------------------------
// existing agents

/// The live agent a step names: a terminal handle (exact) or an exact, unambiguous name. A pinned
/// handle must still belong to the named agent.
fn select<'a>(snap: &'a Snapshot, key: &str, pin: Option<&str>) -> Result<&'a Agent, Dispatch> {
    if let Some(h) = pin {
        let a = snap.agents.iter().find(|a| a.handle.as_deref() == Some(h)).ok_or_else(|| Dispatch::Failed(format!("terminal {h} is gone")))?;
        if !key.is_empty() && key != h && a.name != key {
            return Err(Dispatch::Failed(format!("terminal {h} now belongs to {}, not {key}", a.name)));
        }
        return Ok(a);
    }
    if key.is_empty() {
        return Err(Dispatch::Failed("no agent named".into()));
    }
    if let Some(a) = snap.agents.iter().find(|a| a.handle.as_deref() == Some(key)) {
        return Ok(a);
    }
    let mut hits = snap.agents.iter().filter(|a| a.name == key);
    let a = hits.next().ok_or_else(|| Dispatch::Failed(format!("unknown agent {key}")))?;
    if hits.next().is_some() || a.ambiguous {
        return Err(Dispatch::Failed(format!("the name {key} is ambiguous; name the terminal handle")));
    }
    Ok(a)
}

fn send_named(snap: &Snapshot, key: &str, pin: Option<&str>, prompt: &str) -> Dispatch {
    let a = match select(snap, key, pin) {
        Ok(a) => a,
        Err(d) => return d,
    };
    let Some(h) = a.handle.clone() else { return Dispatch::Failed(format!("{} has no live terminal", a.name)) };
    let lk = dispatch_lock(&h);
    let _g = lk.plock();
    if !a.mapping_exact {
        return Dispatch::Held(format!("{}'s session is not identified yet", a.name));
    }
    send_checked(snap, a, prompt)
}

// ---------------------------------------------------------------------------------------------
// sending

/// Refusals readable off the snapshot, before the terminal is touched.
fn precheck(a: &Agent) -> Option<Dispatch> {
    if a.handle.as_deref().is_none_or(str::is_empty) {
        return Some(Dispatch::Failed(format!("{} has no live terminal", a.name)));
    }
    if !SUPPORTED.contains(&a.agent_type.as_str()) {
        return Some(Dispatch::Failed(format!("{} runs {}, which workflows cannot drive", a.name, a.agent_type)));
    }
    if a.state == "asking" || a.ask.is_some() {
        return Some(Dispatch::Held("question".into()));
    }
    match a.state.as_str() {
        "working" => return Some(Dispatch::Held("working".into())),
        "trust" | "auth" | "approval" => return Some(Dispatch::Held(a.state.clone())),
        _ => {}
    }
    if a.queued.is_some() {
        return Some(Dispatch::Held("queued input".into()));
    }
    if a.draft.is_some() {
        return Some(Dispatch::Held("draft".into()));
    }
    if crate::network::agent_held(a) {
        return Some(Dispatch::Held("network".into()));
    }
    None
}

/// The dashboard send path's answer as a dispatch outcome. Errors raised before anything was typed
/// are failures; any other error may have left keystrokes behind.
fn classify(handle: &str, identity: Option<String>, r: Res<Value>) -> Dispatch {
    match r {
        Ok(v) if v["delivered"] == true => Dispatch::Sent { handle: handle.to_string(), identity },
        Ok(v) => {
            let held = v["held"].as_str().unwrap_or("held");
            let detail = v["detail"].as_str().filter(|d| !d.is_empty());
            if held == "not_submitted" {
                return Dispatch::Uncertain(detail.unwrap_or("typed but not submitted").to_string());
            }
            Dispatch::Held(match detail {
                Some(d) => format!("{held}: {d}"),
                None => held.to_string(),
            })
        }
        Err(e) if e.starts_with("not delivered") || e.starts_with("unknown agent") || e == "empty text" || e == "agent has no terminal" => Dispatch::Failed(e),
        Err(e) => Dispatch::Uncertain(e),
    }
}

fn send_checked(snap: &Snapshot, a: &Agent, prompt: &str) -> Dispatch {
    if let Some(d) = precheck(a) {
        return d;
    }
    let h = a.handle.clone().unwrap_or_default();
    // the send path resolves its target by name before handle: a name equal to this handle
    // would send elsewhere
    if snap.agents.iter().any(|x| x.name == h && x.handle.as_deref() != Some(h.as_str())) {
        return Dispatch::Failed(format!("another agent is named {h}"));
    }
    let identity = a.mapping_exact.then(|| a.identity.clone());
    classify(&h, identity, crate::server::op_send(snap, &h, prompt, &[], false))
}

// ---------------------------------------------------------------------------------------------
// observation

/// Normalized state of the agent in terminal `handle` for the dashboard and the engine:
/// `{state, identity?, handle, axes: {presence, binding, activity, attention}, …}`.
/// `state`: gone | rebound | starting | working | waiting | asking | blocked | error.
pub fn observe(snap: &Snapshot, handle: &str, identity: Option<&str>) -> Value {
    let a = snap.agents.iter().find(|a| a.handle.as_deref() == Some(handle));
    let mark = a.and_then(|_| read_mark(handle));
    observe_agent(a, handle, identity, mark.as_ref())
}

fn observe_agent(a: Option<&Agent>, handle: &str, identity: Option<&str>, mark: Option<&WorkerMark>) -> Value {
    let Some(a) = a else {
        return json!({"state": "gone", "handle": handle, "expectedIdentity": identity,
            "axes": {"presence": "gone", "binding": "none", "activity": "none", "attention": null}});
    };
    let trusted = a.mapping_exact;
    let binding = match identity {
        Some(i) if trusted && a.identity != i => "changed",
        _ if trusted => "trusted",
        _ => "untrusted",
    };
    let attention = if a.state == "asking" || a.ask.is_some() {
        Some("question")
    } else if matches!(a.state.as_str(), "trust" | "auth" | "approval") {
        Some(a.state.as_str())
    } else if a.state == "error" {
        Some("error")
    } else if a.stalled_since.is_some() {
        Some("stalled")
    } else if a.queued.is_some() {
        Some("queued")
    } else if a.draft.is_some() {
        Some("draft")
    } else {
        None
    };
    let activity = match a.state.as_str() {
        "working" => "working",
        "done" | "idle" | "error" | "asking" | "trust" | "auth" | "approval" => "idle",
        _ => "unknown",
    };
    let state = if binding == "changed" {
        "rebound"
    } else if a.state == "asking" || a.ask.is_some() {
        "asking"
    } else {
        match a.state.as_str() {
            "working" => "working",
            "error" => "error",
            "trust" | "auth" | "approval" => "blocked",
            _ if !trusted => "starting",
            _ => "waiting",
        }
    };
    let mut v = json!({
        "state": state,
        "handle": handle,
        "name": a.name,
        "harness": a.agent_type,
        "model": a.model,
        "project": a.project,
        "cwd": a.cwd.as_ref().map(|c| c.to_string_lossy().into_owned()).unwrap_or_else(|| a.worktree_path.clone()),
        "rawState": a.state,
        "stateSince": a.state_since,
        "lastAnswerAt": a.last_answer_at,
        "lastHumanAt": a.last_human_at,
        "stalledSince": a.stalled_since,
        "tool": a.tool,
        "ask": a.ask,
        "draft": a.draft.is_some(),
        "error": a.last_error.as_ref().map(|e| e.message.clone()),
        "needsHuman": a.needs_human,
        "axes": {"presence": "live", "binding": binding, "activity": activity, "attention": attention},
    });
    if trusted {
        v["identity"] = json!(a.identity);
    }
    if let Some(i) = identity.filter(|_| binding == "changed") {
        v["expectedIdentity"] = json!(i);
    }
    if let Some(m) = mark {
        v["worker"] = json!({"fingerprint": m.fingerprint, "job": m.job, "boundIdentity": (!m.identity.is_empty()).then_some(&m.identity)});
    }
    v
}

// ---------------------------------------------------------------------------------------------
// evidence

static TRANSCRIPTS: LazyLock<Mutex<TranscriptCache>> = LazyLock::new(Default::default);

/// Files named by adash's own pointer lines in `text` that lie inside `inbox`.
fn pointer_files(text: &str, inbox: &Path) -> Vec<PathBuf> {
    let Ok(inbox) = inbox.canonicalize() else { return vec![] };
    text.match_indices(POINTER)
        .filter_map(|(i, _)| {
            let rest = &text[i + POINTER.len()..];
            let end = rest.find(POINTER_END).or_else(|| rest.find(char::is_whitespace)).unwrap_or(rest.len());
            let p = Path::new(rest[..end].trim()).canonicalize().ok()?;
            p.starts_with(&inbox).then_some(p)
        })
        .collect()
}

/// A user-role message among `messages` (transcript JSON) carries `marker`, directly or in an
/// adash inbox file it points to.
fn user_has_marker(messages: &[Value], marker: &str, inbox: &Path) -> bool {
    messages.iter().filter(|m| m["role"] == "user").filter_map(|m| m["text"].as_str()).any(|t| {
        t.contains(marker)
            || pointer_files(t, inbox)
                .iter()
                .any(|p| std::fs::metadata(p).is_ok_and(|md| md.len() <= 4 << 20) && std::fs::read_to_string(p).is_ok_and(|s| s.contains(marker)))
    })
}

/// Did `marker` reach the agent in terminal `handle`? True only when the terminal's session is
/// trusted (and is `identity`, when given) and a user-role message of that session carries the
/// marker. Assistant text, tool output and pending launch prompts never count.
pub fn evidence(snap: &Snapshot, handle: &str, identity: Option<&str>, marker: &str) -> bool {
    let marker = marker.trim();
    if marker.chars().count() < MIN_MARKER {
        return false;
    }
    let Some(a) = snap.agents.iter().find(|a| a.handle.as_deref() == Some(handle)) else { return false };
    if !a.mapping_exact || identity.is_some_and(|i| i != a.identity) {
        return false;
    }
    let Some(path) = a.session_path.as_deref() else { return false };
    let view = {
        let mut c = TRANSCRIPTS.plock();
        let live: std::collections::HashSet<PathBuf> = snap.agents.iter().filter_map(|x| x.session_path.clone()).collect();
        c.prune(&live);
        c.session_view(&a.agent_type, path, None, 2000)
    };
    let Ok(view) = view else { return false };
    user_has_marker(view["messages"].as_array().map(Vec::as_slice).unwrap_or(&[]), marker, &inbox_dir())
}

/// Local-network-free result channel. Require a completed, identified Codex turn,
/// the exact job prefix on the latest user request and an explicit JSON envelope
/// in the last assistant reply. Never interpret a tool result, quote or older turn.
pub(crate) fn codex_result(snap: &Snapshot, handle: &str, identity: &str, attempt: &str) -> Option<Value> {
    let a = snap.agents.iter().find(|a| a.handle.as_deref() == Some(handle))?;
    if a.agent_type != "codex" || !a.mapping_exact || a.identity != identity || a.state != "done" || a.last_error.is_some() {
        return None;
    }
    let mut cache = TRANSCRIPTS.plock();
    let messages = cache.update("codex", a.session_path.as_deref()?);
    let last = messages.last()?;
    if last.role != "assistant" || last.text.len() > 66 * 1024 {
        return None;
    }
    let user = messages.iter().rfind(|m| m.role == "user")?;
    if job_marker(&user.text) != format!("[adash job {attempt}]") {
        return None;
    }
    let mut reply: Value = serde_json::from_str(&last.text).ok()?;
    if reply["adashJob"] != attempt || !reply["result"].is_object() {
        return None;
    }
    Some(reply["result"].take())
}

/// Dedicated workers launched for job `marker` (`[adash job <attempt>]`), for recovery after a
/// restart that lost the launch result: terminals whose worker mark names the job, or whose
/// trusted session shows it in a user message. More than one hit is for the caller to resolve.
pub fn recover(snap: &Snapshot, marker: &str) -> Vec<String> {
    let marker = marker.trim();
    if marker.chars().count() < MIN_MARKER {
        return vec![];
    }
    snap.agents
        .iter()
        .filter(|a| SUPPORTED.contains(&a.agent_type.as_str()))
        .filter_map(|a| a.handle.clone())
        .filter(|h| {
            let mark = read_mark(h);
            mark.as_ref().is_some_and(|m| m.job == marker) || (mark.is_some() && evidence(snap, h, None, marker))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile() -> Profile {
        Profile {
            id: "rev-a".into(),
            name: "Reviewer A".into(),
            harness: "omp".into(),
            model: "acme/model-x".into(),
            effort: Some("high".into()),
            role: "reviewer".into(),
            instructions: "Be strict.".into(),
            timeout_secs: 600,
        }
    }

    fn agent(name: &str, handle: &str) -> Agent {
        Agent {
            name: name.into(),
            handle: Some(handle.into()),
            agent_type: "omp".into(),
            model: Some("acme/model-x:high".into()),
            state: "done".into(),
            mapping_exact: true,
            identity: format!("/sessions/{handle}.jsonl"),
            ..Default::default()
        }
    }

    fn mark_for(p: &Profile, identity: &str) -> WorkerMark {
        WorkerMark { fingerprint: fingerprint(p), job: "[adash job a1]".into(), identity: identity.into(), cwd: "/work/demo".into() }
    }

    fn scratch(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("adash-runtime-{tag}-{}-{}", std::process::id(), now_ms()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn fingerprint_tracks_behavior_not_display() {
        let p = profile();
        let mut renamed = p.clone();
        renamed.name = "Other".into();
        renamed.timeout_secs = 1;
        assert_eq!(fingerprint(&p), fingerprint(&renamed));
        let changes: [fn(&mut Profile); 4] = [
            |q: &mut Profile| q.model = "acme/model-y".into(),
            |q: &mut Profile| q.effort = Some("low".into()),
            |q: &mut Profile| q.instructions = "Be kind.".into(),
            |q: &mut Profile| q.harness = "codex".into(),
        ];
        for change in changes {
            let mut q = p.clone();
            change(&mut q);
            assert_ne!(fingerprint(&p), fingerprint(&q));
        }
        // field boundaries count: "ab"+"c" is not "a"+"bc"
        let (mut x, mut y) = (p.clone(), p.clone());
        x.id = "ab".into();
        x.harness = "c".into();
        y.id = "a".into();
        y.harness = "bc".into();
        assert_ne!(fingerprint(&x), fingerprint(&y));
    }

    #[test]
    fn worker_mark_round_trips_and_rejects_foreign_values() {
        let m = mark_for(&profile(), "");
        assert_eq!(WorkerMark::decode(&m.encode()), Some(m));
        assert_eq!(WorkerMark::decode("1"), None);
        assert_eq!(WorkerMark::decode(r#"{"v":2,"fp":"x","job":"","identity":"","cwd":""}"#), None);
        assert_eq!(WorkerMark::decode(r#"{"v":1,"fp":"","job":"","identity":"","cwd":""}"#), None);
    }

    #[test]
    fn job_marker_only_from_the_first_line() {
        assert_eq!(job_marker("[adash job a-17] review the plan\nmore"), "[adash job a-17]");
        assert_eq!(job_marker("\n  [adash job x]"), "[adash job x]");
        assert_eq!(job_marker("review\n[adash job a-17]"), "");
        assert_eq!(job_marker("[adash job ] empty"), "");
        assert_eq!(job_marker("[adash job open"), "");
    }

    #[test]
    fn precheck_holds_unsafe_states_and_fails_unsupported() {
        let ok = agent("DEMO", "t_aaaaaa");
        assert_eq!(precheck(&ok), None);
        let mut idle_error = ok.clone();
        idle_error.state = "error".into();
        assert_eq!(precheck(&idle_error), None);
        let held = |f: fn(&mut Agent)| {
            let mut a = ok.clone();
            f(&mut a);
            precheck(&a)
        };
        assert_eq!(held(|a| a.state = "asking".into()), Some(Dispatch::Held("question".into())));
        assert_eq!(held(|a| a.state = "working".into()), Some(Dispatch::Held("working".into())));
        assert_eq!(held(|a| a.state = "trust".into()), Some(Dispatch::Held("trust".into())));
        assert_eq!(held(|a| a.draft = Some(json!({"text": "half"}))), Some(Dispatch::Held("draft".into())));
        assert_eq!(held(|a| a.queued = Some(json!({}))), Some(Dispatch::Held("queued input".into())));
        assert!(matches!(held(|a| a.handle = None), Some(Dispatch::Failed(_))));
        assert!(matches!(held(|a| a.agent_type = "bash".into()), Some(Dispatch::Failed(_))));
    }

    #[test]
    fn send_results_map_to_dispatch_outcomes() {
        let id = Some("/s/1.jsonl".to_string());
        assert_eq!(classify("t_1", id.clone(), Ok(json!({"delivered": true}))), Dispatch::Sent { handle: "t_1".into(), identity: id.clone() });
        assert!(matches!(classify("t_1", None, Ok(json!({"delivered": false, "held": "not_submitted", "detail": "box"}))), Dispatch::Uncertain(_)));
        assert_eq!(classify("t_1", None, Ok(json!({"delivered": false, "held": "possible_draft", "detail": "d"}))), Dispatch::Held("possible_draft: d".into()));
        assert_eq!(classify("t_1", None, Ok(json!({"delivered": false, "held": "dialog", "detail": ""}))), Dispatch::Held("dialog".into()));
        assert!(matches!(classify("t_1", None, Err("not delivered (X): busy".into())), Dispatch::Failed(_)));
        assert!(matches!(classify("t_1", None, Err("unknown agent X".into())), Dispatch::Failed(_)));
        // a failure while typing may have left keystrokes
        assert!(matches!(classify("t_1", None, Err("tmux send-keys: exit 1".into())), Dispatch::Uncertain(_)));
    }

    #[test]
    fn selection_refuses_ambiguity_and_moved_handles() {
        let snap = Snapshot { agents: vec![agent("DUP", "t_aaaaaa"), agent("DUP", "t_bbbbbb"), agent("SOLO", "t_cccccc")], ..Default::default() };
        assert!(matches!(select(&snap, "DUP", None), Err(Dispatch::Failed(e)) if e.contains("ambiguous")));
        assert_eq!(select(&snap, "t_bbbbbb", None).unwrap().handle.as_deref(), Some("t_bbbbbb"));
        assert_eq!(select(&snap, "SOLO", None).unwrap().name, "SOLO");
        // case or prefix guesses are not taken
        assert!(select(&snap, "solo", None).is_err());
        assert!(select(&snap, "t_ccc", None).is_err());
        // a pinned handle must still carry the named agent
        assert!(matches!(select(&snap, "SOLO", Some("t_aaaaaa")), Err(Dispatch::Failed(_))));
        assert!(matches!(select(&snap, "SOLO", Some("t_gone00")), Err(Dispatch::Failed(e)) if e.contains("gone")));
        assert!(select(&snap, "SOLO", Some("t_cccccc")).is_ok());
        let mut flagged = snap.clone();
        flagged.agents[2].ambiguous = true;
        assert!(select(&flagged, "SOLO", None).is_err());
    }

    #[test]
    fn claude_launch_alias_matches_only_its_resolved_family() {
        use crate::model_switch::matches_launch;
        assert!(matches_launch("claude", "haiku", "claude-haiku-5-5"));
        assert!(!matches_launch("claude", "haiku", "claude-sonnet-5-5"));
        assert!(!matches_launch("claude", "claude-haiku-5-4", "claude-haiku-5-5"));
        assert!(!matches_launch("omp", "haiku", "claude-haiku-5-5"));
    }

    #[test]
    fn worker_reuse_requires_the_exact_profile_folder_model_and_session() {
        let p = profile();
        let a = agent("W", "t_work01");
        let bound = mark_for(&p, &a.identity);
        assert_eq!(check_worker(&a, Some(&bound), &p, "/work/demo/"), Ok(None));
        assert_eq!(check_worker(&a, Some(&mark_for(&p, "")), &p, "/work/demo"), Ok(Some(a.identity.clone())));
        assert!(matches!(check_worker(&a, None, &p, "/work/demo"), Err(Dispatch::Failed(e)) if e.contains("not a dedicated")));
        let mut other = p.clone();
        other.effort = Some("low".into());
        assert!(matches!(check_worker(&a, Some(&bound), &other, "/work/demo"), Err(Dispatch::Failed(e)) if e.contains("different profile")));
        assert!(matches!(check_worker(&a, Some(&bound), &p, "/work/other"), Err(Dispatch::Failed(_))));
        let mut swapped = a.clone();
        swapped.model = Some("acme/model-z".into());
        assert!(matches!(check_worker(&swapped, Some(&bound), &p, "/work/demo"), Err(Dispatch::Failed(e)) if e.contains("model")));
        let mut resumed = a.clone();
        resumed.identity = "/sessions/new.jsonl".into();
        assert!(matches!(check_worker(&resumed, Some(&bound), &p, "/work/demo"), Err(Dispatch::Failed(e)) if e.contains("another session")));
        let mut fresh = a.clone();
        fresh.mapping_exact = false;
        assert!(matches!(check_worker(&fresh, Some(&bound), &p, "/work/demo"), Err(Dispatch::Held(_))));
    }

    #[test]
    fn observation_normalizes_states_and_binding() {
        let a = agent("W", "t_work01");
        let gone = observe_agent(None, "t_work01", Some("/s/x"), None);
        assert_eq!(gone["state"], "gone");
        assert_eq!(gone["axes"]["presence"], "gone");
        let waiting = observe_agent(Some(&a), "t_work01", Some(&a.identity), Some(&mark_for(&profile(), "")));
        assert_eq!(waiting["state"], "waiting");
        assert_eq!(waiting["identity"], a.identity.as_str());
        assert_eq!(waiting["axes"]["binding"], "trusted");
        assert_eq!(waiting["worker"]["job"], "[adash job a1]");
        assert!(waiting["worker"]["boundIdentity"].is_null());
        let rebound = observe_agent(Some(&a), "t_work01", Some("/s/old.jsonl"), None);
        assert_eq!(rebound["state"], "rebound");
        assert_eq!(rebound["expectedIdentity"], "/s/old.jsonl");
        let mut starting = a.clone();
        starting.mapping_exact = false;
        starting.state = "idle".into();
        let s = observe_agent(Some(&starting), "t_work01", Some("/s/x"), None);
        assert_eq!(s["state"], "starting");
        assert!(s.get("identity").is_none());
        let mut asking = a.clone();
        asking.state = "asking".into();
        let q = observe_agent(Some(&asking), "t_work01", None, None);
        assert_eq!((q["state"].as_str(), q["axes"]["attention"].as_str()), (Some("asking"), Some("question")));
        let mut trust = a.clone();
        trust.state = "trust".into();
        assert_eq!(observe_agent(Some(&trust), "t_work01", None, None)["state"], "blocked");
        let mut busy = a.clone();
        busy.state = "working".into();
        busy.draft = Some(json!({}));
        let b = observe_agent(Some(&busy), "t_work01", None, None);
        assert_eq!((b["state"].as_str(), b["axes"]["attention"].as_str()), (Some("working"), Some("draft")));
    }

    #[test]
    fn marker_counts_only_in_user_messages_and_own_inbox_files() {
        let dir = scratch("inbox");
        let inbox = dir.join("inbox");
        std::fs::create_dir_all(&inbox).unwrap();
        let file = inbox.join("flow-x.md");
        std::fs::write(&file, "[adash job a-42] long prompt").unwrap();
        let outside = dir.join("elsewhere.md");
        std::fs::write(&outside, "[adash job a-42]").unwrap();
        let m = "[adash job a-42]";
        assert!(!user_has_marker(&[json!({"role": "assistant", "text": m})], m, &inbox));
        assert!(user_has_marker(&[json!({"role": "user", "text": format!("{m} review")})], m, &inbox));
        let ptr = |p: &Path| json!({"role": "user", "text": format!("{POINTER}{}{POINTER_END}", p.display())});
        assert!(user_has_marker(&[ptr(&file)], m, &inbox));
        assert!(!user_has_marker(&[ptr(&outside)], m, &inbox));
        assert!(!user_has_marker(&[ptr(&inbox.join("../elsewhere.md"))], m, &inbox));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn codex_receipt_requires_the_assigned_turn_and_final_json() {
        use std::io::Write;
        let dir = scratch("receipt");
        let path = dir.join("session.jsonl");
        let mut f = std::fs::File::create(&path).unwrap();
        let mut a = agent("W", "t_test");
        a.agent_type = "codex".into();
        a.session_path = Some(path.clone());
        let id = a.identity.clone();
        let mut snap = Snapshot { agents: vec![a], ..Default::default() };
        let mut append = |role: &str, text: &str| {
            let item = json!({"type":"response_item","payload":{"type":"message","role":role,"content":[{"type":"output_text","text":text}]}});
            writeln!(f, "{item}").unwrap();
        };
        let reply = r#"{"adashJob":"a-2","result":{"ok":true}}"#;
        append("user", "[adash job a-2] Read the brief");
        append("assistant", "Done");
        assert!(codex_result(&snap, "t_test", &id, "a-2").is_none());
        append("assistant", reply);
        assert!(codex_result(&snap, "t_test", &id, "a-1").is_none());
        assert!(codex_result(&snap, "t_test", "different", "a-2").is_none());
        snap.agents[0].state = "working".into();
        assert!(codex_result(&snap, "t_test", &id, "a-2").is_none());
        snap.agents[0].state = "done".into();
        assert_eq!(codex_result(&snap, "t_test", &id, "a-2"), Some(json!({"ok":true})));
        append("user", "new user request");
        append("assistant", reply);
        assert!(codex_result(&snap, "t_test", &id, "a-2").is_none());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn evidence_needs_a_trusted_matching_session() {
        let dir = scratch("evidence");
        let path = dir.join("s.jsonl");
        let lines = [
            json!({"type":"message","id":"u1","timestamp":"2027-01-01T00:00:00.000Z","message":{"role":"user","content":[{"type":"text","text":"[adash job a-77] review the note"}]}}),
            json!({"type":"message","id":"a1","timestamp":"2027-01-01T00:00:01.000Z","message":{"role":"assistant","content":[{"type":"text","text":"saw [adash job zz-echo]"}]}}),
        ];
        std::fs::write(&path, lines.iter().map(|l| l.to_string() + "\n").collect::<String>()).unwrap();
        let mut a = agent("W", "t_evid01");
        a.session_path = Some(path.clone());
        a.identity = path.to_string_lossy().into_owned();
        let snap = Snapshot { agents: vec![a.clone()], ..Default::default() };
        let id = a.identity.as_str();
        assert!(evidence(&snap, "t_evid01", Some(id), "[adash job a-77]"));
        assert!(evidence(&snap, "t_evid01", None, "[adash job a-77]"));
        // only an assistant echo
        assert!(!evidence(&snap, "t_evid01", Some(id), "[adash job zz-echo]"));
        // another session, another terminal, a short marker
        assert!(!evidence(&snap, "t_evid01", Some("/sessions/other.jsonl"), "[adash job a-77]"));
        assert!(!evidence(&snap, "t_other1", None, "[adash job a-77]"));
        assert!(!evidence(&snap, "t_evid01", Some(id), "a-77"));
        let mut guessed = snap.clone();
        guessed.agents[0].mapping_exact = false;
        assert!(!evidence(&guessed, "t_evid01", None, "[adash job a-77]"));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
