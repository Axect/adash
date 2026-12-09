//! `adash digest --since 24h [--json]`: what the agents did and what waits on you, for a morning
//! brief. Finished (done or idle, or put to sleep, within the window), open questions, decisions
//! waiting, errors, and agents working for longer than `--stuck-hours`.

use crate::collect::{Agent, Snapshot};
use serde_json::{json, Value};

/// "24h", "90m", "2d" → milliseconds.
pub fn parse_since(s: &str) -> Result<i64, String> {
    let s = s.trim();
    let (n, unit) = s.split_at(s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len()));
    let n: i64 = n.parse().map_err(|_| format!("bad duration {s} (e.g. 24h, 90m, 2d)"))?;
    let m = match unit {
        "m" => 60_000,
        "h" | "" => 3_600_000,
        "d" => 86_400_000,
        _ => return Err(format!("bad duration {s} (e.g. 24h, 90m, 2d)")),
    };
    Ok(n * m)
}

fn line(a: &Agent) -> Value {
    json!({"name": a.name, "project": a.project, "handle": a.handle, "since": a.state_since})
}

/// The digest over the live agents and the sleeping ones (`asleep`: `{name, project, idleSince,
/// sleptAt}` entries).
pub fn build(snap: &Snapshot, asleep: &[Value], now: i64, window_ms: i64, stuck_ms: i64) -> Value {
    let from = now - window_ms;
    let live: Vec<&Agent> = snap.agents.iter().filter(|a| !a.hidden).collect();
    let mut finished: Vec<Value> = live
        .iter()
        .filter(|a| matches!(a.state.as_str(), "done" | "idle") && a.state_since >= from && !a.last_message.trim().is_empty())
        .map(|a| {
            let mut v = line(a);
            v["answer"] = json!(crate::util::first_line(&a.last_message, 160));
            v
        })
        .collect();
    finished.extend(
        asleep
            .iter()
            .filter(|e| e["sleptAt"].as_i64().is_some_and(|t| t >= from) && e["idleSince"].as_i64().is_some_and(|t| t >= from))
            .map(|e| json!({"name": e["name"], "project": e["project"], "since": e["idleSince"], "asleep": true})),
    );
    let questions: Vec<Value> = live
        .iter()
        .filter(|a| a.state == "asking")
        .map(|a| {
            let mut v = line(a);
            v["question"] = json!(a.ask.as_ref().map(|q| crate::util::first_line(&q.question, 160)));
            v
        })
        .collect();
    let decisions: Vec<Value> = live
        .iter()
        .filter(|a| a.decisions.as_array().is_some_and(|d| !d.is_empty()))
        .map(|a| {
            let mut v = line(a);
            v["decisions"] =
                json!(a.decisions.as_array().map(|d| d.iter().filter_map(|x| x["text"].as_str()).map(|t| crate::util::first_line(t, 120)).collect::<Vec<_>>()));
            v
        })
        .collect();
    let errors: Vec<Value> = live
        .iter()
        .filter(|a| a.state == "error")
        .map(|a| {
            let mut v = line(a);
            v["error"] = json!(a.last_error.as_ref().map(|e| format!(
                "{}{}",
                e.status.map(|s| format!("{s} ")).unwrap_or_default(),
                crate::util::first_line(&e.message, 120)
            )));
            v
        })
        .collect();
    let stuck: Vec<Value> = live
        .iter()
        .filter(|a| a.state == "working" && now - a.state_since > stuck_ms)
        .map(|a| {
            let mut v = line(a);
            v["hours"] = json!(((now - a.state_since) as f64 / 3_600_000.0 * 10.0).round() / 10.0);
            v
        })
        .collect();
    json!({"generatedAt": now, "from": from, "finished": finished, "questions": questions, "decisions": decisions, "errors": errors, "stuck": stuck})
}

/// Plain text for a chat message.
pub fn text(d: &Value) -> String {
    let mut out = String::new();
    let sec = |out: &mut String, title: &str, k: &str, f: &dyn Fn(&Value) -> String| {
        let v = d[k].as_array().cloned().unwrap_or_default();
        if v.is_empty() {
            return;
        }
        out.push_str(&format!("{title} ({})\n", v.len()));
        for x in &v {
            out.push_str(&format!("- {} · {}{}\n", x["name"].as_str().unwrap_or("?"), x["project"].as_str().unwrap_or(""), f(x)));
        }
    };
    sec(&mut out, "Finished", "finished", &|x| {
        x["answer"].as_str().map(|a| format!(": {a}")).unwrap_or_else(|| if x["asleep"] == true { " (asleep)".into() } else { String::new() })
    });
    sec(&mut out, "Open questions", "questions", &|x| x["question"].as_str().map(|q| format!(": {q}")).unwrap_or_default());
    sec(&mut out, "Decisions waiting", "decisions", &|x| {
        format!(": {}", x["decisions"].as_array().map(|d| d.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(" / ")).unwrap_or_default())
    });
    sec(&mut out, "Errors", "errors", &|x| x["error"].as_str().map(|e| format!(": {e}")).unwrap_or_default());
    sec(&mut out, "Working a long time", "stuck", &|x| format!(": {} h", x["hours"]));
    if out.is_empty() {
        out.push_str("Nothing finished or waiting.\n");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agent(name: &str, state: &str, since: i64) -> Agent {
        Agent { name: name.into(), project: "p".into(), state: state.into(), state_since: since, ..Default::default() }
    }

    #[test]
    fn durations() {
        assert_eq!(parse_since("24h").unwrap(), 86_400_000);
        assert_eq!(parse_since("90m").unwrap(), 5_400_000);
        assert_eq!(parse_since("2d").unwrap(), 172_800_000);
        assert!(parse_since("x").is_err());
    }

    #[test]
    fn the_digest_sorts_agents_into_its_sections() {
        let now = 100 * 3_600_000;
        let mut done = agent("DONE", "done", now - 3_600_000);
        done.last_message = "Pushed abc.\nmore".into();
        let mut old = agent("OLD", "done", now - 48 * 3_600_000);
        old.last_message = "old".into();
        let mut dec = agent("DEC", "done", now - 30 * 3_600_000);
        dec.decisions = json!([{"text": "Date: A / B"}]);
        let ask = agent("ASK", "asking", now - 60_000);
        let err = agent("ERR", "error", now - 60_000);
        let stuck = agent("LONG", "working", now - 5 * 3_600_000);
        let busy = agent("BUSY", "working", now - 60_000);
        let mut hidden = agent("HID", "error", now);
        hidden.hidden = true;
        let snap = Snapshot { agents: vec![done, old, dec, ask, err, stuck, busy, hidden], ..Default::default() };
        let asleep = vec![json!({"name": "NAP", "project": "p", "idleSince": now - 7_200_000, "sleptAt": now - 600_000})];
        let d = build(&snap, &asleep, now, 24 * 3_600_000, 3 * 3_600_000);
        let names = |k: &str| d[k].as_array().unwrap().iter().map(|x| x["name"].as_str().unwrap().to_string()).collect::<Vec<_>>();
        assert_eq!(names("finished"), ["DONE", "NAP"]);
        assert_eq!(d["finished"][0]["answer"], "Pushed abc.");
        assert_eq!(names("questions"), ["ASK"]);
        assert_eq!(names("decisions"), ["DEC"]);
        assert_eq!(names("errors"), ["ERR"]);
        assert_eq!(names("stuck"), ["LONG"]);
        assert!(text(&d).contains("Working a long time (1)"));
    }
}
