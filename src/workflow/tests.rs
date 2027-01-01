use super::*;

fn graph(yaml: &str) -> Res<Value> {
    let mut run = compile::compile(&format!("apiVersion: adash/v1\nname: sample\nsteps:\n{yaml}"), &json!({}), &profiles::Settings::default())?;
    run["id"] = json!("w123");
    run["status"] = json!("running");
    Ok(run)
}

#[test]
fn human_gate_keeps_the_approved_work_in_the_handoff() {
    let mut run = json!({"steps":[
        {"id":"draft","type":"agent","result":{"text":"draft A"}},
        {"id":"gate","type":"approval","needs":["draft"],"result":{"at":1}},
        {"id":"style","type":"question","needs":["gate"],"result":{"answer":"short"}}
    ]});
    let next = json!({"needs":["style"]});
    assert_eq!(engine::job_inputs(&run, &next).len(), 1);
    run["digest"] = json!("edited");
    let inputs = engine::job_inputs(&run, &next);
    assert_eq!(inputs[0]["result"]["answer"], "short");
    assert_eq!(inputs[2]["result"]["text"], "draft A");
}

#[test]
fn late_planner_result_cannot_complete_the_first_task() {
    let mut r = graph("- {id: first, type: agent, agent: cedar, prompt: Draft}").unwrap();
    r["proposal"] = json!({"request":"Draft"});
    let planning = engine::attempt_id(&r, 0, 1);
    r["proposal"]["approved"] = json!(true);
    let first = engine::attempt_id(&r, 0, 1);
    r["steps"][0]["attempt"] = json!(first);
    r["steps"][0]["status"] = json!("running");
    r["steps"][0]["handle"] = json!("t1");
    let reply = json!({"handle":"t1","result":{"name":"Late plan","stages":[[{"type":"approval","prompt":"Run?"}]]}});
    assert!(engine::job(&mut r, &planning, "submit", &reply, &Snapshot::default()).is_err());
    assert_eq!(r["steps"][0]["status"], "running");
}

#[test]
fn rejects_cycles_unbounded_loops_and_injected_execution_state() {
    for invalid in [
        "- {id: wait, type: wait, needs: [wait], seconds: 1}",
        "- {id: wait, type: wait, needs: [lost], seconds: 1}",
        "- {id: a, type: wait, seconds: 1}\n- {id: a, type: approval, prompt: ok}",
        "- {id: a, type: approval, prompt: ok, status: succeeded}",
        "- {id: a, type: repeat, steps: []}",
        "- {id: a, type: shell, command: arbitrary}",
        "- {id: a, type: wait, seconds: -1}",
    ] {
        assert!(graph(invalid).is_err(), "{invalid}")
    }
}

#[test]
fn stale_approval_and_wrong_branch_cannot_advance() {
    let db = Store::memory().unwrap();
    db.create(
        &graph(
            "- {id: start, type: approval, prompt: 'Proceed?'}\n- id: later\n  type: wait\n  seconds: 45\n  needs: [start]\n  when: {eq: ['$start.answer', no]}",
        )
        .unwrap(),
    )
    .unwrap();
    let snap = Snapshot::default();
    engine::tick(&db, &snap).unwrap();
    let r = db.get("w123").unwrap();
    assert_eq!(r["status"], "approval");
    let approve = || db.update("w123", "approve", |run| engine::control(run, "approve", &json!({"revision":r["revision"],"step":"start"})));
    approve().unwrap();
    assert!(approve().is_err());
    engine::tick(&db, &snap).unwrap();
    let r = db.get("w123").unwrap();
    assert_eq!(r["steps"][1]["status"], "skipped");
    assert_eq!(r["status"], "succeeded");
}

#[test]
fn parallel_members_and_repeat_have_distinct_ids_and_stop_at_success() {
    let db = Store::memory().unwrap();
    let r=graph("- id: m\n  type: map\n  items: [a, b]\n  steps:\n    - {id: run, type: wait, seconds: 0}\n- id: loop\n  needs: [m]\n  type: repeat\n  max_iterations: 3\n  until: {eq: ['$verify.status', succeeded]}\n  steps:\n    - {id: verify, type: wait, seconds: 0}").unwrap();
    db.create(&r).unwrap();
    engine::tick(&db, &Snapshot::default()).unwrap();
    let r = db.get("w123").unwrap();
    assert_eq!(r["status"], "succeeded");
    assert_eq!(r["steps"][0]["item"], "a");
    assert_eq!(r["steps"][1]["item"], "b");
    assert_eq!(steps(&r).iter().find(|s| s["id"] == "loop_2_verify").unwrap()["status"], "skipped");
}

fn assigned() -> Value {
    json!({"id":"w123","status":"running","maxAttempts":2,"revision":1,"steps":[{"id":"a","status":"running","type":"agent","needs":[],"attemptNo":1,"attempt":"w123-1-1","handle":"t_abcd"}]})
}

#[test]
fn interrupted_intents_are_not_sent_again_on_recovery() {
    let db = Store::memory().unwrap();
    let mut run = assigned();
    run["steps"][0]["status"] = json!("dispatching");
    db.create(&run).unwrap();
    let snap = Snapshot::default();
    for _ in 0..2 {
        engine::tick(&db, &snap).unwrap();
    }
    let r = db.get("w123").unwrap();
    assert_eq!(r["steps"][0]["status"], "uncertain");
    assert_eq!(r["steps"][0]["attemptNo"], 1);
}

#[test]
fn manual_retry_and_cancellation_reject_late_results() {
    let mut r = assigned();
    let snap = Snapshot::default();
    let msg = json!({"handle":"t_abcd","reason":"need a reference","result":{"answer":"yes"}});
    assert!(engine::job(&mut r, "w123-1-1", "submit", &json!({"handle":"t_other","result":{"answer":true}}), &snap).is_err());
    engine::job(&mut r, "w123-1-1", "block", &msg, &snap).unwrap();
    let mut other = r.clone();
    engine::control(&mut other, "cancel", &json!({"revision":1})).unwrap();
    engine::control(&mut r, "retry", &json!({"step":"a","revision":1})).unwrap();
    for run in [&mut r, &mut other] {
        assert!(engine::job(run, "w123-1-1", "submit", &msg, &snap).is_err())
    }
}

#[test]
fn review_execution_success_is_not_acceptance() {
    let mut run = assigned();
    run["review"] = json!({"mode":"accept","group":{"policy":"unanimous"}});
    let mut answer = json!({"handle":"t_abcd","result":{"verdict":"changes_requested","findings":[]}});
    let snap = Snapshot::default();
    assert!(engine::job(&mut run, "w123-1-1", "submit", &answer, &snap).is_err());
    answer["result"]["findings"] = json!(["Missing assumption"]);
    for _ in 0..2 {
        engine::job(&mut run, "w123-1-1", "submit", &answer, &snap).unwrap()
    }
    assert_eq!(run["steps"][0]["status"], "succeeded");
    assert_eq!(review::outcome(&run), "changes_requested");
    run["steps"].as_array_mut().unwrap().push(json!({"id":"b","result":{"verdict":"accepted"}}));
    run["review"]["group"]["policy"] = json!("majority");
    assert_eq!(review::outcome(&run), "changes_requested");
    run["review"]["group"] = json!({"policy":"quorum","quorum":1});
    assert_eq!(review::outcome(&run), "accepted");
}

#[test]
fn a_late_submission_never_votes_in_a_new_round_even_on_the_same_worker() {
    let mut r = assigned();
    r["review"] = json!({"round":1,"mode":"accept"});
    let old = engine::attempt_id(&r, 0, 1);
    r["review"]["round"] = json!(2);
    r["steps"][0]["attempt"] = json!(engine::attempt_id(&r, 0, 1));
    let j = json!({"handle":"t_abcd","result":{"verdict":"accepted","findings":[]}});
    assert!(engine::job(&mut r, &old, "submit", &j, &Snapshot::default()).is_err());
    assert_eq!(r["steps"][0]["status"], "running");
}

#[test]
fn a_paused_run_keeps_its_write_lease_until_cancelled() {
    let db = Store::memory().unwrap();
    let mut r = assigned();
    r["status"] = json!("paused");
    r["steps"][0]["resources"] = json!({"write":["paper.md"]});
    db.create(&r).unwrap();
    let mut other = graph("- {id: edit, type: agent, agent: second, prompt: inspect, resources: {read: [paper.md]}}").unwrap();
    other["id"] = json!("other");
    db.create(&other).unwrap();
    engine::tick(&db, &Snapshot::default()).unwrap();
    assert_eq!(db.get("other").unwrap()["steps"][0]["status"], "ready");
    db.update("w123", "cancel", |r| engine::control(r, "cancel", &json!({"revision":1}))).unwrap();
    engine::tick(&db, &Snapshot::default()).unwrap();
    // With no session named second it now reaches agent resolution and fails without sending.
    assert_eq!(db.get("other").unwrap()["steps"][0]["status"], "failed");
}

#[test]
fn compile_review_freezes_distinct_profiles_with_the_same_model() {
    let mut settings: profiles::Settings = serde_json::from_value(json!({
        "profiles":[{"id":"a","model":"test/model"},{"id":"b","model":"test/model"}],
        "groups":[{"id":"pair","members":["a","b"],"maxParallel":1}],"defaultGroup":"pair"
    }))
    .unwrap();
    let definition = "apiVersion: adash/v1\nname: review\nsteps:\n  - {id: check, type: review, file: sample.md}";
    let run = compile::compile(definition, &json!({}), &settings).unwrap();
    settings.groups.clear();
    let ss = steps(&run);
    assert_eq!(ss[0]["type"], "snapshot");
    assert_eq!(ss[1]["profile"]["id"], "a");
    assert_eq!(ss[2]["profile"]["id"], "b");
    assert_eq!(ss[2]["limit"], 1);
    assert_eq!(ss[3]["needs"], json!(["check_member_1", "check_member_2", "check_snapshot"]));
}

#[test]
fn content_drift_prevents_approval() {
    let root = std::env::temp_dir().join(format!("workflow-drift-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let f = root.join("source.txt");
    let copy = root.join("frozen.txt");
    std::fs::write(&f, "first").unwrap();
    std::fs::write(&copy, "first").unwrap();
    let hash = review::artifact("unused", &f, false).unwrap()["sha256"].clone();
    let mut r = json!({"revision":2,"cwd":root,"review":{"file":f,"artifact":{"path":copy,"sha256":hash}},"steps":[{"id":"human","type":"approval","status":"approval"}]});
    let j = json!({"revision":2,"step":"human"});
    review::check(&r).unwrap();
    std::fs::write(&f, "second").unwrap();
    assert!(engine::control(&mut r, "approve", &j).is_err());
    assert_eq!(r["steps"][0]["status"], "approval");
    std::fs::remove_dir_all(root).unwrap();
}
