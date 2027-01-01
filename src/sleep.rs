//! Agents that sat idle for a long time are put to sleep: closed gracefully (the session stays),
//! remembered in `sleep.json`, kept on the board as "asleep", and reopened on the same session
//! when something has to reach them (a message, an answer, "다시 열기", a thread or magi run).
//! A tmux server restart (reboot) does not bring them back: they have no terminal to restore.
use crate::collect::{Agent, Snapshot};
use crate::util::{now_ms, LockExt};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::PathBuf;
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

/// Minutes between sleep rounds.
const ROUND_MIN: i64 = 30;
/// A dedicated worker of a successful workflow run sleeps this long after both the run completed
/// and the worker went idle (when nothing happened to it since the completion).
const WORKER_AFTER_MS: i64 = 30 * 60_000;

/// How the workflow engine sees an agent (`workflow::worker_sleep`, checked again at execution).
#[derive(Clone, Copy, Debug, PartialEq)]
enum Worker {
    /// not a dedicated worker, or one the human resumed: the ordinary idle policy
    Ordinary,
    /// in use by, failed in, or contested between workflow runs: never slept automatically
    Protected,
    /// dedicated worker of a run that succeeded at this time (ms), untouched since
    Done(i64),
}

#[derive(serde::Serialize, serde::Deserialize, Default, Clone, Debug)]
#[serde(default, rename_all = "camelCase")]
pub struct Store {
    /// identity → {name, project, agentType, model, sessionPath, idleSince, sleptAt}
    pub asleep: BTreeMap<String, Value>,
    /// identities that never sleep
    pub pinned: BTreeSet<String>,
    /// identity → when it was last woken: its idle time counts from then
    pub woken: BTreeMap<String, i64>,
    /// thread id → when it woke its agent (a thread wakes an agent once)
    pub woke_for: BTreeMap<String, i64>,
    /// identity → recent sleep times (sleep/wake loop guard)
    pub slept: BTreeMap<String, Vec<i64>>,
}

/// Sleeps within an hour that mark a sleep/wake loop: the agent is kept awake.
const LOOP_SLEEPS: usize = 3;

/// The agent was put to sleep `LOOP_SLEEPS` times within one hour during the last day: it stays
/// awake for that day.
fn looping(st: &Store, id: &str, now: i64) -> bool {
    let v: Vec<i64> = st.slept.get(id).map(|v| v.iter().copied().filter(|&t| now - t < 86_400_000).collect()).unwrap_or_default();
    v.windows(LOOP_SLEEPS).any(|w| w[LOOP_SLEEPS - 1] - w[0] < 3_600_000)
}

/// Sleeping agents a thread must reach now, with the thread: a queued request (its target) or a
/// reply to relay (its requester). A delivered or detected exchange ("external") has nothing to
/// hand over, and a thread wakes its agent only once.
pub fn wake_targets(threads: &[crate::threads::Thread], st: &Store) -> Vec<(String, String)> {
    let mut out = vec![];
    for t in threads.iter().filter(|t| !st.woke_for.contains_key(&t.id)) {
        let who = match (t.phase.as_str(), t.status.as_str()) {
            ("relay", _) => &t.from,
            ("request", "queued" | "held") => &t.to,
            _ => continue,
        };
        if st.find(who).is_some() {
            out.push((who.clone(), t.id.clone()));
        }
    }
    out
}

/// Record that `thread` woke its agent.
pub fn woke_for_thread(thread: &str) {
    let _g = LOCK.plock();
    let mut st = Store::load();
    let now = now_ms();
    st.woke_for.retain(|_, t| now - *t < 30 * 86_400_000);
    st.woke_for.insert(thread.to_string(), now);
    st.save();
}

fn path() -> PathBuf {
    if cfg!(test) {
        return std::env::temp_dir().join(format!("adash-test-sleep-{}.json", std::process::id()));
    }
    crate::util::state_dir().join("sleep.json")
}

static LOCK: Mutex<()> = Mutex::new(());
/// identities being woken now (the board says "깨우는 중…")
pub static WAKING: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Default::default);
/// Agents that just hit the sleep/wake loop guard (the server warns once per agent).
pub static LOOP_WARN: LazyLock<Mutex<Vec<String>>> = LazyLock::new(Default::default);
static LAST_ROUND: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);
/// When the next finished worker's 30 minutes are up (0 = none known): the round runs then
/// instead of waiting for the 30-minute interval.
static NEXT_EARLY: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);

impl Store {
    pub fn load() -> Store {
        std::fs::read_to_string(path()).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
    }
    fn save(&self) {
        let _ = crate::util::atomic_write(&path(), serde_json::to_string_pretty(self).unwrap().as_bytes());
    }
    /// The sleeping agent a name or identity refers to.
    pub fn find(&self, key: &str) -> Option<(String, Value)> {
        if let Some(v) = self.asleep.get(key) {
            return Some((key.to_string(), v.clone()));
        }
        // by name, else by the terminal handle it had (`adash ls` printed it before it slept)
        let by = |f: &str| self.asleep.iter().find(|(_, v)| v[f] == key).map(|(k, v)| (k.clone(), v.clone()));
        by("name").or_else(|| by("handle"))
    }
}

fn log(action: &str, name: &str, detail: Value) {
    if cfg!(test) {
        return;
    }
    if let Ok(db) = crate::analytics::open() {
        db.log_action(action, name, &detail);
    }
}

/// Pin (never sleep) or unpin an agent by identity.
pub fn pin(identity: &str, on: bool) {
    let _g = LOCK.plock();
    let mut s = Store::load();
    if on {
        s.pinned.insert(identity.to_string());
    } else {
        s.pinned.remove(identity);
    }
    s.save();
}

/// Terminal handles a tmux client is looking at now.
fn watched() -> HashSet<String> {
    let panes: HashSet<String> = crate::term::tmux(&["list-clients", "-F", "#{pane_id}"]).unwrap_or_default().lines().map(|l| l.trim().to_string()).collect();
    crate::term::panes().unwrap_or_default().into_iter().filter(|p| panes.contains(&p.pane_id)).map(|p| p.handle).collect()
}

/// A worker may write its final answer after submitting the job. The original job
/// marker still has to match; a later state change starts a fresh idle clock.
fn resumed(a: &Agent, done: i64, st: &Store) -> bool {
    let after = |t: Option<i64>| t.is_some_and(|t| t > done);
    after(a.last_human_at) || after(a.interrupted_at) || after(st.woken.get(&a.identity).copied())
}

/// An omp btw question was asked or answered after `done`.
fn btw_since(a: &Agent, done: i64) -> bool {
    let Some(p) = a.session_path.as_deref() else { return false };
    crate::btw::load(p).iter().any(|e| e.created > done || e.updated > done || e.follow_ups.iter().any(|f| f.created > done || f.updated > done))
}

/// `sleep` is `workflow::worker_sleep`; `prompt_ok` says the agent's current job is the
/// assignment of that run (a reused terminal or session is not slept for an earlier one).
fn worker_kind(sleep: Option<i64>, a: &Agent, st: &Store, prompt_ok: impl FnOnce() -> bool) -> Worker {
    match sleep {
        None => Worker::Ordinary,
        Some(t) if t <= 0 => Worker::Protected,
        Some(t) if resumed(a, t, st) || !prompt_ok() || btw_since(a, t) => Worker::Ordinary,
        Some(t) => Worker::Done(t),
    }
}

fn worker_of(a: &Agent, st: &Store) -> Worker {
    worker_kind(crate::workflow::worker_sleep(&a.identity), a, st, || crate::workflow::worker_prompt(&a.identity, &a.prompt))
}

/// What keeps a finished worker awake although its 30 minutes are up: anything that needs the
/// human or may still change, and a session identity that is not exact.
fn worker_guard(a: &Agent) -> Option<&'static str> {
    if !a.mapping_exact || a.session_path.as_ref().is_none_or(|p| p.to_string_lossy() != a.identity.as_str()) {
        return Some("identity");
    }
    // collect marks even an acknowledged "done" answer as needs_human.
    // Unread answers and unresolved decisions have separate guards.
    if (a.needs_human && a.state != "done") || a.ask.is_some() || a.auth.is_some() {
        return Some("needs_human");
    }
    if a.queued.is_some() {
        return Some("queued");
    }
    if a.last_error.is_some() || a.retrying.is_some() || a.stalled_since.is_some() {
        return Some("error");
    }
    if !a.decisions_answered && a.decisions.as_array().is_some_and(|d| !d.is_empty()) {
        return Some("decisions");
    }
    if a.commit_check.is_some() {
        return Some("commit_check");
    }
    if a.subagents.as_ref().and_then(|v| v.as_array()).is_some_and(|v| v.iter().any(|s| s["running"] == true)) {
        return Some("subagents");
    }
    if crate::network::agent_held(a) {
        return Some("network");
    }
    if WAKING.plock().contains(&a.identity) {
        return Some("waking");
    }
    if a.handle.as_ref().is_some_and(|h| crate::server::BTW_OPEN.plock().get(h).is_some_and(|v| v["open"] == true)) {
        return Some("btw");
    }
    None
}

/// Why `a` may not sleep now (None = it may).
fn blocker(a: &Agent, now: i64, after_ms: i64, worker: Worker, st: &Store, busy: &HashSet<String>, watched: &HashSet<String>) -> Option<&'static str> {
    judge(a, now, after_ms, worker, st, busy, watched).err()
}

/// Ok(true): a finished worker's early sleep; Ok(false): the ordinary sleep; Err: why not.
/// A worker with unresolved input must not fall through to ordinary idle sleep.
fn judge(a: &Agent, now: i64, after_ms: i64, worker: Worker, st: &Store, busy: &HashSet<String>, watched: &HashSet<String>) -> Result<bool, &'static str> {
    let ordinary = || base_blocker(a, now, after_ms, 0, st, busy, watched);
    match worker {
        Worker::Protected => Err("workflow"),
        Worker::Ordinary => ordinary().map_or(Ok(false), Err),
        Worker::Done(t) => base_blocker(a, now, WORKER_AFTER_MS, t.max(a.last_answer_at.unwrap_or_default()), st, busy, watched)
            .or_else(|| worker_guard(a))
            .map_or(Ok(true), Err),
    }
}

/// The ordinary rules; the idle time counts from the latest of its last state change, its last
/// wake and `since`.
fn base_blocker(a: &Agent, now: i64, after_ms: i64, since: i64, st: &Store, busy: &HashSet<String>, watched: &HashSet<String>) -> Option<&'static str> {
    if !matches!(a.state.as_str(), "done" | "idle") {
        return Some("state");
    }
    // idle since the later of its last state change and its last wake
    if now - a.state_since.max(st.woken.get(&a.identity).copied().unwrap_or(0)).max(since) < after_ms {
        return Some("recent");
    }
    if looping(st, &a.identity, now) {
        return Some("loop");
    }
    if a.handle.is_none() || a.session_path.as_ref().is_none_or(|p| !p.exists()) {
        return Some("not_reopenable");
    }
    if st.pinned.contains(&a.identity) {
        return Some("pinned");
    }
    if a.draft.as_ref().is_some_and(|d| !d.is_null()) {
        return Some("draft");
    }
    if a.unread {
        return Some("unread");
    }
    if a.snoozed_until.is_some_and(|t| t > now) {
        return Some("snoozed");
    }
    if crate::workflow::owns(a.handle.as_deref()) {
        return Some("workflow");
    }
    if busy.contains(&a.name) {
        return Some("thread");
    }
    if crate::outdated::WHEN_IDLE.plock().contains(&a.name) {
        return Some("restart_pending");
    }
    if a.handle.as_ref().is_some_and(|h| watched.contains(h)) {
        return Some("watched");
    }
    None
}

/// Names an open adash thread or magi run still has to reach. Detected exchanges (phase
/// "external") stay "delivered" forever and threads older than the sleep window are history:
/// neither keeps an agent awake.
fn busy_names() -> HashSet<String> {
    let mut out = HashSet::new();
    let since = now_ms() - (crate::config::get().sleep.after_hours.max(1) as i64) * 3_600_000;
    for t in crate::threads::load_all().into_iter().filter(|t| t.phase != "external" && t.created_at >= since) {
        if (!matches!(t.status.as_str(), "answered" | "done" | "failed" | "cancelled") || t.phase == "relay") && t.phase != "done" {
            out.insert(t.to.clone());
            out.insert(t.from.clone());
        }
    }
    for r in crate::magi::RunState::load_all().into_iter().filter(|r| matches!(r.status.as_str(), "queued" | "held" | "delivered")) {
        out.insert(r.source.clone());
        out.extend(r.targets.iter().cloned());
    }
    out
}

type Verdict<'a> = (&'a Agent, Worker, Result<bool, &'static str>);

/// Every live agent with its workflow view and verdict, and when the next finished worker's 30
/// minutes are up (0 = none waiting).
fn verdicts(snap: &Snapshot, now: i64) -> (Vec<Verdict<'_>>, i64) {
    let after = (crate::config::get().sleep.after_hours.max(1) as i64) * 3_600_000;
    let st = Store::load();
    let (busy, w) = (busy_names(), watched());
    let mut next = 0;
    let out = snap
        .agents
        .iter()
        .filter(|a| a.handle.is_some())
        .map(|a| {
            let worker = worker_of(a, &st);
            let v = judge(a, now, after, worker, &st, &busy, &w);
            if let (Worker::Done(t), Err("recent")) = (worker, v) {
                let due = a.state_since.max(a.last_answer_at.unwrap_or_default()).max(t) + WORKER_AFTER_MS;
                if due > now && (next == 0 || due < next) {
                    next = due;
                }
            }
            (a, worker, v)
        })
        .collect();
    (out, next)
}

/// Every live agent with its verdict: `{name, harness, idleHours, sleep: bool, early: bool, reason?}`
/// (`early`: a finished workflow worker, 30 minutes after its run completed).
pub fn plan(snap: &Snapshot) -> Vec<Value> {
    let now = now_ms();
    verdicts(snap, now)
        .0
        .into_iter()
        .map(|(a, _, v)| {
            json!({"name": a.name, "identity": a.identity, "harness": a.agent_type, "project": a.project, "state": a.state,
                   "idleHours": ((now - a.state_since) as f64 / 3_600_000.0 * 10.0).round() / 10.0, "sleep": v.is_ok(), "early": v == Ok(true), "reason": v.err()})
        })
        .collect()
}

/// One round (every 30 min): the due agents go to sleep, at most `[sleep] perRound` per harness
/// (0 = no limit). `force` skips the interval.
pub fn round(sh: &crate::server::Shared, force: bool) -> Vec<Value> {
    let cfg = crate::config::get().sleep.clone();
    if !cfg.enabled {
        return vec![];
    }
    let now = now_ms();
    let last = LAST_ROUND.load(std::sync::atomic::Ordering::SeqCst);
    let next = NEXT_EARLY.load(std::sync::atomic::Ordering::SeqCst);
    if !force && now - last < ROUND_MIN * 60_000 && !(next > 0 && now >= next) {
        return vec![];
    }
    LAST_ROUND.store(now, std::sync::atomic::Ordering::SeqCst);
    let snap = sh.snap.plock().clone();
    let mut per: BTreeMap<String, usize> = BTreeMap::new();
    let (all, next) = verdicts(&snap, now);
    NEXT_EARLY.store(next, std::sync::atomic::Ordering::SeqCst);
    let mut ready: Vec<(Agent, Option<i64>)> = all
        .into_iter()
        .filter_map(|(a, w, v)| match (w, v) {
            (Worker::Done(t), Ok(true)) => Some((a.clone(), Some(t))),
            (_, Ok(_)) => Some((a.clone(), None)),
            _ => None,
        })
        .collect();
    // longest idle first
    ready.sort_by_key(|(a, _)| a.state_since);
    let picks: Vec<(Agent, Option<i64>)> = ready
        .into_iter()
        .filter(|(a, _)| {
            let n = per.entry(a.agent_type.clone()).or_default();
            *n += 1;
            cfg.per_round == 0 || *n <= cfg.per_round as usize
        })
        .collect();
    let mut out = vec![];
    for (a, early) in picks {
        out.push(put_to_sleep(sh, &a, early));
    }
    out
}

/// Put one agent to sleep now (menu "잠재우기"): every rule but the idle time applies.
pub fn sleep_now(sh: &crate::server::Shared, key: &str) -> Result<Value, String> {
    let snap = sh.snap.plock().clone();
    let a = snap.agents.iter().find(|a| a.name == key || a.identity == key).ok_or_else(|| format!("unknown agent {key}"))?;
    let mut st = Store::load();
    st.pinned.remove(&a.identity);
    // a worker a workflow run uses (or failed in) stays for the run
    let worker = match crate::workflow::worker_sleep(&a.identity) {
        Some(t) if t <= 0 => Worker::Protected,
        _ => Worker::Ordinary,
    };
    if let Some(why) = blocker(a, now_ms(), 0, worker, &st, &busy_names(), &watched()) {
        return Err(format!("cannot sleep now: {why}"));
    }
    Ok(put_to_sleep(sh, a, None))
}

/// A finished worker's early sleep, checked again right before the close on fresh state: the
/// same terminal, session and workflow completion, every rule, and a harness process of its kind
/// in that terminal.
fn recheck_worker(cur: &Agent, a: &Agent, done: i64) -> Option<&'static str> {
    if cur.handle != a.handle || cur.session_path != a.session_path || !cur.mapping_exact {
        return Some("identity");
    }
    let st = Store::load();
    if worker_of(cur, &st) != Worker::Done(done) {
        return Some("workflow");
    }
    let after = (crate::config::get().sleep.after_hours.max(1) as i64) * 3_600_000;
    match judge(cur, now_ms(), after, Worker::Done(done), &st, &busy_names(), &watched()) {
        Ok(true) => {}
        Ok(false) => return Some("changed"),
        Err(why) => return Some(why),
    }
    let h = cur.handle.as_deref().unwrap_or_default();
    if !crate::session::scan_procs().get(h).is_some_and(|v| v.iter().any(|p| p.kind == cur.agent_type)) {
        return Some("process");
    }
    None
}

/// Close one agent gracefully and remember it as asleep; the screen and state are read again
/// first (an agent that started work or got a question since the plan stays awake). `early`: the
/// completion time of the workflow run whose finished worker sleeps early.
fn put_to_sleep(sh: &crate::server::Shared, a: &Agent, early: Option<i64>) -> Value {
    let snap = sh.snap.plock().clone();
    let Some(cur) = snap.agents.iter().find(|x| x.identity == a.identity) else { return json!({"name": a.name, "ok": false, "reason": "gone"}) };
    if cur.state != a.state || cur.state_since != a.state_since {
        return json!({"name": a.name, "ok": false, "reason": "changed"});
    }
    if let Some(why) = early.and_then(|t| recheck_worker(cur, a, t)) {
        return json!({"name": a.name, "ok": false, "reason": why});
    }
    let h = cur.handle.clone().unwrap_or_default();
    let ready = crate::term::input_screen(&h).ok().and_then(|t| crate::threads::composer_empty(&cur.agent_type, "screen", &t));
    if ready != Some(true) {
        return json!({"name": a.name, "ok": false, "reason": "composer"});
    }
    match crate::lifecycle::close(&snap, cur, &json!({"mode": "graceful", "requireExit": early.is_some()})) {
        Ok(v) if v["ok"] != true => json!({"name":a.name,"ok":false,"reason":"close_unconfirmed"}),
        Ok(v) => {
            let _g = LOCK.plock();
            let mut st = Store::load();
            st.asleep.insert(
                cur.identity.clone(),
                json!({"name": cur.name, "handle": cur.handle, "project": cur.project, "agentType": cur.agent_type, "model": cur.model, "sessionPath": cur.session_path,
                       "idleSince": cur.state_since, "sleptAt": now_ms(), "workflowDoneAt": early}),
            );
            let now = now_ms();
            let times = st.slept.entry(cur.identity.clone()).or_default();
            times.retain(|&t| now - t < 86_400_000);
            times.push(now);
            if looping(&st, &cur.identity, now) {
                LOOP_WARN.plock().push(cur.name.clone());
            }
            st.save();
            log("sleep", &cur.name, json!({"identity": cur.identity, "idleSince": cur.state_since, "workflowDoneAt": early, "close": v}));
            json!({"name": cur.name, "ok": true})
        }
        Err((code, v)) => json!({"name": cur.name, "ok": false, "code": code, "reason": v}),
    }
}

/// Reopen a sleeping agent (name or identity) on its session and wait until its input box is
/// empty and steady (≤ 120 s). Returns the new terminal handle; None when `key` is not asleep.
pub fn wake(sh: &crate::server::Shared, key: &str, why: &str) -> Option<Result<String, String>> {
    let (id, e) = Store::load().find(key)?;
    if !WAKING.plock().insert(id.clone()) {
        // another request wakes it: wait for that one
        for _ in 0..180 {
            std::thread::sleep(Duration::from_millis(500));
            if !WAKING.plock().contains(&id) {
                break;
            }
        }
        return Some(sh.snap.plock().agents.iter().find(|a| a.identity == id).and_then(|a| a.handle.clone()).ok_or_else(|| "wake failed".into()));
    }
    let r = (|| -> Result<String, String> {
        let snap = sh.snap.plock().clone();
        let v = crate::lifecycle::reopen(&snap, &id).map_err(|(_, v)| v["error"].as_str().or(v["reason"].as_str()).unwrap_or("reopen failed").to_string())?;
        let h = v["handle"].as_str().ok_or("no handle")?.to_string();
        // the folder was trusted before: accept the trust screen if the harness asks again
        crate::launch::AUTO_TRUST.plock().insert(h.clone());
        let kind = e["agentType"].as_str().unwrap_or("omp").to_string();
        let mut ok = 0;
        for _ in 0..120 {
            std::thread::sleep(Duration::from_secs(1));
            if kind == "antigravity" {
                crate::server::dismiss_agy_notice(&h);
            }
            let empty = crate::term::input_screen(&h).ok().and_then(|t| crate::threads::composer_empty(&kind, "screen", &t));
            ok = if empty == Some(true) { ok + 1 } else { 0 };
            if ok >= 3 {
                break;
            }
        }
        if ok < 3 {
            return Err("the agent did not reach its input box within 120 s".into());
        }
        Ok(h)
    })();
    if r.is_ok() {
        let _g = LOCK.plock();
        let mut st = Store::load();
        st.asleep.remove(&id);
        st.woken.insert(id.clone(), now_ms());
        st.save();
    }
    log("wake", e["name"].as_str().unwrap_or(key), json!({"identity": id, "why": why, "ok": r.is_ok(), "error": r.as_ref().err()}));
    WAKING.plock().remove(&id);
    Some(r)
}

/// Close a sleeping agent for good (cleanup): it leaves the board; its session stays and
/// `adash reopen` still finds it.
pub fn forget(key: &str) -> Option<String> {
    let _g = LOCK.plock();
    let mut st = Store::load();
    let (id, e) = st.find(key)?;
    st.asleep.remove(&id);
    st.save();
    log("forget", e["name"].as_str().unwrap_or(key), json!({"identity": id}));
    Some(id)
}

/// The board's view: `[{name, identity, project, agentType, model, idleSince, sleptAt, waking, pinned}]`
/// plus the pinned identities.
pub fn view() -> Value {
    let st = Store::load();
    let waking = WAKING.plock().clone();
    let list: Vec<Value> = st
        .asleep
        .iter()
        .map(|(id, v)| {
            let mut v = v.clone();
            v["identity"] = json!(id);
            v["waking"] = json!(waking.contains(id));
            v
        })
        .collect();
    let cfg = &crate::config::get().sleep;
    let now = now_ms();
    let looping: Vec<&String> = st.slept.keys().filter(|id| looping(&st, id, now)).collect();
    json!({"asleep": list, "pinned": st.pinned, "looping": looping, "enabled": cfg.enabled, "afterHours": cfg.after_hours})
}

/// Live agents with a resumable session as last seen: (agent, cwd, argv). Agents that leave
/// without adash closing them (exited in their terminal, crashed, terminal killed) are kept as
/// asleep, so they stay on the board and a message reopens them.
static SEEN: LazyLock<Mutex<std::collections::HashMap<String, (Agent, String, Vec<String>)>>> = LazyLock::new(Default::default);

pub fn keep_vanished(snap: &Snapshot) {
    let procs = crate::session::scan_procs();
    let tests = crate::history::test_handles();
    let live: HashSet<&str> = snap.agents.iter().map(|a| a.identity.as_str()).collect();
    let mut seen = SEEN.plock();
    let now = now_ms();
    let gone: Vec<(Agent, String, Vec<String>)> = seen.iter().filter(|(id, _)| !live.contains(id.as_str())).map(|(_, v)| v.clone()).collect();
    seen.retain(|id, _| live.contains(id.as_str()));
    for a in &snap.agents {
        let (Some(h), Some(p)) = (&a.handle, &a.session_path) else { continue };
        if !a.mapping_exact || tests.contains(h) || !p.exists() {
            continue;
        }
        if let Some(pr) = procs.get(h).and_then(|v| v.iter().find(|x| x.kind == a.agent_type)) {
            seen.insert(a.identity.clone(), (a.clone(), pr.cwd.to_string_lossy().into_owned(), pr.args.clone()));
        }
    }
    drop(seen);
    if gone.is_empty() {
        return;
    }
    let _g = LOCK.plock();
    let mut st = Store::load();
    let mut changed = false;
    let handles: HashSet<&str> = snap.agents.iter().filter_map(|a| a.handle.as_deref()).collect();
    for (a, cwd, args) in gone {
        // its terminal still runs an agent: the session changed (`/new`, a resume), nothing left
        if a.handle.as_deref().is_some_and(|h| handles.contains(h)) {
            continue;
        }
        // closed by adash (close, sleep, restart, archive) a moment ago: that path keeps its record
        if crate::lifecycle::closed_at(&a.identity).is_some_and(|t| now - t < 5 * 60_000) || st.asleep.contains_key(&a.identity) {
            continue;
        }
        crate::lifecycle::remember(&a, &cwd, &args);
        st.asleep.insert(
            a.identity.clone(),
            json!({"name": a.name, "handle": a.handle, "project": a.project, "agentType": a.agent_type, "model": a.model, "sessionPath": a.session_path,
                   "idleSince": a.state_since, "sleptAt": now, "vanished": true}),
        );
        log("vanished", &a.name, json!({"identity": a.identity}));
        changed = true;
    }
    if changed {
        st.save();
    }
}

/// Drop entries whose agent is live again (reopened by hand, or by a restore).
/// An entry stays unless its session runs again; a snapshot taken before the agent was put to
/// sleep (it still shows the old terminal) does not count.
fn keep_asleep(id: &str, e: &Value, snap_at: i64, live: &HashSet<&str>, waking: &HashSet<String>) -> bool {
    !live.contains(id) || waking.contains(id) || e["sleptAt"].as_i64().is_some_and(|t| t >= snap_at)
}

pub fn prune(snap: &Snapshot) {
    let _g = LOCK.plock();
    let mut st = Store::load();
    let live: HashSet<&str> = snap.agents.iter().map(|a| a.identity.as_str()).collect();
    let before = st.asleep.len();
    let waking = WAKING.plock().clone();
    st.asleep.retain(|id, e| keep_asleep(id, e, snap.at, &live, &waking));
    if st.asleep.len() != before {
        st.save();
    }
}

#[cfg(test)]
mod loop_tests {
    use super::*;

    fn thread(id: &str, from: &str, to: &str, status: &str, phase: &str) -> crate::threads::Thread {
        serde_json::from_value(json!({"id": id, "from": from, "to": to, "status": status, "phase": phase, "createdAt": 0, "hops": 0})).unwrap()
    }

    // 2026-12-08: a peer review delivered on 11-20 (status delivered, phase external) woke
    // REVIEWER every 30 minutes for weeks; only something to hand over wakes, and once
    #[test]
    fn only_undelivered_threads_wake_and_only_once() {
        let mut st = Store::default();
        for n in ["REVIEWER", "REQ", "TARGET"] {
            st.asleep.insert(format!("/s/{n}"), json!({"name": n}));
        }
        let threads = vec![
            thread("T1", "WRITER", "REVIEWER", "delivered", "external"),
            thread("T2", "REQ", "X", "answered", "relay"),
            thread("T3", "ASKER", "TARGET", "queued", "request"),
            thread("T4", "A", "B", "relayed", "done"),
        ];
        assert_eq!(wake_targets(&threads, &st), vec![("REQ".to_string(), "T2".to_string()), ("TARGET".to_string(), "T3".to_string())]);
        st.woke_for.insert("T3".into(), 1);
        assert_eq!(wake_targets(&threads, &st), vec![("REQ".to_string(), "T2".to_string())]);
    }

    #[test]
    fn a_wake_restarts_the_idle_clock_and_three_sleeps_an_hour_stop_sleeping() {
        let now = 100 * 86_400_000;
        let a = Agent { identity: "/s/a".into(), state: "idle".into(), state_since: now - 30 * 86_400_000, ..Default::default() };
        let (busy, w) = (HashSet::new(), HashSet::new());
        let mut st = Store::default();
        st.woken.insert("/s/a".into(), now - 60_000);
        assert_eq!(blocker(&a, now, 24 * 3_600_000, Worker::Ordinary, &st, &busy, &w), Some("recent"));
        st.woken.clear();
        st.slept.insert("/s/a".into(), vec![now - 3_000_000, now - 1_800_000, now - 60_000]);
        assert_eq!(blocker(&a, now, 24 * 3_600_000, Worker::Ordinary, &st, &busy, &w), Some("loop"));
        // spread over more than an hour: no loop
        st.slept.insert("/s/a".into(), vec![now - 9_000_000, now - 5_000_000, now - 60_000]);
        assert!(!looping(&st, "/s/a", now));
    }
}

#[cfg(test)]
mod find_tests {
    use serde_json::json;

    // a sleeping agent is found by identity, by name and by the handle it had
    #[test]
    fn asleep_agents_resolve_by_identity_name_or_old_handle() {
        let mut st = super::Store::default();
        st.asleep.insert("/s/a.jsonl".into(), json!({"name": "BRIEF", "handle": "t_1234abcd"}));
        st.asleep.insert("/s/b.jsonl".into(), json!({"name": "OTHER"}));
        assert_eq!(st.find("/s/a.jsonl").unwrap().0, "/s/a.jsonl");
        assert_eq!(st.find("BRIEF").unwrap().0, "/s/a.jsonl");
        assert_eq!(st.find("t_1234abcd").unwrap().0, "/s/a.jsonl");
        assert!(st.find("t_00000000").is_none());
        assert!(st.find("NOPE").is_none());
    }

    // 2026-12-07: a poll that started before `sleep now` closed the terminal still listed the
    // agent and pruned the fresh entry, so a tell right after found "unknown agent"
    #[test]
    fn a_snapshot_older_than_the_sleep_does_not_prune_it() {
        let live: std::collections::HashSet<&str> = ["/s/a"].into();
        let none = std::collections::HashSet::new();
        assert!(super::keep_asleep("/s/a", &json!({"sleptAt": 2000}), 1000, &live, &none));
        assert!(!super::keep_asleep("/s/a", &json!({"sleptAt": 2000}), 3000, &live, &none));
        assert!(super::keep_asleep("/s/b", &json!({"sleptAt": 2000}), 3000, &live, &none));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_long_idle_quiet_agents_sleep() {
        let now = now_ms();
        let file = std::env::temp_dir().join(format!("adash-sleep-test-{}.jsonl", std::process::id()));
        std::fs::write(&file, "").unwrap();
        let a = Agent {
            name: "A".into(),
            identity: "id-a".into(),
            state: "done".into(),
            state_since: now - 25 * 3_600_000,
            handle: Some("t_1".into()),
            session_path: Some(file.clone()),
            ..Default::default()
        };
        let (st, busy, w) = (Store::default(), HashSet::new(), HashSet::new());
        let day = 24 * 3_600_000;
        let o = Worker::Ordinary;
        assert_eq!(blocker(&a, now, day, o, &st, &busy, &w), None);
        assert_eq!(blocker(&Agent { state_since: now - 3_600_000, ..a.clone() }, now, day, o, &st, &busy, &w), Some("recent"));
        assert_eq!(blocker(&Agent { state: "asking".into(), ..a.clone() }, now, day, o, &st, &busy, &w), Some("state"));
        assert_eq!(blocker(&Agent { unread: true, ..a.clone() }, now, day, o, &st, &busy, &w), Some("unread"));
        assert_eq!(blocker(&Agent { draft: Some(json!({"text": "x"})), ..a.clone() }, now, day, o, &st, &busy, &w), Some("draft"));
        let pinned = Store { pinned: ["id-a".to_string()].into(), ..Default::default() };
        assert_eq!(blocker(&a, now, day, o, &pinned, &busy, &w), Some("pinned"));
        assert_eq!(blocker(&a, now, day, o, &st, &["A".to_string()].into(), &w), Some("thread"));
        assert_eq!(blocker(&a, now, day, o, &st, &busy, &["t_1".to_string()].into()), Some("watched"));
        let _ = std::fs::remove_file(&file);
    }

    fn finished_worker(tag: &str, now: i64, done: i64) -> (Agent, std::path::PathBuf) {
        let file = std::env::temp_dir().join(format!("adash-worker-{tag}-{}.jsonl", std::process::id()));
        std::fs::write(&file, "").unwrap();
        let a = Agent {
            name: "W".into(),
            identity: file.to_string_lossy().into(),
            state: "done".into(),
            state_since: done - 60_000,
            last_answer_at: Some(done - 60_000),
            last_human_at: Some(done - 3_600_000),
            handle: Some(format!("t_{tag}")),
            session_path: Some(file.clone()),
            mapping_exact: true,
            decisions: Value::Null,
            ..Default::default()
        };
        assert!(now > done);
        (a, file)
    }

    // a dedicated worker of a successful run sleeps 30 minutes after both completion and idle;
    // a run in use or failed never auto-sleeps
    #[test]
    fn a_finished_worker_sleeps_thirty_minutes_after_completion() {
        let now = now_ms();
        let (busy, w, st, day) = (HashSet::new(), HashSet::new(), Store::default(), 24 * 3_600_000);
        let (a, file) = finished_worker("early", now, now - 31 * 60_000);
        let done = Worker::Done(now - 31 * 60_000);
        assert_eq!(judge(&a, now, day, done, &st, &busy, &w), Ok(true));
        assert_eq!(judge(&a, now, day, Worker::Ordinary, &st, &busy, &w), Err("recent"));
        // completed 10 minutes ago after a long idle: the clock counts from the completion
        let recent = Worker::Done(now - 10 * 60_000);
        assert_eq!(judge(&Agent { state_since: now - 5 * 3_600_000, ..a.clone() }, now, day, recent, &st, &busy, &w), Err("recent"));
        // in use, failed or contested: not even the ordinary day-long sleep
        let old = Agent { state_since: now - 2 * day, ..a.clone() };
        assert_eq!(judge(&old, now, day, Worker::Protected, &st, &busy, &w), Err("workflow"));
        // every ordinary protection still applies
        let pinned = Store { pinned: [a.identity.clone()].into(), ..Default::default() };
        assert_eq!(judge(&a, now, day, done, &pinned, &busy, &w), Err("pinned"));
        assert_eq!(judge(&Agent { unread: true, ..a.clone() }, now, day, done, &st, &busy, &w), Err("unread"));
        assert_eq!(judge(&Agent { draft: Some(json!({"text": "x"})), ..a.clone() }, now, day, done, &st, &busy, &w), Err("draft"));
        assert_eq!(judge(&a, now, day, done, &st, &["W".to_string()].into(), &w), Err("thread"));
        assert_eq!(judge(&a, now, day, done, &st, &busy, &[a.handle.clone().unwrap()].into()), Err("watched"));
        let _ = std::fs::remove_file(&file);
    }

    // An unresolved worker remains protected after the ordinary idle cutoff too.
    #[test]
    fn early_sleep_needs_an_exact_quiet_session() {
        let now = now_ms();
        let (busy, w, st, day) = (HashSet::new(), HashSet::new(), Store::default(), 24 * 3_600_000);
        let (a, file) = finished_worker("guard", now, now - 40 * 60_000);
        let done = Worker::Done(now - 40 * 60_000);
        let cases: Vec<(Agent, &str)> = vec![
            (Agent { mapping_exact: false, ..a.clone() }, "identity"),
            (Agent { identity: "t_guard".into(), ..a.clone() }, "identity"),
            (Agent { queued: Some(json!({"phrase": "next"})), ..a.clone() }, "queued"),
            (Agent { needs_human: true, state: "idle".into(), ..a.clone() }, "needs_human"),
            (Agent { auth: Some(json!({"reason": "login"})), ..a.clone() }, "needs_human"),
            (Agent { stalled_since: Some(now - 60_000), ..a.clone() }, "error"),
            (Agent { decisions: json!([{"id": 1, "text": "pick"}]), ..a.clone() }, "decisions"),
            (Agent { commit_check: Some(json!({"missing": ["abc"]})), ..a.clone() }, "commit_check"),
            (Agent { subagents: Some(json!([{"running": true}])), ..a.clone() }, "subagents"),
        ];
        for (x, why) in cases {
            assert_eq!(judge(&x, now, day, done, &st, &busy, &w), Err(why));
            let old = Agent { state_since: now - 2 * day, ..x };
            let long_done = Worker::Done(old.state_since + 60_000);
            assert_eq!(judge(&old, now, day, long_done, &st, &busy, &w), Err(why));
        }
        assert_eq!(judge(&Agent { needs_human: true, ..a.clone() }, now, day, done, &st, &busy, &w), Ok(true));
        assert_eq!(judge(&Agent { last_answer_at: Some(now - 1000), ..a.clone() }, now, day, done, &st, &busy, &w), Err("recent"));
        // answered decisions do not hold it
        assert_eq!(judge(&Agent { decisions: json!([{"id": 1}]), decisions_answered: true, ..a.clone() }, now, day, done, &st, &busy, &w), Ok(true));
        let _ = std::fs::remove_file(&file);
    }

    // a follow-up, a later job, a wake, a btw question or another assignment in the same
    // terminal after the completion: the ordinary policy, never a shorter one
    #[test]
    fn a_resumed_or_reassigned_worker_keeps_the_ordinary_policy() {
        let now = now_ms();
        let t = now - 40 * 60_000;
        let (a, file) = finished_worker("resume", now, t);
        let st = Store::default();
        assert_eq!(worker_kind(None, &a, &st, || true), Worker::Ordinary);
        assert_eq!(worker_kind(Some(0), &a, &st, || true), Worker::Protected);
        assert_eq!(worker_kind(Some(-5), &a, &st, || true), Worker::Protected);
        assert_eq!(worker_kind(Some(t), &a, &st, || true), Worker::Done(t));
        assert_eq!(worker_kind(Some(t), &a, &st, || false), Worker::Ordinary);
        assert_eq!(worker_kind(Some(t), &Agent { last_human_at: Some(t + 1), ..a.clone() }, &st, || true), Worker::Ordinary);
        assert_eq!(worker_kind(Some(t), &Agent { last_answer_at: Some(t + 1), ..a.clone() }, &st, || true), Worker::Done(t));
        assert_eq!(worker_kind(Some(t), &Agent { interrupted_at: Some(t + 1), ..a.clone() }, &st, || true), Worker::Ordinary);
        assert_eq!(worker_kind(Some(t), &Agent { state_since: t + 1, ..a.clone() }, &st, || true), Worker::Done(t));
        let woken = Store { woken: [(a.identity.clone(), t + 1)].into(), ..Default::default() };
        assert_eq!(worker_kind(Some(t), &a, &woken, || true), Worker::Ordinary);
        // a btw question asked after the completion
        let dir = crate::btw::dir(&file);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("entry-1.json"),
            json!({"id": "1", "question": "q", "answer": "", "status": "complete", "createdAt": t + 5, "updatedAt": t + 5}).to_string(),
        )
        .unwrap();
        assert_eq!(worker_kind(Some(t), &a, &st, || true), Worker::Ordinary);
        let _ = std::fs::remove_dir_all(file.with_extension(""));
        let _ = std::fs::remove_file(&file);
    }

    #[test]
    fn a_vanished_agent_stays_asleep_but_a_session_switch_does_not() {
        let file = std::env::temp_dir().join(format!("adash-vanish-{}.jsonl", std::process::id()));
        std::fs::write(&file, "").unwrap();
        let a = Agent {
            name: "V".into(),
            identity: file.to_string_lossy().into(),
            handle: Some("t_vanish01".into()),
            session_path: Some(file.clone()),
            mapping_exact: true,
            ..Default::default()
        };
        SEEN.plock().insert(a.identity.clone(), (a.clone(), "/tmp".into(), vec!["omp".into()]));
        // the same terminal now runs another session: not vanished
        let other = Agent { identity: "other".into(), handle: Some("t_vanish01".into()), ..Default::default() };
        keep_vanished(&Snapshot { agents: vec![other], ..Default::default() });
        assert!(!Store::load().asleep.contains_key(&a.identity));
        SEEN.plock().insert(a.identity.clone(), (a.clone(), "/tmp".into(), vec!["omp".into()]));
        keep_vanished(&Snapshot::default());
        assert_eq!(Store::load().asleep[&a.identity]["vanished"], true);
        let _ = std::fs::remove_file(path());
        let _ = std::fs::remove_file(&file);
    }
}
