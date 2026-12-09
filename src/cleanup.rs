//! Cleanup suggestions (never applied on their own): agents asleep for more than three weeks
//! (close: they leave the board, the session stays reopenable) and projects untouched for more
//! than four weeks (archive).

use crate::collect::Snapshot;
use serde_json::{json, Value};
use std::collections::BTreeMap;

/// Every project the dashboard knows: settings, live agents, sleeping and closed agents (the
/// same set the cleanup list and the project actions — archive, hide — accept).
pub fn project_names(meta: &crate::meta::Meta, snap: &Snapshot, asleep: &BTreeMap<String, Value>, closed: &Value) -> std::collections::BTreeSet<String> {
    let mut names: std::collections::BTreeSet<String> = meta.projects.keys().cloned().collect();
    names.extend(snap.agents.iter().map(|a| a.project.clone()));
    names.extend(asleep.values().chain(closed.as_object().into_iter().flatten().map(|(_, v)| v)).filter_map(|e| e["project"].as_str().map(String::from)));
    names.retain(|n| !n.is_empty());
    names
}

pub const ASLEEP_DAYS: i64 = 21;
pub const PROJECT_DAYS: i64 = 28;
const DAY: i64 = 86_400_000;

/// `asleep`: identity → sleep entry; `closed`: closed_agents.json; `projects`: (name, archived).
pub fn suggest(snap: &Snapshot, asleep: &BTreeMap<String, Value>, closed: &Value, projects: &[(String, bool)], now: i64) -> Value {
    let agents: Vec<Value> = asleep
        .iter()
        .filter(|(_, e)| e["sleptAt"].as_i64().is_some_and(|t| now - t > ASLEEP_DAYS * DAY))
        .map(|(id, e)| json!({"identity": id, "name": e["name"], "project": e["project"], "sleptAt": e["sleptAt"], "days": (now - e["sleptAt"].as_i64().unwrap_or(now)) / DAY}))
        .collect();
    // last activity per project: live agents, sleeping ones, closed ones
    let mut last: BTreeMap<String, i64> = BTreeMap::new();
    let mut bump = |p: &str, t: i64| {
        if !p.is_empty() {
            let e = last.entry(p.to_string()).or_insert(0);
            *e = (*e).max(t);
        }
    };
    let mut live: BTreeMap<String, usize> = BTreeMap::new();
    for a in &snap.agents {
        bump(&a.project, a.state_since);
        if a.handle.is_some() {
            *live.entry(a.project.clone()).or_default() += 1;
        }
    }
    for e in asleep.values() {
        bump(e["project"].as_str().unwrap_or(""), e["idleSince"].as_i64().unwrap_or(0).max(e["sleptAt"].as_i64().unwrap_or(0)));
    }
    for e in closed.as_object().into_iter().flatten().map(|(_, v)| v) {
        bump(e["project"].as_str().unwrap_or(""), e["closedAt"].as_i64().unwrap_or(0));
    }
    let projects: Vec<Value> = projects
        .iter()
        .filter(|(_, archived)| !archived)
        .filter_map(|(p, _)| {
            let t = *last.get(p).filter(|t| **t > 0)?;
            (now - t > PROJECT_DAYS * DAY).then(|| json!({"name": p, "lastActive": t, "days": (now - t) / DAY, "live": live.get(p).copied().unwrap_or(0)}))
        })
        .collect();
    json!({"agents": agents, "projects": projects, "asleepDays": ASLEEP_DAYS, "projectDays": PROJECT_DAYS})
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::collect::Agent;

    #[test]
    fn long_asleep_agents_and_untouched_projects_are_suggested() {
        let now = 100 * DAY;
        let mut asleep = BTreeMap::new();
        asleep.insert("/s/old".to_string(), json!({"name": "OLD", "project": "dusty", "sleptAt": now - 30 * DAY, "idleSince": now - 31 * DAY}));
        asleep.insert("/s/new".to_string(), json!({"name": "NEW", "project": "busy", "sleptAt": now - 2 * DAY, "idleSince": now - 3 * DAY}));
        let snap = Snapshot {
            agents: vec![Agent { project: "busy".into(), state_since: now - DAY, handle: Some("t_1".into()), ..Default::default() }],
            ..Default::default()
        };
        let closed = json!({"/s/c": {"project": "gone", "closedAt": now - 40 * DAY}, "/s/d": {"project": "fresh", "closedAt": now - DAY}});
        let projects = vec![
            ("dusty".to_string(), false),
            ("busy".into(), false),
            ("gone".into(), false),
            ("fresh".into(), false),
            ("archived".into(), true),
            ("unknown".into(), false),
        ];
        let s = suggest(&snap, &asleep, &closed, &projects, now);
        assert_eq!(s["agents"].as_array().unwrap().iter().map(|a| a["name"].as_str().unwrap()).collect::<Vec<_>>(), ["OLD"]);
        assert_eq!(s["agents"][0]["days"], 30);
        let names: Vec<&str> = s["projects"].as_array().unwrap().iter().map(|p| p["name"].as_str().unwrap()).collect();
        assert_eq!(names, ["dusty", "gone"], "no activity known: not suggested; archived: not suggested");
    }

    // 2026-12-10: "gone" (known only from a closed agent) was suggested but archive said
    // "unknown project"; both use project_names now
    #[test]
    fn a_project_known_only_from_closed_agents_is_a_project() {
        let closed = json!({"/s/c": {"project": "gone", "closedAt": 1}});
        let names = project_names(&crate::meta::Meta::default(), &Snapshot::default(), &BTreeMap::new(), &closed);
        assert!(names.contains("gone"));
        assert!(!names.contains(""));
    }
}
