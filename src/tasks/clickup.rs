//! ClickUp backend (`[tasks] backend = "clickup"`).
//!
//! - The list: open tasks of `[tasks] clickupLists` assigned to `clickupUser`, subtasks
//!   included (`GET /list/{id}/task`), cached in memory and in `clickup_tasks.json` in the state
//!   directory with the same refresh, forced-refresh, back-off and 429 rules as Morgen's list.
//!   Each list's statuses (`GET /list/{id}`) are read again every 10 minutes.
//! - An agent attached to a task is a task comment whose first line is
//!   `🤖 adash: host=<label> handle=<t_xxxxxxxx> at=<ISO-8601 UTC>`. Comments are read only for
//!   tasks in one of the two agent stages, again when the task changed or after 10 minutes, at
//!   most 5 per list per refresh; links made on this host also come from its own records.
//! - Stages: `to do` → working → waiting → `완료` (or the closed status). The two agent stages
//!   are `[tasks] agentStatuses` (default `에이전트 작업 중` / `검토 대기`), names matched without
//!   case. The adash on the host that owns an attached terminal moves its task as the agent works
//!   (`tick`), and records what it last reported per handle in `clickup_agents.json`, so a
//!   restart never posts the same comment twice. A stage missing on the list is skipped (the
//!   comment still goes out) and named in `humanTasksStatus.warning`; a finished task (closed or
//!   done-type status) keeps its status.
//! - `[tasks] notifyCommand` runs with a JSON event on stdin when an attached agent waits, fails,
//!   ends or is attached.
//! - ClickUp allows 100 requests per minute per token, shared by everything using it: list,
//!   status and comment reads stop at 20 per minute per adash process; a 429 holds every call
//!   until `X-RateLimit-Reset`.
use super::*;
use crate::collect::{Agent, Snapshot};
use chrono::TimeZone;
use std::collections::{BTreeMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};

const API_CU: &str = "https://api.clickup.com/api/v2";

/// One of the two agent stages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    Working,
    Waiting,
}

/// The status names of the agent stages (`[tasks] agentStatuses`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stages {
    pub working: String,
    pub waiting: String,
}

impl Default for Stages {
    fn default() -> Self {
        Stages::from(&crate::config::AgentStatuses::default())
    }
}

impl From<&crate::config::AgentStatuses> for Stages {
    /// an empty name keeps the default
    fn from(a: &crate::config::AgentStatuses) -> Self {
        let d = crate::config::AgentStatuses::default();
        let pick = |s: &str, d: String| if s.trim().is_empty() { d } else { s.trim().to_string() };
        Stages { working: pick(&a.working, d.working), waiting: pick(&a.waiting, d.waiting) }
    }
}

impl Stages {
    pub fn current() -> Stages {
        Stages::from(&crate::config::get().tasks.agent_statuses)
    }

    pub fn name(&self, s: Stage) -> &str {
        match s {
            Stage::Working => &self.working,
            Stage::Waiting => &self.waiting,
        }
    }

    /// `status` (any case) is one of the two stages.
    pub fn contains(&self, status: &str) -> bool {
        let s = status.trim().to_lowercase();
        s == self.working.to_lowercase() || s == self.waiting.to_lowercase()
    }
}

pub const STAGE_DONE: &str = "완료";
pub const STAGE_TODO: &str = "to do";
/// how long the lists' statuses are trusted
const STATUSES_TTL_MS: i64 = 600_000;
/// how long the links read from a task's comments are trusted when the task did not change
const LINKS_TTL_MS: i64 = 600_000;
/// comment reads per configured list and refresh
const COMMENT_READS_PER_LIST: usize = 5;
/// list / status / comment reads per minute (writes are not held back)
const BACKGROUND_PER_MIN: usize = 20;
/// longest snippet sent in a comment or to the notify hook (characters)
pub const SNIPPET_MAX: usize = 1500;
/// an agent seen on its terminal counts as gone after this long without it
const GONE_AFTER_MS: i64 = 60_000;
/// an agent never seen counts as gone this long after its attach
const UNSEEN_GONE_AFTER_MS: i64 = 600_000;
const HOOK_TIMEOUT_S: u64 = 30;
/// task pages (100 tasks each) read per list
const MAX_PAGES: u32 = 5;
/// task fields kept in the cache
const KEEP_CU: [&str; 8] = ["id", "name", "due_date", "date_updated", "date_closed", "url", "parent", "status"];
/// gone records are forgotten after this long
const TRACK_KEEP_MS: i64 = 30 * 86_400_000;

// ---------------------------------------------------------------------------------------------
// configuration

pub fn credentials_path() -> PathBuf {
    match crate::config::get().tasks.clickup_credentials.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(p) => crate::config::expand(p),
        None => crate::util::home().join(".config/clickup-cli/config.toml"),
    }
}

fn token() -> Result<String, String> {
    let p = credentials_path();
    let t = std::fs::read_to_string(&p).map_err(|e| format!("{}: {e}", p.display()))?;
    let v: toml::Table = t.parse().map_err(|e| format!("{}: {e}", p.display()))?;
    v.get("auth")
        .and_then(|a| a.get("token"))
        .and_then(|t| t.as_str())
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(String::from)
        .ok_or_else(|| format!("{}: no [auth] token", p.display()))
}

fn lists() -> Vec<String> {
    crate::config::get().tasks.clickup_lists.clone()
}

fn user() -> String {
    crate::config::get().tasks.clickup_user.clone()
}

/// `[tasks] timeZone` (None: this machine's zone).
fn tz() -> Option<chrono_tz::Tz> {
    crate::config::get().tasks.time_zone.as_deref().and_then(|z| z.trim().parse().ok())
}

// ---------------------------------------------------------------------------------------------
// rate budget

static CALLS: LazyLock<Mutex<VecDeque<i64>>> = LazyLock::new(|| Mutex::new(VecDeque::new()));

fn recent_calls(q: &mut VecDeque<i64>, now: i64) -> usize {
    while q.front().is_some_and(|&t| now - t >= 60_000) {
        q.pop_front();
    }
    q.len()
}

/// A background read (list, statuses, comments) may run now.
fn background_ok(now: i64) -> bool {
    recent_calls(&mut CALLS.plock(), now) < BACKGROUND_PER_MIN
}

fn call_cu(r: &Req) -> Result<Value, Fail> {
    let tok = token().map_err(|e| Fail { kind: "config", msg: e, retry_after: None })?;
    {
        let now = now_ms();
        let mut q = CALLS.plock();
        recent_calls(&mut q, now);
        q.push_back(now);
    }
    run_curl(&curl_config_cu(r, &tok))
}

/// curl `-K -` config of a ClickUp request (the token stays off the command line).
pub fn curl_config_cu(r: &Req, token: &str) -> String {
    curl_config_at(API_CU, &format!("Authorization: {token}"), r)
}

// ---------------------------------------------------------------------------------------------
// requests

/// A due date: epoch ms and whether the time of day matters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Due {
    pub ms: i64,
    pub time: bool,
}

fn user_json(u: &str) -> Value {
    u.parse::<u64>().map(Value::from).unwrap_or_else(|_| json!(u))
}

pub fn tasks_req(list: &str, user: &str, page: u32) -> Req {
    Req {
        method: "GET",
        // no user: every open task of the list
        path: if user.is_empty() {
            format!("/list/{}/task?include_closed=false&subtasks=true&page={page}", urlenc(list))
        } else {
            format!("/list/{}/task?include_closed=false&subtasks=true&assignees%5B%5D={}&page={page}", urlenc(list), urlenc(user))
        },
        body: None,
    }
}

pub fn statuses_req(list: &str) -> Req {
    Req { method: "GET", path: format!("/list/{}", urlenc(list)), body: None }
}

pub fn task_req(id: &str) -> Req {
    Req { method: "GET", path: format!("/task/{}", urlenc(id)), body: None }
}

pub fn comments_req(id: &str) -> Req {
    Req { method: "GET", path: format!("/task/{}/comment", urlenc(id)), body: None }
}

pub fn create_req(list: &str, name: &str, user: &str, due: Option<Due>) -> Req {
    let mut b = json!({"name": name});
    if !user.is_empty() {
        b["assignees"] = json!([user_json(user)]);
    }
    if let Some(d) = due {
        b["due_date"] = json!(d.ms);
        b["due_date_time"] = json!(d.time);
    }
    post(&format!("/list/{}/task", urlenc(list)), b)
}

/// Patch: `due` Some(None) clears the due date.
pub fn update_req(id: &str, name: Option<&str>, due: Option<Option<Due>>, status: Option<&str>) -> Req {
    let mut b = json!({});
    if let Some(n) = name {
        b["name"] = json!(n);
    }
    match due {
        Some(Some(d)) => {
            b["due_date"] = json!(d.ms);
            b["due_date_time"] = json!(d.time);
        }
        Some(None) => b["due_date"] = Value::Null,
        None => {}
    }
    if let Some(s) = status {
        b["status"] = json!(s);
    }
    Req { method: "PUT", path: format!("/task/{}", urlenc(id)), body: Some(b) }
}

pub fn comment_req(id: &str, text: &str) -> Req {
    post(&format!("/task/{}/comment", urlenc(id)), json!({"comment_text": text, "notify_all": false}))
}

// ---------------------------------------------------------------------------------------------
// link comments

static COMMENT_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^🤖 adash: host=([A-Za-z0-9._-]+) handle=([A-Za-z0-9_]+) at=([0-9T:.+Z-]+)$").unwrap());

/// `🤖 adash: host=<label> handle=<handle> at=<ISO-8601 UTC seconds>`
pub fn link_comment(host: &str, handle: &str, at: chrono::DateTime<chrono::Utc>) -> String {
    format!("🤖 {}", link_line(host, handle, at))
}

/// The link a comment records: its first line, exactly in the `link_comment` form.
pub fn comment_link(text: &str) -> Option<Link> {
    let first = text.lines().next()?.trim_end();
    COMMENT_RE.captures(first).map(|c| Link { host: c[1].to_string(), handle: c[2].to_string(), at: c[3].to_string() })
}

/// Links in a `GET /task/{id}/comment` answer (newest first there), oldest first.
pub fn comment_links(v: &Value) -> Vec<Link> {
    v["comments"].as_array().into_iter().flatten().rev().filter_map(|c| comment_link(c["comment_text"].as_str().unwrap_or(""))).collect()
}

// ---------------------------------------------------------------------------------------------
// task mapping

fn ms_of(v: &Value) -> Option<i64> {
    v.as_str().and_then(|s| s.trim().parse().ok()).or_else(|| v.as_i64())
}

/// A ClickUp due (epoch ms) → (`YYYY-MM-DD`, `HH:MM` unless the start or end of the day) in `tz`.
pub fn due_local(ms: i64, tz: Option<chrono_tz::Tz>) -> (Option<String>, Option<String>) {
    let Some(utc) = chrono::DateTime::from_timestamp_millis(ms) else { return (None, None) };
    let s = match tz {
        Some(z) => utc.with_timezone(&z).format("%Y-%m-%dT%H:%M").to_string(),
        None => utc.with_timezone(&chrono::Local).format("%Y-%m-%dT%H:%M").to_string(),
    };
    due_parts(&s)
}

/// A due date from the dashboard (`YYYY-MM-DD` = the end of that day, or a local time) in `tz`.
pub fn due_ms(input: &str, tz: Option<chrono_tz::Tz>) -> Result<Due, String> {
    let local = due_input(input)?;
    let time = chrono::NaiveDate::parse_from_str(input.trim(), "%Y-%m-%d").is_err();
    let n = chrono::NaiveDateTime::parse_from_str(&local, "%Y-%m-%dT%H:%M:%S").map_err(|e| format!("due: {e}"))?;
    let ms = match tz {
        Some(z) => z.from_local_datetime(&n).earliest().map(|d| d.timestamp_millis()),
        None => chrono::Local.from_local_datetime(&n).earliest().map(|d| d.timestamp_millis()),
    };
    ms.map(|ms| Due { ms, time }).ok_or_else(|| format!("due: {local} does not exist in that time zone"))
}

/// A closed- or done-type status: the task is finished (not listed, never moved by an agent,
/// never picked to reopen it).
pub fn is_finished_type(ty: &Value) -> bool {
    ty == "closed" || ty == "done"
}

pub fn in_agent_stage(t: &Value, stages: &Stages) -> bool {
    stages.contains(t["status"]["status"].as_str().unwrap_or(""))
}

/// A ClickUp task → the `humanTasks` shape (plus `status`, `statusType`, `url`).
pub fn map_task(t: &Value, tz: Option<chrono_tz::Tz>, agents: &[Link]) -> Value {
    let title = t["name"].as_str().unwrap_or("");
    let (due, due_time) = ms_of(&t["due_date"]).map(|m| due_local(m, tz)).unwrap_or((None, None));
    json!({
        "id": t["id"],
        "title": title,
        "project": project_tag(title),
        "due": due,
        "dueTime": due_time,
        "done": is_finished_type(&t["status"]["type"]),
        "source": "clickup",
        "agents": agents,
        "status": t["status"]["status"],
        "statusType": t["status"]["type"],
        "url": t["url"],
    })
}

/// The cached part of a task: `KEEP_CU`, `status` as `{status, type}`, `list` as `{id}`.
fn trim_cu(t: &Value) -> Value {
    let mut o: serde_json::Map<String, Value> = KEEP_CU.iter().filter_map(|k| t.get(*k).map(|v| (k.to_string(), v.clone()))).collect();
    if let Some(s) = t.get("status") {
        o.insert("status".into(), json!({"status": s["status"], "type": s["type"]}));
    }
    if let Some(l) = t["list"]["id"].as_str() {
        o.insert("list".into(), json!({"id": l}));
    }
    Value::Object(o)
}

// ---------------------------------------------------------------------------------------------
// statuses

/// The list status named `want` (case-insensitive), else the first of `fallback_type`.
pub fn pick_status(statuses: &[Value], want: &str, fallback_type: Option<&str>) -> Option<String> {
    let name = |s: &Value| s["status"].as_str().unwrap_or("").to_string();
    let want = want.trim().to_lowercase();
    statuses.iter().find(|s| name(s).trim().to_lowercase() == want).or_else(|| fallback_type.and_then(|ty| statuses.iter().find(|s| s["type"] == ty))).map(name)
}

#[derive(Debug, PartialEq, Eq)]
pub enum Pick {
    /// set this status
    Set(String),
    /// already there
    Same,
    /// the task is finished (closed- or done-type status): its status stays
    Closed,
    /// the list has no such status
    Missing,
}

/// Moving a task now in `current` (`{status, type}`) to the stage `want`.
pub fn stage_change(current: &Value, statuses: &[Value], want: &str) -> Pick {
    if is_finished_type(&current["type"]) {
        return Pick::Closed;
    }
    match pick_status(statuses, want, None) {
        None => Pick::Missing,
        Some(s) if s.trim().to_lowercase() == current["status"].as_str().unwrap_or("").trim().to_lowercase() => Pick::Same,
        Some(s) => Pick::Set(s),
    }
}

/// One line naming the agent stages a configured list lacks.
pub fn stage_warning(statuses: &BTreeMap<String, Vec<Value>>, lists: &[String], stages: &Stages) -> Option<String> {
    lists.iter().find_map(|l| {
        let s = statuses.get(l)?;
        let missing: Vec<&str> = [stages.working.as_str(), stages.waiting.as_str()].into_iter().filter(|w| pick_status(s, w, None).is_none()).collect();
        (!missing.is_empty()).then(|| format!("ClickUp list {l} has no status {}: agent stage changes are skipped", missing.join(", ")))
    })
}

// ---------------------------------------------------------------------------------------------
// cache

#[derive(Serialize, Deserialize, Default, Clone, Debug)]
#[serde(default, rename_all = "camelCase")]
pub struct Links {
    /// the task's `date_updated` when its comments were read
    pub updated: String,
    pub at: i64,
    pub links: Vec<Link>,
}

#[derive(Serialize, Deserialize, Default, Clone, Debug)]
#[serde(default, rename_all = "camelCase")]
pub struct CuCache {
    #[serde(flatten)]
    pub base: Cache,
    /// list id → its statuses `[{status, type}]`
    pub statuses: BTreeMap<String, Vec<Value>>,
    pub statuses_at: i64,
    /// task id → the agent links in its comments
    pub links: BTreeMap<String, Links>,
}

impl CuCache {
    fn task(&mut self, id: &str) -> Option<&mut Value> {
        self.base.tasks.iter_mut().find(|t| t["id"] == id)
    }

    fn upsert(&mut self, t: Value) {
        match self.task(t["id"].as_str().unwrap_or("")) {
            Some(e) => *e = t,
            None => self.base.tasks.push(t),
        }
    }
}

static CU: LazyLock<Mutex<Option<CuCache>>> = LazyLock::new(|| Mutex::new(None));

fn cu_path() -> PathBuf {
    crate::platform::state_dir().join("clickup_tasks.json")
}

fn load_cu() -> CuCache {
    if cfg!(test) {
        return CuCache::default();
    }
    std::fs::read_to_string(cu_path()).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

static CU_EDITS: AtomicU64 = AtomicU64::new(0);

fn save_cu(c: &CuCache) {
    CU_EDITS.fetch_add(1, Ordering::SeqCst);
    if cfg!(test) {
        return;
    }
    let p = cu_path();
    if let Some(d) = p.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    if let Err(e) = crate::util::atomic_write(&p, serde_json::to_string(c).unwrap_or_default().as_bytes()) {
        eprintln!("adash: {}: {e}", p.display());
    }
}

fn with_cu<R>(f: impl FnOnce(&mut CuCache) -> R) -> R {
    let mut g = CU.plock();
    let c = g.get_or_insert_with(load_cu);
    f(c)
}

fn read_statuses(list: &str) -> Result<Vec<Value>, Fail> {
    let v = call_cu(&statuses_req(list))?;
    Ok(v["statuses"].as_array().into_iter().flatten().map(|s| json!({"status": s["status"], "type": s["type"]})).collect())
}

fn fetch_list(c: &mut CuCache, now: i64, force: bool) {
    let (lists, user) = (lists(), user());
    if lists.is_empty() {
        c.base.record_fail(now, &Fail { kind: "config", msg: "[tasks] clickupLists is empty".into(), retry_after: None });
        return;
    }
    let mut tasks: Vec<Value> = Vec::new();
    for l in &lists {
        for page in 0..MAX_PAGES {
            match call_cu(&tasks_req(l, &user, page)) {
                Ok(v) => {
                    // done-type statuses (done, cancelled) come back with include_closed=false; finished work is not listed
                    for t in v["tasks"].as_array().into_iter().flatten().filter(|t| !is_finished_type(&t["status"]["type"])) {
                        // a task in several lists once
                        if !tasks.iter().any(|x| x["id"] == t["id"]) {
                            tasks.push(trim_cu(t));
                        }
                    }
                    if v["last_page"] != false {
                        break;
                    }
                }
                Err(f) => {
                    c.base.record_fail(now, &f);
                    return;
                }
            }
        }
    }
    c.base.record_ok(now, tasks);
    if force || now - c.statuses_at >= STATUSES_TTL_MS || lists.iter().any(|l| !c.statuses.contains_key(l)) {
        let mut all = true;
        for l in &lists {
            match read_statuses(l) {
                Ok(s) => {
                    c.statuses.insert(l.clone(), s);
                }
                Err(f) => {
                    c.base.note_fail(now, &f);
                    all = false;
                    break;
                }
            }
        }
        if all {
            c.statuses_at = now;
        }
    }
    refresh_links(c, now, lists.len());
}

/// Comments are read for a task in an agent stage that changed since, or after `LINKS_TTL_MS`.
pub fn needs_comments(t: &Value, entry: Option<&Links>, now: i64, stages: &Stages) -> bool {
    in_agent_stage(t, stages) && entry.is_none_or(|e| e.updated != t["date_updated"].as_str().unwrap_or("") || now - e.at >= LINKS_TTL_MS)
}

fn refresh_links(c: &mut CuCache, now: i64, n_lists: usize) {
    let stages = Stages::current();
    let due: Vec<(String, String)> = c
        .base
        .tasks
        .iter()
        .filter(|t| needs_comments(t, c.links.get(t["id"].as_str().unwrap_or("")), now, &stages))
        .map(|t| (t["id"].as_str().unwrap_or("").to_string(), t["date_updated"].as_str().unwrap_or("").to_string()))
        .take(COMMENT_READS_PER_LIST * n_lists.max(1))
        .collect();
    for (id, updated) in due {
        if !background_ok(now) {
            break;
        }
        match call_cu(&comments_req(&id)) {
            Ok(v) => {
                c.links.insert(id, Links { updated, at: now, links: comment_links(&v) });
            }
            Err(f) => {
                c.base.note_fail(now, &f);
                break;
            }
        }
    }
    let open: HashSet<&str> = c.base.tasks.iter().filter_map(|t| t["id"].as_str()).collect();
    c.links.retain(|id, _| open.contains(id.as_str()));
}

/// Links of task `id`: from its comments, then this host's own records not among them.
pub fn task_links(comments: Option<&Links>, tracks: &Tracks, id: &str, host: &str) -> Vec<Link> {
    let mut out = comments.map(|l| l.links.clone()).unwrap_or_default();
    for t in tracks.values().filter(|t| t.task_id == id) {
        if !out.iter().any(|l| l.handle == t.handle && l.host == host) {
            out.push(Link { host: host.to_string(), handle: t.handle.clone(), at: t.at.clone() });
        }
    }
    out
}

fn relist_cu(force: bool) -> bool {
    let refresh = refresh_ms();
    let begin = |c: &mut CuCache, again: bool| {
        let now = now_ms();
        if !again {
            if !c.base.should_fetch(now, refresh, force) {
                return false;
            }
            // another adash process on this host (the CLI, the service) may have listed already
            let disk = load_cu();
            if disk.base.attempt_at > c.base.attempt_at {
                *c = disk;
            }
            if !c.base.should_fetch(now, refresh, force) {
                return false;
            }
        }
        if c.base.retry_at > now || !background_ok(now) {
            return false;
        }
        c.base.attempt_at = now;
        true
    };
    let new = relist(&CU, load_cu, &CU_EDITS, begin, |c| fetch_list(c, now_ms(), force));
    new.inspect(save_cu).is_some()
}

pub fn view(list: List) -> View {
    let refresh = refresh_ms();
    let fetched = list.run(
        || {
            let now = now_ms();
            with_cu(|c| c.base.should_fetch(now, refresh, false)) && background_ok(now)
        },
        relist_cu,
    );
    let now = now_ms();
    let tracks = load_tracks();
    let (host, lists, tz) = (host_label(), lists(), tz());
    with_cu(|c| {
        let nz = |x: i64| if x > 0 { json!(x) } else { Value::Null };
        let items = c
            .base
            .tasks
            .iter()
            .map(|t| {
                let id = t["id"].as_str().unwrap_or("");
                map_task(t, tz, &task_links(c.links.get(id), &tracks, id, &host))
            })
            .collect();
        let names: Vec<Value> = lists.first().and_then(|l| c.statuses.get(l)).into_iter().flatten().map(|s| s["status"].clone()).collect();
        View {
            items,
            status: json!({
                "backend": "clickup",
                "hostLabel": host,
                "fetchedAt": nz(c.base.fetched_at),
                "attemptAt": nz(c.base.attempt_at),
                "fetched": fetched,
                "error": c.base.error,
                "errorKind": c.base.error_kind,
                "retryAt": if c.base.retry_at > now { json!(c.base.retry_at) } else { Value::Null },
                "nextRefreshAt": c.base.next_auto_at(refresh),
                "refreshSecs": refresh / 1000,
                "lists": lists,
                "statuses": names,
                "warning": stage_warning(&c.statuses, &lists, &Stages::current()),
            }),
        }
    })
}

// ---------------------------------------------------------------------------------------------
// writes

/// A write's failure also shows on the list (a 429 holds list calls too).
fn wcall(r: &Req) -> Result<Value, ApiErr> {
    call_cu(r).map_err(|f| {
        note_shared_fail(&f);
        f.api()
    })
}

fn note_shared_fail(f: &Fail) {
    if matches!(f.kind, "rateLimited" | "auth" | "unreachable") {
        with_cu(|c| {
            c.base.note_fail(now_ms(), f);
            save_cu(c);
        });
    }
}

fn cached_cu(id: &str) -> Option<Value> {
    with_cu(|c| c.task(id).cloned())
}

/// The list a task lives in (its cached `list.id`, else the first configured list).
fn list_of(task: Option<&Value>) -> String {
    task.and_then(|t| t["list"]["id"].as_str().map(String::from)).or_else(|| lists().first().cloned()).unwrap_or_default()
}

fn statuses_of(list: &str) -> Result<Vec<Value>, Fail> {
    if let Some(s) = with_cu(|c| c.statuses.get(list).cloned()) {
        return Ok(s);
    }
    let s = read_statuses(list)?;
    with_cu(|c| {
        c.statuses.insert(list.to_string(), s.clone());
        save_cu(c);
    });
    Ok(s)
}

fn set_cached_status(id: &str, statuses: &[Value], name: &str) {
    let ty = statuses.iter().find(|s| s["status"] == name).map(|s| s["type"].clone()).unwrap_or(Value::Null);
    with_cu(|c| {
        if let Some(t) = c.task(id) {
            t["status"] = json!({"status": name, "type": ty});
        }
        save_cu(c);
    });
}

/// `POST /api/human-tasks {title, project?, due?}`: a task in the first list, assigned to you.
pub fn create(j: &Value) -> Result<Value, ApiErr> {
    let mut title = j["title"].as_str().unwrap_or("").trim().to_string();
    if title.is_empty() {
        return Err((400, "title required".into()));
    }
    if let Some(p) = j["project"].as_str().map(str::trim).filter(|p| !p.is_empty()) {
        if project_tag(&title).is_empty() {
            title = set_tag(&title, p);
        }
    }
    let tz = tz();
    let due = j["due"].as_str().filter(|s| !s.trim().is_empty()).map(|s| due_ms(s, tz)).transpose().map_err(|e| (400, e))?;
    let list = lists().first().cloned().ok_or((500, "[tasks] clickupLists is empty".to_string()))?;
    let t = wcall(&create_req(&list, &title, &user(), due))?;
    if t["id"].as_str().is_none() {
        return Err((502, "ClickUp: create returned no id".into()));
    }
    let t = trim_cu(&t);
    with_cu(|c| {
        c.upsert(t.clone());
        save_cu(c);
    });
    Ok(map_task(&t, tz, &[]))
}

/// `PATCH /api/human-tasks/{id} {done?, title?, due?, project?}`: done = the list's closed
/// status (`완료` first), not done = `to do` (else the open status).
pub fn patch(id: &str, j: &Value) -> Result<Value, ApiErr> {
    let old = cached_cu(id);
    let old_title = old.as_ref().and_then(|t| t["name"].as_str()).unwrap_or("").to_string();
    let tz = tz();
    if let Some(d) = j["done"].as_bool() {
        let list = list_of(old.as_ref());
        let st = statuses_of(&list).map_err(|f| {
            note_shared_fail(&f);
            f.api()
        })?;
        let target = if d { pick_status(&st, STAGE_DONE, Some("closed")) } else { pick_status(&st, STAGE_TODO, Some("open")) }
            .ok_or_else(|| (409, format!("ClickUp list {list} has no {} status", if d { "closed" } else { "open" })))?;
        wcall(&update_req(id, None, None, Some(&target)))?;
        set_cached_status(id, &st, &target);
    }
    let mut name = j["title"].as_str().map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    if let Some(p) = j["project"].as_str() {
        name = Some(set_tag(name.as_deref().unwrap_or(&old_title), p));
    }
    let due: Option<Option<Due>> = match j.get("due") {
        None => None,
        Some(v) => Some(v.as_str().filter(|s| !s.trim().is_empty()).map(|s| due_ms(s, tz)).transpose().map_err(|e| (400, e))?),
    };
    if name.is_some() || due.is_some() {
        wcall(&update_req(id, name.as_deref(), due, None))?;
        with_cu(|c| {
            if let Some(t) = c.task(id) {
                if let Some(n) = &name {
                    t["name"] = json!(n);
                }
                if let Some(d) = due {
                    t["due_date"] = d.map(|d| json!(d.ms.to_string())).unwrap_or(Value::Null);
                }
            }
            save_cu(c);
        });
    }
    Ok(cached_cu(id).map(|t| map_task(&t, tz, &[])).unwrap_or_else(|| json!({"id": id, "source": "clickup"})))
}

/// Move task `id` (in `list`) to the agent stage `stage`. `Ok(Some(why))` when the status stays
/// (finished task, missing stage).
fn set_stage(id: &str, list: &str, stage: Stage) -> Result<Option<String>, Fail> {
    let stages = Stages::current();
    let want = stages.name(stage);
    let (loaded, cur) = with_cu(|c| (c.base.fetched_at > 0, c.task(id).map(|t| t["status"].clone())));
    let current = match (loaded, cur) {
        (_, Some(s)) => s,
        (true, None) => return Ok(Some(format!("task {id} is not open: status left as it is"))),
        (false, None) => call_cu(&task_req(id))?["status"].clone(),
    };
    let statuses = statuses_of(list)?;
    match stage_change(&current, &statuses, want) {
        Pick::Set(s) => {
            call_cu(&update_req(id, None, None, Some(&s)))?;
            set_cached_status(id, &statuses, &s);
            Ok(None)
        }
        Pick::Same => Ok(None),
        Pick::Closed => Ok(Some(format!("task {id} is finished: status left as it is"))),
        Pick::Missing => Ok(Some(format!("ClickUp list {list} has no status {want}"))),
    }
}

/// `POST /api/human-tasks/{id}/attach {cwd, harness?, model?, effort?, project?, extra?, focus?}`: start an agent
/// in `cwd` with the task as its first message, post the link comment, move the task to
/// `에이전트 작업 중`, record the handle for `tick` and run the notify hook.
pub fn attach(id: &str, j: &Value) -> Result<crate::launch::Launched, ApiErr> {
    let (harness, model, effort) = crate::launch::task_choice(j)?;
    let cwd = j["cwd"].as_str().map(str::trim).filter(|c| !c.is_empty()).ok_or((400, "cwd required".to_string()))?;
    let task = wcall(&task_req(id))?;
    if task["id"] != id {
        return Err((502, "ClickUp: unexpected task answer".into()));
    }
    let title = task["name"].as_str().unwrap_or("").to_string();
    let desc = task["text_content"].as_str().or(task["description"].as_str()).unwrap_or("").to_string();
    let prompt = task_prompt(&title, &desc, j["extra"].as_str().unwrap_or(""));
    let mut l = crate::launch::task_session(
        cwd,
        &harness,
        model.as_deref(),
        effort.as_deref(),
        j["project"].as_str(),
        &title,
        &prompt,
        j["focus"].as_bool().unwrap_or(false),
    )?;
    let handle = l.body["handle"].as_str().unwrap_or("").to_string();
    let (host, now) = (host_label(), chrono::Utc::now());
    let line = link_comment(&host, &handle, now);
    let trimmed = trim_cu(&task);
    let track = Track {
        task_id: id.to_string(),
        task_title: title.clone(),
        task_url: task["url"].as_str().unwrap_or("").to_string(),
        list_id: list_of(Some(&trimmed)),
        handle: handle.clone(),
        at: now.to_rfc3339_opts(chrono::SecondsFormat::Secs, false),
        attached_at: now.timestamp_millis(),
        reported: "working".into(),
        ..Default::default()
    };
    // recorded first: this host's `tick` owns the agent even when the writes below fail
    update_tracks(|t| {
        t.insert(handle.clone(), track.clone());
    });
    with_cu(|c| {
        if !is_finished_type(&trimmed["status"]["type"]) {
            c.upsert(trimmed.clone());
        }
        save_cu(c);
    });
    let mut errors = Vec::new();
    match wcall(&comment_req(id, &format!("{line}\n{harness} · {cwd}"))) {
        Ok(_) => with_cu(|c| {
            let link = Link { host: host.clone(), handle: handle.clone(), at: track.at.clone() };
            c.links.entry(id.to_string()).or_default().links.push(link);
            save_cu(c);
        }),
        Err(e) => errors.push(e.1),
    }
    match set_stage(id, &track.list_id, Stage::Working) {
        Ok(Some(w)) => l.body["statusWarning"] = json!(w),
        Ok(None) => {}
        Err(f) => {
            note_shared_fail(&f);
            errors.push(f.api().1);
        }
    }
    run_hook(payload("attached", &track, &host, &prompt));
    if !errors.is_empty() {
        l.body["linkError"] = json!(errors.join("; "));
    }
    l.body["taskId"] = json!(id);
    l.body["taskUrl"] = json!(track.task_url);
    l.body["link"] = json!(line);
    Ok(l)
}

// ---------------------------------------------------------------------------------------------
// agent tracks and the transition engine

/// An agent attached on this host, with what was last reported for it.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct Track {
    pub task_id: String,
    pub task_title: String,
    pub task_url: String,
    pub list_id: String,
    pub handle: String,
    /// the agent's name once seen on its terminal
    pub agent_name: String,
    /// the link's `at` (ISO-8601 UTC) and the same time in ms
    pub at: String,
    pub attached_at: i64,
    /// last reported: working | waiting | error | gone
    pub reported: String,
    /// seen on its terminal at least once / seen working at least once
    pub seen: bool,
    pub seen_working: bool,
    /// first poll without the agent on its terminal
    pub absent_since: Option<i64>,
}

/// handle → track
pub type Tracks = BTreeMap<String, Track>;

static TRACKS_LOCK: Mutex<()> = Mutex::new(());

fn tracks_path() -> PathBuf {
    crate::platform::state_dir().join("clickup_agents.json")
}

fn load_tracks() -> Tracks {
    if cfg!(test) {
        return Tracks::new();
    }
    std::fs::read_to_string(tracks_path()).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

/// Read, change and write the track file (re-read each time: the CLI may attach while the server runs).
fn update_tracks(f: impl FnOnce(&mut Tracks)) {
    if cfg!(test) {
        return;
    }
    let _g = TRACKS_LOCK.plock();
    let mut t = load_tracks();
    f(&mut t);
    let now = now_ms();
    t.retain(|_, x| x.reported != "gone" || now - x.attached_at < TRACK_KEEP_MS);
    let p = tracks_path();
    if let Some(d) = p.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    if let Err(e) = crate::util::atomic_write(&p, serde_json::to_string_pretty(&t).unwrap_or_default().as_bytes()) {
        eprintln!("adash: {}: {e}", p.display());
    }
}

/// What a poll saw on a track's terminal.
#[derive(Debug, Clone, PartialEq)]
pub enum Obs {
    Working {
        name: String,
    },
    /// any other state with the agent there (turn ended, question, prompt, idle)
    Waiting {
        name: String,
        message: String,
    },
    Error {
        name: String,
        message: String,
    },
    /// no agent on the terminal
    Absent,
}

pub fn obs_of(a: Option<&Agent>) -> Obs {
    let Some(a) = a else { return Obs::Absent };
    let name = a.name.clone();
    match a.state.as_str() {
        "working" => Obs::Working { name },
        "error" => {
            let message = a
                .last_error
                .as_ref()
                .map(|e| format!("{}{}", e.status.map(|s| format!("{s} ")).unwrap_or_default(), e.message))
                .unwrap_or_else(|| a.last_message.clone());
            Obs::Error { name, message }
        }
        _ => Obs::Waiting { name, message: a.last_message.clone() },
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    Stage(Stage),
    Comment(String),
    /// notify hook: event, snippet
    Notify(&'static str, String),
}

/// At most `n` characters (an ellipsis marks a cut).
pub fn clip(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        let mut t: String = s.chars().take(n.saturating_sub(1)).collect();
        t.push('…');
        t
    }
}

/// One poll of a track: its next state and what to do. Only changes are reported: a turn
/// ending after work (→ waiting stage + `🙋` comment), an error (→ waiting stage + `⚠️`), work
/// again (→ working stage), the terminal gone (`🛑`, last).
/// Comments are written in the dashboard's UI language (`en`).
pub fn step(t: &Track, o: &Obs, now: i64, en: bool) -> (Track, Vec<Action>) {
    let (wait, err, end) = if en { ("waiting for you", "error", "ended") } else { ("답 대기", "오류", "종료") };
    let mut n = t.clone();
    if t.reported == "gone" {
        return (n, Vec::new());
    }
    if let Obs::Working { name } | Obs::Waiting { name, .. } | Obs::Error { name, .. } = o {
        if !name.is_empty() {
            n.agent_name = name.clone();
        }
        n.seen = true;
        n.absent_since = None;
    }
    let who = if n.agent_name.is_empty() { n.handle.clone() } else { n.agent_name.clone() };
    let mut acts = Vec::new();
    match o {
        Obs::Working { .. } => {
            n.seen_working = true;
            if t.reported != "working" {
                n.reported = "working".into();
                acts.push(Action::Stage(Stage::Working));
            }
        }
        // a fresh agent may sit idle before its first prompt runs: only a turn after work counts
        Obs::Waiting { message, .. } => {
            if t.reported == "working" && t.seen_working {
                let snip = clip(message.trim(), SNIPPET_MAX);
                n.reported = "waiting".into();
                acts.push(Action::Stage(Stage::Waiting));
                acts.push(Action::Comment(if snip.is_empty() { format!("🙋 {who} {wait}") } else { format!("🙋 {who} {wait}\n\n{snip}") }));
                acts.push(Action::Notify("waiting", snip));
            }
        }
        Obs::Error { message, .. } => {
            if t.reported != "error" {
                let snip = clip(message.trim(), SNIPPET_MAX);
                n.reported = "error".into();
                acts.push(Action::Stage(Stage::Waiting));
                acts.push(Action::Comment(format!("⚠️ {who} {err}: {snip}")));
                acts.push(Action::Notify("error", snip));
            }
        }
        Obs::Absent => {
            let since = *n.absent_since.get_or_insert(now);
            let gone = if t.seen { now - since >= GONE_AFTER_MS } else { now - t.attached_at >= UNSEEN_GONE_AFTER_MS };
            if gone {
                n.reported = "gone".into();
                n.absent_since = None;
                acts.push(Action::Comment(format!("🛑 {who} {end}")));
                acts.push(Action::Notify("gone", String::new()));
            }
        }
    }
    (n, acts)
}

/// The notify hook's stdin.
pub fn payload(event: &str, t: &Track, host: &str, snippet: &str) -> Value {
    json!({
        "event": event,
        "taskId": t.task_id,
        "taskTitle": t.task_title,
        "taskUrl": t.task_url,
        "host": host,
        "handle": t.handle,
        "agentName": t.agent_name,
        "snippet": clip(snippet, SNIPPET_MAX),
    })
}

/// `[tasks] notifyCommand` with `p` on stdin, in the background (30 s limit, failures logged).
fn run_hook(p: Value) {
    let argv = crate::config::get().tasks.notify_command.clone();
    if argv.is_empty() || argv[0].trim().is_empty() || cfg!(test) {
        return;
    }
    std::thread::spawn(move || {
        let ev = p["event"].as_str().unwrap_or("").to_string();
        let mut cmd = crate::platform::timeout(HOOK_TIMEOUT_S);
        cmd.arg(crate::config::expand(&argv[0]))
            .args(&argv[1..])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped());
        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => return eprintln!("adash: notifyCommand ({ev}): {e}"),
        };
        if let Some(mut stdin) = child.stdin.take() {
            use std::io::Write;
            if let Err(e) = stdin.write_all(p.to_string().as_bytes()) {
                eprintln!("adash: notifyCommand ({ev}) stdin: {e}");
            }
        }
        match child.wait_with_output() {
            Ok(o) if o.status.success() => {}
            Ok(o) => eprintln!("adash: notifyCommand ({ev}) {}: {}", o.status, crate::util::truncate(String::from_utf8_lossy(&o.stderr).trim(), 300)),
            Err(e) => eprintln!("adash: notifyCommand ({ev}): {e}"),
        }
    });
}

static BUSY: AtomicBool = AtomicBool::new(false);

/// Each server poll: move the tasks of agents attached on this host (in the background, one
/// pass at a time).
pub fn tick(snap: &Snapshot) {
    if backend() != Backend::ClickUp || snap.at == 0 {
        return;
    }
    let obs: Vec<(String, Obs)> = load_tracks()
        .values()
        .filter(|t| t.reported != "gone")
        .map(|t| (t.handle.clone(), obs_of(snap.agents.iter().find(|a| a.handle.as_deref() == Some(t.handle.as_str())))))
        .collect();
    if obs.is_empty() || BUSY.swap(true, Ordering::SeqCst) {
        return;
    }
    let now = snap.at;
    std::thread::spawn(move || {
        drive(obs, now);
        BUSY.store(false, Ordering::SeqCst);
    });
}

fn drive(obs: Vec<(String, Obs)>, now: i64) {
    let host = host_label();
    for (handle, o) in obs {
        let Some(t) = load_tracks().get(&handle).cloned() else { continue };
        let (mut n, acts) = step(&t, &o, now, crate::server::UI_EN.load(std::sync::atomic::Ordering::Relaxed));
        if acts.is_empty() {
            if n != t {
                update_tracks(|x| {
                    x.insert(handle.clone(), n);
                });
            }
            continue;
        }
        // a 429 holds every call until its reset
        if with_cu(|c| c.base.retry_at > now_ms()) {
            break;
        }
        match execute(&n, &acts, &host) {
            Ok(()) => {}
            Err(f) if f.kind == "notFound" => {
                eprintln!("adash: ClickUp task {} is gone; no longer followed", n.task_id);
                n.reported = "gone".into();
            }
            Err(f) => {
                // nothing recorded: the next poll repeats the step (a stage already set is skipped)
                eprintln!("adash: ClickUp task {}: {}", n.task_id, f.msg);
                note_shared_fail(&f);
                break;
            }
        }
        update_tracks(|x| {
            x.insert(handle.clone(), n);
        });
    }
}

fn execute(t: &Track, acts: &[Action], host: &str) -> Result<(), Fail> {
    for a in acts {
        match a {
            Action::Stage(s) => {
                if let Some(w) = set_stage(&t.task_id, &t.list_id, *s)? {
                    eprintln!("adash: ClickUp: {w}");
                }
            }
            Action::Comment(text) => {
                call_cu(&comment_req(&t.task_id, text))?;
            }
            Action::Notify(ev, snip) => run_hook(payload(ev, t, host, snip)),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn st(name: &str, ty: &str) -> Value {
        json!({"status": name, "type": ty})
    }

    fn list() -> Vec<Value> {
        vec![st("to do", "open"), st("에이전트 작업 중", "custom"), st("검토 대기", "custom"), st("완료", "closed")]
    }

    #[test]
    fn link_comments_format_and_parse() {
        let at = chrono::DateTime::parse_from_rfc3339("2026-11-29T03:04:05Z").unwrap().with_timezone(&chrono::Utc);
        let c = link_comment("server", "t_9ab43de2", at);
        assert_eq!(c, "🤖 adash: host=server handle=t_9ab43de2 at=2026-11-29T03:04:05+00:00");
        let l = comment_link(&format!("{c}\nomp · /home/x")).unwrap();
        assert_eq!(l, Link { host: "server".into(), handle: "t_9ab43de2".into(), at: "2026-11-29T03:04:05+00:00".into() });
        // only the first line, only exactly that form
        assert!(comment_link(&format!("note\n{c}")).is_none());
        assert!(comment_link(&format!("see {c}")).is_none());
        assert!(comment_link("🤖 adash: host=server handle=t_1").is_none());
        assert!(comment_link("").is_none());
        // ClickUp lists comments newest first; links come out oldest first
        let v = json!({"comments": [
            {"comment_text": "🤖 adash: host=laptop handle=t_2 at=2026-11-29T05:00:00+00:00"},
            {"comment_text": "🙋 X 답 대기\n\nok"},
            {"comment_text": "🤖 adash: host=server handle=t_1 at=2026-11-29T04:00:00+00:00\nomp · /srv"}
        ]});
        let ls = comment_links(&v);
        assert_eq!(ls.iter().map(|l| l.handle.as_str()).collect::<Vec<_>>(), ["t_1", "t_2"]);
        assert!(comment_links(&json!({"comments": []})).is_empty());
        // this host's own records fill in what the comments miss
        let mut tracks = Tracks::new();
        tracks.insert("t_3".into(), Track { task_id: "a".into(), handle: "t_3".into(), at: "x".into(), ..Default::default() });
        tracks.insert("t_2".into(), Track { task_id: "a".into(), handle: "t_2".into(), ..Default::default() });
        tracks.insert("t_9".into(), Track { task_id: "b".into(), handle: "t_9".into(), ..Default::default() });
        let entry = Links { links: ls, ..Default::default() };
        let all = task_links(Some(&entry), &tracks, "a", "laptop");
        assert_eq!(all.iter().map(|l| (l.host.as_str(), l.handle.as_str())).collect::<Vec<_>>(), [("server", "t_1"), ("laptop", "t_2"), ("laptop", "t_3")]);
    }

    #[test]
    fn clickup_tasks_map_to_the_human_task_shape() {
        let seoul: chrono_tz::Tz = "Asia/Seoul".parse().unwrap();
        let shanghai: chrono_tz::Tz = "Asia/Shanghai".parse().unwrap();
        // 1796396340000 = 2026-12-04 23:59 in Seoul, 22:59 in Shanghai
        let t = json!({"id": "z8t8qh4r9h", "name": "[DMPNP2027] 발표 제목 송부", "due_date": "1796396340000",
            "status": {"status": "to-do", "type": "open"}, "url": "https://app.clickup.com/t/z8t8qh4r9h"});
        let m = map_task(&t, Some(seoul), &[]);
        assert_eq!(
            (m["id"].as_str(), m["project"].as_str(), m["due"].as_str(), m["done"].as_bool(), m["source"].as_str()),
            (Some("z8t8qh4r9h"), Some("DMPNP2027"), Some("2026-12-04"), Some(false), Some("clickup"))
        );
        assert!(m["dueTime"].is_null(), "end of day: no time");
        assert_eq!(
            (m["status"].as_str(), m["statusType"].as_str(), m["url"].as_str()),
            (Some("to-do"), Some("open"), Some("https://app.clickup.com/t/z8t8qh4r9h"))
        );
        assert_eq!(m["agents"], json!([]));
        assert_eq!(map_task(&t, Some(shanghai), &[])["dueTime"].as_str(), Some("22:59"));
        let m = map_task(&json!({"id": "c", "name": "no tag", "status": {"status": "완료", "type": "closed"}, "due_date": null}), None, &[]);
        assert_eq!((m["project"].as_str(), m["done"].as_bool()), (Some(""), Some(true)));
        assert!(m["due"].is_null());
        assert!(!is_finished_type(&json!("custom")) && !is_finished_type(&json!("open")));
        let d = Stages::default();
        assert!(in_agent_stage(&json!({"status": {"status": "검토 대기", "type": "custom"}}), &d));
        assert!(!in_agent_stage(&json!({"status": {"status": "to do", "type": "open"}}), &d));
        let custom = Stages { working: "in progress".into(), waiting: "검토 대기".into() };
        assert!(in_agent_stage(&json!({"status": {"status": "IN PROGRESS", "type": "custom"}}), &custom));
        assert!(!in_agent_stage(&json!({"status": {"status": "에이전트 작업 중", "type": "custom"}}), &custom));
        // done-type statuses (done, cancelled) are finished like the closed type
        for s in ["done", "cancelled"] {
            let t = json!({"id": "d", "name": "t", "status": {"status": s, "type": "done"}});
            assert_eq!(map_task(&t, None, &[])["done"].as_bool(), Some(true), "{s}");
            assert!(is_finished_type(&t["status"]["type"]));
        }
        // an empty configured name keeps the default
        let a = crate::config::AgentStatuses { working: " ".into(), waiting: "Review".into() };
        assert_eq!(Stages::from(&a), Stages { working: "에이전트 작업 중".into(), waiting: "Review".into() });
        // due input → ms in the zone: a bare date is the end of that day without a time
        assert_eq!(due_ms("2026-12-04", Some(seoul)).unwrap(), Due { ms: 1796396399000, time: false });
        assert_eq!(due_ms("2026-12-04T09:30", Some(seoul)).unwrap(), Due { ms: 1796344200000, time: true });
        assert!(due_ms("12/04", Some(seoul)).is_err());
        let trimmed =
            trim_cu(&json!({"id": "a", "name": "t", "status": {"status": "x", "type": "open", "color": "#fff"}, "list": {"id": "L", "name": "n"}, "tags": []}));
        assert_eq!(trimmed, json!({"id": "a", "name": "t", "status": {"status": "x", "type": "open"}, "list": {"id": "L"}}));
    }

    #[test]
    fn statuses_are_picked_without_case_and_never_out_of_closed() {
        let l = list();
        assert_eq!(pick_status(&l, "TO DO", Some("open")).as_deref(), Some("to do"));
        assert_eq!(pick_status(&l, STAGE_DONE, Some("closed")).as_deref(), Some("완료"));
        // the list as it is today: German defaults, no agent stages
        let de = vec![st("to-do", "open"), st("in bearbeitung", "custom"), st("vollständig", "closed")];
        assert_eq!(pick_status(&de, STAGE_TODO, Some("open")).as_deref(), Some("to-do"));
        assert_eq!(pick_status(&de, STAGE_DONE, Some("closed")).as_deref(), Some("vollständig"));
        assert_eq!(pick_status(&de, "에이전트 작업 중", None), None);
        let (w, r) = ("에이전트 작업 중", "검토 대기");
        let open = st("to do", "open");
        assert_eq!(stage_change(&open, &l, w), Pick::Set("에이전트 작업 중".into()));
        assert_eq!(stage_change(&st("에이전트 작업 중", "custom"), &l, w), Pick::Same);
        assert_eq!(stage_change(&st("완료", "closed"), &l, r), Pick::Closed);
        assert_eq!(stage_change(&open, &de, r), Pick::Missing);
        let d = Stages::default();
        let mut m = BTreeMap::new();
        m.insert("L".to_string(), de);
        let warn = stage_warning(&m, &["L".into()], &d).unwrap();
        assert!(warn.contains("에이전트 작업 중, 검토 대기"), "{warn}");
        m.insert("L".to_string(), list());
        assert_eq!(stage_warning(&m, &["L".into()], &d), None);
        assert_eq!(stage_warning(&BTreeMap::new(), &["L".into()], &d), None, "unknown statuses: no warning yet");
        // a personal list: a done-type and a closed-type status; agentStatuses = in progress / 검토 대기
        let rw = vec![st("to do", "open"), st("in progress", "custom"), st("done", "done"), st("cancelled", "done"), st("completed", "closed")];
        assert_eq!(pick_status(&rw, STAGE_DONE, Some("closed")).as_deref(), Some("completed"), "done = the closed type, not done-type");
        assert_eq!(pick_status(&rw, STAGE_TODO, Some("open")).as_deref(), Some("to do"));
        let only_done = vec![st("todo", "custom"), st("done", "done"), st("completed", "closed")];
        assert_eq!(pick_status(&only_done, STAGE_TODO, Some("open")), None, "a done-type status is never picked to reopen");
        let custom = Stages { working: "in progress".into(), waiting: "검토 대기".into() };
        m.insert("R".to_string(), rw.clone());
        assert_eq!(stage_warning(&m, &["R".into()], &custom).as_deref(), Some("ClickUp list R has no status 검토 대기: agent stage changes are skipped"));
        assert_eq!(stage_change(&st("to do", "open"), &rw, "In Progress"), Pick::Set("in progress".into()));
        assert_eq!(stage_change(&st("cancelled", "done"), &rw, "in progress"), Pick::Closed, "a done-type task keeps its status");
        let mut rw2 = rw;
        rw2.push(st("검토 대기", "custom"));
        m.insert("R".to_string(), rw2);
        assert_eq!(stage_warning(&m, &["R".into()], &custom), None);
    }

    fn working(n: &str) -> Obs {
        Obs::Working { name: n.into() }
    }

    fn waiting(m: &str) -> Obs {
        Obs::Waiting { name: "DEMO-OMP".into(), message: m.into() }
    }

    fn kinds(a: &[Action]) -> Vec<String> {
        a.iter()
            .map(|x| match x {
                Action::Stage(s) => format!("stage:{}", Stages::default().name(*s)),
                Action::Comment(c) => format!("comment:{}", c.lines().next().unwrap_or("")),
                Action::Notify(e, _) => format!("notify:{e}"),
            })
            .collect()
    }

    #[test]
    fn transitions_report_changes_once() {
        let t0 = Track { task_id: "a".into(), handle: "t_1".into(), attached_at: 1_000, reported: "working".into(), ..Default::default() };
        // idle before the first prompt runs: nothing
        let (t, a) = step(&t0, &waiting(""), 2_000, false);
        assert!(a.is_empty() && t.seen && !t.seen_working);
        // working: already reported at attach
        let (t, a) = step(&t, &working("DEMO-OMP"), 3_000, false);
        assert!(a.is_empty() && t.seen_working);
        assert_eq!(t.agent_name, "DEMO-OMP");
        // turn ends: review stage, comment with the message, hook
        let (t, a) = step(&t, &waiting("done, see PR"), 4_000, false);
        assert_eq!(kinds(&a), ["stage:검토 대기", "comment:🙋 DEMO-OMP 답 대기", "notify:waiting"]);
        assert_eq!(a[1], Action::Comment("🙋 DEMO-OMP 답 대기\n\ndone, see PR".into()));
        // still waiting: nothing again, also after a restart (the track is read back from disk)
        let t: Track = serde_json::from_str(&serde_json::to_string(&t).unwrap()).unwrap();
        assert!(step(&t, &waiting("done, see PR"), 5_000, false).1.is_empty());
        // working again: stage only
        let (t, a) = step(&t, &working("DEMO-OMP"), 6_000, false);
        assert_eq!(kinds(&a), ["stage:에이전트 작업 중"]);
        // error: review stage + error comment, once
        let (t, a) = step(&t, &Obs::Error { name: "DEMO-OMP".into(), message: "429 overloaded".into() }, 7_000, false);
        // an English dashboard writes English comments
        let en = step(&t0, &Obs::Error { name: "DEMO-OMP".into(), message: "429".into() }, 7_000, true).1;
        assert_eq!(en[1], Action::Comment("⚠️ DEMO-OMP error: 429".into()));
        assert_eq!(kinds(&a), ["stage:검토 대기", "comment:⚠️ DEMO-OMP 오류: 429 overloaded", "notify:error"]);
        assert!(step(&t, &Obs::Error { name: "DEMO-OMP".into(), message: "429 overloaded".into() }, 8_000, false).1.is_empty());
        // waiting right after an error: already in review, no second comment
        let (t, a) = step(&t, &waiting("x"), 9_000, false);
        assert!(a.is_empty());
        // terminal gone: only after a minute without it, then never again
        let (t, a) = step(&t, &Obs::Absent, 10_000, false);
        assert!(a.is_empty() && t.absent_since == Some(10_000));
        let (t2, a) = step(&t, &Obs::Absent, 10_000 + GONE_AFTER_MS - 1, false);
        assert!(a.is_empty());
        // back before the minute: not gone
        let (back, _) = step(&t2, &waiting("x"), 50_000, false);
        assert_eq!(back.absent_since, None);
        let (t, a) = step(&t2, &Obs::Absent, 10_000 + GONE_AFTER_MS, false);
        assert_eq!(kinds(&a), ["comment:🛑 DEMO-OMP 종료", "notify:gone"]);
        assert_eq!(t.reported, "gone");
        assert!(step(&t, &working("DEMO-OMP"), 99_000, false).1.is_empty());
        // never seen: gone ten minutes after the attach; the handle names it
        let (_, a) = step(&t0, &Obs::Absent, 1_000 + UNSEEN_GONE_AFTER_MS, false);
        assert_eq!(kinds(&a), ["comment:🛑 t_1 종료", "notify:gone"]);
        // long messages are cut to the snippet size
        let mut w = t0.clone();
        w.seen_working = true;
        let (_, a) = step(&w, &waiting(&"가".repeat(3000)), 2_000, false);
        let Action::Notify(_, snip) = &a[2] else { panic!() };
        assert_eq!(snip.chars().count(), SNIPPET_MAX);
    }

    #[test]
    fn notify_payload_has_the_contract_fields() {
        let t = Track {
            task_id: "z8t8qh4r9h".into(),
            task_title: "[DMPNP2027] 발표 제목 송부".into(),
            task_url: "https://app.clickup.com/t/z8t8qh4r9h".into(),
            handle: "t_9ab43de2".into(),
            agent_name: "DEMO-OMP".into(),
            ..Default::default()
        };
        let p = payload("waiting", &t, "server", &"x".repeat(2000));
        assert_eq!(
            p.as_object().unwrap().keys().map(String::as_str).collect::<Vec<_>>(),
            ["agentName", "event", "handle", "host", "snippet", "taskId", "taskTitle", "taskUrl"]
        );
        assert_eq!((p["event"].as_str(), p["host"].as_str(), p["agentName"].as_str()), (Some("waiting"), Some("server"), Some("DEMO-OMP")));
        assert_eq!(p["snippet"].as_str().unwrap().chars().count(), SNIPPET_MAX);
    }

    #[test]
    fn requests_are_built_as_clickup_expects() {
        let r = tasks_req("901234567", "4242", 0);
        assert_eq!((r.method, r.path.as_str()), ("GET", "/list/901234567/task?include_closed=false&subtasks=true&assignees%5B%5D=4242&page=0"));
        assert_eq!(statuses_req("L").path, "/list/L");
        assert_eq!(comments_req("a b").path, "/task/a%20b/comment");
        assert_eq!(task_req("x").path, "/task/x");
        let due = Due { ms: 1796396399000, time: false };
        assert_eq!(
            create_req("L", "[P] t", "4242", Some(due)),
            Req {
                method: "POST",
                path: "/list/L/task".into(),
                body: Some(json!({"name": "[P] t", "assignees": [4242u64], "due_date": 1796396399000i64, "due_date_time": false}))
            }
        );
        assert_eq!(create_req("L", "t", "abc", None).body, Some(json!({"name": "t", "assignees": ["abc"]})));
        assert_eq!(update_req("i", None, None, Some("완료")), Req { method: "PUT", path: "/task/i".into(), body: Some(json!({"status": "완료"})) });
        assert_eq!(update_req("i", Some("n"), Some(None), None).body, Some(json!({"name": "n", "due_date": null})));
        assert_eq!(update_req("i", None, Some(Some(Due { ms: 5, time: true })), None).body, Some(json!({"due_date": 5, "due_date_time": true})));
        assert_eq!(
            comment_req("i", "🙋 A 답 대기"),
            Req { method: "POST", path: "/task/i/comment".into(), body: Some(json!({"comment_text": "🙋 A 답 대기", "notify_all": false})) }
        );
        let c = curl_config_cu(&comment_req("i", "a \"b\"\nc"), "pk_TOKEN");
        assert!(c.contains("url = \"https://api.clickup.com/api/v2/task/i/comment\"\n") && c.contains("request = \"POST\"\n"), "{c}");
        assert!(c.contains("header = \"Authorization: pk_TOKEN\"\n"), "{c}");
        assert!(c.contains(r#"data-raw = "{\"comment_text\":\"a \\\"b\\\"\\nc\",\"notify_all\":false}""#), "{c}");
        assert!(!curl_config_cu(&task_req("i"), "k").contains("data-raw"));
        // a 429 waits for X-RateLimit-Reset
        assert_eq!(retry_after_at("HTTP/2 429\r\nx-ratelimit-remaining: 0\r\nx-ratelimit-reset: 1795892393\r\n", 1795892350), Some(43));
        assert_eq!(retry_after_at("x-ratelimit-reset: 10\n", 100), Some(1), "a reset in the past waits a second");
    }

    #[test]
    fn rate_budget_holds_background_reads() {
        let mut q = VecDeque::new();
        for i in 0..BACKGROUND_PER_MIN as i64 {
            q.push_back(1_000 + i);
        }
        assert_eq!(recent_calls(&mut q, 2_000), BACKGROUND_PER_MIN);
        assert_eq!(recent_calls(&mut q, 61_000), BACKGROUND_PER_MIN - 1, "a call a minute old no longer counts");
        let t = json!({"id": "a", "status": {"status": "검토 대기", "type": "custom"}, "date_updated": "5"});
        let d = Stages::default();
        assert!(needs_comments(&t, None, 0, &d));
        let fresh = Links { updated: "5".into(), at: 0, links: vec![] };
        assert!(!needs_comments(&t, Some(&fresh), LINKS_TTL_MS - 1, &d));
        assert!(needs_comments(&t, Some(&fresh), LINKS_TTL_MS, &d));
        assert!(needs_comments(&t, Some(&Links { updated: "4".into(), ..fresh.clone() }), 1, &d));
        assert!(!needs_comments(&json!({"status": {"status": "to do"}}), None, 0, &d), "comments only for tasks in an agent stage");
    }
}
