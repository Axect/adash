//! Your tasks ("내 할 일"). `[tasks] backend = "local"` keeps them in `meta.yaml`;
//! `"morgen"` and `"clickup"` read and write them through that service's API, so every host
//! running adash shows the same list (ClickUp: see the `clickup` module).
//!
//! Morgen backend:
//! - the list comes from `GET /v3/tasks/list`, cached in memory and in the state directory
//!   (`morgen_tasks.json`, shared with `adash ls`): at most one list call per `refreshSecs`
//!   (default 300) per host, a forced refresh at most every 15 s, a 429 waits for `Retry-After`,
//!   other failures back off from 60 s (doubling, capped at `refreshSecs`);
//! - writes (`POST /api/human-tasks`, `PATCH /api/human-tasks/{id}`) call create / close /
//!   reopen / update and patch the cached entry instead of listing again;
//! - agents attached to a task are recorded as lines appended to its description,
//!   `adash: host=<label> handle=<t_xxxxxxxx> at=<ISO-8601 UTC>` (one per attachment).
//!
//! HTTP goes through the `curl` program (no TLS library linked); the API key is handed to curl
//! on stdin (`-K -`), never on its command line.
use crate::meta::Meta;
use crate::util::{now_ms, LockExt};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
use std::sync::{LazyLock, Mutex};

pub type ApiErr = (u16, String);

pub mod clickup;

const API: &str = "https://api.morgen.so/v3";
/// least time between two forced list calls (refresh button)
pub const FORCE_GAP_MS: i64 = 15_000;
/// first wait after a failed list; doubles per failure, capped at the refresh period
pub const FAIL_BACKOFF_MS: i64 = 60_000;
/// wait after a 429 that names no `Retry-After`
const DEFAULT_RETRY_AFTER_S: u64 = 60;
/// task fields kept in the cache
const KEEP: [&str; 10] = ["id", "title", "description", "due", "timeZone", "progress", "priority", "updated", "taskListId", "integrationId"];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Backend {
    Local,
    Morgen,
    ClickUp,
}

/// `[tasks] backend`; unset: Morgen when its credentials file exists, else local.
pub fn backend() -> Backend {
    match crate::config::get().tasks.backend.as_deref() {
        Some("morgen") => Backend::Morgen,
        Some("clickup") => Backend::ClickUp,
        Some(_) => Backend::Local,
        None if cfg!(test) => Backend::Local,
        None if credentials_path().is_file() => Backend::Morgen,
        None => Backend::Local,
    }
}

/// The service name in error messages.
fn service() -> &'static str {
    match backend() {
        Backend::ClickUp => "ClickUp",
        _ => "Morgen",
    }
}

pub fn credentials_path() -> PathBuf {
    match crate::config::get().tasks.credentials.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(p) => crate::config::expand(p),
        None => crate::util::home().join(".config/morgen-skill/credentials.json"),
    }
}

fn api_key() -> Result<String, String> {
    let p = credentials_path();
    let t = std::fs::read_to_string(&p).map_err(|e| format!("{}: {e}", p.display()))?;
    let v: Value = serde_json::from_str(&t).map_err(|e| format!("{}: {e}", p.display()))?;
    v["api_key"].as_str().map(str::trim).filter(|k| !k.is_empty()).map(String::from).ok_or_else(|| format!("{}: no api_key", p.display()))
}

/// This host in link lines: `[tasks] hostLabel`, else the short hostname.
pub fn host_label() -> String {
    let raw = crate::config::get().tasks.host_label.clone().filter(|s| !s.trim().is_empty()).unwrap_or_else(hostname);
    clean_label(&raw)
}

fn clean_label(s: &str) -> String {
    let l: String = s.trim().chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') { c } else { '-' }).collect();
    if l.is_empty() {
        "host".into()
    } else {
        l
    }
}

fn hostname() -> String {
    let mut buf = [0u8; 256];
    // SAFETY: the buffer outlives the call and its length is passed
    let r = unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) };
    if r != 0 {
        return "host".into();
    }
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    let h = String::from_utf8_lossy(&buf[..end]).into_owned();
    h.split('.').next().unwrap_or("host").to_string()
}

/// `refreshSecs`, at least 60 s for Morgen (100 points per 15 min) and 30 s for ClickUp.
fn refresh_ms() -> i64 {
    let min = if backend() == Backend::ClickUp { 30 } else { 60 };
    crate::config::get().tasks.refresh_secs.max(min) as i64 * 1000
}

// ---------------------------------------------------------------------------------------------
// link lines

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Link {
    pub host: String,
    pub handle: String,
    pub at: String,
}

static LINK_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"adash: host=([A-Za-z0-9._-]+) handle=([A-Za-z0-9_]+) at=([0-9T:.+Z-]+)").unwrap());

/// Every link line in a description, in order.
pub fn parse_links(desc: &str) -> Vec<Link> {
    LINK_RE.captures_iter(desc).map(|c| Link { host: c[1].to_string(), handle: c[2].to_string(), at: c[3].to_string() }).collect()
}

fn is_link_line(l: &str) -> bool {
    l.trim_start().starts_with("adash: host=") && LINK_RE.is_match(l)
}

/// The description without its link lines (what an agent is told about the task).
pub fn strip_links(desc: &str) -> String {
    desc.lines().filter(|l| !is_link_line(l)).collect::<Vec<_>>().join("\n").trim().to_string()
}

pub fn link_line(host: &str, handle: &str, at: chrono::DateTime<chrono::Utc>) -> String {
    format!("adash: host={host} handle={handle} at={}", at.to_rfc3339_opts(chrono::SecondsFormat::Secs, false))
}

/// `desc` with `line` appended on its own line (the existing text is kept as it is).
pub fn append_link(desc: &str, line: &str) -> String {
    let d = desc.trim_end_matches(['\n', '\r', ' ', '\t']);
    if d.is_empty() {
        line.to_string()
    } else {
        format!("{d}\n{line}")
    }
}

/// First prompt of an agent attached to a task: title, description (no link lines), extra.
pub fn task_prompt(title: &str, desc: &str, extra: &str) -> String {
    let mut p = title.trim().to_string();
    for part in [strip_links(desc), extra.trim().to_string()] {
        if !part.is_empty() {
            p.push_str("\n\n");
            p.push_str(&part);
        }
    }
    p
}

// ---------------------------------------------------------------------------------------------
// task mapping

/// Text inside a leading `[TAG]` of the title, else "".
pub fn project_tag(title: &str) -> String {
    let t = title.trim_start();
    t.strip_prefix('[').and_then(|r| r.find(']').map(|e| r[..e].trim().to_string())).unwrap_or_default()
}

/// The title with its leading `[TAG]` replaced by `[project]` (removed for an empty project).
pub fn set_tag(title: &str, project: &str) -> String {
    let t = title.trim_start();
    let rest = match t.strip_prefix('[').and_then(|r| r.find(']').map(|e| &r[e + 1..])) {
        Some(r) => r.trim_start(),
        None => t,
    };
    let p = project.trim();
    if p.is_empty() {
        rest.to_string()
    } else {
        format!("[{p}] {rest}")
    }
}

/// Morgen `due` (local, no offset) → (`YYYY-MM-DD`, `HH:MM` unless it is the start or end of the day).
pub fn due_parts(due: &str) -> (Option<String>, Option<String>) {
    let date = due.get(..10).filter(|d| chrono::NaiveDate::parse_from_str(d, "%Y-%m-%d").is_ok()).map(String::from);
    let time = date
        .as_ref()
        .and(due.get(11..16))
        .filter(|t| chrono::NaiveTime::parse_from_str(t, "%H:%M").is_ok() && *t != "00:00" && *t != "23:59")
        .map(String::from);
    (date, time)
}

/// A due date from the dashboard (`YYYY-MM-DD` or `YYYY-MM-DDTHH:MM[:SS]`) → Morgen's local
/// datetime without offset (a bare date means the end of that day).
pub fn due_input(s: &str) -> Result<String, String> {
    let s = s.trim();
    if chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d").is_ok() {
        return Ok(format!("{s}T23:59:59"));
    }
    for f in ["%Y-%m-%dT%H:%M:%S", "%Y-%m-%dT%H:%M", "%Y-%m-%d %H:%M"] {
        if let Ok(d) = chrono::NaiveDateTime::parse_from_str(s, f) {
            return Ok(d.format("%Y-%m-%dT%H:%M:%S").to_string());
        }
    }
    Err(format!("due: {s} is not YYYY-MM-DD or YYYY-MM-DDTHH:MM"))
}

/// A Morgen task → the `humanTasks` shape.
pub fn map_task(t: &Value) -> Value {
    let title = t["title"].as_str().unwrap_or("");
    let (due, due_time) = t["due"].as_str().map(due_parts).unwrap_or((None, None));
    json!({
        "id": t["id"],
        "title": title,
        "project": project_tag(title),
        "due": due,
        "dueTime": due_time,
        "done": t["progress"] == "completed",
        "source": "morgen",
        "agents": parse_links(t["description"].as_str().unwrap_or("")),
    })
}

fn trim_task(t: &Value) -> Value {
    Value::Object(KEEP.iter().filter_map(|k| t.get(*k).map(|v| (k.to_string(), v.clone()))).collect())
}

// ---------------------------------------------------------------------------------------------
// requests

#[derive(Debug, PartialEq)]
pub struct Req {
    pub method: &'static str,
    pub path: String,
    pub body: Option<Value>,
}

fn post(path: &str, body: Value) -> Req {
    Req { method: "POST", path: path.into(), body: Some(body) }
}

fn urlenc(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

pub fn list_req() -> Req {
    Req { method: "GET", path: "/tasks/list?limit=1000".into(), body: None }
}

pub fn get_req(id: &str) -> Req {
    Req { method: "GET", path: format!("/tasks?id={}", urlenc(id)), body: None }
}

/// `due` is Morgen's local datetime; `timeZone` goes with it (never alone), floating when unknown.
pub fn create_req(title: &str, due: Option<&str>, tz: Option<&str>) -> Req {
    let mut b = json!({"title": title});
    if let Some(d) = due {
        b["due"] = json!(d);
        if let Some(z) = tz {
            b["timeZone"] = json!(z);
        }
    }
    post("/tasks/create", b)
}

pub fn close_req(id: &str) -> Req {
    post("/tasks/close", json!({"id": id}))
}

pub fn reopen_req(id: &str) -> Req {
    post("/tasks/reopen", json!({"id": id}))
}

/// Patch: `due` Some(None) clears the due date; `tz` is sent only together with a new due.
pub fn update_req(id: &str, title: Option<&str>, due: Option<Option<&str>>, tz: Option<&str>, description: Option<&str>) -> Req {
    let mut b = json!({"id": id});
    if let Some(t) = title {
        b["title"] = json!(t);
    }
    match due {
        Some(Some(d)) => {
            b["due"] = json!(d);
            if let Some(z) = tz {
                b["timeZone"] = json!(z);
            }
        }
        Some(None) => b["due"] = Value::Null,
        None => {}
    }
    if let Some(d) = description {
        b["description"] = json!(d);
    }
    post("/tasks/update", b)
}

fn curl_quote(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n").replace('\r', "\\r").replace('\t', "\\t"))
}

/// curl `-K -` config of a Morgen request (keeps the key and the body off the command line).
pub fn curl_config(r: &Req, key: &str) -> String {
    curl_config_at(API, &format!("Authorization: ApiKey {key}"), r)
}

/// curl `-K -` config of a request to `base` with the `auth` header line.
fn curl_config_at(base: &str, auth: &str, r: &Req) -> String {
    let mut c = format!(
        "url = {}\nrequest = {}\nheader = {}\nheader = \"Accept: application/json\"\n",
        curl_quote(&format!("{base}{}", r.path)),
        curl_quote(r.method),
        curl_quote(auth)
    );
    if let Some(b) = &r.body {
        c.push_str("header = \"Content-Type: application/json\"\n");
        c.push_str(&format!("data-raw = {}\n", curl_quote(&b.to_string())));
    }
    c
}

/// A failed call: `kind` = unreachable | rateLimited | auth | notFound | http | config.
#[derive(Debug, Clone, PartialEq)]
pub struct Fail {
    pub kind: &'static str,
    pub msg: String,
    pub retry_after: Option<u64>,
}

impl Fail {
    fn api(&self) -> ApiErr {
        let code = match self.kind {
            "rateLimited" => 429,
            "notFound" => 404,
            "config" => 500,
            _ => 502,
        };
        (code, format!("{}: {}", service(), self.msg))
    }
}

/// Seconds to wait after a 429: `Retry-After` (Morgen) or `X-RateLimit-Reset` (ClickUp, unix
/// seconds) against `now_s`.
pub fn retry_after_at(headers: &str, now_s: i64) -> Option<u64> {
    headers.lines().rev().find_map(|l| {
        let (k, v) = l.split_once(':')?;
        let (k, v) = (k.trim(), v.trim());
        if k.eq_ignore_ascii_case("retry-after") {
            v.parse::<u64>().ok()
        } else if k.eq_ignore_ascii_case("x-ratelimit-reset") {
            v.parse::<i64>().ok().map(|reset| (reset - now_s).clamp(1, 3600) as u64)
        } else {
            None
        }
    })
}

pub fn parse_retry_after(headers: &str) -> Option<u64> {
    retry_after_at(headers, chrono::Utc::now().timestamp())
}

/// HTTP status and body → JSON (empty / 204 → `{}`) or a classified failure.
pub fn classify(status: u16, body: &str, headers: &str) -> Result<Value, Fail> {
    let snippet = || crate::util::truncate(body.trim(), 200);
    match status {
        200..=299 => Ok(if body.trim().is_empty() { json!({}) } else { serde_json::from_str(body).unwrap_or_else(|_| json!({})) }),
        429 => {
            let ra = parse_retry_after(headers).unwrap_or(DEFAULT_RETRY_AFTER_S);
            Err(Fail { kind: "rateLimited", msg: format!("rate limited; retry in {ra} s"), retry_after: Some(ra) })
        }
        401 | 403 => Err(Fail { kind: "auth", msg: format!("credentials rejected (HTTP {status})"), retry_after: None }),
        404 => Err(Fail { kind: "notFound", msg: "task not found".into(), retry_after: None }),
        0 => Err(Fail { kind: "unreachable", msg: "no answer".into(), retry_after: None }),
        s => Err(Fail { kind: "http", msg: format!("HTTP {s}: {}", snippet()), retry_after: None }),
    }
}

fn call(r: &Req) -> Result<Value, Fail> {
    let key = api_key().map_err(|e| Fail { kind: "config", msg: e, retry_after: None })?;
    run_curl(&curl_config(r, &key))
}

/// Run curl with `config` on stdin (`-K -`) and classify its answer.
fn run_curl(config: &str) -> Result<Value, Fail> {
    let mut cmd = crate::platform::timeout(25);
    cmd.args(["curl", "-sS", "--connect-timeout", "8", "--max-time", "20", "-D", "/dev/stderr", "-o", "-", "-w", "\n%{http_code}", "-K", "-"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let unreachable = |m: String| Fail { kind: "unreachable", msg: m, retry_after: None };
    let mut child = cmd.spawn().map_err(|e| unreachable(format!("curl: {e}")))?;
    {
        use std::io::Write;
        let mut stdin = child.stdin.take().ok_or_else(|| unreachable("curl stdin".into()))?;
        stdin.write_all(config.as_bytes()).map_err(|e| unreachable(e.to_string()))?;
    }
    let out = child.wait_with_output().map_err(|e| unreachable(e.to_string()))?;
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    let err = String::from_utf8_lossy(&out.stderr).into_owned();
    let (body, code) = text.rsplit_once('\n').unwrap_or(("", text.as_str()));
    let status = code.trim().parse::<u16>().unwrap_or(0);
    if status == 0 {
        let why = err.lines().rfind(|l| l.starts_with("curl:")).unwrap_or("no answer").to_string();
        return Err(unreachable(why));
    }
    classify(status, body, &err)
}

// ---------------------------------------------------------------------------------------------
// cache

#[derive(Serialize, Deserialize, Default, Clone, Debug)]
#[serde(default, rename_all = "camelCase")]
pub struct Cache {
    /// open tasks of the last list (trimmed Morgen objects), patched by writes
    pub tasks: Vec<Value>,
    /// last successful list (ms), 0 = never
    pub fetched_at: i64,
    /// last list attempt (ms)
    pub attempt_at: i64,
    /// no list call before this (429 `Retry-After`)
    pub retry_at: i64,
    /// failed lists since the last success
    pub failures: u32,
    pub error: Option<String>,
    pub error_kind: Option<String>,
}

impl Cache {
    /// When the next list may run on its own (a page poll), in ms.
    pub fn next_auto_at(&self, refresh_ms: i64) -> i64 {
        if self.attempt_at == 0 {
            return self.retry_at;
        }
        let gap = if self.failures == 0 { refresh_ms } else { (FAIL_BACKOFF_MS << (self.failures - 1).min(10)).min(refresh_ms) };
        (self.attempt_at + gap).max(self.retry_at)
    }

    pub fn should_fetch(&self, now: i64, refresh_ms: i64, force: bool) -> bool {
        if now < self.retry_at {
            return false;
        }
        if force {
            return now - self.attempt_at >= FORCE_GAP_MS;
        }
        now >= self.next_auto_at(refresh_ms)
    }

    pub fn record_ok(&mut self, now: i64, tasks: Vec<Value>) {
        *self = Cache { tasks, fetched_at: now, attempt_at: now, ..Default::default() };
    }

    pub fn record_fail(&mut self, now: i64, f: &Fail) {
        self.attempt_at = now;
        self.failures += 1;
        self.note_fail(now, f);
    }

    /// Error state and 429 wait from any call (writes included), without counting a list attempt.
    pub fn note_fail(&mut self, now: i64, f: &Fail) {
        self.error = Some(f.msg.clone());
        self.error_kind = Some(f.kind.to_string());
        if let Some(ra) = f.retry_after {
            self.retry_at = self.retry_at.max(now + ra as i64 * 1000);
        }
    }

    fn entry(&mut self, id: &str) -> Option<&mut Value> {
        self.tasks.iter_mut().find(|t| t["id"] == id)
    }
}

static CACHE: LazyLock<Mutex<Option<Cache>>> = LazyLock::new(|| Mutex::new(None));

fn cache_path() -> PathBuf {
    crate::platform::state_dir().join("morgen_tasks.json")
}

fn load_disk() -> Cache {
    if cfg!(test) {
        return Cache::default();
    }
    std::fs::read_to_string(cache_path()).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

/// Counts changes of the cached tasks (see `relist`).
static EDITS: AtomicU64 = AtomicU64::new(0);

fn save_disk(c: &Cache) {
    EDITS.fetch_add(1, SeqCst);
    if cfg!(test) {
        return;
    }
    let p = cache_path();
    if let Some(d) = p.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    if let Err(e) = crate::util::atomic_write(&p, serde_json::to_string(c).unwrap_or_default().as_bytes()) {
        eprintln!("adash: {}: {e}", p.display());
    }
}

fn with_cache<R>(f: impl FnOnce(&mut Cache) -> R) -> R {
    let mut g = CACHE.plock();
    let c = g.get_or_insert_with(load_disk);
    f(c)
}

fn fetch_into(c: &mut Cache, now: i64) {
    match call(&list_req()) {
        Ok(v) => {
            let tasks: Vec<Value> = v["data"]["tasks"].as_array().into_iter().flatten().filter(|t| t["progress"] != "completed").map(trim_task).collect();
            c.record_ok(now, tasks);
        }
        Err(f) => c.record_fail(now, &f),
    }
}

/// Run `fetch` on a copy of the cache, so nobody waits on the lock for the network, and put the
/// result back. `begin` (under the lock) says whether a list is due and marks the attempt, which
/// keeps a second caller from listing too. A change made meanwhile (`edits` moved: you finished a
/// task) is newer than the list: list again instead of undoing it. Returns the new cache.
fn relist<C: Clone>(cache: &Mutex<Option<C>>, load: fn() -> C, edits: &AtomicU64, begin: impl Fn(&mut C, bool) -> bool, fetch: impl Fn(&mut C)) -> Option<C> {
    for round in 0..3 {
        let (mut copy, seen) = {
            let mut g = cache.plock();
            let c = g.get_or_insert_with(load);
            if !begin(c, round > 0) {
                return None;
            }
            (c.clone(), edits.load(SeqCst))
        };
        fetch(&mut copy);
        let mut g = cache.plock();
        if edits.load(SeqCst) == seen {
            *g = Some(copy.clone());
            return Some(copy);
        }
    }
    None
}

/// How a view may list the backend's tasks again.
#[derive(Clone, Copy, PartialEq)]
pub enum List {
    /// when due, before answering (the CLI)
    Due,
    /// when due, in the background: the answer is what is known now (the server's board, which
    /// must not wait for another service)
    Behind,
    /// now (the refresh button), unless a 429 wait or the 15 s gap forbids it
    Now,
}

impl List {
    /// Bring the cache up to date; true when this call listed. `due`: is a list due?
    fn run(self, due: impl FnOnce() -> bool, relist: fn(bool) -> bool) -> bool {
        match self {
            List::Due => relist(false),
            List::Now => relist(true),
            List::Behind => {
                if due() {
                    std::thread::spawn(move || {
                        if relist(false) {
                            crate::server::nudge_pages();
                        }
                    });
                }
                false
            }
        }
    }
}

/// Tasks for `/api/state` and `adash ls`, with the backend's status.
pub struct View {
    pub items: Vec<Value>,
    pub status: Value,
}

pub fn view(meta: &Meta, list: List) -> View {
    match backend() {
        Backend::Local => View {
            items: meta
                .human_tasks
                .iter()
                .map(|t| {
                    let mut v = json!(t);
                    v["source"] = json!("local");
                    v["agents"] = json!([]);
                    v
                })
                .collect(),
            status: json!({"backend": "local"}),
        },
        Backend::Morgen => morgen_view(list),
        Backend::ClickUp => clickup::view(list),
    }
}

fn morgen_relist(force: bool) -> bool {
    let refresh = refresh_ms();
    let begin = |c: &mut Cache, again: bool| {
        let now = now_ms();
        if !again {
            if !c.should_fetch(now, refresh, force) {
                return false;
            }
            // another adash process on this host (the CLI, the service) may have listed already
            let disk = load_disk();
            if disk.attempt_at > c.attempt_at {
                *c = disk;
            }
            if !c.should_fetch(now, refresh, force) {
                return false;
            }
        }
        c.attempt_at = now;
        c.retry_at <= now
    };
    let new = relist(&CACHE, load_disk, &EDITS, begin, |c| fetch_into(c, now_ms()));
    new.inspect(save_disk).is_some()
}

fn morgen_view(list: List) -> View {
    let refresh = refresh_ms();
    let fetched = list.run(|| with_cache(|c| c.should_fetch(now_ms(), refresh, false)), morgen_relist);
    let now = now_ms();
    with_cache(|c| {
        let nz = |x: i64| if x > 0 { json!(x) } else { Value::Null };
        View {
            items: c.tasks.iter().map(map_task).collect(),
            status: json!({
                "backend": "morgen",
                "hostLabel": host_label(),
                "fetchedAt": nz(c.fetched_at),
                "attemptAt": nz(c.attempt_at),
                "fetched": fetched,
                "error": c.error,
                "errorKind": c.error_kind,
                "retryAt": if c.retry_at > now { json!(c.retry_at) } else { Value::Null },
                "nextRefreshAt": c.next_auto_at(refresh),
                "refreshSecs": refresh / 1000,
            }),
        }
    })
}

/// A write's failure also shows on the list (a 429 holds list calls too).
fn write_call(r: &Req) -> Result<Value, ApiErr> {
    call(r).map_err(|f| {
        if f.kind == "rateLimited" || f.kind == "auth" || f.kind == "unreachable" {
            with_cache(|c| {
                c.note_fail(now_ms(), &f);
                save_disk(c);
            });
        }
        f.api()
    })
}

fn cached(id: &str) -> Option<Value> {
    with_cache(|c| c.entry(id).cloned())
}

fn patch_cache(id: &str, f: impl FnOnce(&mut Value)) -> Option<Value> {
    with_cache(|c| {
        let out = c.entry(id).map(|e| {
            f(e);
            e.clone()
        });
        save_disk(c);
        out
    })
}

fn tz_default() -> Option<String> {
    crate::config::get().tasks.time_zone.clone().filter(|z| !z.trim().is_empty())
}

/// `POST /api/human-tasks {title, project?, due?}` on Morgen (the project becomes a `[TAG]`).
pub fn create(j: &Value) -> Result<Value, ApiErr> {
    if backend() == Backend::ClickUp {
        return clickup::create(j);
    }
    let mut title = j["title"].as_str().unwrap_or("").trim().to_string();
    if title.is_empty() {
        return Err((400, "title required".into()));
    }
    if let Some(p) = j["project"].as_str().map(str::trim).filter(|p| !p.is_empty()) {
        if project_tag(&title).is_empty() {
            title = set_tag(&title, p);
        }
    }
    let due = j["due"].as_str().filter(|s| !s.trim().is_empty()).map(due_input).transpose().map_err(|e| (400, e))?;
    let tz = tz_default();
    let r = write_call(&create_req(&title, due.as_deref(), tz.as_deref()))?;
    let id = r["data"]["id"].as_str().or(r["id"].as_str()).ok_or((502, "Morgen: create returned no id".to_string()))?.to_string();
    let mut stub = json!({"id": id, "title": title, "description": "", "progress": "needs-action"});
    if let Some(d) = &due {
        stub["due"] = json!(d);
        if let Some(z) = &tz {
            stub["timeZone"] = json!(z);
        }
    }
    with_cache(|c| {
        c.tasks.push(stub.clone());
        save_disk(c);
    });
    Ok(map_task(&stub))
}

/// `PATCH /api/human-tasks/{id} {done?, title?, due?, project?}` on Morgen.
pub fn patch(id: &str, j: &Value) -> Result<Value, ApiErr> {
    if backend() == Backend::ClickUp {
        return clickup::patch(id, j);
    }
    let old = cached(id);
    let old_title = old.as_ref().and_then(|t| t["title"].as_str()).unwrap_or("").to_string();
    if let Some(d) = j["done"].as_bool() {
        write_call(&if d { close_req(id) } else { reopen_req(id) })?;
        patch_cache(id, |t| t["progress"] = json!(if d { "completed" } else { "needs-action" }));
    }
    let mut title = j["title"].as_str().map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    if let Some(p) = j["project"].as_str() {
        title = Some(set_tag(title.as_deref().unwrap_or(&old_title), p));
    }
    let due: Option<Option<String>> = match j.get("due") {
        None => None,
        Some(v) => Some(v.as_str().filter(|s| !s.trim().is_empty()).map(due_input).transpose().map_err(|e| (400, e))?),
    };
    if title.is_some() || due.is_some() {
        let tz = old.as_ref().and_then(|t| t["timeZone"].as_str().map(String::from)).or_else(tz_default);
        write_call(&update_req(id, title.as_deref(), due.as_ref().map(|d| d.as_deref()), tz.as_deref(), None))?;
        patch_cache(id, |t| {
            if let Some(s) = &title {
                t["title"] = json!(s);
            }
            if let Some(d) = &due {
                t["due"] = json!(d);
                if d.is_some() {
                    if let Some(z) = &tz {
                        t["timeZone"] = json!(z);
                    }
                }
            }
        });
    }
    Ok(cached(id).map(|t| map_task(&t)).unwrap_or_else(|| json!({"id": id, "source": "morgen"})))
}

/// One task, read fresh (its description is appended to, never replaced from a stale copy).
fn fetch_task(id: &str) -> Result<Value, ApiErr> {
    let v = write_call(&get_req(id))?;
    let found = [&v["data"]["task"], &v["data"], &v["task"], &v].into_iter().find(|t| t["id"] == id).cloned();
    found.ok_or((502, "Morgen: unexpected task answer".to_string()))
}

/// `POST /api/human-tasks/{id}/attach {cwd, harness?, model?, effort?, project?, extra?, focus?}`: start an agent
/// in `cwd` with the task as its first message, then append a link line to the task.
pub fn attach(id: &str, j: &Value) -> Result<crate::launch::Launched, ApiErr> {
    match backend() {
        Backend::ClickUp => return clickup::attach(id, j),
        Backend::Morgen => {}
        Backend::Local => return Err((409, "attaching agents needs [tasks] backend = \"clickup\" or \"morgen\"".into())),
    }
    let (harness, model, effort) = crate::launch::task_choice(j)?;
    let cwd = j["cwd"].as_str().map(str::trim).filter(|c| !c.is_empty()).ok_or((400, "cwd required".to_string()))?;
    let task = fetch_task(id)?;
    let title = task["title"].as_str().unwrap_or("").to_string();
    let desc = task["description"].as_str().unwrap_or("").to_string();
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
    let line = link_line(&host_label(), &handle, chrono::Utc::now());
    let new_desc = append_link(&desc, &line);
    match write_call(&update_req(id, None, None, None, Some(&new_desc))) {
        Ok(_) => {
            let fresh = trim_task(&task);
            with_cache(|c| {
                match c.entry(id) {
                    Some(e) => e["description"] = json!(new_desc),
                    None => {
                        let mut t = fresh;
                        t["description"] = json!(new_desc);
                        c.tasks.push(t);
                    }
                }
                save_disk(c);
            });
        }
        Err(e) => l.body["linkError"] = json!(e.1),
    }
    l.body["taskId"] = json!(id);
    l.body["link"] = json!(line);
    Ok(l)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_list_never_undoes_what_you_changed_while_it_ran() {
        let cache = Mutex::new(Some(vec!["a", "b"]));
        let (edits, lists) = (AtomicU64::new(0), AtomicU64::new(0));
        let new = relist(
            &cache,
            Vec::new,
            &edits,
            |_, _| true,
            |c| {
                // the lock is free while the network answers
                let mut g = cache.try_lock().expect("the cache can be read during a list");
                if lists.fetch_add(1, SeqCst) == 0 {
                    *c = vec!["a", "b", "c"]; // listed before "a" was finished
                    *g = Some(vec!["b"]);
                    edits.fetch_add(1, SeqCst);
                } else {
                    *c = vec!["b", "c"];
                }
            },
        );
        assert_eq!((new, lists.load(SeqCst)), (Some(vec!["b", "c"]), 2));
        assert_eq!(*cache.lock().unwrap(), Some(vec!["b", "c"]));
        assert!(relist(&cache, Vec::new, &edits, |_, _| false, |_| panic!("not due")).is_none());
    }

    #[test]
    fn link_lines_parse_strip_and_append() {
        let d = "Bring the draft.\nadash: host=server handle=t_9ab43de2 at=2026-11-28T18:40:00+00:00\n  adash: host=laptop handle=t_0000abcd at=2026-11-29T01:02:03+00:00  \nnot adash: a note";
        let l = parse_links(d);
        assert_eq!(l.len(), 2);
        assert_eq!(l[0], Link { host: "server".into(), handle: "t_9ab43de2".into(), at: "2026-11-28T18:40:00+00:00".into() });
        assert_eq!((l[1].host.as_str(), l[1].handle.as_str()), ("laptop", "t_0000abcd"));
        assert_eq!(strip_links(d), "Bring the draft.\nnot adash: a note");
        // an HTML description still yields the link, without swallowing the markup
        assert_eq!(parse_links("<p>adash: host=server handle=t_1 at=2026-11-28T18:40:00+00:00</p>")[0].at, "2026-11-28T18:40:00+00:00");
        assert!(parse_links("adash: host=server handle=t_1").is_empty());
        let at = chrono::DateTime::parse_from_rfc3339("2026-11-28T18:40:00Z").unwrap().with_timezone(&chrono::Utc);
        let line = link_line("server", "t_9ab43de2", at);
        assert_eq!(line, "adash: host=server handle=t_9ab43de2 at=2026-11-28T18:40:00+00:00");
        assert_eq!(append_link("", &line), line);
        assert_eq!(append_link("note\n\n", &line), format!("note\n{line}"));
        assert_eq!(parse_links(&append_link(d, &line)).len(), 3);
        assert_eq!(task_prompt(" Fix it ", d, " use main "), "Fix it\n\nBring the draft.\nnot adash: a note\n\nuse main");
        assert_eq!(task_prompt("Fix it", "adash: host=a handle=t_1 at=2026-11-28T18:40:00+00:00", ""), "Fix it");
        assert_eq!(clean_label(" my laptop "), "my-laptop");
    }

    #[test]
    fn morgen_tasks_map_to_the_human_task_shape() {
        let t = json!({"id": "u1", "title": "[demo-proj] check figure 3", "description": "x\nadash: host=server handle=t_9ab43de2 at=2026-11-28T18:40:00+00:00", "due": "2026-12-03T23:59:59", "progress": "needs-action"});
        let m = map_task(&t);
        assert_eq!(
            (m["id"].as_str(), m["project"].as_str(), m["due"].as_str(), m["done"].as_bool()),
            (Some("u1"), Some("demo-proj"), Some("2026-12-03"), Some(false))
        );
        assert!(m["dueTime"].is_null());
        assert_eq!((m["source"].as_str(), m["agents"][0]["handle"].as_str()), (Some("morgen"), Some("t_9ab43de2")));
        let m = map_task(&json!({"id": "u2", "title": "no tag [x]", "due": "2026-12-03T17:30:00", "progress": "completed"}));
        assert_eq!((m["project"].as_str(), m["dueTime"].as_str(), m["done"].as_bool()), (Some(""), Some("17:30"), Some(true)));
        assert!(map_task(&json!({"id": "u3", "title": "t"}))["due"].is_null());
        assert_eq!(due_parts("2026-12-03T00:00:00"), (Some("2026-12-03".into()), None));
        assert_eq!(due_parts("garbage"), (None, None));
        assert_eq!(set_tag("[old] title", "new"), "[new] title");
        assert_eq!(set_tag("[old] title", ""), "title");
        assert_eq!(set_tag("title", "p"), "[p] title");
        assert_eq!(due_input("2026-12-03").unwrap(), "2026-12-03T23:59:59");
        assert_eq!(due_input("2026-12-03T09:15").unwrap(), "2026-12-03T09:15:00");
        assert!(due_input("12/03").is_err());
        let trimmed = trim_task(&json!({"id": "a", "title": "t", "position": 5, "tags": []}));
        assert_eq!(trimmed, json!({"id": "a", "title": "t"}));
    }

    #[test]
    fn requests_are_built_as_morgen_expects() {
        assert_eq!(close_req("a b"), Req { method: "POST", path: "/tasks/close".into(), body: Some(json!({"id": "a b"})) });
        assert_eq!(reopen_req("x").path, "/tasks/reopen");
        assert_eq!(get_req("a b/c").path, "/tasks?id=a%20b%2Fc");
        assert_eq!(list_req().method, "GET");
        assert_eq!(create_req("t", None, Some("Asia/Seoul")).body, Some(json!({"title": "t"})), "timeZone never without due");
        assert_eq!(
            create_req("t", Some("2026-12-03T23:59:59"), Some("Asia/Seoul")).body,
            Some(json!({"title": "t", "due": "2026-12-03T23:59:59", "timeZone": "Asia/Seoul"}))
        );
        assert_eq!(create_req("t", Some("2026-12-03T23:59:59"), None).body, Some(json!({"title": "t", "due": "2026-12-03T23:59:59"})));
        assert_eq!(update_req("i", Some("new"), None, Some("UTC"), None).body, Some(json!({"id": "i", "title": "new"})));
        assert_eq!(
            update_req("i", None, Some(Some("2026-12-03T23:59:59")), Some("UTC"), None).body,
            Some(json!({"id": "i", "due": "2026-12-03T23:59:59", "timeZone": "UTC"}))
        );
        assert_eq!(update_req("i", None, Some(None), Some("UTC"), None).body, Some(json!({"id": "i", "due": null})));
        assert_eq!(update_req("i", None, None, None, Some("d\nadash: x")).body, Some(json!({"id": "i", "description": "d\nadash: x"})));
        let c = curl_config(&update_req("i", Some("say \"hi\"\\"), None, None, None), "K3Y");
        assert!(c.contains("url = \"https://api.morgen.so/v3/tasks/update\"\n") && c.contains("request = \"POST\"\n"), "{c}");
        assert!(c.contains("header = \"Authorization: ApiKey K3Y\"\n") && c.contains("header = \"Content-Type: application/json\"\n"), "{c}");
        assert!(c.contains(r#"data-raw = "{\"id\":\"i\",\"title\":\"say \\\"hi\\\"\\\\\"}""#), "{c}");
        assert!(!curl_config(&list_req(), "k").contains("data-raw"));
    }

    #[test]
    fn answers_are_classified() {
        assert_eq!(classify(204, "", "").unwrap(), json!({}));
        assert_eq!(classify(200, r#"{"data":{"id":"x"}}"#, "").unwrap()["data"]["id"], "x");
        let h = "HTTP/2 429\r\nRateLimit-Remaining: 0\r\nRetry-After: 120\r\n\r\n";
        let f = classify(429, "", h).unwrap_err();
        assert_eq!((f.kind, f.retry_after), ("rateLimited", Some(120)));
        assert_eq!(classify(429, "", "").unwrap_err().retry_after, Some(DEFAULT_RETRY_AFTER_S));
        assert_eq!(classify(401, "", "").unwrap_err().kind, "auth");
        assert_eq!(classify(404, "", "").unwrap_err().api().0, 404);
        assert_eq!(classify(500, "boom", "").unwrap_err().kind, "http");
        assert_eq!(parse_retry_after("retry-after: 7\n"), Some(7));
    }

    #[test]
    fn cache_lists_rarely_and_backs_off() {
        let refresh = 300_000;
        let mut c = Cache::default();
        assert!(c.should_fetch(1_000_000, refresh, false), "never listed: list now");
        c.record_ok(1_000_000, vec![json!({"id": "a"})]);
        assert!(!c.should_fetch(1_000_000 + 299_999, refresh, false));
        assert!(c.should_fetch(1_000_000 + 300_000, refresh, false));
        assert!(!c.should_fetch(1_000_000 + FORCE_GAP_MS - 1, refresh, true), "refresh button: not twice in 15 s");
        assert!(c.should_fetch(1_000_000 + FORCE_GAP_MS, refresh, true));
        // failures: 60 s, 120 s, 240 s, then capped at the refresh period; the tasks stay
        let net = Fail { kind: "unreachable", msg: "x".into(), retry_after: None };
        let mut t = 2_000_000;
        for gap in [60_000, 120_000, 240_000, 300_000, 300_000] {
            c.record_fail(t, &net);
            assert_eq!(c.next_auto_at(refresh) - t, gap);
            assert!(!c.should_fetch(t + gap - 1, refresh, false) && c.should_fetch(t + gap, refresh, false));
            t += gap;
        }
        assert_eq!((c.tasks.len(), c.error_kind.as_deref()), (1, Some("unreachable")));
        // 429: nothing before Retry-After, forced or not
        let rl = Fail { kind: "rateLimited", msg: "x".into(), retry_after: Some(600) };
        c.record_fail(t, &rl);
        assert!(!c.should_fetch(t + 599_999, refresh, true));
        assert!(c.should_fetch(t + 600_000, refresh, true));
        // a write's 429 holds lists too, without counting a list attempt
        let mut w = Cache::default();
        w.record_ok(0, vec![]);
        w.note_fail(10_000, &Fail { kind: "rateLimited", msg: "x".into(), retry_after: Some(30) });
        assert_eq!((w.failures, w.retry_at), (0, 40_000));
        w.record_ok(50_000, vec![]);
        assert!(w.error.is_none() && w.retry_at == 0 && w.failures == 0);
    }
}
