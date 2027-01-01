//! The shared editable plan: ordered stages of tasks. A stage runs its tasks in parallel and
//! waits for every task of the stage before it. Plans name live sessions by handle or saved
//! profiles by id; nothing else reaches the compiled run. The digest binds a preview to the
//! exact sessions, profiles and prompts that a start will dispatch.
use super::{compile, text};
use crate::{collect::Agent, collect::Snapshot, profiles::Settings, util::Res};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, path::Path};

const MAX_STAGES: usize = 16;
const MAX_STEPS: usize = 32;
const MAX_NAME: usize = 120;
const MAX_PROMPT: usize = 4000;
const MAX_TEXT_BYTES: usize = 192 * 1024;

// Per-task, unsaved launch choices. Never accept a profile's identity, custom
// instructions, executable flags or trust settings from the launch object.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Launch<'a> {
    harness: &'a str,
    model: &'a str,
    effort: Option<&'a str>,
}

enum Target<'a> {
    Agent(&'a str),
    Profile(&'a str),
    Launch(Launch<'a>),
    Manual,
}

struct Row<'a> {
    kind: &'a str,
    target: Target<'a>,
    prompt: &'a str,
    verify: bool,
}

struct Plan<'a> {
    name: &'a str,
    stages: Vec<Vec<Row<'a>>>,
}

fn at(stage: usize, task: usize, msg: impl std::fmt::Display) -> String {
    format!("Stage {stage}, task {task}: {msg}")
}

fn parse(plan: &Value) -> Res<Plan<'_>> {
    let top = plan.as_object().ok_or("The plan must be an object with a name and stages.")?;
    if let Some(k) = top.keys().find(|k| !matches!(k.as_str(), "name" | "stages")) {
        return Err(format!("The plan has an unexpected field \"{k}\". Only name and stages are allowed."));
    }
    let name = plan["name"].as_str().map(str::trim).unwrap_or_default();
    if name.is_empty() {
        return Err("Give the plan a name.".into());
    }
    if name.chars().count() > MAX_NAME || name.chars().any(char::is_control) {
        return Err(format!("The plan name must be one line of at most {MAX_NAME} characters."));
    }
    let stages = plan["stages"].as_array().ok_or("The plan needs a list of stages.")?;
    if stages.is_empty() || stages.len() > MAX_STAGES {
        return Err(format!("A plan needs 1 to {MAX_STAGES} stages; this one has {}.", stages.len()));
    }
    let mut out = Vec::with_capacity(stages.len());
    let (mut total, mut bytes) = (0, 0);
    for (si, stage) in stages.iter().enumerate() {
        let s = si + 1;
        let rows = stage.as_array().ok_or_else(|| format!("Stage {s} must be a list of tasks."))?;
        if rows.is_empty() {
            return Err(format!("Stage {s} is empty. Add a task or remove the stage."));
        }
        total += rows.len();
        if total > MAX_STEPS {
            return Err(format!("A plan can hold at most {MAX_STEPS} tasks in all."));
        }
        let mut parsed: Vec<Row> = Vec::with_capacity(rows.len());
        for (ti, row) in rows.iter().enumerate() {
            let t = ti + 1;
            let obj = row.as_object().ok_or_else(|| at(s, t, "a task must be an object"))?;
            let kind = row["type"].as_str().ok_or_else(|| at(s, t, "choose a task type: agent, approval or question"))?;
            let allowed: &[&str] = match kind {
                "agent" => &["type", "agent", "profile", "launch", "verify", "prompt"],
                "approval" | "question" => &["type", "prompt"],
                _ => return Err(at(s, t, format!("unknown task type \"{kind}\"; use agent, approval or question"))),
            };
            if let Some(k) = obj.keys().find(|k| !allowed.contains(&k.as_str())) {
                return Err(at(s, t, format!("unexpected field \"{k}\" for a {kind} task")));
            }
            let prompt = row["prompt"].as_str().unwrap_or_default();
            if prompt.trim().is_empty() {
                return Err(at(s, t, "write what this task should do"));
            }
            if prompt.chars().count() > MAX_PROMPT {
                return Err(at(s, t, format!("the text is longer than {MAX_PROMPT} characters")));
            }
            if prompt.contains("$inputs.") {
                return Err(at(s, t, "the text may not contain \"$inputs.\"; reword it"));
            }
            bytes += prompt.len();
            let verify = row.get("verify").map(|v| v.as_bool().ok_or_else(|| at(s, t, "verify must be a boolean"))).transpose()?.unwrap_or(false);
            let target = match kind {
                "agent" if row.get("launch").is_some() => {
                    if row.get("agent").is_some() || row.get("profile").is_some() {
                        return Err(at(s, t, "a fresh session cannot also have another recipient"));
                    }
                    let launch = Launch::deserialize(&row["launch"]).map_err(|e| at(s, t, e))?;
                    let valid = |v: &str| !v.is_empty() && v.len() <= 256 && !v.starts_with('-') && !v.chars().any(|c| c.is_control() || c.is_whitespace());
                    if !crate::profiles::HARNESSES.contains(&launch.harness)
                        || !valid(launch.model)
                        || launch.model.contains(':')
                        || launch.effort.is_some_and(|e| !valid(e) || !compile::key(e))
                    {
                        return Err(at(s, t, "choose a valid harness, model and effort"));
                    }
                    Target::Launch(launch)
                }
                "agent" => {
                    let field = |k: &str| -> Res<Option<&str>> {
                        match row.get(k) {
                            None => Ok(None),
                            Some(v) => v.as_str().filter(|x| compile::key(x)).map(Some).ok_or_else(|| at(s, t, format!("\"{k}\" must be a valid id"))),
                        }
                    };
                    match (field("agent")?, field("profile")?) {
                        (Some(h), None) => {
                            if parsed.iter().any(|p| matches!(p.target, Target::Agent(x) if x == h)) {
                                return Err(at(s, t, format!("session {h} already has a task in this stage; move one task to another stage")));
                            }
                            Target::Agent(h)
                        }
                        (None, Some(p)) => Target::Profile(p),
                        (Some(_), Some(_)) => return Err(at(s, t, "choose either a running session or a profile, not both")),
                        (None, None) => return Err(at(s, t, "choose a running session or a profile")),
                    }
                }
                _ => Target::Manual,
            };
            parsed.push(Row { kind, target, prompt, verify });
        }
        out.push(parsed);
    }
    if bytes > MAX_TEXT_BYTES {
        return Err("The task texts are too long in total; shorten them.".into());
    }
    Ok(Plan { name, stages: out })
}

/// Structural checks only: no sessions, profiles or folders are consulted.
pub(super) fn validate(plan: &Value) -> Res<()> {
    parse(plan).map(drop)
}

pub(super) fn same_folder(path: &str, cwd: &Path) -> bool {
    let p = Path::new(path);
    !path.is_empty() && (p == cwd || p.canonicalize().is_ok_and(|c| c == cwd))
}

fn live<'a>(snap: &'a Snapshot, cwd: &Path, handle: &str) -> Res<&'a Agent> {
    let mut found = snap.agents.iter().filter(|a| a.handle.as_deref() == Some(handle));
    let a = found.next().filter(|a| !a.hidden).ok_or_else(|| format!("session {handle} is not running; choose another one"))?;
    if found.next().is_some() {
        return Err(format!("more than one session answers to {handle}; choose the session again"));
    }
    if !same_folder(&a.worktree_path, cwd) {
        return Err(format!("{} ({handle}) works in another folder; choose a session in {}", a.name, cwd.display()));
    }
    if !a.mapping_exact || a.identity.is_empty() {
        return Err(format!("{} ({handle}) has no verified session yet; wait a moment or choose another one", a.name));
    }
    Ok(a)
}

// The full compiled run before dispatch is deterministic, including bound sessions
// and profile instructions, but not live state, attempt IDs or timestamps.
fn digest(run: &Value) -> String {
    let mut hash = Sha256::new();
    serde_json::to_writer(&mut hash, run).expect("serializing a JSON value to a digest cannot fail");
    format!("{:x}", hash.finalize())
}

/// Compile a plan for `cwd` (already canonical) against live sessions and saved profiles.
pub(super) fn compile_plan(plan: &Value, cwd: &Path, snap: &Snapshot, settings: &Settings) -> Res<Value> {
    let parsed = parse(plan)?;
    let width = parsed.stages.iter().map(Vec::len).max().unwrap_or(1);
    let mut nodes = Vec::new();
    let mut bound: BTreeMap<String, &Agent> = BTreeMap::new();
    let mut local = std::borrow::Cow::Borrowed(settings);
    let mut checks = std::collections::BTreeSet::new();
    let mut previous: Vec<String> = Vec::new();
    for (si, stage) in parsed.stages.iter().enumerate() {
        let mut ids = Vec::with_capacity(stage.len());
        for (ti, row) in stage.iter().enumerate() {
            let id = format!("q{}_{}", si + 1, ti + 1);
            let mut node = json!({"id":id,"type":row.kind,"needs":previous,"prompt":row.prompt});
            if row.verify {
                checks.insert(id.clone());
                node["prompt"] =
                    json!(format!("Verify the preceding results independently. Do not edit files. Report findings with supporting evidence. {}", row.prompt));
            }
            match &row.target {
                Target::Agent(h) => {
                    bound.insert(id.clone(), live(snap, cwd, h).map_err(|e| at(si + 1, ti + 1, e))?);
                    node["agent"] = json!(h);
                }
                Target::Profile(p) => {
                    if !settings.profiles.iter().any(|x| x.id == *p) {
                        return Err(at(si + 1, ti + 1, format!("profile {p} is not saved; choose another profile")));
                    }
                    node["profile"] = json!(p);
                }
                Target::Launch(launch) => {
                    let mut profile = crate::profiles::Profile {
                        id: format!("fresh-{id}"),
                        name: format!("{}-{}-{}", launch.harness, si + 1, ti + 1),
                        harness: launch.harness.into(),
                        model: launch.model.into(),
                        effort: launch.effort.map(str::to_owned),
                        role: if row.verify { "reviewer" } else { "worker" }.into(),
                        timeout_secs: 3600,
                        ..Default::default()
                    };
                    while local.profiles.iter().any(|p| p.id == profile.id) {
                        profile.id.push('_');
                    }
                    crate::profiles::check_profile(&profile)?;
                    node["profile"] = json!(profile.id);
                    local.to_mut().profiles.push(profile);
                }
                Target::Manual => (),
            }
            nodes.push(node);
            ids.push(id);
        }
        previous = ids;
    }
    let source = json!({"apiVersion":"adash/v1","name":parsed.name,"policy":{"max_parallel":width},"steps":nodes});
    let mut run = compile::compile(&source.to_string(), &Value::Null, &local)?;
    for s in run["steps"].as_array_mut().ok_or("compiled plan has no steps")? {
        if let Some(a) = bound.get(text(s, "id")) {
            super::bind_session(s, a);
        }
        if checks.contains(text(s, "id")) {
            let (id, name, model) = if s["profile"].is_object() {
                let p = &s["profile"];
                (text(p, "id"), text(p, "name"), text(p, "model"))
            } else {
                (text(s, "handle"), text(s, "agentName"), text(s, "model"))
            };
            let deny = &crate::config::get().review.deny;
            if model.is_empty() && !deny.is_empty() || crate::profiles::review_exclusion(id, name, model, deny).is_some() {
                return Err(format!("{name}: reviewer excluded or model unknown; choose another verifier"));
            }
            s["verify"] = json!(true);
        }
    }
    run["cwd"] = json!(cwd);
    run["digest"] = json!(digest(&run));
    Ok(run)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{profiles::Profile, workflow::steps};

    const CWD: &str = "/work/project";

    fn agent(name: &str, handle: &str, path: &str) -> Agent {
        Agent {
            name: name.into(),
            handle: Some(handle.into()),
            worktree_path: path.into(),
            identity: format!("/sessions/{handle}.jsonl"),
            model: Some("model-a".into()),
            mapping_exact: true,
            state: "waiting".into(),
            ..Default::default()
        }
    }

    fn snap(agents: Vec<Agent>) -> Snapshot {
        Snapshot { agents, ..Default::default() }
    }

    fn settings() -> Settings {
        Settings { profiles: vec![Profile { id: "rev".into(), name: "Reviewer".into(), model: "m1".into(), ..Default::default() }], ..Default::default() }
    }

    fn run(plan: &Value, snap: &Snapshot) -> Res<Value> {
        compile_plan(plan, Path::new(CWD), snap, &settings())
    }

    fn basic() -> Value {
        json!({"name":"Ship it","stages":[
            [{"type":"agent","agent":"t_1","prompt":"Write the draft"},{"type":"agent","profile":"rev","prompt":"Check the tests"}],
            [{"type":"approval","prompt":"Proceed?"}],
            [{"type":"question","prompt":"Anything else?"}]]})
    }

    #[test]
    fn compiles_stages_in_order_with_bound_sessions() {
        let s = snap(vec![agent("Writer", "t_1", CWD)]);
        let r = run(&basic(), &s).unwrap();
        let ids: Vec<&str> = steps(&r).iter().map(|s| text(s, "id")).collect();
        assert_eq!(ids, ["q1_1", "q1_2", "q2_1", "q3_1"]);
        let st = steps(&r);
        assert_eq!(st[0]["needs"], json!([]));
        assert_eq!(st[2]["needs"], json!(["q1_1", "q1_2"]));
        assert_eq!(st[3]["needs"], json!(["q2_1"]));
        assert_eq!(
            (&st[0]["agent"], &st[0]["handle"], &st[0]["agentName"], &st[0]["model"]),
            (&json!("t_1"), &json!("t_1"), &json!("Writer"), &json!("model-a"))
        );
        assert_eq!(st[0]["identity"], "/sessions/t_1.jsonl");
        assert_eq!(st[1]["profile"]["id"], "rev");
        assert!(st[1]["handle"].is_null() && st[2]["agent"].is_null());
        assert_eq!((&r["name"], &r["cwd"], &r["maxParallel"], &r["version"]), (&json!("Ship it"), &json!(CWD), &json!(2), &json!(1)));
        assert!(r["maxAttempts"].is_u64() && r["inputs"] == json!({}));
        let d = text(&r, "digest");
        assert!(d.len() == 64 && d.bytes().all(|c| c.is_ascii_hexdigit()));
        assert_eq!(run(&basic(), &s).unwrap()["digest"], r["digest"]);
    }

    #[test]
    fn preview_preserves_the_worker_and_its_reported_effort() {
        let mut a = agent("Auditor", "t_1", CWD);
        a.agent_type = "antigravity".into();
        a.model = Some("gemini-4-neon-medium".into());
        let r = run(&basic(), &snap(vec![a.clone()])).unwrap();
        let step = &steps(&r)[0];
        assert_eq!(step["agentName"], "Auditor");
        assert_eq!(step["harness"], "antigravity");
        assert_eq!(step["model"], "gemini-4-neon-medium");
        assert_eq!(step["effort"], "medium");
        a.agent_type = "claude".into();
        let other = run(&basic(), &snap(vec![a])).unwrap();
        assert!(steps(&other)[0]["effort"].is_null());
        assert_ne!(other["digest"], r["digest"]);
    }

    #[test]
    fn digest_tracks_binding_not_status() {
        let base = run(&basic(), &snap(vec![agent("Writer", "t_1", CWD)])).unwrap()["digest"].clone();
        let mut busy = agent("Writer", "t_1", CWD);
        busy.state = "working".into();
        busy.state_since = 99;
        assert_eq!(run(&basic(), &snap(vec![busy])).unwrap()["digest"], base);
        let mut restarted = agent("Writer", "t_1", CWD);
        restarted.identity = "/sessions/other.jsonl".into();
        let mut switched = agent("Writer", "t_1", CWD);
        switched.model = Some("model-b".into());
        let renamed = agent("Editor", "t_1", CWD);
        for a in [restarted, switched, renamed] {
            assert_ne!(run(&basic(), &snap(vec![a])).unwrap()["digest"], base);
        }
        let mut changed = settings();
        changed.profiles[0].model = "m2".into();
        let other = compile_plan(&basic(), Path::new(CWD), &snap(vec![agent("Writer", "t_1", CWD)]), &changed).unwrap();
        assert_ne!(other["digest"], base);
        let mut edited = basic();
        edited["stages"][1][0]["prompt"] = json!("Proceed now?");
        assert_ne!(run(&edited, &snap(vec![agent("Writer", "t_1", CWD)])).unwrap()["digest"], base);
    }

    #[test]
    fn rejects_extras_and_injection() {
        let row = |r: Value| json!({"name":"x","stages":[[r]]});
        for bad in [
            json!({"name":"x","stages":[[{"type":"approval","prompt":"ok"}]],"policy":{"max_parallel":99}}),
            json!({"name":"x","stages":[[{"type":"approval","prompt":"ok"}]],"steps":[]}),
            row(json!({"type":"approval","prompt":"ok","status":"succeeded"})),
            row(json!({"type":"agent","agent":"t_1","prompt":"ok","id":"q9_9"})),
            row(json!({"type":"agent","agent":"t_1","prompt":"ok","needs":["x"]})),
            row(json!({"type":"agent","agent":"t_1","prompt":"ok","handle":"t_2"})),
            row(json!({"type":"agent","agent":"t_1","prompt":"ok","identity":"/forged"})),
            row(json!({"type":"agent","agent":"t_1","prompt":"ok","resources":{"write":["a"]}})),
            row(json!({"type":"agent","agent":"t_1","profile":"rev","prompt":"ok"})),
            row(json!({"type":"agent","prompt":"ok"})),
            row(json!({"type":"agent","agent":"../t_1","prompt":"ok"})),
            row(json!({"type":"agent","agent":7,"prompt":"ok"})),
            row(json!({"type":"approval","agent":"t_1","prompt":"ok"})),
            row(json!({"type":"shell","prompt":"rm -rf"})),
            row(json!({"type":"observe","agent":"t_1","prompt":"ok"})),
            row(json!({"type":"question","prompt":"$inputs.secret"})),
            row(json!({"type":"question","prompt":"see $inputs.path here"})),
            row(json!({"type":"question","prompt":"   "})),
            row(json!({"type":"question"})),
            row(json!("approval")),
        ] {
            assert!(validate(&bad).is_err(), "{bad}");
            assert!(run(&bad, &snap(vec![agent("Writer", "t_1", CWD)])).is_err(), "{bad}");
        }
        assert!(validate(&row(json!({"type":"question","prompt":"What about $HOME or inputs.x?"}))).is_ok());
    }

    #[test]
    fn rejects_invalid_counts_and_names() {
        let task = json!({"type":"approval","prompt":"ok"});
        let stages = |n: usize, per: usize| json!({"name":"x","stages":vec![vec![task.clone(); per]; n]});
        assert!(validate(&stages(16, 2)).is_ok());
        assert!(validate(&stages(1, 32)).is_ok());
        for bad in [
            stages(0, 1),
            stages(17, 1),
            stages(1, 33),
            stages(11, 3),
            json!({"name":"x","stages":[[task], []]}),
            json!({"name":"x","stages":[task]}),
            json!({"name":"  ","stages":[[task]]}),
            json!({"name":"two\nlines","stages":[[task]]}),
            json!({"name":"x".repeat(121),"stages":[[task]]}),
            json!({"stages":[[task]]}),
            json!({"name":"x","stages":[[{"type":"question","prompt":"a".repeat(4001)}]]}),
            json!([]),
        ] {
            assert!(validate(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn duplicate_handle_only_within_a_stage() {
        let s = snap(vec![agent("Writer", "t_1", CWD)]);
        let t = json!({"type":"agent","agent":"t_1","prompt":"go"});
        let dup = json!({"name":"x","stages":[[t, t]]});
        assert!(validate(&dup).unwrap_err().contains("already has a task"));
        let seq = json!({"name":"x","stages":[[t], [t]]});
        let r = run(&seq, &s).unwrap();
        assert_eq!(steps(&r)[1]["needs"], json!(["q1_1"]));
        assert_eq!(steps(&r)[1]["handle"], "t_1");
    }

    #[test]
    fn binds_only_unique_verified_sessions_in_this_folder() {
        let plan = json!({"name":"x","stages":[[{"type":"agent","agent":"t_1","prompt":"go"}]]});
        let mut hidden = agent("Writer", "t_1", CWD);
        hidden.hidden = true;
        let mut guessed = agent("Writer", "t_1", CWD);
        guessed.mapping_exact = false;
        let mut anonymous = agent("Writer", "t_1", CWD);
        anonymous.identity.clear();
        for agents in [
            vec![],
            vec![agent("Writer", "t_2", CWD)],
            vec![agent("Writer", "t_1", CWD), agent("Twin", "t_1", CWD)],
            vec![agent("Writer", "t_1", "/work/other")],
            vec![agent("Writer", "t_1", "/work/project-two")],
            vec![agent("Writer", "t_1", "")],
            vec![hidden],
            vec![guessed],
            vec![anonymous],
        ] {
            let err = run(&plan, &snap(agents)).unwrap_err();
            assert!(err.starts_with("Stage 1, task 1: "), "{err}");
        }
        // A live session named like a profile never captures the profile task, and vice versa.
        let s = snap(vec![agent("Reviewer", "t_9", CWD), agent("rev", "t_8", CWD)]);
        let p = json!({"name":"x","stages":[[{"type":"agent","profile":"rev","prompt":"go"}]]});
        let r = run(&p, &s).unwrap();
        assert!(steps(&r)[0]["handle"].is_null() && steps(&r)[0]["profile"]["id"] == "rev");
        let unknown = json!({"name":"x","stages":[[{"type":"agent","profile":"t_9","prompt":"go"}]]});
        assert!(run(&unknown, &s).unwrap_err().contains("not saved"));
        let by_name = json!({"name":"x","stages":[[{"type":"agent","agent":"rev","prompt":"go"}]]});
        assert!(run(&by_name, &s).unwrap_err().contains("not running"));
    }

    #[test]
    fn fresh_sessions_are_independent_and_digest_bound() {
        let task = json!({"type":"agent","launch":{"harness":"antigravity","model":"gemini-4-neon","effort":"medium"},"prompt":"Inspect"});
        let mut plan = json!({"name":"parallel","stages":[[{"type":"agent","agent":"t1","prompt":"First"},task,task],[{"type":"approval","prompt":"Continue?"}],[{"type":"agent","agent":"t1","prompt":"Combine"}]]});
        let snap = snap(vec![agent("Writer", "t1", CWD)]);
        let r = run(&plan, &snap).unwrap();
        let st = steps(&r);
        assert_ne!(st[1]["profile"]["id"], st[2]["profile"]["id"]);
        assert_eq!(st[1]["profile"]["effort"], "medium");
        assert_eq!(st[3]["needs"], json!(["q1_1", "q1_2", "q1_3"]));
        assert_eq!(st[4]["needs"], json!(["q2_1"]));
        plan["stages"][0][1]["launch"]["effort"] = json!("high");
        assert_ne!(r["digest"], run(&plan, &snap).unwrap()["digest"]);
        for key in ["agent", "profile"] {
            let mut bad = plan.clone();
            bad["stages"][0][1][key] = json!("t1");
            assert!(validate(&bad).is_err());
        }
        plan["stages"][0][1]["launch"]["autoTrust"] = json!(true);
        assert!(validate(&plan).is_err());
    }

    #[test]
    fn mixed_stage_runs_in_parallel() {
        let s = snap(vec![agent("Writer", "t_1", CWD), agent("Critic", "t_2", CWD)]);
        let plan = json!({"name":"x","stages":[
            [{"type":"agent","agent":"t_1","prompt":"a"},{"type":"agent","agent":"t_2","prompt":"b"},
             {"type":"agent","profile":"rev","prompt":"c"},{"type":"question","prompt":"d"}],
            [{"type":"agent","agent":"t_2","prompt":"e"},{"type":"approval","prompt":"f"}]]});
        let r = run(&plan, &s).unwrap();
        let st = steps(&r);
        assert_eq!(r["maxParallel"], 4);
        assert!(st[..4].iter().all(|x| x["needs"] == json!([])));
        assert!(st[4..].iter().all(|x| x["needs"] == json!(["q1_1", "q1_2", "q1_3", "q1_4"])));
        assert_eq!((text(&st[1], "handle"), text(&st[4], "handle"), text(&st[4], "id")), ("t_2", "t_2", "q2_1"));
    }
}
