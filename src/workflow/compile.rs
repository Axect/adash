//! Compile the public YAML dialect into a closed graph. No execution fields, shell code or
//! conditional expressions supplied by an author are copied into the runtime unchecked.
use super::{steps, text};
use crate::{profiles, util::Res};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Definition {
    #[serde(rename = "apiVersion")]
    version: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    metadata: Value,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    inputs: BTreeMap<String, Value>,
    #[serde(default)]
    policy: Policy,
    steps: Vec<Value>,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Policy {
    max_parallel: Option<u64>,
    max_attempts: Option<u64>,
}

pub(super) fn key(s: &str) -> bool {
    !s.is_empty() && s.len() <= 80 && s.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
}

// A value reference replaces one whole field. Text, especially an agent's answer, is never
// parsed again as workflow source.
fn bind(v: &mut Value, vars: &Value) -> Res<()> {
    match v {
        Value::String(s) if s.starts_with("$inputs.") => {
            *v = vars.get(&s[8..]).ok_or_else(|| format!("unknown input {s}"))?.clone();
        }
        Value::Object(o) => {
            for (k, x) in o {
                if k != "type" && k != "id" && k != "needs" {
                    bind(x, vars)?;
                }
            }
        }
        Value::Array(a) => {
            for x in a {
                bind(x, vars)?;
            }
        }
        _ => (),
    }
    Ok(())
}

pub(super) fn compile(source: &str, inputs: &Value, settings: &profiles::Settings) -> Res<Value> {
    if source.len() > 256 * 1024 {
        return Err("workflow exceeds 256 KiB".into());
    }
    let mut def: Definition = serde_yaml::from_str(source).map_err(|e| e.to_string())?;
    if def.version != "adash/v1" || def.kind.is_some_and(|k| k != "Workflow") {
        return Err("expected apiVersion: adash/v1 and kind: Workflow".into());
    }
    if def.name.is_empty() {
        def.name = text(&def.metadata, "name").into();
    }
    let parallel = def.policy.max_parallel.unwrap_or(4);
    let attempts = def.policy.max_attempts.unwrap_or(2);
    if def.name.trim().is_empty() || !(1..=128).contains(&parallel) || !(1..=32).contains(&attempts) {
        return Err("name, max_parallel (1..128) and max_attempts (1..32) required".into());
    }
    if !inputs.is_null() && inputs.as_object().is_none_or(|o| o.keys().any(|k| !def.inputs.contains_key(k))) {
        return Err("inputs must match the declared workflow fields".into());
    }
    let mut vars = json!({});
    for (name, rule) in &def.inputs {
        let v = inputs.get(name).unwrap_or(&rule["default"]);
        if v.is_null() && rule["required"] != true {
            continue;
        }
        let valid = match text(rule, "type") {
            "integer" => v.is_i64(),
            "file" | "string" => v.is_string(),
            "boolean" => v.is_boolean(),
            "list" => v.is_array(),
            _ => false,
        };
        if !valid {
            return Err(format!("missing or invalid input: {name}"));
        }
        vars[name] = v.clone();
    }
    let mut nodes = Vec::new();
    for mut step in def.steps {
        bind(&mut step, &vars)?;
        expand(step, settings, &mut nodes, 0)?;
    }
    check_graph(&nodes)?;
    Ok(json!({"name":def.name,"version":1,"steps":nodes,"maxParallel":parallel,"maxAttempts":attempts,"inputs":vars}))
}

fn strings(v: &Value) -> Res<Vec<String>> {
    v.as_array()
        .ok_or("expected list")?
        .iter()
        .map(|x| x.as_str().filter(|s| !s.is_empty()).map(str::to_owned).ok_or_else(|| "expected nonempty string".into()))
        .collect()
}

fn condition(c: &Value, deps: &[String]) -> Res<()> {
    let pair = c["eq"].as_array().filter(|a| a.len() == 2).ok_or("expected {eq: [$dependency.field, value]}")?;
    let reference = pair[0].as_str().and_then(|s| s.strip_prefix('$')).and_then(|s| s.split_once('.')).ok_or("invalid condition reference")?;
    if !deps.iter().any(|d| d == reference.0) {
        return Err("condition must reference a direct dependency".into());
    }
    Ok(())
}

pub(super) fn matches(c: &Value, deps: &[&Value]) -> bool {
    let Some((id, field)) = c["eq"][0].as_str().and_then(|s| s.strip_prefix('$')).and_then(|s| s.split_once('.')) else { return false };
    let Some(node) = deps.iter().find(|d| d["id"] == id) else { return false };
    let result = if field == "status" { node.get("status") } else { node["result"].get(field) };
    result == Some(&c["eq"][1])
}

fn expand(mut node: Value, settings: &profiles::Settings, out: &mut Vec<Value>, depth: usize) -> Res<()> {
    if depth > 8 || out.len() >= 512 {
        return Err("workflow exceeds nesting or step limit".into());
    }
    let id = text(&node, "id").to_owned();
    if !key(&id) {
        return Err(format!("invalid step id: {id}"));
    }
    let kind = text(&node, "type").to_owned();
    let extra = match kind.as_str() {
        "agent" => "agent profile prompt timeout resources",
        "review" => "file reviewers prompt",
        "observe" => "agent timeout",
        "approval" | "question" => "prompt",
        "notify" => "message",
        "snapshot" | "validate" => "file sha256",
        "join" => "mode quorum",
        "condition" => "test",
        "wait" => "seconds",
        "map" => "items steps",
        "repeat" => "max_iterations until steps",
        "subworkflow" => "steps",
        _ => return Err(format!("{id}: unknown step type {kind}")),
    };
    for k in node.as_object().unwrap().keys() {
        if !matches!(k.as_str(), "id" | "type" | "needs" | "when") && !extra.split_whitespace().any(|s| s == k) {
            return Err(format!("{id}: unexpected field {k}"));
        }
    }
    if node.get("needs").is_none() {
        node["needs"] = json!([])
    }
    let deps = strings(&node["needs"])?;
    if deps.iter().collect::<HashSet<_>>().len() != deps.len() {
        return Err(format!("{id}: repeated dependency"));
    }
    if let Some(c) = node.get("when") {
        condition(c, &deps)?;
    }
    match kind.as_str() {
        "review" => {
            if text(&node, "file").is_empty() {
                return Err(format!("{id}: review needs a file"));
            }
            let (g, roster) = settings.resolve(&node["reviewers"])?;
            if g.policy == "human" {
                return Err("use a separate approval step after a collect review in YAML".into());
            }
            let snap_id = format!("{id}_snapshot");
            let mut snapshot = json!({"id":snap_id,"type":"snapshot","file":node["file"],"needs":deps,"status":"waiting"});
            if node.get("when").is_some() {
                snapshot["when"] = node["when"].clone()
            }
            out.push(snapshot);
            let mut members = Vec::new();
            for (i, p) in roster.iter().enumerate() {
                let member = format!("{id}_member_{}", i + 1);
                let prompt=format!("Review only the frozen path in inputs. Do not edit the project. Submit {{\"verdict\":\"accepted\" or \"changes_requested\", \"findings\":[strings]}}. {}",text(&node,"prompt"));
                out.push(json!({"id":member,"type":"agent","agent":p.name,"profile":p,"prompt":prompt,"reviewMember":true,"cohort":id,"limit":g.max_parallel,"needs":[snap_id],"status":"waiting"}));
                members.push(member);
            }
            members.push(snap_id);
            node = json!({"id":id,"type":"review","policy":g.policy,"quorum":g.quorum,"needs":members,"status":"waiting"});
        }
        "agent" | "observe" => {
            if kind == "agent" && text(&node, "prompt").trim().is_empty() {
                return Err(format!("{id}: prompt required"));
            }
            if let Some(name) = node.get("profile") {
                if node.get("agent").is_some() {
                    return Err(format!("{id}: choose agent or profile"));
                }
                let p = settings.profiles.iter().find(|p| name == &p.id).ok_or_else(|| format!("{id}: unknown profile {name}"))?;
                node["profile"] = json!(p);
                node["agent"] = json!(p.name);
            }
            if text(&node, "agent").trim().is_empty() {
                return Err(format!("{id}: agent required"));
            }
            if node.get("timeout").is_some() && !matches!(node["timeout"].as_u64(), Some(1..=31_536_000)) {
                return Err(format!("{id}: invalid timeout seconds"));
            }
            if let Some(res) = node.get("resources") {
                for (k, v) in res.as_object().ok_or("invalid resources")? {
                    if !matches!(k.as_str(), "read" | "write") {
                        return Err(format!("unexpected resource {k}"));
                    }
                    strings(v)?;
                }
            }
        }
        "wait" if !matches!(node["seconds"].as_u64(), Some(0..=31_536_000)) => return Err(format!("{id}: invalid wait seconds")),
        "approval" | "question" if text(&node, "prompt").trim().is_empty() => return Err(format!("{id}: prompt required")),
        "notify" if text(&node, "message").is_empty() => return Err(format!("{id}: message required")),
        "snapshot" | "validate" if text(&node, "file").is_empty() => return Err(format!("{id}: file required")),
        "condition" => condition(&node["test"], &deps)?,
        "join" => {
            let mode = text(&node, "mode");
            if deps.is_empty()
                || !matches!(mode, "" | "all" | "all_settled" | "any_success" | "first_success" | "quorum")
                || (mode == "quorum" && !node["quorum"].as_u64().is_some_and(|n| n > 0 && n <= deps.len() as u64))
            {
                return Err(format!("{id}: invalid join mode, dependencies or quorum"));
            }
        }
        "map" | "subworkflow" | "repeat" => {
            let template = node["steps"].as_array().ok_or("steps required")?;
            let items = match kind.as_str() {
                "map" => node["items"].as_array().filter(|a| !a.is_empty() && a.len() <= 512).ok_or("map requires 1..512 items")?.clone(),
                "repeat" => vec![
                    Value::Null;
                    node["max_iterations"].as_u64().filter(|n| (1..=100).contains(n)).ok_or("repeat requires max_iterations (1..100)")? as usize
                ],
                _ => vec![Value::Null],
            };
            let mut leaves = Vec::new();
            let mut previous: Option<String> = None;
            for (i, item) in items.iter().enumerate() {
                let prefix = format!("{id}_{}_", i + 1);
                let mut local = Vec::new();
                for child in template {
                    expand(child.clone(), settings, &mut local, depth + 1)?;
                }
                check_graph(&local)?;
                let mut batch = Vec::new();
                for mut c in local {
                    let child = format!("{prefix}{}", text(&c, "id"));
                    c["id"] = json!(child);
                    if kind == "map" {
                        c["item"] = item.clone()
                    }
                    let ns = strings(&c["needs"])?;
                    let mut needs: Vec<String> = ns.iter().map(|n| format!("{prefix}{n}")).collect();
                    if ns.is_empty() {
                        needs.extend(deps.iter().cloned());
                        if let Some(when) = node.get("when") {
                            c["parentWhen"] = when.clone();
                        }
                        if let Some(prior) = &previous {
                            c["untilGate"] = json!(prior);
                            needs.push(prior.clone());
                        }
                    } else if let Some(gate) = c["untilGate"].as_str() {
                        c["untilGate"] = json!(format!("{prefix}{gate}"))
                    }
                    c["needs"] = json!(needs);
                    for field in ["test", "when", "until", "parentWhen"] {
                        if let Some(r) = c[field]["eq"][0].as_str().and_then(|s| s.strip_prefix('$')) {
                            if ns.iter().any(|n| r.starts_with(&format!("{n}."))) {
                                c[field]["eq"][0] = json!(format!("${prefix}{r}"));
                            }
                        }
                    }
                    batch.push(child);
                    out.push(c);
                    if out.len() > 512 {
                        return Err("workflow exceeds 512 steps".into());
                    }
                }
                if kind == "repeat" {
                    let mut until = node["until"].clone();
                    let r = until["eq"][0].as_str().and_then(|s| s.strip_prefix('$')).ok_or("repeat needs until.eq")?;
                    until["eq"][0] = json!(format!("${prefix}{r}"));
                    condition(&until, &batch)?;
                    let end = format!("{prefix}end");
                    if let Some(prior) = &previous {
                        batch.push(prior.clone());
                    }
                    out.push(json!({"id":end,"needs":batch,"type":"iteration","until":until,"untilGate":previous,"last":i+1==items.len(),"status":"waiting"}));
                    previous = Some(end.clone());
                    leaves.push(end);
                } else {
                    leaves.extend(batch)
                }
            }
            node = json!({"id":id,"needs":leaves,"type":"join","mode":"all","grouped":true});
        }
        _ => (),
    }
    node["status"] = json!("waiting");
    out.push(node);
    Ok(())
}

fn check_graph(nodes: &[Value]) -> Res<()> {
    if nodes.is_empty() || nodes.len() > 512 {
        return Err("workflow needs 1..512 steps".into());
    }
    let mut done = HashSet::new();
    let mut left = BTreeMap::new();
    for n in nodes {
        if left.insert(text(n, "id"), strings(&n["needs"])?).is_some() {
            return Err(format!("duplicate step {}", n["id"]));
        }
    }
    while !left.is_empty() {
        let count = left.len();
        left.retain(|id, deps| {
            if deps.iter().all(|k| done.contains(k.as_str())) {
                done.insert(*id);
                false
            } else {
                true
            }
        });
        if count == left.len() {
            return Err(format!("cycle or unknown dependency at {}", left.keys().next().unwrap()));
        }
    }
    Ok(())
}

pub(super) fn preflight(run: &Value) -> Res<()> {
    let profiles =
        steps(run).iter().filter_map(|s| s.get("profile")).map(|p| serde_json::from_value(p.clone()).map_err(|e| e.to_string())).collect::<Res<Vec<_>>>()?;
    if !profiles.is_empty() {
        profiles::validate_available(&profiles)?;
    }
    Ok(())
}
