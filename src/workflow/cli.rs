use crate::{
    util::{http, Res},
    Args,
};
use serde_json::{json, Value};

fn request(method: &str, path: &str, j: &Value) -> Res<Value> {
    let (code, v) = http(method, path, (method != "GET").then_some(j))?;
    if code >= 400 {
        return Err(v["error"].as_str().unwrap_or("operation failed").into());
    }
    Ok(v)
}
fn get(path: &str) -> Res<Value> {
    request("GET", path, &Value::Null)
}
fn cwd(a: &Args) -> Res<String> {
    let pwd = std::env::current_dir().map_err(|e| e.to_string())?;
    Ok(a.get("cwd").map(|dir| pwd.join(super::review::expand(&dir))).unwrap_or(pwd).to_string_lossy().into_owned())
}
fn split(v: String) -> Vec<String> {
    v.split(',').map(|s| s.trim().to_owned()).collect()
}
fn roster(a: &Args) -> Value {
    let mut j = json!({});
    for k in ["group", "project", "note", "mode"] {
        if let Some(s) = a.get(k) {
            j[k] = json!(s)
        }
    }
    if let Some(m) = a.get("reviewers") {
        j["members"] = json!(split(m))
    }
    j
}
fn reviewer(a: &Args) -> Res<Value> {
    let sub = a.pos.first().map(String::as_str).unwrap_or("list");
    if sub == "resolve" {
        return request("POST", "/api/profiles/resolve", &roster(a));
    }
    let mut data = get("/api/profiles")?;
    let arg = |i: usize| a.pos.get(i).ok_or("reviewer or group id required");
    match sub {
        "list" => return Ok(data),
        "add" => {
            let id = arg(1)?;
            data["profiles"].as_array_mut().ok_or("invalid settings")?.push(json!({"id":id,"name":a.get("name").as_ref().unwrap_or(id),"harness":a.get("harness").ok_or("--harness required")?,"model":a.get("model").ok_or("--model required")?,"effort":a.get("effort"),"role":a.get("role").unwrap_or_default(),"instructions":a.get("instructions").unwrap_or_default(),"timeoutSecs":3600}));
        }
        "group" if arg(1)? == "create" => {
            let id = arg(2)?;
            data["groups"].as_array_mut().ok_or("invalid settings")?.push(json!({"id":id,"name":id,"members":split(a.get("members").ok_or("--members required")?),"policy":"unanimous","quorum":1,"maxParallel":0,"maxRounds":5,"reuse":true}));
        }
        "group" if arg(1)? == "default" => {
            if let Some(p) = a.get("project") {
                data["projects"][p] = json!(arg(2)?)
            } else {
                data["defaultGroup"] = json!(arg(2)?)
            }
        }
        _ => return Err("reviewer list|resolve|add ID|group create ID|group default ID".into()),
    }
    request("PUT", "/api/profiles", &data)
}

fn run(cmd: &str, a: &Args) -> Res<Value> {
    if cmd == "reviewer" {
        return reviewer(a);
    }
    let op = a.pos.first().map(String::as_str).unwrap_or("ls");
    let arg = || a.pos.get(1).map(String::as_str).ok_or("file or id required");
    if cmd == "job" {
        let handle = crate::collect::my_handle().ok_or("job commands require an assigned adash terminal")?;
        let mut j = json!({"handle":handle,"reason":a.get("reason").or_else(||a.get("message"))});
        if op == "submit" {
            let body = if let Some(p) = a.get("result") {
                std::fs::read_to_string(p).map_err(|e| e.to_string())?
            } else {
                a.get("body").ok_or("--body JSON or --result FILE required")?
            };
            j["result"] = serde_json::from_str(&body).map_err(|e| format!("result must be JSON: {e}"))?;
        }
        if !super::compile::key(arg()?) || !matches!(op, "accept" | "block" | "fail" | "progress" | "submit") {
            return Err("invalid job operation or attempt id".into());
        }
        return request("POST", &format!("/api/jobs/{}/{op}", arg()?), &j);
    }
    let document = || -> Res<Value> {
        let body = if let Some(body) = a.get("body") { body } else { std::fs::read_to_string(arg()?).map_err(|e| e.to_string())? };
        serde_json::from_str(&body).map_err(|e| format!("expected JSON: {e}"))
    };
    match op {
        "feedback" => {
            let id = arg()?;
            if !super::compile::key(id) {
                return Err("invalid run id".into());
            }
            let event = a.pos.get(2).ok_or("flow feedback ID accepted|edited|rejected|succeeded|failed|cancelled")?;
            request("POST", &format!("/api/flows/{id}/feedback"), &json!({"event":event}))
        }
        "context" | "optimize" | "alternatives" => {
            let mut j = if op == "context" && !a.has("body") && a.pos.len() == 1 { json!({}) } else { document()? };
            if !j.is_object() {
                return Err("expected an object".into());
            }
            j["cwd"] = json!(cwd(a)?);
            for k in ["project", "group"] {
                if let Some(v) = a.get(k) {
                    j[k] = json!(v);
                }
            }
            if let Some(handle) = crate::collect::my_handle() {
                j["requester"] = json!(handle);
            }
            request("POST", &format!("/api/flows/{op}"), &j)
        }
        "propose" => {
            let plan = document()?;
            let mut j = json!({"plan":plan,"cwd":cwd(a)?});
            if a.has("auto") {
                j["automatic"] = json!(true);
                j["requester"] = json!(crate::collect::my_handle().ok_or("--auto requires an adash terminal")?);
            }
            request("POST", "/api/flows/propose", &j)
        }
        "run" | "validate" | "plan" => {
            let source = std::fs::read_to_string(arg()?).map_err(|e| e.to_string())?;
            let mut inputs = json!({});
            for (_, v) in a.flags.iter().filter(|(k, _)| k == "input") {
                let (k, v) = v.as_deref().and_then(|v| v.split_once('=')).ok_or("--input key=value required")?;
                inputs[k] = serde_json::from_str(v).unwrap_or_else(|_| json!(v));
            }
            request("POST", if op == "run" { "/api/flows" } else { "/api/flows/plan" }, &json!({"source":source,"cwd":cwd(a)?,"inputs":inputs}))
        }
        "review" | "start" => {
            let mut j = roster(a);
            let p = super::review::expand(arg()?);
            if !p.is_absolute() || a.has("cwd") {
                j["cwd"] = json!(cwd(a)?)
            }
            j["file"] = json!(p);
            request("POST", "/api/flows/review", &j)
        }
        "ls" => get("/api/flows"),
        _ => {
            let id = arg()?;
            if !super::compile::key(id) {
                return Err("invalid run id".into());
            }
            let path = format!("/api/flows/{id}");
            if op == "events" {
                return get(&format!("{path}/events"));
            }
            let r = get(&path)?;
            match op {
                "show" | "explain" => Ok(r),
                "pause" | "resume" | "cancel" | "retry" | "next" => {
                    request("POST", &format!("{path}/{op}"), &json!({"revision":r["revision"],"step":a.pos.get(2)}))
                }
                _ => Err("use flow show|events|pause|resume|cancel|retry|next; approvals are made from the dashboard".into()),
            }
        }
    }
}

pub fn execute(cmd: &str, a: &Args) -> Res<()> {
    if cmd == "flow" && a.pos.first().is_some_and(|s| s == "protocol") {
        println!("{}", super::automatic::protocol(&a.get("harness").ok_or("flow protocol --harness omp|claude|codex|antigravity")?)?);
        return Ok(());
    }
    let v = run(cmd, a)?;
    if cmd == "flow" && a.pos.first().is_some_and(|s| s == "explain") {
        println!("{}: {}", super::text(&v, "name"), super::text(&v, "status"));
        for s in super::steps(&v).iter().filter(|s| s["status"] != "succeeded") {
            println!(
                "{}: {} {} {} (needs {})",
                super::text(s, "id"),
                super::text(s, "status"),
                super::text(s, "message"),
                super::text(s, "prompt"),
                s["needs"]
            );
        }
    } else {
        println!("{}", serde_json::to_string_pretty(&v).map_err(|e| e.to_string())?)
    }
    Ok(())
}
