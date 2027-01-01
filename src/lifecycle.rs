//! Close an agent from the dashboard and reopen it later on the same session.
//! Exit commands per harness: omp `/exit` (its "Exit the application" command; Ctrl+D also
//! exits), claude `/exit`, codex `/quit`, agy Ctrl+C twice; then the terminal is closed. The
//! session file stays; a closed agent's launch details go to `closed_agents.json` for `reopen`.
use crate::collect::{Agent, Snapshot};
use crate::term;
use crate::util::{now_ms, LockExt};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub type ApiErr = (u16, Value);

fn store_path() -> PathBuf {
    if cfg!(test) {
        return std::env::temp_dir().join(format!("adash-test-closed-{}.json", std::process::id()));
    }
    crate::util::state_dir().join("closed_agents.json")
}

pub fn load_store() -> Value {
    std::fs::read_to_string(store_path()).ok().and_then(|s| serde_json::from_str(&s).ok()).filter(Value::is_object).unwrap_or_else(|| json!({}))
}

pub(crate) fn sq(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// Session id a harness resumes by: claude = file stem, codex = trailing uuid of the rollout
/// name, agy = db stem.
pub(crate) fn session_id(kind: &str, file: &Path) -> String {
    let stem = file.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    if kind == "codex" && stem.len() >= 36 {
        return stem[stem.len() - 36..].to_string();
    }
    stem
}

/// The shell command that resumes `file` with the recorded flags, the model and thinking level
/// taken from the session: a model switched after launch (omp Alt+P or `/switch`, claude or codex
/// `/model`) must survive a restart, a sleep or a reboot.
pub fn resume_command(kind: &str, file: &Path, args: &[String]) -> Option<String> {
    let (model, effort) = session_model(kind, file);
    crate::harness::get(kind)?.resume_command(file, &current_args(kind, args, model.as_deref(), effort.as_deref()))
}

/// The model and thinking level a session ran with last, as the harness recorded them.
/// omp: `model_change` or the answering model, `thinking_level_change`; claude: the answering
/// model (no effort record); codex: `turn_context`. agy is not read (its db has no ordered record).
fn session_model(kind: &str, file: &Path) -> (Option<String>, Option<String>) {
    use std::io::BufRead;
    let (mut model, mut effort) = (None, None);
    if !matches!(kind, "omp" | "claude" | "codex") {
        return (model, effort);
    }
    let Ok(f) = std::fs::File::open(file) else { return (model, effort) };
    for line in std::io::BufReader::new(f).lines().map_while(Result::ok) {
        let wanted = match kind {
            "omp" => line.contains("\"model_change\"") || line.contains("\"thinking_level_change\"") || line.contains("\"role\":\"assistant\""),
            "claude" => line.contains("\"assistant\"") && line.contains("\"model\""),
            _ => line.contains("\"turn_context\""),
        };
        if !wanted {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
        let text = |x: &Value| x.as_str().filter(|s| !s.is_empty() && !s.starts_with('<')).map(String::from);
        match kind {
            "omp" if v["type"] == "model_change" => model = text(&v["model"]).or(model),
            "omp" if v["type"] == "thinking_level_change" => effort = text(&v["thinkingLevel"]).or(effort),
            "omp" => {
                let m = &v["message"];
                if let Some(id) = text(&m["model"]) {
                    model = Some(match m["provider"].as_str() {
                        Some(p) if !id.contains('/') => format!("{p}/{id}"),
                        _ => id,
                    });
                }
            }
            "claude" => model = text(&v["message"]["model"]).or(model),
            _ => {
                model = text(&v["payload"]["model"]).or(model);
                effort = text(&v["payload"]["effort"]).or(effort);
            }
        }
    }
    (model, effort)
}

/// `args` with `--model` (and the thinking level) set to the session's current ones. omp carries
/// the level as a `:level` suffix unless `--thinking` was given; claude and codex keep `--effort`,
/// codex's updated when the session recorded one.
fn current_args(kind: &str, args: &[String], model: Option<&str>, effort: Option<&str>) -> Vec<String> {
    let Some(model) = model else { return args.to_vec() };
    let mut out: Vec<String> = vec![];
    let mut it = args.iter().cloned();
    let (mut old_model, mut has_thinking) = (None, false);
    while let Some(a) = it.next() {
        if a == "--model" || a == "-m" {
            old_model = it.next();
        } else if let Some(v) = a.strip_prefix("--model=") {
            old_model = Some(v.to_string());
        } else if (a == "--thinking" && kind == "omp") || (a == "--effort" && kind == "codex") {
            let v = it.next();
            has_thinking = true;
            out.push(a);
            out.extend(effort.map(String::from).or(v));
        } else {
            out.push(a);
        }
    }
    let value = if kind == "omp" && !has_thinking {
        let old_level = old_model.as_deref().and_then(|m| m.rsplit_once(':')).map(|(_, l)| l.to_string());
        match effort.map(String::from).or(old_level) {
            Some(l) => format!("{model}:{l}"),
            None => model.to_string(),
        }
    } else {
        model.to_string()
    };
    if out.is_empty() {
        out.push(kind.to_string());
    }
    out.insert(1, "--model".into());
    out.insert(2, value);
    out
}

fn exit_keys(kind: &str) -> Vec<(&'static str, bool)> {
    crate::harness::get(kind).map(|h| h.exit_keys()).unwrap_or_else(|| vec![("\u{3}", false), ("\u{3}", false)])
}

fn alive(pid: u32) -> bool {
    crate::platform::alive(pid)
}

fn err(code: u16, reason: &str, extra: Value) -> ApiErr {
    let mut v = json!({"error": reason, "reason": reason});
    if let Value::Object(m) = extra {
        for (k, x) in m {
            v[k] = x;
        }
    }
    (code, v)
}

/// (pane identity, session file) of closed agents recorded under their pane key.
pub fn pane_rekeys() -> Vec<(String, String)> {
    load_store()
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(k, v)| v["sessionPath"].as_str().filter(|p| *p != k && !k.starts_with('/')).map(|p| (k.clone(), p.to_string())))
        .collect()
}

/// `POST /api/agents/{name}/close {mode, confirmWorking?, discardDraft?}`.
/// Remember how to start `a` again (`closed_agents.json`), as a close does.
pub fn remember(a: &Agent, cwd: &str, args: &[String]) {
    let Some(file) = &a.session_path else { return };
    let mut st = load_store();
    st[a.identity.as_str()] = json!({
        "name": a.name, "role": a.role, "agentType": a.agent_type, "project": a.project, "cwd": cwd, "args": args,
        "sessionPath": file, "mapping": a.mapping_confidence, "closedAt": now_ms(), "model": a.model,
    });
    let _ = crate::util::atomic_write(&store_path(), serde_json::to_string_pretty(&st).unwrap().as_bytes());
}

/// For a closed (not sleeping) agent named or identified by `key`: how to start it again.
pub fn closed_hint(key: &str) -> Option<String> {
    let st = load_store();
    let (id, v) = st.as_object()?.iter().filter(|(id, v)| id.as_str() == key || v["name"] == key).max_by_key(|(_, v)| v["closedAt"].as_i64().unwrap_or(0))?;
    Some(format!("it was closed, not asleep; start it again with: adash reopen {}", sq(v["sessionPath"].as_str().unwrap_or(id))))
}

/// When adash itself closed this session last (ms), if ever.
pub fn closed_at(identity: &str) -> Option<i64> {
    load_store().get(identity).and_then(|v| v["closedAt"].as_i64())
}

pub fn close(snap: &Snapshot, a: &Agent, j: &Value) -> Result<Value, ApiErr> {
    let mode = j["mode"].as_str().unwrap_or("graceful");
    if !matches!(mode, "graceful" | "force") {
        return Err(err(400, "mode", json!({"error": "mode must be graceful|force"})));
    }
    let h = a.handle.clone().ok_or_else(|| err(409, "no_terminal", json!({})))?;
    // only agent panes: a process of a known harness runs in this terminal
    let procs = crate::session::scan_procs().remove(&h).unwrap_or_default();
    if procs.is_empty() {
        return Err(err(409, "not_agent_pane", json!({"error": "no agent process in this terminal"})));
    }
    if matches!(a.state.as_str(), "working" | "asking") && j["confirmWorking"] != true {
        return Err(err(409, &a.state, json!({"state": a.state})));
    }
    let draft = a.draft.as_ref().and_then(|d| d["text"].as_str()).filter(|t| !t.trim().is_empty()).map(String::from);
    if let (Some(d), false) = (&draft, j["discardDraft"] == true) {
        return Err(err(409, "draft", json!({"draft": d})));
    }
    // remember how to start it again (name/role stay in the registry, keyed by session identity)
    let main = procs.iter().find(|p| p.kind == a.agent_type).or(procs.first()).cloned().unwrap();
    if let Some(file) = &a.session_path {
        let mut st = load_store();
        st[a.identity.as_str()] = json!({
            "name": a.name, "role": a.role, "agentType": a.agent_type, "project": a.project, "cwd": main.cwd, "args": main.args,
            "sessionPath": file, "mapping": a.mapping_confidence, "closedAt": now_ms(), "model": a.model,
        });
        let _ = crate::util::atomic_write(&store_path(), serde_json::to_string_pretty(&st).unwrap().as_bytes());
    }
    let _ = snap;
    let lk = term::send_lock(&h);
    let _g = lk.plock();
    let mut steps = vec![];
    // keep the agent's last screen for later diagnosis
    if term::snapshot(&h, "close").is_some() {
        steps.push("snapshot");
    }
    if mode == "graceful" {
        if a.state == "working" {
            let _ = term::interrupt(&h, &a.agent_type);
            steps.push("interrupt");
            std::thread::sleep(Duration::from_millis(1500));
        }
        if draft.is_some() {
            let _ = term::send_text(&h, "\u{15}");
            steps.push("clear_draft");
        }
        for (k, enter) in exit_keys(&a.agent_type) {
            let r = if enter { term::send_line(&h, k) } else { term::send_text(&h, k) };
            r.map_err(|e| err(502, "send_failed", json!({"error": e})))?;
            std::thread::sleep(Duration::from_millis(300));
        }
        steps.push("exit_command");
        let t0 = now_ms();
        while now_ms() - t0 < 10_000 && procs.iter().any(|p| alive(p.pid)) {
            std::thread::sleep(Duration::from_millis(300));
        }
    }
    let exited_before_close = procs.iter().all(|p| !alive(p.pid));
    // Early workflow retirement is optional. Do not force-close a terminal
    // whose harness ignored the exit command or is still asking for input.
    if j["requireExit"] == true && !exited_before_close {
        return Err(err(409, "exit_unconfirmed", json!({"error":"worker did not exit gracefully"})));
    }
    if term::exists(&h) {
        if let Err(e) = term::close(&h) {
            if term::exists(&h) {
                return Err(err(502, "close_failed", json!({"error": e})));
            }
        }
        steps.push("terminal_close");
    }
    let t0 = now_ms();
    while now_ms() - t0 < 5_000 && (procs.iter().any(|p| alive(p.pid)) || term::exists(&h)) {
        std::thread::sleep(Duration::from_millis(300));
    }
    let exited = procs.iter().all(|p| !alive(p.pid));
    let gone = !term::exists(&h);
    Ok(
        json!({"name": a.name, "ok": exited && gone, "mode": mode, "steps": steps, "exitedGracefully": exited_before_close, "processExited": exited, "terminalClosed": gone, "reopenable": a.session_path.is_some()}),
    )
}

/// `POST /api/agents/{name}/restart`: close it (same gates as close: a working agent or a draft
/// needs `confirmWorking` / `discardDraft`) and start it again on the same session, so the
/// harness re-reads its sign-in and settings. Without a session file it starts the same command.
pub fn restart(snap: &Snapshot, a: &Agent, j: &Value) -> Result<Value, ApiErr> {
    let h = a.handle.clone().ok_or_else(|| err(409, "no_terminal", json!({})))?;
    let main = crate::session::scan_procs().remove(&h).unwrap_or_default().into_iter().find(|p| p.kind == a.agent_type);
    if a.agent_type == "antigravity" {
        // a news box holds the input (and the exit keys)
        crate::server::dismiss_agy_notice(&h);
    }
    // an open question is cancelled by the restart: with `renotifyAsk`, tell the agent afterwards
    let asked: Vec<String> = a
        .ask
        .as_ref()
        .filter(|_| a.state == "asking")
        .map(|q| {
            q.questions.iter().map(|x| if x.question.is_empty() { x.id.clone() } else { x.question.clone() }).filter(|t| !t.is_empty()).collect::<Vec<_>>()
        })
        .map(|v| if v.is_empty() { vec![a.ask.as_ref().map(|q| q.question.clone()).unwrap_or_default()] } else { v })
        .unwrap_or_default();
    let mut cj = j.clone();
    cj["mode"] = json!("graceful");
    let closed = close(snap, a, &cj)?;
    if closed["terminalClosed"] != true {
        return Err(err(502, "close_failed", json!({"error": "the terminal did not close", "close": closed})));
    }
    // the closed agent is gone from the snapshot the reopen check looks at
    let mut rest = snap.clone();
    rest.agents.retain(|x| x.identity != a.identity);
    let opened = if a.session_path.is_some() {
        reopen_with(&rest, &a.identity, j["model"].as_str())?
    } else {
        let p = main.ok_or_else(|| err(409, "no_command", json!({"error": "no session file and no command to start again"})))?;
        let cmd = p.args.iter().map(|x| crate::harness::shell_quote(x)).collect::<Vec<_>>().join(" ");
        let handle = term::create(Path::new(&p.cwd), &a.project, &a.name, Some(&cmd), None).map_err(|x| err(502, "create_failed", json!({"error": x})))?;
        json!({"ok": true, "name": a.name, "handle": handle, "command": cmd})
    };
    let mut notified = false;
    if j["renotifyAsk"] == true && !asked.is_empty() {
        if let Some(h) = opened["handle"].as_str().map(String::from) {
            let name = a.name.clone();
            let text = format!(
                "[adash] 이전 질문이 재시작으로 취소됐습니다. 필요하면 다시 물어봐 주세요: {}",
                asked.iter().filter(|t| !t.is_empty()).cloned().collect::<Vec<_>>().join(" / ")
            );
            // after the harness is up and idle
            std::thread::spawn(move || {
                for _ in 0..30 {
                    std::thread::sleep(Duration::from_secs(3));
                    let Ok(l) = term::screen(&h) else { continue };
                    if l.iter().any(|x| x.starts_with("> ") || x.trim() == ">" || x.trim_start().starts_with('❯') || x.contains("? for shortcuts")) {
                        std::thread::sleep(Duration::from_secs(2));
                        let _ = term::send_line(&h, &text);
                        eprintln!("adash: {name}: told about the cancelled question");
                        return;
                    }
                }
            });
            notified = true;
        }
    }
    // a turn cut by the restart: once the harness is up and its input box is empty, retry it
    // (omp F5, the others their retry message)
    if let (true, Some(h)) = (j["resumeWork"] == true && a.state == "working", opened["handle"].as_str()) {
        let (h, kind) = (h.to_string(), a.agent_type.clone());
        std::thread::spawn(move || {
            for _ in 0..30 {
                std::thread::sleep(Duration::from_secs(3));
                let Ok(l) = term::input_screen(&h) else { continue };
                if crate::threads::composer_empty(&kind, "screen", &l) == Some(true) {
                    std::thread::sleep(Duration::from_secs(2));
                    let _ = match crate::harness::get(&kind).map(|x| x.retry()) {
                        Some(crate::harness::Retry::Key(seq, _)) => term::send_text(&h, seq),
                        _ => term::send_line(&h, &crate::server::retry_message()),
                    };
                    return;
                }
            }
        });
    }
    // "다시 보내기": the last message again, once the harness is up
    if let (Some(t), Some(h)) = (j["resend"].as_str().filter(|t| !t.trim().is_empty()), opened["handle"].as_str()) {
        let (h, t, kind) = (h.to_string(), t.to_string(), a.agent_type.clone());
        std::thread::spawn(move || {
            for _ in 0..30 {
                std::thread::sleep(Duration::from_secs(3));
                let Ok(l) = term::screen(&h) else { continue };
                let empty = term::input_screen(&h).ok().and_then(|i| crate::threads::composer_empty(&kind, "screen", &i)) == Some(true);
                if empty || l.iter().any(|x| x.trim() == ">" || x.starts_with("> ") || x.contains("? for shortcuts")) {
                    std::thread::sleep(Duration::from_secs(2));
                    let _ = if t.contains('\n') { term::send_paste(&h, &t) } else { term::send_line(&h, &t) };
                    return;
                }
            }
        });
    }
    Ok(json!({"ok": true, "name": a.name, "restarted": true, "close": closed, "open": opened, "askRenotify": notified}))
}

/// Launch details for a closed/offline agent: the dashboard's close record, else the
/// analytics session (exact identity = session file) with default flags.
fn closed_entry(key: &str) -> Option<Value> {
    let st = load_store();
    if let Some(v) = st.get(key) {
        return Some(v.clone());
    }
    let by_name = st.as_object()?.values().filter(|v| v["name"] == key).max_by_key(|v| v["closedAt"].as_i64().unwrap_or(0)).cloned();
    if by_name.is_some() {
        return by_name;
    }
    let db = crate::analytics::open_read().ok()?;
    db.conn
        .query_row(
            "SELECT file, agent_type, cwd, project, COALESCE(json_extract(names, '$[#-1]'), json_extract(titles, '$[#-1]'), project) FROM sessions WHERE file = ?1 OR EXISTS (SELECT 1 FROM json_each(names) WHERE value = ?1) ORDER BY last_ts DESC LIMIT 1",
            [key],
            |r| Ok(json!({"sessionPath": r.get::<_, String>(0)?, "agentType": r.get::<_, String>(1)?, "cwd": r.get::<_, Option<String>>(2)?, "project": r.get::<_, Option<String>>(3)?, "name": r.get::<_, Option<String>>(4)?.unwrap_or_else(|| key.to_string()), "args": []})),
        )
        .ok()
}

/// `POST /api/agents/{name}/reopen` (name or session identity of an offline agent).
pub fn reopen(snap: &Snapshot, key: &str) -> Result<Value, ApiErr> {
    reopen_with(snap, key, None)
}

/// `reopen` with another `--model` (an agent whose model is not available any more).
pub fn reopen_with(snap: &Snapshot, key: &str, model: Option<&str>) -> Result<Value, ApiErr> {
    let e = closed_entry(key).ok_or_else(|| err(404, "unknown", json!({"error": format!("no closed or offline agent {key}")})))?;
    let file = PathBuf::from(e["sessionPath"].as_str().unwrap_or(""));
    let kind = e["agentType"].as_str().unwrap_or("omp").to_string();
    if !file.exists() {
        return Err(err(409, "session_missing", json!({"error": format!("session file {} is gone", file.display())})));
    }
    // two writers would corrupt the session: refuse when any live process has it (also
    // processes outside adash terminals)
    if snap.agents.iter().any(|a| a.session_path.as_deref() == Some(file.as_path())) || crate::session::procs_using_session(&file, &session_id(&kind, &file)) {
        return Err(err(409, "already_open", json!({"error": "a live agent already uses this session"})));
    }
    let mut args: Vec<String> = e["args"].as_array().into_iter().flatten().filter_map(|x| x.as_str().map(String::from)).collect();
    if let Some(m) = model.filter(|m| !m.is_empty()) {
        // drop the old --model (both spellings), then the chosen one
        let mut out: Vec<String> = vec![];
        let mut it = args.into_iter();
        while let Some(a) = it.next() {
            if a == "--model" {
                it.next();
            } else if !a.starts_with("--model=") {
                out.push(a);
            }
        }
        if out.is_empty() {
            out.push(kind.clone());
        }
        out.insert(1, "--model".into());
        out.insert(2, m.to_string());
        args = out;
    }
    // a chosen model wins over the session's; without one the session's current model is used
    let cmd = match model.filter(|m| !m.is_empty()) {
        Some(_) => crate::harness::get(&kind).and_then(|h| h.resume_command(&file, &args)),
        None => resume_command(&kind, &file, &args),
    }
    .ok_or_else(|| err(501, "harness", json!({"error": format!("cannot reopen {kind}")})))?;
    let cwd = e["cwd"].as_str().filter(|c| !c.is_empty()).ok_or_else(|| err(409, "no_cwd", json!({"error": "working directory unknown"})))?;
    let name = e["name"].as_str().unwrap_or(key).to_string();
    let project = e["project"]
        .as_str()
        .filter(|p| !p.is_empty())
        .map(String::from)
        .unwrap_or_else(|| crate::meta::Meta::load().project_for_path(cwd).unwrap_or_else(|| crate::collect::project_name("", cwd)));
    let handle = term::create(Path::new(cwd), &project, &name, Some(&cmd), None).map_err(|x| err(502, "create_failed", json!({"error": x})))?;
    Ok(json!({"ok": true, "name": name, "handle": handle, "command": cmd, "sessionPath": file}))
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    #[test]
    fn resume_uses_the_model_switched_to_after_launch() {
        let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<String>>();
        // omp launched on neon:medium, switched to fable with Alt+P, level changed to high
        let launch = s(&["omp", "--model", "google-ai-ultra/gemini-4-neon:medium", "--resume", "/s/x.jsonl"]);
        let dir = std::env::temp_dir().join(format!("adash-test-resume-model-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("x.jsonl");
        std::fs::write(
            &f,
            [
                r#"{"type":"model_change","model":"google-ai-ultra/gemini-4-neon"}"#,
                r#"{"type":"thinking_level_change","thinkingLevel":"medium"}"#,
                r#"{"type":"message","message":{"role":"assistant","provider":"google-ai-ultra","model":"gemini-4-neon"}}"#,
                r#"{"type":"model_change","model":"anthropic/claude-fable-5-2","role":"temporary"}"#,
                r#"{"type":"message","message":{"role":"assistant","provider":"anthropic","model":"claude-fable-5-2"}}"#,
            ]
            .join("\n"),
        )
        .unwrap();
        let cmd = super::resume_command("omp", &f, &launch).unwrap();
        assert!(cmd.starts_with("omp '--model' 'anthropic/claude-fable-5-2:medium' --resume"), "{cmd}");
        std::fs::write(&f, format!("{}\n{}", std::fs::read_to_string(&f).unwrap(), r#"{"type":"thinking_level_change","thinkingLevel":"high"}"#)).unwrap();
        assert!(super::resume_command("omp", &f, &launch).unwrap().contains("'anthropic/claude-fable-5-2:high'"));
        // --thinking given separately is updated, the model gets no suffix
        assert_eq!(
            super::current_args("omp", &s(&["omp", "--model", "a/b", "--thinking", "low"]), Some("c/d"), Some("high")),
            s(&["omp", "--model", "c/d", "--thinking", "high"])
        );
        // claude: /model recorded by the answering model; claude's error stubs ("<synthetic>") are skipped
        let cf = dir.join("0f1e.jsonl");
        std::fs::write(
            &cf,
            [
                r#"{"type":"assistant","message":{"model":"claude-opus-5-5"}}"#,
                r#"{"type":"assistant","message":{"model":"claude-sonnet-5"}}"#,
                r#"{"type":"assistant","message":{"model":"<synthetic>"}}"#,
            ]
            .join("\n"),
        )
        .unwrap();
        assert_eq!(
            super::resume_command("claude", &cf, &s(&["claude", "--model", "opus", "--effort", "low"])).unwrap(),
            "claude '--model' 'claude-sonnet-5' '--effort' 'low' --resume '0f1e'"
        );
        // nothing recorded yet: the launch flags stay
        let empty = dir.join("e.jsonl");
        std::fs::write(&empty, "").unwrap();
        assert_eq!(
            super::resume_command("omp", &empty, &launch).unwrap(),
            "omp '--model' 'google-ai-ultra/gemini-4-neon:medium' --resume '/tmp/x'".replace("/tmp/x", &empty.to_string_lossy())
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn resume_commands_keep_model_flags_and_quote() {
        let args: Vec<String> =
            ["omp", "--config", "fresh.yml", "--model", "anthropic/claude-opus-5-5", "--prompt", "x"].iter().map(|s| s.to_string()).collect();
        assert_eq!(
            super::resume_command("omp", Path::new("/s/a b.jsonl"), &args).unwrap(),
            "omp '--config' 'fresh.yml' '--model' 'anthropic/claude-opus-5-5' --resume '/s/a b.jsonl'"
        );
        assert_eq!(super::resume_command("claude", Path::new("/p/0f1e.jsonl"), &[]).unwrap(), "claude --resume '0f1e'");
        let codex = Path::new("/c/rollout-2026-10-31T01-02-03-01a18e7b-14de-72af-bfcf-dfd164b211eb.jsonl");
        assert_eq!(super::resume_command("codex", codex, &[]).unwrap(), "codex resume '01a18e7b-14de-72af-bfcf-dfd164b211eb'");
    }
}
