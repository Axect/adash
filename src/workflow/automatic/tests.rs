use super::*;

fn agent(harness: &str) -> Agent {
    Agent {
        name: "Writer".into(),
        handle: Some("t_writer".into()),
        identity: "session-a".into(),
        mapping_exact: true,
        state: "done".into(),
        agent_type: harness.into(),
        last_answer_at: Some(10000),
        ..Default::default()
    }
}
fn message() -> Value {
    json!({"text":"두 버전을 독립적으로 검토하고 차이를 종합한 뒤 내 승인을 받아 줘. 검토해 줘.","clientId":"browser-42","suggestion":true})
}

#[test]
fn ordinary_messages_commands_and_followups_do_not_change() {
    let mut m = message();
    let a = agent("omp");
    for input in [
        "안녕",
        "설정 값을 변경해 줘",
        "What is the best way to review in parallel?",
        "이 워크플로는 어떻게 동작해?",
        "1. 승인하고 검토해 줘",
        "!run in parallel then ask me",
        "/btw 검토하고 승인을 받아 줘",
        "[adash job w-0-1] review then ask me",
        "no workflow, please review independently then verify",
    ] {
        m["text"] = json!(input);
        assert!(offer(&a, &m).is_none(), "{input}");
    }
    for (field, val) in [
        ("force", json!(true)),
        ("from", json!("other")),
        ("asText", json!(true)),
        ("files", json!(["file"])),
        ("images", json!(["img"])),
        ("suggestion", json!(false)),
        ("clientId", json!("")),
    ] {
        let mut m = message();
        m[field] = val;
        assert!(offer(&a, &m).is_none(), "{field}");
    }
    let mut a = a;
    a.decisions = json!([{"id":"d1"}]);
    assert!(offer(&a, &message()).is_none());
    a.decisions = Value::Null;
    a.state = "working".into();
    assert!(offer(&a, &message()).is_none());
}

#[test]
fn only_the_exact_final_answer_of_the_armed_turn_is_a_plan() {
    for harness in crate::profiles::HARNESSES {
        let mut a = agent(harness);
        let offer = offer(&a, &message()).unwrap();
        let mut ticket = offer.ticket;
        ticket.sent = 9700;
        ticket.typed_hash = hash(&offer.text);
        a.prompt = offer.text;
        let plan = json!({"name":"Compare","stages":[[{"type":"question","prompt":"Accept?"}]]});
        let envelope = json!({"adashProposal":ticket.token,"plan":plan});
        a.last_message = envelope.to_string();
        assert_eq!(reply(&ticket, &a), Some(plan));
        let mut board = Snapshot { agents: vec![a.clone()], ..Default::default() };
        summarize_replies(&mut board);
        assert_eq!(board.agents[0].last_message, "Compare");
        board.agents[0].last_message = r#"{"adashProposal":"example","plan":{"name":"Not a ticket","stages":[]}}"#.into();
        summarize_replies(&mut board);
        assert!(board.agents[0].last_message.starts_with('{'));
        for (k, v) in [("adashProposal", json!("not-this-ticket")), ("plan", Value::Null)] {
            let mut bad = envelope.clone();
            bad[k] = v;
            a.last_message = bad.to_string();
            assert!(reply(&ticket, &a).is_none());
        }
        a.last_message = format!("quoting {envelope}");
        assert!(reply(&ticket, &a).is_none());
        a.last_message = envelope.to_string();
        a.state = "working".into();
        assert!(reply(&ticket, &a).is_none());
        a.state = "done".into();
        a.last_answer_at = Some(1);
        assert!(reply(&ticket, &a).is_none());
        a.last_answer_at = Some(10000);
        a.prompt = "new question".into();
        assert!(reply(&ticket, &a).is_none());
        a.prompt = "[adash] pointer".into();
        ticket.typed_hash = hash(&a.prompt);
        assert!(reply(&ticket, &a).is_some());
        a.identity = "different".into();
        assert!(reply(&ticket, &a).is_none());
    }
}

#[test]
fn codex_job_preview_requires_a_matching_request() {
    let mut a = agent("codex");
    a.prompt = "[adash job other] Read brief".into();
    a.last_message = r#"{"adashJob":"w1-0-1-1","result":{"title":"Night sky"}}"#.into();
    let mut snap = Snapshot { agents: vec![a], ..Default::default() };
    summarize_replies(&mut snap);
    assert!(snap.agents[0].last_message.starts_with('{'));
    snap.agents[0].prompt = "[adash job w1-0-1-1] Read brief".into();
    summarize_replies(&mut snap);
    assert_eq!(snap.agents[0].last_message, "Night sky");
}

#[test]
fn actual_feedback_changes_eligibility_without_changing_explicit_modes() {
    let mut cfg = Suggestion::default();
    let req = classify("Please compare these inputs independently").unwrap();
    let weak = classify("Please write the two drafts in parallel.").unwrap();
    let yes = json!({"accepted":2,"edited":1,"succeeded":2});
    let no = json!({"rejected":2});
    assert!(req.strength >= threshold(&cfg, &Value::Null));
    assert!(req.strength < threshold(&cfg, &no));
    assert!(weak.strength < threshold(&cfg, &Value::Null));
    assert!(weak.strength >= threshold(&cfg, &yes));
    assert!(req.strength < threshold(&cfg, &json!({"failed":2})));
    cfg.learn_from_history = false;
    assert_eq!(threshold(&cfg, &yes), threshold(&cfg, &no));
    for (mode, expected) in [("off", u8::MAX), ("conservative", 3), ("proactive", 1)] {
        cfg.mode = mode.into();
        cfg.learn_from_history = true;
        assert_eq!(threshold(&cfg, &yes), expected);
        assert_eq!(threshold(&cfg, &no), expected);
    }
}

#[test]
fn unconfigured_review_can_use_a_permitted_independent_session_only() {
    let mut origin = agent("antigravity");
    origin.model = Some("model-name-medium".into());
    let mut p = json!({"stages":[[{"type":"review","prompt":"Verify"},{"type":"review","profile":"other","prompt":"Verify"}]]});
    let snap = Snapshot { agents: vec![origin.clone()], ..Default::default() };
    let settings = crate::profiles::Settings::default();
    let mut cfg = Suggestion { allow_new_sessions: false, ..Default::default() };
    independent_session(&mut p, &origin, &snap, &settings, &cfg, &[]);
    assert!(p["stages"][0][0]["launch"].is_null());
    cfg.allow_new_sessions = true;
    independent_session(&mut p, &origin, &snap, &settings, &cfg, &["model-name".into()]);
    assert!(p["stages"][0][0]["launch"].is_null());
    independent_session(&mut p, &origin, &snap, &settings, &cfg, &[]);
    assert_eq!(p["stages"][0][0]["launch"], json!({"harness":"antigravity","model":"model-name","effort":"medium"}));
    assert!(p["stages"][0][1]["launch"].is_null());
}

#[test]
fn only_the_proposing_session_and_original_turn_can_act() {
    let a = Agent {
        prompt: "Check the inputs and ask me".into(),
        last_human_at: Some(9000),
        worktree_path: "/work".into(),
        model: Some("one".into()),
        ..agent("omp")
    };
    let run = json!({"cwd":"/work","automatic":{"key":turn_key(&a),"originHandle":a.handle,"originSession":hash(&a.identity),
        "originTurnAt":9000,"originModel":"one","originHarness":"omp"}});
    let snap = Snapshot { agents: vec![a.clone()], ..Default::default() };
    assert_eq!(origin(&run, &snap).unwrap().name, "Writer");
    for update in [
        (|x: &mut Agent| x.identity = "other".into()) as fn(&mut Agent),
        |x| x.prompt = "a later message".into(),
        |x| x.last_human_at = Some(9001),
        |x| x.model = Some("other".into()),
        |x| x.agent_type = "claude".into(),
        |x| x.worktree_path = "/other".into(),
        |x| x.state = "working".into(),
        |x| x.hidden = true,
        |x| x.mapping_exact = false,
        |x| x.handle = None,
    ] {
        let mut changed = snap.clone();
        update(&mut changed.agents[0]);
        assert!(origin(&run, &changed).is_err());
    }
    let mut ambiguous = snap;
    ambiguous.agents.push(a);
    assert!(origin(&run, &ambiguous).is_err());
}

#[test]
fn card_reference_disappears_on_approval_even_for_an_immediate_question() {
    let store = super::super::store::Store::memory().unwrap();
    let plan = json!({"name":"Example","stages":[[{"type":"question","prompt":"Question?"}]]});
    let mut r = planning::pending(std::path::Path::new("/work"), &plan).unwrap();
    r["automatic"] = json!({"originHandle":"t1","originTurnAt":100,"bucket":"checkpoint","key":"key","proposedDigest":"before"});
    r["id"] = json!("w1");
    r["status"] = json!("approval");
    store.create(&r).unwrap();
    let before = store.get("w1").unwrap();
    assert_eq!(store.board().unwrap()["chats"], json!([{"id":"w1","revision":1,"handle":"t1","turnAt":100}]));
    let mut changed = json!({"cwd":"/work","steps":[],"digest":"changed"});
    assert!(bind(&mut changed, &before, &plan).is_err());
    store
        .update("w1", "plan_approved", |r| {
            r["proposal"]["approved"] = json!(true);
            r["steps"] = json!([{"id":"q1_1","type":"question","status":"approval","needs":[]}]);
            Ok(())
        })
        .unwrap();
    let board = store.board().unwrap();
    assert_eq!(board["approvals"], 1);
    assert_eq!(board["chats"], json!([]));
}

#[test]
fn editing_proposed_work_changes_feedback_and_keeps_origin() {
    let p = json!({"name":"Example","stages":[[{"type":"approval","prompt":"Ship?"}]]});
    let origin = json!({"automatic":{"originHandle":"t_writer","key":"key"},"proposal":{"plan":p}});
    let mut run = json!({"maxParallel":9,"steps":[],"digest":"d0"});
    bind(&mut run, &origin, &p).unwrap();
    assert_eq!(run["automatic"]["edited"], false);
    assert_eq!(run["maxParallel"], 4);
    let mut changed = p;
    changed["name"] = json!("Different");
    bind(&mut run, &origin, &changed).unwrap();
    assert_eq!(run["automatic"]["edited"], true);
    assert_eq!(run["automatic"]["originHandle"], "t_writer");
}
