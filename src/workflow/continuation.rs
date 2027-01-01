//! Continuing from one succeeded agent result. A source names the run, the step and the run
//! revision the user saw. A discussion or a branch leaves the original run untouched. A
//! revision replaces only the still pending steps of a paused staged run, and only when the
//! user approves the new plan: the approved plan becomes a new run linked from the old one,
//! and the old run closes in the same transaction, so nothing pending there can dispatch.
use super::{engine, proposal, steps, store::Store, text};
use crate::{
    collect::Snapshot,
    util::{LockExt, Res},
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::path::Path;

/// Longest question and answer a result discussion hands on, in characters.
const MAX_DISCUSSION: usize = 8000;

struct Source<'a> {
    run: &'a str,
    step: &'a str,
    revision: i64,
    mode: &'a str,
}

fn parse(v: &Value) -> Res<Source<'_>> {
    let obj = v.as_object().ok_or("source must name a run, step, revision and mode")?;
    if let Some(k) = obj.keys().find(|k| !matches!(k.as_str(), "run" | "step" | "revision" | "mode" | "discussion")) {
        return Err(format!("source has an unexpected field \"{k}\""));
    }
    let id = |k: &str| v[k].as_str().filter(|s| !s.trim().is_empty()).ok_or_else(|| format!("source needs a {k} id"));
    let (run, step) = (id("run")?, id("step")?);
    let revision = v["revision"].as_u64().and_then(|r| i64::try_from(r).ok()).filter(|r| *r >= 1).ok_or("source needs the run revision you saw")?;
    let mode = v["mode"].as_str().filter(|m| matches!(*m, "discuss" | "branch" | "revise")).ok_or("source mode must be discuss, branch or revise")?;
    match v.get("discussion") {
        None => (),
        Some(Value::String(d)) if d.chars().count() <= MAX_DISCUSSION => (),
        Some(_) => return Err(format!("the discussion must be text of at most {MAX_DISCUSSION} characters")),
    }
    Ok(Source { run, step, revision, mode })
}

fn step<'a>(doc: &'a Value, id: &str) -> Option<&'a Value> {
    steps(doc).iter().find(|s| s["id"] == id)
}

/// Not started and not finished: what a revision may replace.
fn pending(s: &Value) -> bool {
    matches!(text(s, "status"), "waiting" | "ready" | "approval")
}

fn revisable(doc: &Value, revision: i64) -> Res<()> {
    if doc["revision"].as_i64() != Some(revision) {
        return Err("revision conflict: the workflow changed since you opened this result; reopen it before revising".into());
    }
    if !doc["digest"].is_string() || doc["proposal"].is_object() && doc["proposal"]["approved"] != true {
        return Err("only an approved staged plan can be revised; start a new branch instead".into());
    }
    if doc["status"] != "paused" {
        return Err("pause the workflow before revising its remaining steps".into());
    }
    if steps(doc).iter().any(|s| matches!(text(s, "status"), "running" | "dispatching" | "uncertain" | "blocked")) {
        return Err("some started steps are still open; let them finish or resolve them before revising".into());
    }
    if !steps(doc).iter().any(pending) {
        return Err("nothing is left to revise; start a new branch instead".into());
    }
    Ok(())
}

/// The source run, checked, and the inputs a continued plan receives: the selected result
/// first, then for a revision every completed result the replaced steps would have received.
fn resolve(store: &Store, src: &Source) -> Res<(Value, Value)> {
    let (doc, unchanged) = store.get_since(src.run, src.step, src.revision)?;
    let s = step(&doc, src.step).ok_or("the selected result is no longer part of that workflow")?;
    if s["type"] != "agent" || s["status"] != "succeeded" || s["result"].as_object().is_none_or(|o| o.is_empty()) {
        return Err("only a succeeded agent result can be continued".into());
    }
    if !unchanged {
        return Err("revision conflict: the selected result changed; reopen it".into());
    }
    let mut inputs = vec![json!({"id":s["id"],"status":s["status"],"result":s["result"]})];
    if src.mode == "revise" {
        revisable(&doc, src.revision)?;
        for p in steps(&doc).iter().filter(|s| pending(s)) {
            for input in engine::job_inputs(&doc, p) {
                if input["status"] == "succeeded" && !inputs.iter().any(|i| i["id"] == input["id"]) {
                    inputs.push(input);
                }
            }
        }
    }
    Ok((doc, Value::Array(inputs)))
}

fn remaining(doc: &Value) -> Value {
    let who = |s: &Value| [&s["agentName"], &s["profile"]["name"], &s["agent"]].into_iter().find(|v| v.is_string()).cloned().unwrap_or(Value::Null);
    steps(doc)
        .iter()
        .filter(|s| pending(s))
        .map(|s| json!({"id":s["id"],"type":s["type"],"status":s["status"],"prompt":s["prompt"],"agent":who(s),"needs":s["needs"]}))
        .collect()
}

/// Check a source for a discussion or a plan request and return what the originating
/// session needs: `{cwd, agent, identity, answer, remaining}`. The session that produced
/// the result must still be live under the same identity.
pub(super) fn context(source: &Value, snap: &Snapshot) -> Res<Value> {
    context_in(super::db()?, source, snap)
}

fn context_in(store: &Store, source: &Value, snap: &Snapshot) -> Res<Value> {
    let src = parse(source)?;
    let (doc, _) = resolve(store, &src)?;
    let s = step(&doc, src.step).ok_or("the selected result is no longer part of that workflow")?;
    let (handle, identity) = (text(s, "handle"), text(s, "identity"));
    let mut live = snap.agents.iter().filter(|a| !handle.is_empty() && a.handle.as_deref() == Some(handle));
    let gone = "the session that produced this result is no longer running; start a new branch from the board instead";
    let a = live.next().ok_or(gone)?;
    if live.next().is_some() || a.hidden || !a.mapping_exact || identity.is_empty() || a.identity != identity {
        return Err(gone.into());
    }
    if !proposal::same_folder(&a.worktree_path, Path::new(text(&doc, "cwd"))) {
        return Err("the session that produced this result now works in another folder".into());
    }
    Ok(json!({"cwd":doc["cwd"],"agent":handle,"identity":identity,"answer":s["result"],"remaining":remaining(&doc)}))
}

fn bind(run: &Value) -> String {
    let mut hash = Sha256::new();
    serde_json::to_writer(&mut hash, &json!([run["digest"], run["source"], run["sourceInputs"]])).expect("serializing a JSON value to a digest cannot fail");
    format!("{:x}", hash.finalize())
}

/// Bind a compiled plan (with its digest) to a branch or revision source: `source` is kept
/// as given, the source results become `sourceInputs`, and the digest covers both, so a
/// start fails when the selected result changed after the preview.
pub(super) fn attach(run: &mut Value, source: &Value) -> Res<()> {
    attach_in(super::db()?, run, source)
}

fn attach_in(store: &Store, run: &mut Value, source: &Value) -> Res<()> {
    let src = parse(source)?;
    if src.mode == "discuss" {
        return Err("a discussion does not start a plan; ask for a branch or a revision".into());
    }
    if !run["digest"].is_string() || !run["cwd"].is_string() {
        return Err("compile the plan before continuing from a result".into());
    }
    let (doc, inputs) = resolve(store, &src)?;
    if !proposal::same_folder(text(&doc, "cwd"), Path::new(text(run, "cwd"))) {
        return Err("a continued plan must run in the folder of the original workflow".into());
    }
    run["source"] = source.clone();
    run["sourceInputs"] = inputs;
    run["digest"] = json!(bind(run));
    Ok(())
}

/// Approve proposal `id`, requested from the result named in `run.source`, with the checked
/// and attached plan `run`. A branch leaves the original run unchanged; a revision closes the
/// original's pending steps and links both runs in the same transaction.
pub(super) fn activate(id: &str, j: &Value, run: Value) -> Res<Value> {
    let store = super::db()?;
    let _owner = super::OWNER.plock();
    let out = activate_in(store, id, j, run)?;
    super::refresh_handles(store)?;
    Ok(out)
}

fn activate_in(store: &Store, id: &str, j: &Value, mut run: Value) -> Res<Value> {
    let source = run["source"].clone();
    let src = parse(&source)?;
    if src.mode == "discuss" {
        return Err("a discussion does not start a plan".into());
    }
    if id.is_empty() || id == src.run {
        return Err("request a plan from the result first".into());
    }
    if store.get(id)?["source"] != source {
        return Err("revision conflict: this plan was requested for another result; request a plan again".into());
    }
    let (doc, inputs) = resolve(store, &src)?;
    if inputs != run["sourceInputs"] {
        return Err("revision conflict: the selected result changed; preview again".into());
    }
    let pinned = doc["revision"].clone();
    let revise = src.mode == "revise";
    if revise {
        run["supersedes"] = json!(src.run);
    }
    store.update_pair((src.run, "superseded"), (id, "plan_approved"), |old, r| {
        if old["revision"] != pinned {
            return Err("revision conflict: the original workflow changed; reopen the result".into());
        }
        super::planning::approve(r, j, run)?;
        if revise {
            for s in old["steps"].as_array_mut().into_iter().flatten().filter(|s| pending(s)) {
                s["status"] = json!("cancelled");
                s["message"] = json!(format!("replaced by approved revision {id}"));
            }
            old["status"] = json!("cancelled");
            old["outcome"] = json!("superseded");
            old["supersededBy"] = json!(id);
        }
        Ok(())
    })?;
    store.get(id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::collect::Agent;

    const CWD: &str = "/work/project";

    fn live(handle: &str) -> Snapshot {
        let a = Agent {
            name: "Writer".into(),
            handle: Some(handle.into()),
            worktree_path: CWD.into(),
            identity: format!("/s/{handle}.jsonl"),
            mapping_exact: true,
            ..Default::default()
        };
        Snapshot { agents: vec![a], ..Default::default() }
    }

    fn original(status: &str) -> Value {
        json!({"id":"w_old","status":status,"cwd":CWD,"digest":"d0","steps":[
            {"id":"q1_1","type":"agent","status":"succeeded","handle":"t1","identity":"/s/t1.jsonl","needs":[],"result":{"answer":"draft at a.md"}},
            {"id":"q2_1","type":"approval","status":"waiting","needs":["q1_1"],"prompt":"Accept?"},
            {"id":"q3_1","type":"agent","status":"waiting","handle":"t1","needs":["q2_1"],"prompt":"Polish"}]})
    }

    fn source(mode: &str, revision: i64) -> Value {
        json!({"run":"w_old","step":"q1_1","revision":revision,"mode":mode,"discussion":"Q: why? A: because."})
    }

    fn compiled() -> Value {
        json!({"name":"Next","cwd":CWD,"digest":"d1","version":1,"steps":[{"id":"q1_1","type":"agent","status":"waiting","needs":[],"prompt":"Continue"}]})
    }

    fn proposal_run(db: &Store, id: &str, src: &Value) -> Value {
        db.create(&json!({"id":id,"status":"approval","cwd":CWD,"source":src,"proposal":{"request":"continue"},"steps":[
            {"id":"planner","type":"agent","status":"succeeded","agentName":"Writer","result":{"name":"Next","stages":[]}},
            {"id":"confirm_plan","type":"approval","status":"approval","needs":["planner"]}]}))
            .unwrap();
        db.get(id).unwrap()
    }

    fn attached(db: &Store, src: &Value) -> Value {
        let mut run = compiled();
        attach_in(db, &mut run, src).unwrap();
        run
    }

    #[test]
    fn context_requires_the_live_source_session_and_a_stable_result() {
        let db = Store::memory().unwrap();
        db.create(&original("running")).unwrap();
        let ctx = context_in(&db, &source("discuss", 1), &live("t1")).unwrap();
        assert_eq!((ctx["cwd"].as_str(), ctx["agent"].as_str(), ctx["identity"].as_str()), (Some(CWD), Some("t1"), Some("/s/t1.jsonl")));
        assert_eq!(ctx["answer"]["answer"], "draft at a.md");
        assert_eq!(ctx["remaining"].as_array().unwrap().len(), 2);
        assert!(context_in(&db, &source("discuss", 1), &live("t2")).is_err());
        let mut other = live("t1");
        other.agents[0].identity = "/s/other.jsonl".into();
        assert!(context_in(&db, &source("discuss", 1), &other).is_err());
        let mut bad = source("discuss", 1);
        bad["extra"] = json!(1);
        assert!(context_in(&db, &bad, &live("t1")).is_err());
        bad = source("discuss", 1);
        bad["discussion"] = json!("x".repeat(MAX_DISCUSSION + 1));
        assert!(context_in(&db, &bad, &live("t1")).is_err());
        assert!(context_in(&db, &source("discuss", 2), &live("t1")).is_err());
        // Later progress elsewhere keeps the result valid; a change to the result does not.
        db.update("w_old", "advance", |r| {
            r["steps"][1]["status"] = json!("approval");
            Ok(())
        })
        .unwrap();
        assert!(context_in(&db, &source("branch", 1), &live("t1")).is_ok());
        db.update("w_old", "retry", |r| {
            r["steps"][0]["result"] = json!({"answer":"other"});
            Ok(())
        })
        .unwrap();
        assert!(context_in(&db, &source("branch", 1), &live("t1")).is_err());
        assert!(context_in(&db, &source("branch", 3), &live("t1")).is_ok());
    }

    #[test]
    fn revise_needs_a_paused_staged_run_without_open_work() {
        let db = Store::memory().unwrap();
        db.create(&original("running")).unwrap();
        assert!(context_in(&db, &source("revise", 1), &live("t1")).unwrap_err().contains("pause"));
        db.update("w_old", "pause", |r| {
            r["status"] = json!("paused");
            r["steps"][2]["status"] = json!("running");
            Ok(())
        })
        .unwrap();
        assert!(context_in(&db, &source("revise", 2), &live("t1")).unwrap_err().contains("still open"));
        db.update("w_old", "done", |r| {
            r["steps"][2]["status"] = json!("waiting");
            Ok(())
        })
        .unwrap();
        assert!(context_in(&db, &source("revise", 2), &live("t1")).unwrap_err().contains("revision conflict"));
        assert!(context_in(&db, &source("revise", 3), &live("t1")).is_ok());
    }

    #[test]
    fn attach_binds_source_and_result_into_the_digest() {
        let db = Store::memory().unwrap();
        db.create(&original("running")).unwrap();
        let src = source("branch", 1);
        let run = attached(&db, &src);
        assert_eq!(run["source"], src);
        assert_eq!(run["sourceInputs"], json!([{"id":"q1_1","status":"succeeded","result":{"answer":"draft at a.md"}}]));
        assert_ne!(run["digest"], "d1");
        assert_eq!(attached(&db, &src)["digest"], run["digest"]);
        let mut edited = src.clone();
        edited["discussion"] = json!("another question");
        assert_ne!(attached(&db, &edited)["digest"], run["digest"]);
        let mut elsewhere = compiled();
        elsewhere["cwd"] = json!("/work/other");
        assert!(attach_in(&db, &mut elsewhere, &src).is_err());
        assert!(attach_in(&db, &mut compiled(), &source("discuss", 1)).is_err());
        assert!(attach_in(&db, &mut compiled(), &source("revise", 1)).is_err());
    }

    #[test]
    fn branch_approval_leaves_the_original_untouched() {
        let db = Store::memory().unwrap();
        db.create(&original("running")).unwrap();
        let src = source("branch", 1);
        let p = proposal_run(&db, "w_new", &src);
        let run = attached(&db, &src);
        let j = json!({"revision":p["revision"],"source":src,"proposalId":"w_new"});
        assert!(activate_in(&db, "", &j, run.clone()).is_err());
        let mut forged = run.clone();
        forged["sourceInputs"][0]["result"] = json!({"answer":"forged"});
        assert!(activate_in(&db, "w_new", &j, forged).is_err());
        let started = activate_in(&db, "w_new", &j, run).unwrap();
        assert_eq!(started["status"], "running");
        assert_eq!(started["source"], src);
        assert_eq!(started["proposal"]["approved"], true);
        assert!(started.get("supersedes").is_none());
        let old = db.get("w_old").unwrap();
        assert_eq!((old["revision"].as_i64(), old["status"].as_str()), (Some(1), Some("running")));
    }

    #[test]
    fn revise_approval_supersedes_the_pending_tail_once() {
        let db = Store::memory().unwrap();
        db.create(&original("paused")).unwrap();
        let src = source("revise", 1);
        let run = attached(&db, &src);
        assert_eq!(run["sourceInputs"].as_array().map(Vec::len), Some(1));
        let p = proposal_run(&db, "w_new", &src);
        let twin = proposal_run(&db, "w_twin", &src);
        let mut other = src.clone();
        other["mode"] = json!("branch");
        let wrong = proposal_run(&db, "w_wrong", &other);
        let j = |p: &Value| json!({"revision":p["revision"],"source":src,"proposalId":p["id"]});
        assert!(activate_in(&db, "w_wrong", &j(&wrong), run.clone()).unwrap_err().contains("another result"));
        let started = activate_in(&db, "w_new", &j(&p), run.clone()).unwrap();
        assert_eq!((started["status"].as_str(), started["supersedes"].as_str()), (Some("running"), Some("w_old")));
        let old = db.get("w_old").unwrap();
        assert_eq!((old["status"].as_str(), old["supersededBy"].as_str()), (Some("cancelled"), Some("w_new")));
        let statuses: Vec<&str> = steps(&old).iter().map(|s| text(s, "status")).collect();
        assert_eq!(statuses, ["succeeded", "cancelled", "cancelled"]);
        assert_eq!(old["steps"][0]["result"]["answer"], "draft at a.md");
        assert!(activate_in(&db, "w_twin", &j(&twin), run).is_err());
        assert_eq!(db.get("w_twin").unwrap()["status"], "approval");
    }

    #[test]
    fn revise_rejects_a_changed_original_at_approval() {
        let db = Store::memory().unwrap();
        db.create(&original("paused")).unwrap();
        let src = source("revise", 1);
        let run = attached(&db, &src);
        let p = proposal_run(&db, "w_new", &src);
        db.update("w_old", "resume", |r| {
            r["status"] = json!("running");
            Ok(())
        })
        .unwrap();
        let j = json!({"revision":p["revision"],"source":src,"proposalId":"w_new"});
        assert!(activate_in(&db, "w_new", &j, run).is_err());
        assert_eq!(db.get("w_new").unwrap()["status"], "approval");
        assert_eq!(db.get("w_old").unwrap()["steps"][2]["status"], "waiting");
    }
}
