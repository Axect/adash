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
