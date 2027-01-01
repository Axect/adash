//! Reviewer profiles and named groups (`profiles.json` in the config directory).
//!
//! A profile is one reviewer: a harness, a model and effort, a role and its instructions. A group
//! names profiles and the policy that turns their answers into a verdict. Projects map to groups,
//! with one global default. Saves carry the revision they were based on: a stale revision is a
//! conflict, never a silent overwrite. `Settings::resolve` picks the reviewers of one run (pure, no
//! harness lookups); `validate_available` checks them against the launch catalog before dispatch.

use crate::util::Res;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub const HARNESSES: [&str; 4] = ["omp", "claude", "codex", "antigravity"];
pub const POLICIES: [&str; 5] = ["unanimous", "majority", "quorum", "collect", "human"];
/// Id of the group built for a run when no saved group applies.
pub const ADHOC_GROUP: &str = "adhoc";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Profile {
    pub id: String,
    pub name: String,
    pub harness: String,
    /// empty: the harness's default model
    pub model: String,
    /// none: the harness's default effort
    pub effort: Option<String>,
    pub role: String,
    pub instructions: String,
    /// 0: no timeout
    pub timeout_secs: u64,
}

impl Default for Profile {
    fn default() -> Self {
        Profile {
            id: String::new(),
            name: String::new(),
            harness: "omp".into(),
            model: String::new(),
            effort: None,
            role: "reviewer".into(),
            instructions: String::new(),
            timeout_secs: 0,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Group {
    pub id: String,
    pub name: String,
    /// profile ids, in dispatch order
    pub members: Vec<String>,
    /// unanimous | majority | quorum | collect | human
    pub policy: String,
    /// accepts needed under the `quorum` policy (1..=members)
    pub quorum: usize,
    /// reviewers asked at once; 0: automatic
    pub max_parallel: usize,
    pub max_rounds: usize,
    /// reuse a reviewer's agent across rounds instead of launching a new one
    pub reuse: bool,
}

impl Default for Group {
    fn default() -> Self {
        Group { id: String::new(), name: String::new(), members: vec![], policy: "unanimous".into(), quorum: 0, max_parallel: 0, max_rounds: 3, reuse: false }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Settings {
    pub profiles: Vec<Profile>,
    pub groups: Vec<Group>,
    /// group used when neither the request nor the project names one; empty: none
    pub default_group: String,
    /// project name -> group id
    pub projects: BTreeMap<String, String>,
    /// bumped by every save; a save must send the revision it was based on
    pub revision: u64,
}

pub fn path() -> PathBuf {
    if cfg!(test) {
        return std::env::temp_dir().join(format!("adash-profiles-test-{}", std::process::id())).join("profiles.json");
    }
    crate::platform::config_dir().join("profiles.json")
}

/// The saved settings (none saved yet: empty, revision 0).
pub fn load() -> Res<Settings> {
    load_from(&path())
}

/// Replace the saved settings with `v` (a whole `Settings`). `v.revision` must be the stored
/// revision; the result carries the next one.
pub fn save(v: &Value) -> Res<Settings> {
    save_to(&path(), v)
}

/// Harness enabled and installed, model and effort offered by the launch catalog (a harness whose
/// model list cannot be read takes any model). Run before dispatching resolved profiles.
pub fn validate_available(profiles: &[Profile]) -> Res<()> {
    for p in profiles {
        denied(p, &crate::config::get().review.deny)?;
    }
    let cat = crate::launch::catalog();
    check_available(&cat, |h| crate::config::get().harness_enabled(h), profiles)
}

impl Settings {
    /// The group and profiles of one run. Request keys (all optional): `group` (group id),
    /// `project` (project name), `members` (profile ids, replacing the group's), `overrides` (whole
    /// profiles used for this run only: one whose id is a member replaces it, others are added),
    /// `policy`, `quorum`. The group is the one named by `group`, else the project's, else the
    /// default; with none of them, `members` or `overrides` form an ad hoc group.
    pub fn resolve(&self, request: &Value) -> Res<(Group, Vec<Profile>)> {
        self.resolve_with(request, &crate::config::get().review.deny)
    }

    fn resolve_with(&self, req: &Value, deny: &[String]) -> Res<(Group, Vec<Profile>)> {
        if !(req.is_object() || req.is_null()) {
            return Err("resolve request must be an object".into());
        }
        let group_id = opt_str(req, "group")?;
        let project = opt_str(req, "project")?;
        let members = opt_ids(req, "members")?.filter(|m| !m.is_empty());
        let overrides = overrides(req)?;
        let policy = opt_str(req, "policy")?;
        let quorum = match &req["quorum"] {
            Value::Null => None,
            q => Some(q.as_u64().ok_or("quorum must be a non-negative integer")? as usize),
        };

        let find = |id: &str| self.groups.iter().find(|g| g.id == id);
        let base = if req["adhoc"] == true {
            None
        } else if let Some(id) = &group_id {
            Some(find(id.as_str()).ok_or_else(|| format!("unknown group {id}"))?)
        } else if let Some(g) = project.as_ref().and_then(|p| self.projects.get(p).map(|g| (p, g))) {
            Some(find(g.1.as_str()).ok_or_else(|| format!("project {} maps to missing group {}", g.0, g.1))?)
        } else if !self.default_group.is_empty() {
            Some(find(self.default_group.as_str()).ok_or_else(|| format!("default group {} is missing", self.default_group))?)
        } else {
            None
        };
        if base.is_none() && members.is_none() && overrides.is_empty() {
            return Err("no reviewer group: set a default group, map the project to a group, or pass group, members or overrides".into());
        }
        let mut group = base.cloned().unwrap_or_else(|| Group { id: ADHOC_GROUP.into(), name: "Ad hoc".into(), ..Group::default() });

        let mut ids = members.unwrap_or_else(|| group.members.clone());
        for o in &overrides {
            if !ids.contains(&o.id) {
                ids.push(o.id.clone());
            }
        }
        let mut profiles = Vec::with_capacity(ids.len());
        for (i, id) in ids.iter().enumerate() {
            if ids[..i].contains(id) {
                return Err(format!("profile {id} is listed twice"));
            }
            let p = match overrides.iter().find(|o| &o.id == id) {
                Some(o) => o.clone(),
                None => self.profiles.iter().find(|p| &p.id == id).cloned().ok_or_else(|| format!("unknown profile {id}"))?,
            };
            denied(&p, deny)?;
            profiles.push(p);
        }
        group.members = ids;
        if let Some(p) = policy {
            group.policy = p.to_lowercase();
        }
        if let Some(q) = quorum {
            group.quorum = q;
        }
        check_group(&group, |_| true)?;
        Ok((group, profiles))
    }
}

// ---------------------------------------------------------------------------------------------
// storage

static SAVE: Mutex<()> = Mutex::new(());

fn read_raw(p: &Path) -> Res<Option<Settings>> {
    let text = match std::fs::read_to_string(p) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("reading {}: {e}", p.display())),
    };
    if text.trim().is_empty() {
        return Ok(None);
    }
    serde_json::from_str(&text).map(Some).map_err(|e| format!("{} does not parse: {e}", p.display()))
}

fn load_from(p: &Path) -> Res<Settings> {
    let mut s = read_raw(p)?.unwrap_or_default();
    normalize(&mut s);
    validate(&s).map_err(|e| format!("{}: {e}", p.display()))?;
    Ok(s)
}

fn save_to(p: &Path, v: &Value) -> Res<Settings> {
    let mut s = Settings::deserialize(v).map_err(|e| format!("invalid profile settings: {e}"))?;
    normalize(&mut s);
    validate(&s)?;
    let _guard = SAVE.lock().unwrap_or_else(|e| e.into_inner());
    let _file = file_lock(p)?;
    crate::util::guard_config(p, |t| serde_json::from_str::<Settings>(t).is_ok())?;
    let stored = read_raw(p)?.map_or(0, |c| c.revision);
    if s.revision != stored {
        return Err(format!("revision conflict: profiles were changed elsewhere (stored revision {stored}, sent {}); reload and retry", s.revision));
    }
    s.revision = stored + 1;
    let mut text = serde_json::to_string_pretty(&s).map_err(|e| e.to_string())?;
    text.push('\n');
    crate::util::atomic_write(p, text.as_bytes())?;
    Ok(s)
}

/// Exclusive lock beside the file, held while the revision is compared and the file replaced, so
/// two adash processes cannot both save on the same revision.
#[cfg(unix)]
fn file_lock(p: &Path) -> Res<std::fs::File> {
    use std::os::unix::io::AsRawFd;
    let dir = p.parent().ok_or("profiles path has no directory")?;
    std::fs::create_dir_all(dir).map_err(|e| format!("mkdir {}: {e}", dir.display()))?;
    let lp = dir.join(format!(".{}.lock", p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()));
    let f = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(&lp).map_err(|e| format!("opening {}: {e}", lp.display()))?;
    // SAFETY: flock on a descriptor owned by `f`, which outlives the lock (closing it releases it)
    if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX) } != 0 {
        return Err(format!("locking {}: {}", lp.display(), std::io::Error::last_os_error()));
    }
    Ok(f)
}

#[cfg(not(unix))]
fn file_lock(_p: &Path) -> Res<()> {
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// validation

fn normalize_profile(p: &mut Profile) {
    for f in [&mut p.id, &mut p.name, &mut p.harness, &mut p.model, &mut p.role] {
        *f = f.trim().to_string();
    }
    p.harness = p.harness.to_lowercase();
    if p.name.is_empty() {
        p.name = p.id.clone();
    }
    p.effort = p.effort.take().map(|e| e.trim().to_string()).filter(|e| !e.is_empty());
}

fn normalize(s: &mut Settings) {
    s.profiles.iter_mut().for_each(normalize_profile);
    for g in &mut s.groups {
        g.id = g.id.trim().to_string();
        g.name = g.name.trim().to_string();
        if g.name.is_empty() {
            g.name = g.id.clone();
        }
        g.policy = g.policy.trim().to_lowercase();
        g.members.iter_mut().for_each(|m| *m = m.trim().to_string());
    }
    s.default_group = s.default_group.trim().to_string();
    s.projects = std::mem::take(&mut s.projects).into_iter().map(|(k, v)| (k.trim().to_string(), v.trim().to_string())).collect();
}

/// `[a-z0-9][a-z0-9_-]*`, at most 64 characters.
fn check_id(kind: &str, id: &str) -> Res<()> {
    let ok = !id.is_empty()
        && id.len() <= 64
        && id.bytes().next().is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-');
    if ok {
        Ok(())
    } else {
        Err(format!("{kind} id {id:?} must be lowercase letters, digits, _ or - (starting with a letter or digit, at most 64)"))
    }
}

fn check_profile(p: &Profile) -> Res<()> {
    check_id("profile", &p.id)?;
    if !HARNESSES.contains(&p.harness.as_str()) {
        return Err(format!("profile {}: unknown harness {:?} (one of {})", p.id, p.harness, HARNESSES.join(", ")));
    }
    if p.model.chars().any(char::is_whitespace) {
        return Err(format!("profile {}: model {:?} contains whitespace", p.id, p.model));
    }
    let model = Some(p.model.as_str()).filter(|m| !m.is_empty());
    crate::launch::model_args(&p.harness, model, p.effort.as_deref()).map_err(|(_, e)| format!("profile {}: {e}", p.id))?;
    Ok(())
}

fn check_group(g: &Group, known: impl Fn(&str) -> bool) -> Res<()> {
    let id = &g.id;
    if g.members.is_empty() {
        return Err(format!("group {id} has no members"));
    }
    if g.members.len() > 512 || g.max_parallel > 128 {
        return Err(format!("group {id}: at most 512 members and 128 simultaneous launches"));
    }
    for (i, m) in g.members.iter().enumerate() {
        if g.members[..i].contains(m) {
            return Err(format!("group {id} lists profile {m} twice"));
        }
        if !known(m) {
            return Err(format!("group {id}: unknown profile {m}"));
        }
    }
    if !POLICIES.contains(&g.policy.as_str()) {
        return Err(format!("group {id}: unknown policy {:?} (one of {})", g.policy, POLICIES.join(", ")));
    }
    if g.policy == "quorum" && !(1..=g.members.len()).contains(&g.quorum) {
        return Err(format!("group {id}: quorum {} must be between 1 and {} members", g.quorum, g.members.len()));
    }
    if g.max_rounds == 0 {
        return Err(format!("group {id}: maxRounds must be at least 1"));
    }
    Ok(())
}

fn validate(s: &Settings) -> Res<()> {
    for (i, p) in s.profiles.iter().enumerate() {
        check_profile(p)?;
        if s.profiles[..i].iter().any(|q| q.id == p.id) {
            return Err(format!("profile id {} is used twice", p.id));
        }
    }
    for (i, g) in s.groups.iter().enumerate() {
        check_id("group", &g.id)?;
        if g.id == ADHOC_GROUP {
            return Err(format!("group id {ADHOC_GROUP} is reserved for ad hoc runs"));
        }
        if s.groups[..i].iter().any(|h| h.id == g.id) {
            return Err(format!("group id {} is used twice", g.id));
        }
        check_group(g, |m| s.profiles.iter().any(|p| p.id == m))?;
    }
    let has = |g: &str| s.groups.iter().any(|x| x.id == g);
    if !s.default_group.is_empty() && !has(&s.default_group) {
        return Err(format!("default group {} does not exist", s.default_group));
    }
    for (project, g) in &s.projects {
        if project.is_empty() {
            return Err("a project mapping has an empty project name".into());
        }
        if !has(g) {
            return Err(format!("project {project} maps to missing group {g:?}"));
        }
    }
    Ok(())
}

/// `[review] deny` (case-insensitive substrings) against the profile's id, name and model.
fn denied(p: &Profile, deny: &[String]) -> Res<()> {
    for field in [&p.id, &p.name, &p.model] {
        let l = field.to_lowercase();
        if let Some(d) = deny.iter().map(|d| d.trim()).find(|d| !d.is_empty() && l.contains(&d.to_lowercase())) {
            return Err(format!("profile {} is refused by [review] deny ({d})", p.id));
        }
    }
    Ok(())
}

fn opt_str(req: &Value, key: &str) -> Res<Option<String>> {
    match &req[key] {
        Value::Null => Ok(None),
        Value::String(s) => Ok(Some(s.trim().to_string()).filter(|s| !s.is_empty())),
        _ => Err(format!("{key} must be a string")),
    }
}

fn opt_ids(req: &Value, key: &str) -> Res<Option<Vec<String>>> {
    match &req[key] {
        Value::Null => Ok(None),
        Value::Array(a) => a
            .iter()
            .map(|v| v.as_str().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).ok_or_else(|| format!("{key} must list profile ids")))
            .collect::<Res<Vec<_>>>()
            .map(Some),
        _ => Err(format!("{key} must be an array of profile ids")),
    }
}

fn overrides(req: &Value) -> Res<Vec<Profile>> {
    let a = match &req["overrides"] {
        Value::Null => return Ok(vec![]),
        Value::Array(a) => a,
        _ => return Err("overrides must be an array of profiles".into()),
    };
    let mut out: Vec<Profile> = Vec::with_capacity(a.len());
    for v in a {
        let mut p = Profile::deserialize(v).map_err(|e| format!("invalid override profile: {e}"))?;
        normalize_profile(&mut p);
        check_profile(&p)?;
        if out.iter().any(|o| o.id == p.id) {
            return Err(format!("override {} is given twice", p.id));
        }
        out.push(p);
    }
    Ok(out)
}

/// Profiles against a launch catalog (`launch::catalog` shape). A `model:level` suffix counts
/// as the effort.
fn check_available(cat: &Value, enabled: impl Fn(&str) -> bool, profiles: &[Profile]) -> Res<()> {
    for p in profiles {
        let id = &p.id;
        if !enabled(&p.harness) {
            return Err(format!("profile {id}: harness {} is disabled", p.harness));
        }
        let entry = cat["agents"].as_array().and_then(|a| a.iter().find(|e| e["id"] == p.harness.as_str()));
        let Some(entry) = entry else { return Err(format!("profile {id}: harness {} is not in the launch catalog", p.harness)) };
        if entry["installed"] == false {
            return Err(format!("profile {id}: {} is not installed", p.harness));
        }
        if p.model.is_empty() {
            continue;
        }
        let (base, suffix) = match p.model.split_once(':') {
            Some((b, e)) => (b, Some(e)),
            None => (p.model.as_str(), None),
        };
        fn listed(k: &Value) -> Vec<&str> {
            k.as_array().map(|a| a.iter().filter_map(Value::as_str).collect()).unwrap_or_default()
        }
        let models = listed(&entry["models"]);
        if !models.is_empty() && !models.contains(&base) {
            return Err(format!("profile {id}: model {base} is not offered by {}", p.harness));
        }
        let levels = listed(&entry["effortsByModel"][base]);
        for e in [p.effort.as_deref(), suffix].into_iter().flatten() {
            if !levels.is_empty() && !levels.contains(&e) {
                return Err(format!("profile {id}: effort {e} is not offered for {base}"));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn prof(id: &str, harness: &str, model: &str) -> Profile {
        Profile { id: id.into(), name: id.into(), harness: harness.into(), model: model.into(), ..Profile::default() }
    }

    fn group(id: &str, members: &[&str]) -> Group {
        Group { id: id.into(), name: id.into(), members: members.iter().map(|m| m.to_string()).collect(), ..Group::default() }
    }

    fn sample() -> Settings {
        let mut s = Settings {
            profiles: vec![prof("alpha", "omp", "model-a"), prof("beta", "codex", "model-b"), prof("gamma", "claude", "model-a")],
            groups: vec![group("pair", &["alpha", "beta"]), group("trio", &["alpha", "beta", "gamma"]), group("solo", &["gamma"])],
            default_group: "pair".into(),
            ..Settings::default()
        };
        s.projects.insert("demo-project".into(), "trio".into());
        s
    }

    fn ids(ps: &[Profile]) -> Vec<&str> {
        ps.iter().map(|p| p.id.as_str()).collect()
    }

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("adash-profiles-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d.join("profiles.json")
    }

    #[test]
    fn save_bumps_revision_and_refuses_stale_writes() {
        let f = tmp("rev");
        assert_eq!(load_from(&f).unwrap(), Settings::default(), "nothing saved: empty, revision 0");
        let saved = save_to(&f, &serde_json::to_value(sample()).unwrap()).unwrap();
        assert_eq!(saved.revision, 1);
        assert_eq!(load_from(&f).unwrap(), saved);
        let before = std::fs::read_to_string(&f).unwrap();
        let stale = save_to(&f, &serde_json::to_value(sample()).unwrap()).unwrap_err();
        assert!(stale.starts_with("revision conflict"), "{stale}");
        assert_eq!(std::fs::read_to_string(&f).unwrap(), before, "a stale save leaves the file alone");
        let mut next = saved.clone();
        next.default_group = "solo".into();
        assert_eq!(save_to(&f, &serde_json::to_value(&next).unwrap()).unwrap().revision, 2);
        let _ = std::fs::remove_dir_all(f.parent().unwrap());
    }

    #[test]
    fn save_normalizes_camel_case_input() {
        let f = tmp("camel");
        let v = json!({
            "profiles": [{"id": " alpha ", "harness": "Codex", "model": "m", "effort": " ", "timeoutSecs": 90}],
            "groups": [{"id": "g", "members": ["alpha"], "policy": "Quorum", "quorum": 1, "maxParallel": 2, "maxRounds": 4}],
            "defaultGroup": "g", "revision": 0
        });
        let s = save_to(&f, &v).unwrap();
        let p = &s.profiles[0];
        assert_eq!((p.id.as_str(), p.name.as_str(), p.harness.as_str(), p.effort.clone(), p.timeout_secs), ("alpha", "alpha", "codex", None, 90));
        assert_eq!((s.groups[0].policy.as_str(), s.groups[0].max_parallel, s.groups[0].max_rounds), ("quorum", 2, 4));
        let text = std::fs::read_to_string(&f).unwrap();
        assert!(text.contains("\"timeoutSecs\": 90") && text.contains("\"defaultGroup\""), "{text}");
        let _ = std::fs::remove_dir_all(f.parent().unwrap());
    }

    #[test]
    fn invalid_settings_are_refused_and_not_written() {
        let f = tmp("invalid");
        let cases: Vec<(&str, Box<dyn Fn(&mut Settings)>)> = vec![
            ("unknown profile", Box::new(|s: &mut Settings| s.groups[0].members.push("nobody".into()))),
            ("twice", Box::new(|s: &mut Settings| s.groups[0].members.push("alpha".into()))),
            ("no members", Box::new(|s: &mut Settings| s.groups[0].members.clear())),
            ("unknown policy", Box::new(|s: &mut Settings| s.groups[0].policy = "vote".into())),
            (
                "quorum",
                Box::new(|s: &mut Settings| {
                    s.groups[0].policy = "quorum".into();
                    s.groups[0].quorum = 3;
                }),
            ),
            ("maxRounds", Box::new(|s: &mut Settings| s.groups[0].max_rounds = 0)),
            ("used twice", Box::new(|s: &mut Settings| s.profiles.push(prof("alpha", "claude", "other")))),
            ("must be lowercase", Box::new(|s: &mut Settings| s.profiles[0].id = "Alpha!".into())),
            ("unknown harness", Box::new(|s: &mut Settings| s.profiles[0].harness = "vim".into())),
            (
                "requires a model",
                Box::new(|s: &mut Settings| {
                    s.profiles[1].model.clear();
                    s.profiles[1].effort = Some("high".into());
                }),
            ),
            ("default group", Box::new(|s: &mut Settings| s.default_group = "gone".into())),
            (
                "missing group",
                Box::new(|s: &mut Settings| {
                    s.projects.insert("other".into(), "gone".into());
                }),
            ),
            ("reserved", Box::new(|s: &mut Settings| s.groups[2].id = ADHOC_GROUP.into())),
        ];
        for (want, edit) in cases {
            let mut s = sample();
            edit(&mut s);
            let e = save_to(&f, &serde_json::to_value(&s).unwrap()).unwrap_err();
            assert!(e.contains(want), "expected {want:?} in {e:?}");
            assert!(!f.exists(), "nothing written for {want}");
        }
        assert!(save_to(&f, &json!({"profiles": "x"})).is_err());
        let _ = std::fs::remove_dir_all(f.parent().unwrap());
    }

    #[test]
    fn unparseable_file_is_kept() {
        let f = tmp("bad");
        std::fs::create_dir_all(f.parent().unwrap()).unwrap();
        std::fs::write(&f, "{not json").unwrap();
        assert!(load_from(&f).is_err());
        assert!(save_to(&f, &serde_json::to_value(sample()).unwrap()).is_err());
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "{not json");
        let _ = std::fs::remove_dir_all(f.parent().unwrap());
    }

    #[test]
    fn concurrent_saves_on_one_revision_let_exactly_one_win() {
        let f = tmp("race");
        let v = serde_json::to_value(sample()).unwrap();
        let wins: usize = std::thread::scope(|sc| {
            let hs: Vec<_> = (0..6).map(|_| sc.spawn(|| save_to(&f, &v).is_ok() as usize)).collect();
            hs.into_iter().map(|h| h.join().unwrap()).sum()
        });
        assert_eq!(wins, 1);
        assert_eq!(load_from(&f).unwrap().revision, 1);
        let _ = std::fs::remove_dir_all(f.parent().unwrap());
    }

    #[test]
    fn group_comes_from_request_then_project_then_default() {
        let s = sample();
        let (g, p) = s.resolve_with(&json!({"group": "solo", "project": "demo-project"}), &[]).unwrap();
        assert_eq!((g.id.as_str(), ids(&p)), ("solo", vec!["gamma"]));
        let (g, _) = s.resolve_with(&json!({"project": "demo-project"}), &[]).unwrap();
        assert_eq!(g.id, "trio");
        let (g, p) = s.resolve_with(&json!({"project": "unmapped", "group": ""}), &[]).unwrap();
        assert_eq!((g.id.as_str(), ids(&p)), ("pair", vec!["alpha", "beta"]));
        assert!(s.resolve_with(&json!({"group": "gone"}), &[]).unwrap_err().contains("unknown group"));
        let mut broken = sample();
        broken.projects.insert("stale".into(), "gone".into());
        assert!(broken.resolve_with(&json!({"project": "stale"}), &[]).unwrap_err().contains("missing group"));
    }

    #[test]
    fn members_and_overrides_shape_the_run() {
        let s = sample();
        let (g, p) = s.resolve_with(&json!({"members": ["gamma", "alpha"]}), &[]).unwrap();
        assert_eq!((g.id.as_str(), g.members.clone(), ids(&p)), ("pair", vec!["gamma".to_string(), "alpha".into()], vec!["gamma", "alpha"]));
        let req = json!({"members": [], "overrides": [
            {"id": "beta", "harness": "claude", "model": "model-a", "effort": "high"},
            {"id": "delta", "harness": "omp", "model": "model-a"}
        ]});
        let (g, p) = s.resolve_with(&req, &[]).unwrap();
        assert_eq!(ids(&p), vec!["alpha", "beta", "delta"], "empty members keep the group's; overrides replace in place or append");
        assert_eq!((p[1].harness.as_str(), p[1].effort.as_deref()), ("claude", Some("high")));
        assert_eq!(g.members, vec!["alpha", "beta", "delta"]);
        assert!(p.iter().filter(|x| x.model == "model-a").count() >= 2, "one model may serve several profiles");
        assert!(s.resolve_with(&json!({"members": ["alpha", "alpha"]}), &[]).unwrap_err().contains("twice"));
        assert!(s.resolve_with(&json!({"members": ["nobody"]}), &[]).unwrap_err().contains("unknown profile"));
        let dup = json!({"overrides": [{"id": "x", "harness": "omp"}, {"id": "x", "harness": "codex"}]});
        assert!(s.resolve_with(&dup, &[]).unwrap_err().contains("twice"));
        assert!(s.resolve_with(&json!({"overrides": [{"id": "x", "harness": "omp", "effort": "high"}]}), &[]).is_err());
    }

    #[test]
    fn ad_hoc_runs_need_no_saved_group() {
        let s = Settings { profiles: vec![prof("alpha", "omp", "m")], ..Settings::default() };
        assert!(s.resolve_with(&json!({}), &[]).unwrap_err().contains("no reviewer group"));
        assert!(s.resolve_with(&Value::Null, &[]).is_err());
        let (g, p) = s.resolve_with(&json!({"members": ["alpha"]}), &[]).unwrap();
        assert_eq!((g.id.as_str(), g.policy.as_str(), ids(&p)), (ADHOC_GROUP, "unanimous", vec!["alpha"]));
        let (g, p) =
            Settings::default().resolve_with(&json!({"overrides": [{"id": "solo", "harness": "codex", "model": "m"}], "policy": "collect"}), &[]).unwrap();
        assert_eq!((g.policy.as_str(), ids(&p)), ("collect", vec!["solo"]));
    }

    #[test]
    fn policy_and_quorum_are_checked_after_overrides() {
        let s = sample();
        let (adhoc, _) = s.resolve_with(&json!({"adhoc":true, "members":["alpha"]}), &[]).unwrap();
        assert_eq!(adhoc.id, ADHOC_GROUP);
        let (g, _) = s.resolve_with(&json!({"group": "trio", "policy": "Quorum", "quorum": 2}), &[]).unwrap();
        assert_eq!((g.policy.as_str(), g.quorum), ("quorum", 2));
        assert!(s.resolve_with(&json!({"group": "trio", "policy": "quorum"}), &[]).unwrap_err().contains("quorum 0"));
        assert!(s.resolve_with(&json!({"group": "trio", "policy": "quorum", "quorum": 2, "members": ["alpha"]}), &[]).is_err());
        assert!(s.resolve_with(&json!({"policy": "vote"}), &[]).is_err());
        assert!(s.resolve_with(&json!({"quorum": -1}), &[]).is_err());
        assert!(s.resolve_with(&json!({"members": "alpha"}), &[]).is_err());
        assert!(s.resolve_with(&json!({"group": 3}), &[]).is_err());
        assert!(s.resolve_with(&json!([1]), &[]).is_err());
    }

    #[test]
    fn review_deny_refuses_profiles() {
        let s = sample();
        let deny = vec!["MODEL-B".to_string(), String::new()];
        assert!(s.resolve_with(&json!({"group": "solo"}), &deny).is_ok());
        assert!(s.resolve_with(&json!({}), &deny).unwrap_err().contains("refused"), "model substring, any case");
        let over = json!({"group": "solo", "overrides": [{"id": "delta", "name": "Blocked One", "harness": "omp"}]});
        assert!(s.resolve_with(&over, &["blocked".into()]).is_err(), "names count too");
    }

    #[test]
    fn availability_follows_the_launch_catalog() {
        let cat = json!({"agents": [
            {"id": "omp", "installed": true, "models": ["m1"], "effortsByModel": {"m1": ["low", "high"]}},
            {"id": "codex", "installed": true, "models": [], "effortsByModel": {}},
            {"id": "claude", "installed": false, "models": ["c1"]},
        ]});
        let on = |_: &str| true;
        let mut p = prof("a", "omp", "m1:high");
        assert!(check_available(&cat, on, &[p.clone(), prof("b", "codex", "anything"), prof("c", "omp", "")]).is_ok());
        p.model = "m1:max".into();
        assert!(check_available(&cat, on, &[p.clone()]).unwrap_err().contains("effort max"));
        p.model = "m1".into();
        p.effort = Some("max".into());
        assert!(check_available(&cat, on, &[p]).is_err());
        assert!(check_available(&cat, on, &[prof("a", "omp", "m2")]).unwrap_err().contains("not offered"));
        assert!(check_available(&cat, on, &[prof("a", "claude", "c1")]).unwrap_err().contains("not installed"));
        assert!(check_available(&cat, on, &[prof("a", "antigravity", "")]).unwrap_err().contains("catalog"));
        assert!(check_available(&cat, |h| h != "codex", &[prof("b", "codex", "x")]).unwrap_err().contains("disabled"));
    }
}
