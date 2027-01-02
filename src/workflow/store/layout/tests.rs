use super::*;
use crate::collect::Agent;
use crate::sleep::Store as Sleep;

fn sample(id: &str, status: &str) -> Value {
    json!({"id":id,"name":"Example","cwd":"/work/demo","status":status,"steps":[
        {"id":"a","status":"succeeded","type":"agent","handle":"t1","identity":"owned","confirmed":true,"attempt":"job-a","dedicated":true,
         "profile":{"id":"writer","name":"Writer","harness":"omp","model":"m"},"result":{"answer":"private body"}},
        {"id":"b","status":"succeeded","type":"agent","handle":"t2","identity":"borrowed","attempt":"job-b","confirmed":true,"agentName":"Writer","prompt":"private brief"},
        {"id":"c","status":"waiting","type":"agent","handle":"t3","agentName":"Writer"}]})
}
fn live(identity: &str) -> Agent {
    Agent {
        name: "Writer".into(),
        identity: identity.into(),
        mapping_exact: true,
        handle: Some(format!("t_{identity}")),
        project: "Demo".into(),
        ..Default::default()
    }
}
fn snap() -> Snapshot {
    Snapshot { agents: vec![live("owned"), live("borrowed"), live("unrelated")], ..Default::default() }
}
fn grouped(db: &Store, snap: &Snapshot, sleep: &Value) -> Value {
    let mut b = db.board().unwrap();
    db.add_groups(&mut b, snap, sleep, &Default::default());
    b
}
fn change(action: &str, version: i64) -> Value {
    json!({"action":action,"revision":1,"layoutRevision":version,"identities":["borrowed"]})
}

#[test]
fn active_rosters_include_waiting_and_planned_workers_without_changing_ownership() {
    let db = Store::memory().unwrap();
    let mut run = json!({"id":"first","cwd":"/work/Demo","status":"approval","steps":[
        {"id":"gate","type":"question","status":"approval"},
        {"id":"write","type":"agent","status":"waiting","identity":"borrowed","handle":"t_borrowed","prompt":"private"},
        {"id":"read","type":"agent","status":"waiting","profile":{"name":"Peer","harness":"omp","model":"m","effort":"high"}},
        {"id":"edit","type":"agent","status":"waiting","identity":"borrowed","handle":"t_borrowed"}
    ]});
    db.create(&run).unwrap();
    let s = snap();
    let board = grouped(&db, &s, &Value::Null);
    let g = &board["groups"][0];
    assert_eq!(g["active"], true);
    assert_eq!(g["members"].as_array().unwrap().len(), 2);
    assert_eq!(g["members"][0]["identity"], "borrowed");
    assert_eq!(g["members"][0]["owned"], false);
    assert_eq!(g["members"][1]["reference"], "planned");
    assert_eq!(g["members"][1]["project"], "Demo");
    assert!(!board.to_string().contains("private"));
    assert_eq!(db.worker_sleep("borrowed"), Some(0));
    let pinned = grouped(&db, &s, &json!({"pinned":["borrowed"]}));
    assert_eq!(pinned["groups"][0]["members"][0]["reference"], "pinned");
    let mut moved = s.clone();
    moved.agents[1].handle = Some("different".into());
    let missing = grouped(&db, &moved, &Value::Null);
    assert_eq!(missing["groups"][0]["members"][0]["reference"], "offline");
    assert!(missing["groups"][0]["members"][0]["identity"].is_null());
    run["id"] = json!("second");
    run["status"] = json!("running");
    run["steps"][3]["status"] = json!("running");
    db.create(&run).unwrap();
    let both = grouped(&db, &s, &Value::Null);
    assert_eq!(both["groups"].as_array().unwrap().len(), 2);
    assert_eq!(both["groups"][1]["members"][0]["step"], "edit");
    for id in ["first", "second"] {
        db.update(id, "finish", |r| {
            r["status"] = json!("succeeded");
            Ok(())
        })
        .unwrap();
    }
    assert_eq!(grouped(&db, &s, &Value::Null)["groups"], json!([]));
    assert_eq!(db.worker_sleep("borrowed"), None);
    run["id"] = json!("unapproved");
    run["proposal"] = json!({"approved":false});
    db.create(&run).unwrap();
    assert_eq!(grouped(&db, &s, &Value::Null)["groups"], json!([]));
}

#[test]
fn cancelled_team_stays_foldable_until_reassignment_or_manual_reuse() {
    let db = Store::memory().unwrap();
    let mut snap = Snapshot::default();
    let mut team = vec![];
    for i in 0..8 {
        let a = live(&format!("worker{i}"));
        let mut step = json!({"id":a.identity,"type":"agent","identity":a.identity,"handle":a.handle,"status":"cancelled"});
        if i < 6 {
            step["attempt"] = json!(format!("job{i}"));
        }
        team.push(step);
        snap.agents.push(a);
    }
    let mut doc = json!({"id":"z","status":"cancelled","steps":team});
    db.create(&doc).unwrap();
    let end = db.get("z").unwrap()["updatedAt"].as_i64().unwrap();
    snap.agents[0].last_human_at = Some(end + 1);
    snap.agents[0].prompt = "[adash job job0] late dispatch".into();
    let check = |s: &Snapshot, id: &str, count| {
        let board = grouped(&db, s, &Value::Null);
        let groups = board["groups"].as_array().unwrap();
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0]["id"], id);
        let members = groups[0]["members"].as_array().unwrap();
        assert_eq!(members.len(), count);
        assert!(members.iter().all(|m| m["owned"] == false));
    };
    check(&snap, "z", 8);
    assert_eq!(db.worker_sleep("worker0"), None);
    assert!(!db.worker_prompt("worker0", &snap.agents[0].prompt));
    let st = Sleep::default();
    db.organize("z", &change("archive", 0), &snap, &st).unwrap();
    assert_eq!(grouped(&db, &snap, &Value::Null)["groups"][0]["archived"], true);
    let mut replacement = snap.clone();
    replacement.agents[0].prompt = "a separate task".into();
    replacement.agents[1].handle = Some("new-pane".into());
    check(&replacement, "z", 6);
    doc["id"] = json!("a");
    doc["status"] = json!("running");
    doc["steps"][0]["status"] = json!("running");
    db.create(&doc).unwrap();
    check(&snap, "a", 8);
    db.update("a", "finish", |r| {
        r["status"] = json!("succeeded");
        r["createdAt"] = json!(end + 2);
        Ok(())
    })
    .unwrap();
    check(&snap, "a", 8);
    let mut promote = change("promote", 0);
    promote["identities"] = json!(["worker0"]);
    promote["revision"] = json!(2);
    db.organize("a", &promote, &snap, &st).unwrap();
    check(&snap, "a", 7);
}

#[test]
fn exact_identity_only_and_no_shortened_sleep_for_borrowed_or_promoted_agents() {
    let db = Store::memory().unwrap();
    db.create(&sample("w1", "succeeded")).unwrap();
    let snap = snap();
    let st = Sleep::default();
    let before = db.get("w1").unwrap();
    let history = db.events("w1").unwrap();
    let board = grouped(&db, &snap, &Value::Null);
    assert_eq!(board["groups"][0]["members"].as_array().unwrap().len(), 1);
    assert_eq!(board["groups"][0]["members"][0]["identity"], "owned");
    assert!(!board.to_string().contains("private"));
    assert_eq!(db.worker_sleep("owned"), before["updatedAt"].as_i64());
    assert!(db.worker_prompt("owned", "[adash job job-a] Read brief"));
    assert!(!db.worker_prompt("owned", "[adash job other] Read brief"));
    assert_eq!(db.worker_sleep("borrowed"), None);
    let mut mixed = change("group", 0);
    mixed["identities"] = json!(["borrowed", "unrelated"]);
    assert!(db.organize("w1", &mixed, &snap, &st).is_err());
    let mut ambiguous = snap.clone();
    ambiguous.agents.push(live("borrowed"));
    assert!(db.organize("w1", &change("group", 0), &ambiguous, &st).is_err());
    let pinned = Sleep { pinned: ["borrowed".into()].into(), ..Default::default() };
    assert!(db.organize("w1", &change("group", 0), &snap, &pinned).is_err());
    let mut stale = change("group", 0);
    stale["revision"] = json!(0);
    assert!(db.organize("w1", &stale, &snap, &st).is_err());
    db.organize("w1", &change("group", 0), &snap, &st).unwrap();
    assert!(db.organize("w1", &change("promote", 0), &snap, &st).is_err());
    let board = grouped(&db, &snap, &Value::Null);
    assert_eq!(board["groups"][0]["members"].as_array().unwrap().len(), 2);
    assert_eq!(db.worker_sleep("borrowed"), None);
    db.organize("w1", &change("promote", 1), &snap, &st).unwrap();
    assert!(db.promote_pinned("owned").unwrap());
    assert_eq!(db.worker_sleep("owned"), None);
    assert_eq!(grouped(&db, &snap, &Value::Null)["groups"], json!([]));
    assert_eq!(db.get("w1").unwrap(), before);
    assert_eq!(db.events("w1").unwrap(), history);
}

#[test]
fn grouping_a_saved_session_survives_restart_and_archive_is_presentation_only() {
    let path = std::env::temp_dir().join(format!("adash-layout-{}", std::process::id())).join("workflow.db");
    let snap = Snapshot::default();
    let z = json!({"name":"Old","identity":"borrowed","project":"Demo"});
    let sleep = json!({"asleep":[z]});
    let st = Sleep { asleep: [("borrowed".into(), z)].into(), ..Default::default() };
    {
        let db = Store::open_at(&path).unwrap();
        db.create(&sample("w1", "succeeded")).unwrap();
        db.organize("w1", &change("group", 0), &snap, &st).unwrap();
        let b = grouped(&db, &snap, &sleep);
        assert_eq!(b["groups"][0]["members"][0]["name"], "Old");
        db.organize("w1", &change("archive", 1), &snap, &st).unwrap();
    }
    let db = Store::open_at(&path).unwrap();
    let b = grouped(&db, &snap, &sleep);
    assert_eq!(b["groups"][0]["archived"], true);
    assert_eq!(db.organizations(None, Some("Other"), &snap, &st).unwrap(), json!([]));
    let preview = db.organizations(None, Some("Demo"), &snap, &st).unwrap();
    assert_eq!(preview[0]["candidates"][0]["grouped"], true);
    db.organize("w1", &change("restore", 2), &snap, &st).unwrap();
    assert_eq!(grouped(&db, &snap, &sleep)["groups"][0]["archived"], false);
    assert_eq!(db.get("w1").unwrap()["steps"][0]["result"]["answer"], "private body");
    drop(db);
    std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
}

#[test]
fn linked_recovery_never_changes_original_outcome_or_sleeps_a_shared_worker() {
    let db = Store::memory().unwrap();
    db.create(&sample("old", "failed")).unwrap();
    let mut new = sample("new", "running");
    new["steps"][0].as_object_mut().unwrap().remove("dedicated");
    db.create(&new).unwrap();
    let snap = snap();
    let st = Sleep::default();
    let link = json!({"action":"link","revision":1,"layoutRevision":0,"recoveryId":"new"});
    assert!(db.organize("new", &change("archive", 0), &snap, &st).is_err());
    assert!(db.organize("old", &json!({"recoveryId":"old","action":"link","revision":1,"layoutRevision":0}), &snap, &st).is_err());
    db.organize("old", &link, &snap, &st).unwrap();
    assert_eq!(db.worker_sleep("owned"), Some(0));
    assert_eq!(db.worker_sleep("borrowed"), Some(0));
    db.update("new", "finish", |r| {
        r["status"] = json!("succeeded");
        Ok(())
    })
    .unwrap();
    let board = grouped(&db, &snap, &Value::Null);
    assert_eq!(board["groups"][0]["recoveryStatus"], "succeeded");
    assert_eq!(board["groups"][0]["status"], "failed");
    assert_eq!(db.worker_sleep("owned"), Some(0));
    assert_eq!(db.organizations(Some("new"), None, &snap, &st).unwrap()["originalId"], "old");
    db.organize("old", &change("unlink", 1), &snap, &st).unwrap();
    assert!(db.organizations(Some("new"), None, &snap, &st).unwrap()["originalId"].is_null());
    assert_eq!(db.get("old").unwrap()["revision"], 1);
    assert_eq!(db.get("new").unwrap()["revision"], 2);
}

#[test]
fn archive_boundary_and_old_or_unconfirmed_worker_records_are_safe() {
    let mut doc = sample("w", "succeeded");
    doc["updatedAt"] = json!(500);
    doc["steps"][0].as_object_mut().unwrap().remove("dedicated");
    let mut run = Run::from_doc(&doc, Prefs::default(), 0);
    assert!(!run.members["owned"].owned);
    assert!(!run.archived(DAY + 499));
    assert!(run.archived(DAY + 500));
    run.prefs.archive = Some(false);
    assert!(!run.archived(2 * DAY));
    run.status = "failed".into();
    run.prefs.archive = None;
    assert!(!run.archived(2 * DAY));
    doc["steps"][0]["dedicated"] = json!(true);
    doc["steps"][0]["confirmed"] = json!(false);
    assert!(!Run::from_doc(&doc, Prefs::default(), 0).members["owned"].owned);
}
