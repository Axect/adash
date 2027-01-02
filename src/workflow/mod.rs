//! Local workflow control plane. Only adash serve dispatches work. The CLI and web UI
//! share the same validation, identity gates, run revisions and recovery rules.
pub(crate) mod automatic;
pub mod cli;
mod compile;
mod continuation;
mod direct;
mod engine;
mod optimize;
mod planning;
mod proposal;
mod review;
mod store;
#[cfg(test)]
mod tests;

use crate::{
    collect::Snapshot,
    profiles,
    util::{LockExt, Res},
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::HashSet,
    sync::{LazyLock, Mutex},
};
use store::Store;
use tiny_http::Method;

// Two servers on different ports must never drive the same workflow store.
static DB: LazyLock<Res<(Store, std::fs::File)>> = LazyLock::new(|| {
    use std::os::{fd::AsRawFd, unix::fs::OpenOptionsExt};
    let root = crate::platform::data_dir();
    std::fs::create_dir_all(&root).map_err(|e| e.to_string())?;
    let owner = std::fs::OpenOptions::new().create(true).append(true).mode(0o600).open(root.join("workflow.lock")).map_err(|e| e.to_string())?;
    // SAFETY: the File lives at least through flock and stays open for this server's lifetime.
    if unsafe { libc::flock(owner.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err(format!("cannot own workflow store: {}", std::io::Error::last_os_error()));
    }
    Ok((Store::open()?, owner))
});
static ENABLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static OWNER: Mutex<()> = Mutex::new(());
static BUSY: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Default::default);
static BOARD: Mutex<Value> = Mutex::new(Value::Null);

fn current_store() -> Option<&'static Store> {
    if !ENABLED.load(std::sync::atomic::Ordering::Acquire) {
        return None;
    }
    DB.as_ref().ok().map(|(store, _)| store)
}

pub(crate) fn board(snap: &Snapshot, sleep: &Value, meta: &crate::meta::Meta) -> Value {
    let mut board = BOARD.plock().clone();
    if let Some(store) = current_store().filter(|_| board.is_object()) {
        store.add_groups(&mut board, snap, sleep, meta);
    }
    board
}

pub(crate) fn worker_sleep(identity: &str) -> Option<i64> {
    current_store()?.worker_sleep(identity)
}

pub(crate) fn worker_prompt(identity: &str, prompt: &str) -> bool {
    current_store().is_some_and(|store| store.worker_prompt(identity, prompt))
}

pub(crate) fn promote_pinned(identity: &str) -> Res<()> {
    let Some(store) = current_store() else { return Ok(()) };
    let _owner = OWNER.plock();
    if store.promote_pinned(identity)? {
        publish(store);
    }
    Ok(())
}

fn publish(store: &Store) {
    match store.board() {
        Ok(next) => {
            let mut cached = BOARD.plock();
            if next != *cached && next["version"].as_i64() >= cached["version"].as_i64() {
                *cached = next;
                drop(cached);
                crate::server::nudge_pages();
            }
        }
        Err(e) => eprintln!("adash: workflow status: {e}"),
    }
}

fn db() -> Res<&'static Store> {
    let (db, _) = DB.as_ref().map_err(Clone::clone)?;
    ENABLED.store(true, std::sync::atomic::Ordering::Release);
    Ok(db)
}
fn text<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or_default()
}
fn steps(v: &Value) -> &[Value] {
    v["steps"].as_array().map(Vec::as_slice).unwrap_or_default()
}

pub(crate) fn artifact_path(id: &str, step: &str, path: &str) -> Res<std::path::PathBuf> {
    submitted_path(&db()?.get(id)?, step, path)
}

// Resolve only paths explicitly reported as evidence, never arbitrary strings from the answer.
fn submitted_path(run: &Value, step: &str, path: &str) -> Res<std::path::PathBuf> {
    fn listed(v: &Value, p: &str) -> bool {
        match v {
            Value::String(s) => s == p,
            Value::Array(a) => a.iter().any(|v| listed(v, p)),
            Value::Object(o) => o.values().any(|v| listed(v, p)),
            _ => false,
        }
    }
    let result = &steps(run).iter().find(|s| s["id"] == step && s["status"] == "succeeded").ok_or("no completed result")?["result"];
    if path.is_empty() || !["files", "artifacts", "figure", "pdf", "protocol"].iter().any(|key| listed(&result[*key], path)) {
        return Err("not a submitted file".into());
    }
    let root = review::workspace(text(run, "cwd"))?;
    let canonical = review::path_in(&root, path)?;
    if canonical.strip_prefix(&root).map_err(|_| "outside workspace")?.components().any(|part| part.as_os_str().to_string_lossy().starts_with('.')) {
        return Err("hidden files cannot be opened here".into());
    }
    Ok(canonical)
}

pub fn owns(handle: Option<&str>) -> bool {
    handle.is_some_and(|h| BUSY.plock().contains(h))
}
fn refresh_handles(store: &Store) -> Res<()> {
    let mut handles = HashSet::new();
    for id in store.unfinished()? {
        let run = store.get(&id)?;
        for s in steps(&run).iter().filter(|s| engine::claimed(s)) {
            if let Some(h) = s["handle"].as_str() {
                handles.insert(h.to_owned());
            }
        }
    }
    *BUSY.plock() = handles;
    publish(store);
    Ok(())
}

pub fn init() {
    if crate::platform::data_dir().join("workflow.db").exists() {
        if let Err(e) = db().and_then(refresh_handles) {
            eprintln!("adash: workflows: {e}")
        }
    }
}

pub fn schedule(snap: &Snapshot) {
    use std::sync::atomic::{AtomicBool, Ordering};
    static RUNNING: AtomicBool = AtomicBool::new(false);
    if !ENABLED.load(Ordering::Acquire) {
        return;
    }
    let Ok(store) = db() else { return };
    if RUNNING.load(Ordering::Acquire) || store.active().is_ok_and(|ids| ids.is_empty()) || RUNNING.swap(true, Ordering::AcqRel) {
        return;
    }
    let snap = snap.clone();
    std::thread::spawn(move || {
        struct Guard;
        impl Drop for Guard {
            fn drop(&mut self) {
                RUNNING.store(false, Ordering::Release)
            }
        }
        let _done = Guard;
        let _owner = OWNER.plock();
        if let Err(e) = engine::tick(store, &snap).and_then(|_| refresh_handles(store)) {
            eprintln!("adash: workflow scheduler: {e}")
        }
    });
}

fn plan(j: &Value) -> Res<Value> {
    let root = review::workspace(text(j, "cwd"))?;
    let mut run = compile::compile(text(j, "source"), &j["inputs"], &profiles::load()?)?;
    run["cwd"] = json!(root);
    for s in run["steps"].as_array_mut().unwrap() {
        if let Some(res) = s.get_mut("resources").and_then(Value::as_object_mut) {
            for v in res.values_mut().flat_map(|a| a.as_array_mut().into_iter().flatten()) {
                let raw = root.join(v.as_str().ok_or("invalid resource")?);
                let p = if raw.exists() {
                    raw.canonicalize()
                } else {
                    raw.parent().ok_or("resource needs parent directory")?.canonicalize().map(|dir| dir.join(raw.file_name().unwrap_or_default()))
                }
                .map_err(|e| e.to_string())?;
                if !p.starts_with(&root) || crate::paths::denied(&p) || p.is_dir() {
                    return Err("resources must name files in the workspace".into());
                }
                *v = json!(p);
            }
        }
    }
    compile::preflight(&run)?;
    Ok(run)
}

// A handle routes work; it is not a name and does not describe the model used.
// Keep the assignment intelligible even after the session closes or is reused.
fn bind_session(step: &mut Value, agent: &crate::collect::Agent) {
    step["agent"] = json!(agent.handle);
    step["handle"] = json!(agent.handle);
    step["identity"] = json!(agent.identity);
    step["agentName"] = json!(agent.name);
    step["harness"] = json!(agent.agent_type);
    step["model"] = json!(agent.model);
    step["effort"] = json!(crate::usage::effort(agent));
}

fn create(mut run: Value, snap: &Snapshot) -> Res<Value> {
    let id = format!("w{}{}", crate::term::new_handle().trim_start_matches("t_"), crate::term::new_handle().trim_start_matches("t_"));
    run["id"] = json!(id);
    run["status"] = json!(if run["proposal"]["plan"].is_object() { "approval" } else { "running" });
    if !run["review"].is_null() {
        review::new_round(&mut run)?;
    }
    for s in run["steps"].as_array_mut().unwrap().iter_mut().filter(|s| matches!(text(s, "type"), "agent" | "observe") && s["profile"].is_null()) {
        let key = text(s, "agent");
        let mut matches = snap.agents.iter().filter(|a| !a.hidden && (a.name == key || a.handle.as_deref() == Some(key)));
        let a = matches.next().ok_or_else(|| format!("no live agent: {key}"))?;
        if matches.next().is_some() || a.handle.is_none() || !a.mapping_exact {
            return Err(format!("{key}: select a unique active session with verified identity"));
        }
        if s["type"] == "observe" && a.state != "working" {
            return Err(format!("{key}: no work in progress"));
        }
        bind_session(s, a);
    }
    let store = db()?;
    store.create(&run)?;
    publish(store);
    store.get(&id)
}

fn apply(id: &str, event: &str, f: impl FnOnce(&mut Value) -> Res<()>) -> Res<Value> {
    let store = db()?;
    let _owner = OWNER.plock();
    let mut doc = store.get(id)?;
    let revision = doc["revision"].clone();
    f(&mut doc)?;
    store.update(id, event, |r| {
        if r["revision"] != revision {
            return Err("stale workflow revision".into());
        }
        *r = doc;
        Ok(())
    })?;
    refresh_handles(store)?;
    store.get(id)
}

// The deny list belongs to config.toml, never to the editable group defaults.
fn profile_view(s: profiles::Settings) -> Value {
    let mut v = json!(s);
    v["reviewDeny"] = json!(crate::config::get().review.deny);
    v
}

pub fn api(method: &Method, route: &[&str], j: &Value, snap: &Snapshot) -> Res<Value> {
    match (method, route) {
        (Method::Get, ["profiles"]) => profiles::load().map(profile_view),
        (Method::Put, ["profiles"]) => profiles::save(j).map(profile_view),
        (Method::Post, ["profiles", "resolve"]) => {
            let settings = profiles::load()?;
            if j.get("profilesRevision").is_some_and(|v| v.as_u64() != Some(settings.revision)) {
                return Err("revision conflict: reviewer settings changed; reopen review".into());
            }
            let (group, profiles) = settings.resolve(j)?;
            Ok(json!({"group":group,"profiles":profiles}))
        }
        (Method::Get, ["flows"]) => {
            let store = db()?;
            let mut list = store.list()?;
            store.decorate(&mut list);
            Ok(Value::Array(list))
        }
        (Method::Get, ["flows", "organization"]) => db()?.organizations(None, j["project"].as_str(), snap, &crate::sleep::Store::load()),
        (Method::Get, ["flows", id, "organization"]) => db()?.organizations(Some(id), None, snap, &crate::sleep::Store::load()),
        (Method::Post, ["flows", id, "organize"]) => {
            let store = db()?;
            let _owner = OWNER.plock();
            store.organize(id, j, snap, &crate::sleep::Store::load())?;
            publish(store);
            let mut run = store.get(id)?;
            store.decorate(std::slice::from_mut(&mut run));
            Ok(run)
        }
        (Method::Get, ["flows", "settings"]) => Ok(json!(crate::config::suggestion()?)),
        (Method::Put, ["flows", "settings"]) => {
            let parse = |k: &str| {
                let supplied = &j[k];
                let keys = crate::config::SUGGESTION_KEYS;
                if supplied.as_object().is_none_or(|o| o.len() != keys.len() || keys.iter().any(|key| !o.contains_key(*key))) {
                    return Err(format!("invalid {k}: provide exactly the six suggestion settings"));
                }
                crate::config::Suggestion::deserialize(supplied).map_err(|e| format!("invalid {k}: {e}"))
            };
            Ok(json!(crate::config::save_suggestion(&parse("expected")?, &parse("settings")?)?))
        }
        (Method::Post, ["flows", id, "feedback"]) => db()?.feedback(id, text(j, "event")),
        (Method::Get, ["flows", id, "chat"]) => automatic::chat(id, snap),
        (Method::Post, ["flows", id, "direct"]) => direct::proceed(id, j, snap),
        (Method::Post, ["flows", "propose"]) if j["automatic"] == true => automatic::from_cli(j, snap),
        (Method::Post, ["flows", "plan"]) => plan(j),
        (Method::Post, ["flows", op @ ("context" | "optimize" | "alternatives")]) => optimize::advise(op, j, snap),
        (Method::Post, ["flows", "suggest"]) => planning::suggest(j, snap),
        (Method::Post, ["flows", "discuss"]) => planning::discuss(j, snap),
        (Method::Post, ["flows", "propose"]) => planning::propose(j, snap),
        (Method::Post, ["flows", "preview"]) => planning::prepare(j, snap, false),
        (Method::Post, ["flows", "start"]) => planning::prepare(j, snap, true),
        (Method::Post, ["flows"]) => create(plan(j)?, snap),
        (Method::Post, ["flows", "review"]) => create(review::prepare(j)?, snap),
        (Method::Get, ["flows", id]) => {
            let store = db()?;
            let mut run = store.get(id)?;
            store.decorate(std::slice::from_mut(&mut run));
            Ok(run)
        }
        (Method::Get, ["flows", id, "events"]) => Ok(Value::Array(db()?.events(id)?)),
        (Method::Post, ["flows", id, act @ ("respond" | "retry")]) => apply(id, act, |r| engine::recover_step(r, act, j, snap)),
        (Method::Post, ["flows", id, act]) => apply(id, act, |r| engine::control(r, act, j)),
        (Method::Post, ["jobs", attempt, act]) => {
            let (id, _) = attempt.split_once('-').ok_or("expected an attempt id")?;
            let run = apply(id, &format!("job_{act}"), |r| {
                if matches!(text(r, "status"), "cancelled" | "rejected") {
                    return Err("run closed".into());
                }
                engine::job(r, attempt, act, j, snap)
            })?;
            Ok(json!({"ok":true,"attempt":attempt,"revision":run["revision"]}))
        }
        _ => Err("unknown workflow route".into()),
    }
}
