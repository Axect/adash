//! "Just proceed": answer an automatic suggestion by continuing once, directly, in the
//! session that proposed it. The claim closes the proposal durably before anything is
//! typed, so a second click, a restart or the scheduler can never send it again. The
//! outcome is recorded but never retried: a lost or held continuation is the user's to
//! repeat by hand.
use super::{db, planning, publish, steps, store::Store, text, OWNER};
use crate::{
    collect::{Agent, Snapshot},
    runtime::{self, Dispatch},
    util::{now_ms, LockExt, Res},
};
use serde_json::{json, Value};

pub(super) fn proceed(id: &str, j: &Value, snap: &Snapshot) -> Res<Value> {
    let store = db()?;
    // Serialize with approvals, edits and the scheduler for the whole claim-send-record.
    let _owner = OWNER.plock();
    let run = store.get(id)?;
    let origin = super::automatic::origin(&run, snap)?;
    let cwd = text(&run, "cwd").to_owned();
    let out = continue_once(store, id, j, origin, |handle, message| runtime::dispatch(snap, &cwd, handle, None, Some(handle), message));
    publish(store);
    out
}

/// Claim, send through `send(handle, message)` outside any transaction, record the result.
fn continue_once(store: &Store, id: &str, j: &Value, a: &Agent, send: impl FnOnce(&str, &str) -> Dispatch) -> Res<Value> {
    let (token, handle, message) = claim(store, id, j, a)?;
    let result = send(&handle, &message);
    record(store, id, &token, result)?;
    store.get(id)
}

fn check(run: &Value, j: &Value, a: &Agent) -> Res<()> {
    let auto = &run["automatic"];
    if !auto.is_object() {
        return Err("not an automatic suggestion".into());
    }
    let (handle, identity) = (text(j, "handle"), text(j, "identity"));
    if handle.is_empty()
        || identity.is_empty()
        || a.handle.as_deref() != Some(handle)
        || a.identity != identity
        || text(auto, "originHandle") != handle
        || text(auto, "originSession") != super::automatic::hash(identity)
        || !super::proposal::same_folder(&a.worktree_path, std::path::Path::new(text(run, "cwd")))
    {
        return Err("the proposing session changed; reopen the suggestion".into());
    }
    if !a.mapping_exact
        || a.hidden
        || !matches!(a.state.as_str(), "idle" | "done")
        || a.ask.is_some()
        || a.auth.is_some()
        || a.queued.is_some()
        || a.draft.is_some()
        || a.last_error.is_some()
        || super::owns(Some(handle))
    {
        return Err("the proposing session is busy or waiting for input; nothing was sent".into());
    }
    Ok(())
}

fn gated(run: &Value) -> bool {
    let plan = &run["proposal"]["plan"];
    let human = |t: &Value| matches!(text(t, "type"), "approval" | "question");
    plan["stages"].as_array().into_iter().flatten().flat_map(|s| s.as_array().into_iter().flatten()).any(human) || steps(plan).iter().any(human)
}

// One plain line in the user's language. Never the original request (the session has it),
// never a tool or routing command. The `[adash direct` prefix keeps it out of suggestions.
fn message(id: &str, run: &Value, lang: &str) -> Res<String> {
    let (body, gate) = match lang {
        "ko" => (
            "제안한 워크플로 없이 이 세션에서 직접 이어서 진행해 주세요. 다른 에이전트나 워크플로에 맡기지 마세요.",
            " 계획에 있던 승인·질문 단계는 진행 전에 저에게 먼저 물어봐 주세요.",
        ),
        "en" => (
            "Continue directly in this session without the proposed workflow. Do not hand work to other agents or workflows.",
            " Ask me first at each approval or question step the plan had.",
        ),
        _ => return Err("lang must be ko or en".into()),
    };
    Ok(format!("[adash direct {id}] {body}{}", if gated(run) { gate } else { "" }))
}

/// Durably close the proposal before any terminal I/O. Returns (token, handle, message).
fn claim(store: &Store, id: &str, j: &Value, a: &Agent) -> Res<(String, String, String)> {
    let now = now_ms();
    store.update(id, "direct_claim", |r| {
        planning::awaiting(r, j)?;
        check(r, j, a)?;
        let message = message(id, r, text(j, "lang"))?;
        let token = format!("{}-{now}", r["revision"]);
        for s in r["steps"].as_array_mut().into_iter().flatten() {
            match text(s, "status") {
                "succeeded" | "failed" | "skipped" | "rejected" | "cancelled" => {}
                "waiting" | "ready" | "approval" => {
                    s["status"] = json!("cancelled");
                    s["message"] = json!("continued directly in the original session");
                }
                _ => return Err("work from this proposal is in flight".into()),
            }
        }
        // Not approved and cancelled: the suggestion counts as declined in favour of direct work.
        r["status"] = json!("cancelled");
        r["outcome"] = json!("direct");
        let auto = &mut r["automatic"];
        auto["directStatus"] = json!("uncertain");
        auto["directReason"] = json!("claimed; delivery not confirmed yet");
        auto["directAt"] = json!(now);
        auto["directToken"] = json!(token);
        Ok((token, text(j, "handle").to_owned(), message))
    })
}

fn record(store: &Store, id: &str, token: &str, result: Dispatch) -> Res<()> {
    let (status, reason) = match result {
        Dispatch::Sent { .. } => ("sent", "continued in the original session".to_owned()),
        Dispatch::Held(r) => ("held", format!("not sent ({r}); send it yourself if still wanted")),
        Dispatch::Failed(e) => ("failed", format!("not sent ({e}); send it yourself if still wanted")),
        Dispatch::Uncertain(e) => ("uncertain", format!("{e}; check the session before sending again")),
    };
    store.update(id, "direct_result", |r| {
        let auto = &mut r["automatic"];
        if auto["directToken"] != token || auto["directStatus"] != "uncertain" {
            return Err("direct continuation state changed".into());
        }
        auto["directStatus"] = json!(status);
        auto["directReason"] = json!(reason);
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const SECRET: &str = "private original request text";

    fn agent() -> Agent {
        Agent {
            name: "Writer".into(),
            handle: Some("t_writer".into()),
            identity: "session-a".into(),
            mapping_exact: true,
            state: "done".into(),
            agent_type: "omp".into(),
            worktree_path: "/work".into(),
            prompt: SECRET.into(),
            last_human_at: Some(9000),
            ..Default::default()
        }
    }
    fn run(id: &str) -> Value {
        json!({"id":id,"name":"Compare","cwd":"/work","version":1,"status":"approval",
            "proposal":{"request":SECRET,"plan":{"name":"Compare","stages":[[{"type":"agent","prompt":SECRET}],[{"type":"approval","prompt":"Proceed?"}]]}},
            "automatic":{"key":format!("key-{id}"),"bucket":"checkpoint","originHandle":"t_writer","originSession":super::super::automatic::hash("session-a")},
            "steps":[{"id":"confirm_plan","type":"approval","status":"approval","needs":[]}]})
    }
    fn body(lang: &str) -> Value {
        json!({"revision":1,"handle":"t_writer","identity":"session-a","lang":lang})
    }
    fn go(s: &Store, j: &Value, a: &Agent, calls: &AtomicUsize, out: Dispatch) -> Res<Value> {
        continue_once(s, "w1", j, a, |h, m| {
            calls.fetch_add(1, Ordering::SeqCst);
            assert_eq!(h, "t_writer");
            assert!(m.starts_with("[adash direct w1] ") && !m.contains('\n') && !m.contains(SECRET), "{m}");
            out
        })
    }
    fn sent() -> Dispatch {
        Dispatch::Sent { handle: "t_writer".into(), identity: Some("session-a".into()) }
    }

    #[test]
    fn sends_once_and_closes_the_proposal() {
        let s = Store::memory().unwrap();
        s.create(&run("w1")).unwrap();
        let calls = AtomicUsize::new(0);
        let r = go(&s, &body("ko"), &agent(), &calls, sent()).unwrap();
        assert_eq!((r["status"].as_str(), r["outcome"].as_str()), (Some("cancelled"), Some("direct")));
        assert_eq!(r["automatic"]["directStatus"], "sent");
        assert_eq!(r["steps"][0]["status"], "cancelled");
        assert!(!s.active().unwrap().contains(&"w1".to_string()));
        // the same click again, or with the new revision, never sends a second time
        for rev in [1, r["revision"].as_i64().unwrap()] {
            let mut j = body("ko");
            j["revision"] = json!(rev);
            assert!(go(&s, &j, &agent(), &calls, sent()).is_err());
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(message("w1", &r, "en").unwrap().contains("approval"));
        let mut plain = r.clone();
        plain["proposal"]["plan"]["stages"] = json!([[{"type":"agent","prompt":"x"}]]);
        assert!(!message("w1", &plain, "en").unwrap().contains("Ask me"));
    }

    #[test]
    fn concurrent_clicks_dispatch_once() {
        let s = Store::memory().unwrap();
        s.create(&run("w1")).unwrap();
        let calls = AtomicUsize::new(0);
        let gate = std::sync::Barrier::new(4);
        let results: Vec<_> = std::thread::scope(|sc| {
            let hs: Vec<_> = (0..4)
                .map(|_| {
                    sc.spawn(|| {
                        gate.wait();
                        go(&s, &body("en"), &agent(), &calls, sent()).is_ok()
                    })
                })
                .collect();
            hs.into_iter().map(|h| h.join().unwrap()).collect()
        });
        assert_eq!(results.iter().filter(|ok| **ok).count(), 1);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn stale_or_foreign_requests_change_nothing() {
        let s = Store::memory().unwrap();
        s.create(&run("w1")).unwrap();
        let before = s.get("w1").unwrap();
        let calls = AtomicUsize::new(0);
        let mut bad = vec![];
        for (k, v) in [("revision", json!(0)), ("handle", json!("t_other")), ("identity", json!("session-b")), ("lang", json!("de")), ("handle", json!(""))] {
            let mut j = body("ko");
            j[k] = v;
            bad.push((j, agent()));
        }
        for f in [
            (|a: &mut Agent| a.state = "working".into()) as fn(&mut Agent),
            |a| a.queued = Some(json!({})),
            |a| a.draft = Some(json!({"text":"typing"})),
            |a| a.auth = Some(json!({})),
            |a| a.mapping_exact = false,
            |a| a.identity = "session-b".into(),
            |a| a.worktree_path = "/elsewhere".into(),
        ] {
            let mut a = agent();
            f(&mut a);
            bad.push((body("ko"), a));
        }
        for (j, a) in &bad {
            assert!(go(&s, j, a, &calls, sent()).is_err(), "{j} {}", a.state);
        }
        // an approved or edited proposal is no longer awaiting a decision
        s.update("w1", "plan_approved", |r| {
            r["proposal"]["approved"] = json!(true);
            r["status"] = json!("running");
            Ok(())
        })
        .unwrap();
        let mut j = body("ko");
        j["revision"] = json!(2);
        assert!(go(&s, &j, &agent(), &calls, sent()).is_err());
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert_eq!(s.get("w1").unwrap()["automatic"], before["automatic"]);
        assert!(s.get("w1").unwrap()["automatic"].get("directStatus").is_none());
    }

    #[test]
    fn approval_and_direct_are_mutually_exclusive_even_across_tabs() {
        let store = Store::memory().unwrap();
        store.create(&run("w1")).unwrap();
        let calls = AtomicUsize::new(0);
        let barrier = std::sync::Barrier::new(2);
        let (direct_won, approval_won) = std::thread::scope(|scope| {
            let direct = scope.spawn(|| {
                barrier.wait();
                go(&store, &body("en"), &agent(), &calls, sent()).is_ok()
            });
            barrier.wait();
            let approved = store
                .update("w1", "plan_approved", |r| {
                    planning::approve(r, &body("en"), json!({"steps":[{"id":"check","status":"waiting","type":"approval","needs":[]}]}))
                })
                .is_ok();
            (direct.join().unwrap(), approved)
        });
        assert_ne!(direct_won, approval_won);
        assert_eq!(calls.load(Ordering::SeqCst), usize::from(direct_won));
        let stored = store.get("w1").unwrap();
        assert_eq!(stored["status"], if direct_won { "cancelled" } else { "running" });
    }

    #[test]
    fn claim_survives_a_restart_and_is_never_retried() {
        let d = std::env::temp_dir().join(format!("adash-wf-direct-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let path = d.join("workflow.db");
        {
            let s = Store::open_at(&path).unwrap();
            s.create(&run("w1")).unwrap();
            // crash between the durable claim and the send
            claim(&s, "w1", &body("ko"), &agent()).unwrap();
        }
        let s = Store::open_at(&path).unwrap();
        let r = s.get("w1").unwrap();
        assert_eq!((r["status"].as_str(), r["automatic"]["directStatus"].as_str()), (Some("cancelled"), Some("uncertain")));
        assert!(s.active().unwrap().is_empty());
        super::super::engine::tick(&s, &Snapshot::default()).unwrap();
        assert_eq!(s.get("w1").unwrap(), r);
        let calls = AtomicUsize::new(0);
        for rev in [1, r["revision"].as_i64().unwrap()] {
            let mut j = body("ko");
            j["revision"] = json!(rev);
            assert!(go(&s, &j, &agent(), &calls, sent()).is_err());
        }
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        // a late result for another claim cannot overwrite the uncertain record
        assert!(record(&s, "w1", "other-token", sent()).is_err());
        assert_eq!(s.get("w1").unwrap()["automatic"]["directStatus"], "uncertain");
        drop(s);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn held_failed_and_uncertain_are_recorded_without_retry() {
        for (out, want) in [
            (Dispatch::Held("draft".into()), "held"),
            (Dispatch::Failed("terminal gone".into()), "failed"),
            (Dispatch::Uncertain("typed but not submitted".into()), "uncertain"),
        ] {
            let s = Store::memory().unwrap();
            s.create(&run("w1")).unwrap();
            let calls = AtomicUsize::new(0);
            let r = go(&s, &body("ko"), &agent(), &calls, out).unwrap();
            assert_eq!((r["status"].as_str(), r["automatic"]["directStatus"].as_str()), (Some("cancelled"), Some(want)));
            let mut j = body("ko");
            j["revision"] = r["revision"].clone();
            assert!(go(&s, &j, &agent(), &calls, sent()).is_err());
            assert_eq!(calls.load(Ordering::SeqCst), 1);
        }
    }
}
