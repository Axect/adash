//! A review is an immutable roster and one or more content-addressed rounds. A worker
//! completing its assignment is different from the worker accepting the document.
use super::{steps, text};
use crate::{
    profiles::{self, Group, Profile},
    util::{home, Res},
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

pub(super) fn expand(path: &str) -> PathBuf {
    if path == "~" {
        home()
    } else if let Some(tail) = path.strip_prefix("~/") {
        home().join(tail)
    } else {
        PathBuf::from(path)
    }
}

pub(super) fn workspace(path: &str) -> Res<PathBuf> {
    let p = expand(path);
    if !p.is_absolute() || !p.is_dir() {
        return Err("choose an absolute work directory".into());
    }
    let p = p.canonicalize().map_err(|e| e.to_string())?;
    if crate::paths::denied(&p) || !p.starts_with(home().canonicalize().map_err(|e| e.to_string())?) {
        return Err("workflow directory must be under home".into());
    }
    Ok(p)
}

pub(super) fn path_in(root: &Path, file: &str) -> Res<PathBuf> {
    let raw = root.join(expand(file));
    let path = raw.canonicalize().map_err(|e| format!("{}: {e}", raw.display()))?;
    if crate::paths::denied(&raw)
        || crate::paths::denied(&path)
        || !path.starts_with(root)
        || !path.is_file()
        || path.components().any(|c| c.as_os_str().to_string_lossy().starts_with(".env"))
    {
        return Err("expected a regular, non-credential file inside the workflow directory".into());
    }
    Ok(path)
}

fn read(path: &Path) -> Res<Vec<u8>> {
    const MAX: u64 = 16 * 1024 * 1024;
    let file = fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(path).map_err(|e| e.to_string())?;
    if !file.metadata().map_err(|e| e.to_string())?.is_file() {
        return Err("not a regular file".into());
    }
    let mut data = Vec::new();
    file.take(MAX + 1).read_to_end(&mut data).map_err(|e| e.to_string())?;
    if data.len() as u64 > MAX {
        return Err("snapshot files must be at most 16 MiB".into());
    }
    Ok(data)
}

pub(super) fn persist(id: &str, name: &str, bytes: &[u8]) -> Res<PathBuf> {
    let dir = crate::platform::data_dir().join("workflows").join(id);
    fs::DirBuilder::new().mode(0o700).recursive(true).create(&dir).map_err(|e| e.to_string())?;
    let path = dir.join(name);
    match fs::OpenOptions::new().write(true).create_new(true).mode(0o400).open(&path) {
        Ok(mut f) => f.write_all(bytes).and_then(|_| f.sync_all()).map_err(|e| e.to_string())?,
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && read(&path)? == bytes => (),
        Err(e) => return Err(format!("cannot persist {name}: {e}")),
    }
    Ok(path)
}

pub(super) fn artifact(id: &str, path: &Path, copy: bool) -> Res<Value> {
    let data = read(path)?;
    let hash = format!("{:x}", Sha256::digest(&data));
    let mut result = json!({"source":path,"sha256":hash,"size":data.len()});
    if copy {
        let ext = path.extension().and_then(|e| e.to_str()).filter(|s| super::compile::key(s)).unwrap_or("txt");
        result["path"] = json!(persist(id, &format!("{hash}.{ext}"), &data)?);
    }
    Ok(result)
}

pub(super) fn check(run: &Value) -> Res<()> {
    let rev = &run["review"];
    if rev.is_null() {
        return Ok(());
    }
    check_copy(run, text(rev, "file"), &rev["artifact"])
}

pub(super) fn check_copy(run: &Value, source: &str, artifact: &Value) -> Res<()> {
    let file = path_in(Path::new(text(run, "cwd")), source)?;
    let expected = &artifact["sha256"];
    for p in [&file, Path::new(text(artifact, "path"))] {
        if expected.as_str() != Some(format!("{:x}", Sha256::digest(read(p)?)).as_str()) {
            return Err("reviewed content changed; start a new round".into());
        }
    }
    Ok(())
}

pub(super) fn prepare(j: &Value) -> Res<Value> {
    let raw = expand(text(j, "file"));
    let root = if text(j, "cwd").is_empty() { workspace(raw.parent().and_then(Path::to_str).unwrap_or_default())? } else { workspace(text(j, "cwd"))? };
    let file = path_in(&root, text(j, "file"))?;
    let mode = match text(j, "mode") {
        "" => "accept",
        m @ ("accept" | "discuss" | "propose" | "free") => m,
        _ => return Err("unknown review mode".into()),
    };
    let mut request = j.clone();
    if text(j, "project").is_empty() {
        request["project"] = json!(crate::meta::Meta::load()
            .project_for_path(&root.to_string_lossy())
            .unwrap_or_else(|| crate::collect::project_name("", &root.to_string_lossy())));
    }
    let settings = profiles::load()?;
    if j.get("profilesRevision").is_some_and(|v| v.as_u64() != Some(settings.revision)) {
        return Err("revision conflict: reviewer settings changed; reopen review".into());
    }
    let (mut group, profiles) = settings.resolve(&request)?;
    profiles::validate_available(&profiles)?;
    if mode != "accept" {
        group.policy = "collect".into()
    }
    let parallel = if group.max_parallel == 0 { profiles.len().min(4) } else { group.max_parallel };
    if profiles.len() > 512 || parallel > 128 {
        return Err("choose at most 512 reviewers and 128 simultaneous launches".into());
    }
    Ok(
        json!({"name":format!("Review: {}",file.file_name().unwrap_or_default().to_string_lossy()),"cwd":root,"version":1,"maxParallel":parallel,"maxAttempts":3,"steps":[],"review":{"file":file,"group":group,"profiles":profiles,"mode":mode,"note":text(j,"note"),"round":0,"history":[]}}),
    )
}

pub(super) fn new_round(run: &mut Value) -> Res<()> {
    let rev = &run["review"];
    let group: Group = serde_json::from_value(rev["group"].clone()).map_err(|e| e.to_string())?;
    let n = rev["round"].as_u64().unwrap_or_default() + 1;
    if n > group.max_rounds as u64 {
        return Err("review round limit reached".into());
    }
    let file = path_in(Path::new(text(run, "cwd")), text(rev, "file"))?;
    let snapshot = artifact(text(run, "id"), &file, true)?;
    let mut nodes = Vec::new();
    let reviewers: Vec<Profile> = serde_json::from_value(rev["profiles"].clone()).map_err(|e| e.to_string())?;
    for (i, p) in reviewers.iter().enumerate() {
        let task = match text(rev, "mode") {
            "discuss" => "Discuss the evidence, objections and alternatives.",
            "propose" => "Propose distinct alternatives and their tradeoffs.",
            "free" => "Give an independent assessment.",
            _ => "Review critically. Submit a JSON object with verdict (accepted or changes_requested) and findings (an array of evidence-backed strings).",
        };
        let prompt = format!(
            "{task} Review only the frozen copy {} of {}. Do not edit the project. Round {n}. {}",
            text(&snapshot, "path"),
            file.display(),
            text(rev, "note")
        );
        let mut step = json!({"type":"agent","id":format!("r{n}_{}",i+1),"profile":p,"agent":p.name,"needs":[],"status":"waiting","prompt":prompt,"timeout":p.timeout_secs});
        if let Some(prev) = steps(run).iter().find(|s| s["profile"]["id"] == p.id) {
            if group.reuse {
                step["reuseHandle"] = prev["handle"].clone();
                step["reuseIdentity"] = prev["identity"].clone()
            }
            step["previous"] = prev["result"].clone();
        }
        nodes.push(step);
    }
    if group.policy == "human" {
        nodes.push(json!({"id":format!("approve_{n}"),"type":"approval","status":"waiting","needs":nodes.iter().map(|s|&s["id"]).collect::<Vec<_>>(),"prompt":"Approve this reviewed snapshot?"}));
    }
    if n > 1 {
        let previous = rev["artifact"].clone();
        let history = json!({"round":n-1,"artifact":previous,"steps":run["steps"].take()});
        run["review"]["history"].as_array_mut().unwrap().push(history);
    }
    run["review"]["round"] = json!(n);
    run["review"]["artifact"] = snapshot;
    run["steps"] = Value::Array(nodes);
    run["status"] = json!("running");
    run["outcome"] = Value::Null;
    run["message"] = Value::Null;
    Ok(())
}

pub(super) fn outcome(run: &Value) -> &'static str {
    let group = &run["review"]["group"];
    let count = steps(run).iter().filter(|s| s["result"]["verdict"] == "accepted").count();
    let total = steps(run).len();
    let needed = match text(group, "policy") {
        "human" => return "human",
        "collect" => return "collected",
        "majority" => total / 2 + 1,
        "quorum" => group["quorum"].as_u64().unwrap_or_default() as usize,
        _ => total,
    };
    if count >= needed {
        "accepted"
    } else {
        "changes_requested"
    }
}
