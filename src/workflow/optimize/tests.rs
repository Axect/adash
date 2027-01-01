use super::*;

#[test]
fn operator_policy_is_a_ceiling_and_fills_missing_options() {
    let cfg = crate::config::Suggestion {
        allow_new_sessions: false,
        max_parallel: 7,
        prefer_existing_sessions: false,
        strategy: "cost".into(),
        ..Default::default()
    };
    let mut r = Request::default();
    configured(&mut r, &json!({}), &cfg).unwrap();
    assert_eq!(r.policy.max_parallel, 7);
    assert!(!r.policy.prefer_existing_sessions && !r.policy.allow_new_sessions);
    assert_eq!(r.policy.strategy, Strategy::Cost);
    let j = json!({"policy":{"allowNewSessions":true,"maxParallel":20}});
    let mut r = Request::deserialize(&j).unwrap();
    configured(&mut r, &j, &cfg).unwrap();
    assert_eq!(r.policy.max_parallel, 7);
    assert!(!r.policy.allow_new_sessions);
}
use crate::collect::Agent;

fn agent(id: &str, root: &Path) -> Agent {
    Agent {
        name: id.into(),
        handle: Some(id.into()),
        identity: format!("session-{id}"),
        mapping_exact: true,
        worktree_path: root.display().to_string(),
        state: "idle".into(),
        agent_type: "omp".into(),
        model: Some(format!("model-{id}")),
        role: Some("writer".into()),
        ..Default::default()
    }
}
fn settings() -> Settings {
    let mut s:Settings=serde_json::from_value(json!({"profiles":[{"id":"alpha","name":"Alpha","model":"m1"},{"id":"beta","name":"Beta","model":"m2"}],
        "groups":[{"id":"dual","members":["alpha","beta"],"maxParallel":1},{"id":"solo","members":["alpha"]}],"projects":{"docs":"dual"},"defaultGroup":"solo"})).unwrap();
    s.profiles[0].role = "writer".into();
    s
}
fn request(stages: Value) -> Request {
    serde_json::from_value(json!({"name":"Example","stages":stages})).unwrap()
}
fn analyze(req: &Request, names: &[&str], settings: &Settings, deny: &[String]) -> Res<Value> {
    let root = std::env::temp_dir().canonicalize().unwrap();
    let snap = Snapshot { agents: names.iter().map(|n| agent(n, &root)).collect(), ..Default::default() };
    let cat = json!({"agents":[{"id":"omp","installed":true,"models":[{"id":"m1"},{"id":"m2"}]}]});
    let pool = roster(req, &root, &snap, settings, deny, &cat, |_| true);
    let out = compare(req, &root, &pool, true)?;
    for v in out["alternatives"].as_array().unwrap().iter().skip(1) {
        proposal::compile_plan(&v["plan"], &root, &snap, settings)?;
    }
    Ok(out)
}
fn task(prompt: &str) -> Value {
    json!({"type":"agent","prompt":prompt,"resources":{"write":[]}})
}

#[test]
fn roster_keeps_only_verified_local_workers_and_does_not_expose_conversations() {
    let root = std::env::temp_dir();
    let mut snap = Snapshot {
        agents: ["ok", "hidden", "unverified", "outside", "waiting", "draft", "busy", "caller", "gone", "queued"].iter().map(|id| agent(id, &root)).collect(),
        ..Default::default()
    };
    let a = &mut snap.agents;
    a[0].last_message = "private answer".into();
    a[1].hidden = true;
    a[2].mapping_exact = false;
    a[3].worktree_path = "/another/folder".into();
    a[4].state = "asking".into();
    a[5].draft = Some(json!({"text":"private input"}));
    a[6].state = "working".into();
    a[7].state = "working".into();
    a[8].identity.clear();
    a[9].queued = Some(json!({}));
    let r = Request { requester: "caller".into(), ..Default::default() };
    let settings = settings();
    let pool = roster(&r, &root, &snap, &settings, &["moDEL-ok".into()], &Value::Null, |_| true);
    assert_eq!(pool.workers.iter().filter(|w| !w.new_session).count(), 6);
    assert_eq!(pool.workers.iter().filter(|w| w.unavailable.is_none()).map(|w| w.id).collect::<Vec<_>>(), ["ok", "caller"]);
    assert!(!pool.workers[0].review_allowed);
    let text = json!(pool.workers).to_string();
    assert!(!text.contains("private") && !text.contains("session-"));
}

#[test]
fn direct_for_trivial_work_but_respect_handoff_and_role_constraints() {
    let s = Settings::default();
    let solo = analyze(&request(json!([[task("spellcheck")]])), &["one"], &s, &[]).unwrap();
    assert_eq!(solo["kind"], "direct");
    let r = request(json!([[{"type":"agent","role":"writer","model":"model-one","prompt":"Draft"}],
        [{"type":"approval","prompt":"Accept?"}],[{"type":"agent","agent":"two","prompt":"Polish"}]]));
    let out = analyze(&r, &["two", "one"], &s, &[]).unwrap();
    assert_eq!(out["plan"]["stages"][0][0]["agent"], "one");
    assert_eq!(out["metrics"]["humanGates"], 1);
    assert_eq!(out["metrics"]["handoffs"], 1);
    assert_eq!(analyze(&r, &["two"], &s, &[]).unwrap()["kind"], "blocked");
}

#[test]
fn independence_and_conflicting_or_uncertain_access() {
    let run = |a: Value, b: Value| {
        let r = request(json!([[a, b]]));
        analyze(&r, &["a", "b"], &Settings::default(), &[]).unwrap()
    };
    let write = |p: &str| json!({"type":"agent","prompt":"edit","resources":{"write":[p]}});
    let read = json!({"type":"agent","prompt":"check","resources":{"read":["x"],"write":[]}});
    assert_eq!(run(read.clone(), read.clone())["metrics"]["parallelTasks"], 1);
    assert_eq!(run(write("x"), write("y"))["metrics"]["parallelTasks"], 1);
    for other in [read, write("./x"), json!({"type":"agent","prompt":"unknown"}), task("unspecified reads")] {
        let out = run(write("x"), other);
        let workflow = &out["alternatives"][1];
        assert_eq!(workflow["metrics"]["stages"], 2);
        assert!(workflow["reasons"].as_array().unwrap().contains(&json!("file_conflict_or_unknown_writes")));
    }
    let invalid = request(json!([[write("../escape")]]));
    assert!(analyze(&invalid, &["a"], &Settings::default(), &[]).is_err());
}

#[test]
fn project_group_is_complete_capped_and_cannot_bypass_exclusions() {
    let review = json!({"type":"review","prompt":"Check"});
    let mut r = request(json!([[review],[{"type":"agent","agent":"editor","prompt":"Revise"}],[review]]));
    let s = settings();
    r.project = "docs".into();
    let out = analyze(&r, &["editor"], &s, &[]).unwrap();
    assert_eq!(out["metrics"]["reviews"], 4);
    assert_eq!(out["metrics"]["reviewStages"], 2);
    assert_eq!(out["metrics"]["stages"], 5);
    assert_eq!(out["plan"]["stages"][1][0]["profile"], "beta");
    assert!(analyze(&r, &["editor"], &s, &["M2".into()]).unwrap_err().contains("refused"));
    r.group = "solo".into();
    assert_eq!(analyze(&r, &["editor"], &s, &[]).unwrap()["metrics"]["reviews"], 2);
    r.policy.allow_new_sessions = false;
    assert_eq!(analyze(&r, &["editor"], &s, &[]).unwrap()["kind"], "blocked");
}

#[test]
fn excluded_reviewer_can_still_write_but_cannot_review() {
    let s = Settings::default();
    let deny = ["MODEL-A".into()];
    let mut r = request(json!([[{"type":"review","prompt":"Review"}]]));
    assert_eq!(analyze(&r, &["a"], &s, &deny).unwrap()["kind"], "blocked");
    r.requester = "b".into();
    assert_eq!(analyze(&r, &["a", "b"], &s, &deny).unwrap()["kind"], "blocked");
    r.stages[0][0].kind = Kind::Agent;
    r.stages[0][0].agent = Some("a".into());
    assert_eq!(analyze(&r, &["a"], &s, &deny).unwrap()["kind"], "workflow");
}

#[test]
fn alternatives_trade_parallelism_for_launch_cost_without_relaxing_limits() {
    let mut r = request(json!([[task("a"), task("b")]]));
    let s = settings();
    r.policy.strategy = Strategy::Speed;
    let fast = analyze(&r, &["a"], &s, &[]).unwrap();
    assert_eq!(fast["metrics"]["newSessions"], 1);
    assert_eq!(fast["metrics"]["parallelTasks"], 1);
    assert!(fast["alternatives"].as_array().unwrap().iter().any(|a| a["metrics"]["newSessions"] == 0 && a["metrics"]["stages"] == 2));
    r.policy.strategy = Strategy::Cost;
    assert_eq!(analyze(&r, &["a"], &s, &[]).unwrap()["kind"], "direct");
    r.policy.allow_new_sessions = false;
    r.policy.max_parallel = 1;
    let out = analyze(&r, &["a", "b"], &s, &[]).unwrap();
    for option in out["alternatives"].as_array().unwrap().iter().skip(1) {
        assert_eq!(option["metrics"]["parallelTasks"], 0);
        assert_eq!(option["metrics"]["newSessions"], 0);
    }
}

#[test]
fn inline_workers_use_the_catalog_but_need_no_saved_profiles() {
    let mut req = request(json!([[{"type":"agent","prompt":"Analyze","launch":{"harness":"omp","model":"m1"}}]]));
    let mut settings = Settings::default();
    inline_profiles(&mut req, &mut settings).unwrap();
    let out = analyze(&req, &[], &settings, &[]).unwrap();
    assert_eq!(out["plan"]["stages"][0][0]["launch"]["model"], "m1");
    assert!(out["plan"]["stages"][0][0].get("profile").is_none());
    req.policy.allow_new_sessions = false;
    assert_eq!(analyze(&req, &[], &settings, &[]).unwrap()["kind"], "blocked");
}

#[test]
fn active_reservation_blocks_conflicting_assignment() {
    let root = std::env::temp_dir().canonicalize().unwrap();
    let r = request(json!([[{"type":"agent","prompt":"Edit","agent":"a","resources":{"write":["reserved"]}}]]));
    let snap = Snapshot { agents: vec![agent("a", &root)], ..Default::default() };
    let s = Settings::default();
    let mut pool = roster(&r, &root, &snap, &s, &[], &Value::Null, |_| true);
    pool.active.push(Access { read: vec![root.join("reserved")], ..Default::default() });
    assert_eq!(compare(&r, &root, &pool, false).unwrap()["kind"], "blocked");
}
