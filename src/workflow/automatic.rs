//! Suggest in the user's own turn. No second inference, transcript reader or background
//! planner: only an eligible dashboard send can arm a single correlated final reply.
use super::{db, optimize, planning, proposal, review, steps, text};
use crate::{
    collect::{Agent, Snapshot},
    config::{self, Suggestion},
    util::{LockExt, Res},
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex},
};

#[derive(Clone, Copy, Debug)]
struct Signal {
    bucket: &'static str,
    strength: u8,
}

// Cheap, conservative routing hints, not a workflow compiler. The original AI decides
// whether there is useful independent work and supplies the actual dependency barriers.
fn classify(raw: &str) -> Option<Signal> {
    let t = raw.trim();
    if !(10..=12000).contains(&t.len())
        || t.starts_with(['/', '!', '$', '@', '#', '>', '{', '[', '`', '-'])
        || t.starts_with(|c: char| c.is_ascii_digit())
        || t.contains("[adash")
        || t.contains("```")
        || crate::analytics::is_peer_pointer(t)
    {
        return None;
    }
    let lower = t.to_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| lower.contains(w));
    if has(&[
        "do not propose",
        "no workflow",
        "without a workflow",
        "워크플로 없이",
        "워크플로우 없이",
        "제안하지 마",
        "제안하지마",
        "답변만",
        "설명만",
        "just explain",
        "what is ",
        "how do i ",
        "what does ",
        "어떻게 동작",
        "무슨 뜻",
        "무엇인가",
        "/btw ",
        "adash job ",
        "adash flow ",
    ]) {
        return None;
    }
    let action = has(&[
        "해줘",
        "해 줘",
        "해주",
        "해 주",
        "해봐",
        "해 봐",
        "하자",
        "진행해",
        "주세요",
        "달라",
        "부탁",
        "만들어",
        "please ",
        "implement ",
        "review ",
        "run ",
        "compare ",
        "write ",
        "analyze ",
        "test ",
        "build ",
        "check ",
        "verify ",
        "draft ",
        "ask ",
        "split ",
        "have two ",
    ]);
    if !action || (t.ends_with(['?', '？']) && !has(&["could you ", "can you ", "해줄래", "해 줄래", "주시겠", "줄 수 있"])) {
        return None;
    }
    let parallel = has(&[
        "병렬",
        "독립적",
        "각각",
        "동시에",
        "나눠서",
        "나누어",
        "둘이",
        "두 에이전트",
        "in parallel",
        "independently",
        "independent review",
        "separately",
        "parallelize",
        "two agents",
    ]);
    let gate = has(&["승인", "내게 물어", "나에게 물어", "확인받", "허락", "approval", "approve", "ask me", "confirm with me", "sign off"]);
    let review = has(&["검토", "검증", "교차 확인", "review", "verify", "cross-check"]);
    let repeat = has(&["재검토", "다시 검토", "반복", "때까지", "until ", "re-review", "review again", "repeat "]);
    let chain =
        has(&["한 뒤", "한 후", "하고", "하면", "이후", "다음에", "끝나면", "그다음", " and then ", " then ", ", then", "after ", "before ", "followed by"]);
    let merge = has(&["종합", "합쳐", "취합", "비교", "의견", "compare ", "summar", "combine", "merge", "consolidat", "reconcile"]);
    let route = has(&["워크플로", "workflow", "다른 에이전트", "another agent", "delegate "]);
    let strength = [parallel, gate, review, repeat, chain, merge, route].into_iter().filter(|x| *x).count() as u8;
    if !(parallel || gate || route || (review && (chain || repeat)) || (chain && merge)) {
        return None;
    }
    let bucket = if repeat && review {
        "recheck"
    } else if gate {
        "checkpoint"
    } else if parallel {
        "parallel"
    } else {
        "handoff"
    };
    Some(Signal { bucket, strength })
}

fn threshold(cfg: &Suggestion, history: &Value) -> u8 {
    let count = |key: &str| history[key].as_u64().unwrap_or_default();
    match cfg.mode.as_str() {
        "conservative" => 3,
        "proactive" => 1,
        "adaptive" => {
            if cfg.learn_from_history {
                // Ignore isolated votes. A run counts once for preference; execution
                // failures can only make suggestions less frequent.
                let yes = count("accepted") + count("edited");
                let no = count("rejected");
                if no >= yes + 2 || count("failed") >= count("succeeded") + 2 {
                    return 3;
                }
                if yes >= no + 3 && count("succeeded") > count("failed") {
                    return 1;
                }
            }
            2
        }
        _ => u8::MAX,
    }
}
fn eligible(cfg: &Suggestion, signal: Signal) -> Res<bool> {
    let h = if cfg.mode == "adaptive" && cfg.learn_from_history && super::ENABLED.load(std::sync::atomic::Ordering::Acquire) {
        db()?.history(signal.bucket)?
    } else {
        Value::Null
    };
    Ok(signal.strength >= threshold(cfg, &h))
}
fn available(a: &Agent) -> bool {
    a.mapping_exact
        && !a.hidden
        && !a.identity.is_empty()
        && a.handle.is_some()
        && !a.quiet
        && a.ask.is_none()
        && a.auth.is_none()
        && a.queued.is_none()
        && !super::owns(a.handle.as_deref())
        && crate::profiles::HARNESSES.contains(&a.agent_type.as_str())
}
const SHAPE: &str = r#"A candidate is {"name":"short title","stages":[[{"type":"agent","prompt":"Inspect A","resources":{"write":[]}}, {"type":"agent","prompt":"Inspect B","resources":{"write":[]}}],[{"type":"approval","prompt":"Proceed?"}]]}. Adapt to the user, in their language. Each inner list is parallel, next list waits for the previous. Omit assignment for automatic matching; use type review for independent review, question to ask the user. Declare write:[] only for read-only tasks; list known read/write files. Never execute a proposed plan."#;

pub(super) fn protocol(harness: &str) -> Res<String> {
    let native = match harness {
        "omp" | "claude" => "Use this as an appended instruction (--append-system-prompt) in a trusted adash terminal.",
        "codex" => {
            "Use as a project instruction. For a dashboard ticket use the final JSON channel; do not request network access or changes to sandbox permissions."
        }
        "antigravity" => "Use as a workspace rule (agy). Dashboard tickets use the final JSON channel, without tools.",
        _ => return Err("choose --harness omp|claude|codex|antigravity".into()),
    };
    Ok(format!("{native}\nFor eligible ordinary requests only, consider proposing when independent workers, a handoff, re-review or approval would help. Answer simple questions, follow-ups and commands normally. Never propose during an adash job, relay or another plan. For a tagged adash-plan turn follow its reply contract instead of calling the CLI. Otherwise, when local CLI access is available, check `adash flow context` (off means do the work normally); submit a candidate via `adash flow propose --auto --body '<JSON>'` from this session. Do not copy the conversation. If direct, handle it normally; if blocked, explain the constraint. If proposed, wait for dashboard approval. {SHAPE}"))
}

struct Ticket {
    handle: String,
    identity: String,
    token: String,
    signal: Signal,
    sent: i64,
    typed_hash: String,
}
static PENDING: LazyLock<Mutex<HashMap<String, Ticket>>> = LazyLock::new(Default::default);
pub(super) fn hash(s: &str) -> String {
    format!("{:x}", Sha256::digest(s.trim().as_bytes()))
}

pub(crate) struct Offer {
    pub text: String,
    ticket: Ticket,
}
impl Offer {
    // Register only after a successful send. In file mode the transcript records
    // the pointer, not the contents; pin to that precise receipt in either case.
    pub fn delivered(mut self, receipt: &Value) {
        if receipt["delivered"] != true || text(receipt, "typedText").is_empty() {
            return;
        }
        self.ticket.typed_hash = hash(text(receipt, "typedText"));
        self.ticket.sent = receipt["sentAt"].as_i64().unwrap_or(self.ticket.sent);
        PENDING.plock().insert(self.ticket.handle.clone(), self.ticket);
    }
}

pub(crate) fn offer(a: &Agent, j: &Value) -> Option<Offer> {
    if j["suggestion"] != true
        || !crate::sent::valid(text(j, "clientId"))
        || !matches!(text(j, "from"), "" | "human")
        || ["force", "asText", "report", "dismissDialog"].iter().any(|k| j[*k] == true)
        || ["images", "files"].iter().any(|k| j[*k].as_array().is_some_and(|v| !v.is_empty()))
        || !available(a)
        || !matches!(a.state.as_str(), "idle" | "done")
        || a.draft.is_some()
        || a.decisions.as_array().is_some_and(|v| !v.is_empty())
    {
        return None;
    }
    let raw = text(j, "text");
    let signal = classify(raw)?;
    let cfg = config::suggestion().ok()?;
    if !eligible(&cfg, signal).ok()? {
        return None;
    }
    let handle = a.handle.clone()?;
    let token = format!("{}{}", crate::term::new_handle(), crate::term::new_handle());
    let instructions = format!(
        r#"[adash-plan:{token}] Only for this request: propose a workflow BEFORE doing any work when there are dependent tasks with a human approval, parallel work or independent review. Put clarification questions and approvals IN the plan. For simple direct work answer normally. To propose, reply ONLY with raw JSON {{"adashProposal":"{token}","plan":<candidate>}} and wait for approval. No tools for proposing. {SHAPE} Strategy: {}; parallel cap: {}; new sessions: {}. [/adash-plan]"#,
        cfg.strategy, cfg.max_parallel, cfg.allow_new_sessions
    );
    let ticket = Ticket { handle, identity: a.identity.clone(), token, signal, sent: crate::util::now_ms(), typed_hash: String::new() };
    Some(Offer { text: format!("{} {instructions}", raw.trim_end()), ticket })
}

fn reply(t: &Ticket, a: &Agent) -> Option<Value> {
    if a.state != "done"
        || !available(a)
        || a.identity != t.identity
        || a.handle.as_deref() != Some(&t.handle)
        || a.last_error.is_some()
        || a.last_answer_at? < t.sent - 2000
        || a.last_message.len() > 64 * 1024
        || hash(&a.prompt) != t.typed_hash
    {
        return None;
    }
    let mut v: Value = serde_json::from_str(a.last_message.trim()).ok()?;
    if v["adashProposal"] != t.token || !v["plan"].is_object() {
        return None;
    }
    Some(v["plan"].take())
}

// Keep the full envelope in the transcript. A board preview, notification or
// linked task comment needs the title, not a ticket and the workers' prompts.
// This is presentation only: it neither validates nor registers a suggestion.
pub(crate) fn summarize_replies(snap: &mut Snapshot) {
    for a in &mut snap.agents {
        let raw = a.last_message.trim();
        if !raw.starts_with('{') || !(raw.contains("\"adashProposal\"") || raw.contains("\"adashJob\"")) {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(raw) else { continue };
        if let Some(job) = v["adashJob"].as_str() {
            if a.agent_type != "codex" || job.is_empty() || crate::runtime::job_marker(&a.prompt) != format!("[adash job {job}]") {
                continue;
            }
            let Some(result) = v["result"].as_object() else { continue };
            let summary = ["summary", "answer", "verdict"]
                .iter()
                .filter_map(|k| result.get(*k).and_then(Value::as_str))
                .find(|s| !s.trim().is_empty())
                .or_else(|| if result.len() == 1 { result.values().next()?.as_str() } else { None });
            a.last_message = crate::util::first_line(summary.unwrap_or("Workflow result"), 160);
            continue;
        }
        let token = text(&v, "adashProposal");
        let name = text(&v["plan"], "name").trim();
        if token.len() == 20
            && token.as_bytes().chunks_exact(10).all(|s| s.starts_with(b"t_") && s[2..].iter().all(u8::is_ascii_hexdigit))
            && v["plan"]["stages"].is_array()
            && !name.is_empty()
        {
            a.last_message = crate::util::first_line(name, 160);
        }
    }
}

// Only revisit handles explicitly armed by an eligible send. No transcript scans.
pub(crate) fn receive(snap: &Snapshot) {
    let mut pending = PENDING.plock();
    if pending.is_empty() {
        return;
    }
    let mut ready = Vec::new();
    pending.retain(|handle, t| {
        if snap.at - t.sent > 30 * 60_000 {
            return false;
        }
        let Some(a) = snap.agents.iter().find(|a| a.handle.as_ref() == Some(handle)) else { return true };
        if a.identity != t.identity || super::owns(Some(handle)) {
            return false;
        }
        if a.state == "done" && a.last_answer_at.is_some_and(|at| at >= t.sent - 2000) && hash(&a.prompt) == t.typed_hash {
            if let Some(plan) = reply(t, a) {
                ready.push((a, t.signal, plan));
            }
            return false;
        }
        true
    });
    drop(pending);
    for (a, signal, plan) in ready {
        match submit(a, signal, &plan, snap) {
            Ok(v) if matches!(text(&v, "kind"), "proposed" | "duplicate") => (),
            Ok(v) if v["kind"] == "direct" => crate::server::notice(
                format!("{}: 직접 진행이 적합해 계획을 등록하지 않았습니다. 실행하지 않았습니다.", a.name),
                format!("{}: direct work recommended. No plan registered or started.", a.name),
            ),
            _ => crate::server::notice(
                format!("{}: 현재 조건으로 제안을 등록할 수 없습니다. 작업은 시작되지 않았습니다.", a.name),
                format!("{}: could not validate the proposed assignments. No work has started.", a.name),
            ),
        }
    }
}

pub(super) fn from_cli(j: &Value, snap: &Snapshot) -> Res<Value> {
    let h = text(j, "requester");
    let a = snap
        .agents
        .iter()
        .find(|a| a.handle.as_deref() == Some(h) && available(a))
        .ok_or("automatic proposals require the originating live session, outside workflow jobs")?;
    if !proposal::same_folder(&a.worktree_path, &review::workspace(text(j, "cwd"))?) || a.last_human_at.is_none() {
        return Err("use the originating session folder and turn".into());
    }
    let Some(signal) = classify(&a.prompt) else {
        return Ok(json!({"kind":"direct","reason":"not_a_candidate"}));
    };
    submit(a, signal, &j["plan"], snap)
}

// A single open session cannot be its own independent reviewer. If there is no
// configured roster and no eligible peer, a fresh session on the same permitted
// model is an option, never a substitution for a requested reviewer.
fn independent_session(candidate: &mut Value, origin: &Agent, snap: &Snapshot, settings: &crate::profiles::Settings, cfg: &Suggestion, deny: &[String]) {
    let Some(model) = origin.model.as_deref().filter(|m| !m.is_empty()) else { return };
    if !cfg.allow_new_sessions
        || !settings.default_group.is_empty()
        || settings.projects.contains_key(&origin.project)
        || crate::profiles::review_exclusion(origin.handle.as_deref().unwrap_or_default(), &origin.name, model, deny).is_some()
        || settings.profiles.iter().any(|p| crate::profiles::review_exclusion(&p.id, &p.name, &p.model, deny).is_none())
        || snap.agents.iter().any(|a| {
            a.identity != origin.identity
                && a.worktree_path == origin.worktree_path
                && available(a)
                && matches!(a.state.as_str(), "idle" | "done")
                && a.draft.is_none()
                && crate::profiles::review_exclusion(a.handle.as_deref().unwrap_or_default(), &a.name, a.model.as_deref().unwrap_or_default(), deny).is_none()
        })
    {
        return;
    }
    let mut launch = json!({"harness":origin.agent_type,"model":model});
    let parts = match origin.agent_type.as_str() {
        "omp" => model.rsplit_once(':'),
        "antigravity" => model.rsplit_once('-').filter(|(_, level)| matches!(*level, "low" | "medium" | "high" | "xhigh")),
        _ => None,
    };
    if let Some((base, level)) = parts {
        launch["model"] = json!(base);
        launch["effort"] = json!(level);
    }
    for stage in candidate["stages"].as_array_mut().into_iter().flatten() {
        for t in stage.as_array_mut().into_iter().flatten() {
            if t["type"] == "review" && ["agent", "profile", "model", "launch", "role"].iter().all(|k| t.get(*k).is_none()) {
                t["launch"] = launch.clone();
            }
        }
    }
}

pub(super) fn turn_key(a: &Agent) -> String {
    hash(&format!("{}:{}:{}", a.identity, a.last_human_at.unwrap_or_default(), hash(&a.prompt)))
}

// A handle can outlive a session. Matching a name, timestamp or even the same
// session file is insufficient once another user turn has reached the terminal.
pub(super) fn origin<'a>(run: &Value, snap: &'a Snapshot) -> Res<&'a Agent> {
    let meta = &run["automatic"];
    let h = text(meta, "originHandle");
    let mut matching = snap.agents.iter().filter(|a| a.handle.as_deref() == Some(h));
    let stale = "stale workflow proposal: the original conversation, turn or model changed";
    let a = matching.next().ok_or(stale)?;
    if h.is_empty()
        || matching.next().is_some()
        || !available(a)
        || a.prompt.trim().is_empty()
        || !matches!(a.state.as_str(), "idle" | "done")
        || a.last_error.is_some()
        || a.identity.trim().is_empty()
        || hash(&a.identity) != text(meta, "originSession")
        || a.last_human_at.is_none()
        || a.last_human_at != meta["originTurnAt"].as_i64()
        || a.agent_type != text(meta, "originHarness")
        || a.model.as_deref() != meta["originModel"].as_str()
        || turn_key(a) != text(meta, "key")
        || !proposal::same_folder(&a.worktree_path, std::path::Path::new(text(run, "cwd")))
        || snap.agents.iter().any(|b| !std::ptr::eq(a, b) && (b.name == h || b.identity == a.identity))
    {
        return Err(stale.into());
    }
    Ok(a)
}

pub(super) fn chat(id: &str, snap: &Snapshot) -> Res<Value> {
    let run = db()?.get(id)?;
    let a = origin(&run, snap)?;
    let allowed = a.queued.is_none()
        && a.draft.is_none()
        && a.ask.is_none()
        && !crate::network::agent_held(a)
        && !crate::server::BTW_OPEN.plock().get(text(&run["automatic"], "originHandle")).is_some_and(|b| b["open"] == true);
    Ok(json!({"run":run,"directAllowed":allowed,"identity":a.identity}))
}

fn submit(a: &Agent, signal: Signal, plan: &Value, snap: &Snapshot) -> Res<Value> {
    let cfg = config::suggestion()?;
    if !eligible(&cfg, signal)? {
        return Ok(json!({"kind":"direct","reason":"preference"}));
    }
    let h = a.handle.as_deref().ok_or("missing session handle")?;
    let key = turn_key(a);
    let store = db()?;
    if let Some(id) = store.suggestion_id(&key)? {
        return Ok(json!({"kind":"duplicate","id":id}));
    }
    // Never let an agent override the folder, group, requester or operator policy.
    let mut candidate = json!({"name":plan["name"],"stages":plan["stages"],"requester":h,"cwd":a.worktree_path,"project":a.project});
    let settings = crate::profiles::load()?;
    independent_session(&mut candidate, a, snap, &settings, &cfg, &config::get().review.deny);
    let mut advice = optimize::advise("alternatives", &candidate, snap)?;
    if advice["kind"] != "workflow" {
        return Ok(advice);
    }
    let plan = advice["plan"].take();
    let root = review::workspace(&a.worktree_path)?;
    let preview = proposal::compile_plan(&plan, &root, snap, &settings)?;
    super::compile::preflight(&preview)?;
    let automatic = json!({"key":key,"bucket":signal.bucket,"learn":cfg.learn_from_history,"originHandle":h,"originName":a.name,
        "originHarness":a.agent_type,"originSession":hash(&a.identity),"originTurnAt":a.last_human_at,"originModel":a.model,
        "proposedDigest":preview["digest"],"strategy":cfg.strategy,
        "reasons":advice["reasons"],"metrics":advice["metrics"]});
    let mut run = planning::pending(&root, &plan)?;
    run["automatic"] = automatic;
    run["proposal"]["alternatives"] = advice["alternatives"].take();
    match super::create(run, snap) {
        Ok(r) => Ok(json!({"kind":"proposed","id":r["id"],"status":r["status"]})),
        Err(e) if e.starts_with("duplicate suggestion:") => Ok(json!({"kind":"duplicate","id":store.suggestion_id(&key)?})),
        Err(e) => Err(e),
    }
}

pub(super) fn bind(run: &mut Value, original: &Value, edited: &Value) -> Res<()> {
    if run["cwd"] != original["cwd"] {
        return Err("keep automatic suggestions in the originating workspace".into());
    }
    if original["proposal"]["plan"] == *edited && original["automatic"].get("proposedDigest").is_some_and(|d| d != &run["digest"]) {
        return Err("revision conflict: the proposed recipients changed; review and edit the assignments".into());
    }
    let cfg = config::suggestion()?;
    if cfg.mode == "off" {
        return Err("automatic suggestions disabled; create a manual plan instead".into());
    }
    if steps(run).iter().any(|s| s["profile"].is_object()) && !cfg.allow_new_sessions {
        return Err("new sessions are disabled for suggestions".into());
    }
    let max = run["maxParallel"].as_u64().unwrap_or(1).min(cfg.max_parallel as u64);
    run["maxParallel"] = json!(max);
    run["automatic"] = original["automatic"].clone();
    run["automatic"]["edited"] = json!(original["proposal"]["plan"] != *edited);
    run["digest"] = json!(hash(&format!("{}:{}:{max}", run["digest"], original["automatic"]["key"])));
    Ok(())
}

#[cfg(test)]
mod tests;
