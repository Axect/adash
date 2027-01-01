//! Change an agent's model or reasoning effort from the dashboard, the way each harness allows
//! it in its own terminal (checked on throwaway sessions, 2026-11-03):
//!
//! | harness | model | effort | scope |
//! |---|---|---|---|
//! | omp 18.15 | Alt+P "Switch Model" picker (session-only; not Alt+M or `/model`, whose Enter assigns a *role*): type the id, Enter once the highlighted row is exactly it | `/effort <level>` → `thinking_level_change` | this session |
//! | Claude Code 2.1.316 | `/model <alias>` | `/effort <level>` | also saved as the default for new sessions |
//! | Codex 0.164 | `/model <slug> --reasoning=<level>` | same command | this session ("for this session only") |
//! | Antigravity | no | no | — |
//!
//! Every change is confirmed from the session record (omp, Claude Code) or the harness's own
//! confirmation line on screen (Codex); otherwise the request fails.
use crate::collect::Agent;
use crate::util::{now_ms, LockExt};
use serde_json::{json, Value};
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

/// A model the harness offers: (id to send, label, efforts).
#[derive(Clone, Debug, PartialEq)]
pub struct ModelOpt {
    pub id: String,
    pub label: String,
    pub efforts: Vec<String>,
}

const CLAUDE_EFFORTS: &[&str] = &["low", "medium", "high", "xhigh", "max"];
/// Claude Code's model aliases (`claude --help`: "an alias for the latest model").
const CLAUDE_MODELS: &[(&str, &str)] = &[("opus", "Opus (latest)"), ("sonnet", "Sonnet (latest)"), ("haiku", "Haiku (latest)"), ("fable", "Fable (latest)")];

/// Claude records the resolved model ID for a launch alias (e.g. haiku → claude-haiku-5-5).
/// Never relax a concrete model version or apply the alias rule to another harness.
pub(crate) fn matches_launch(kind: &str, requested: &str, observed: &str) -> bool {
    let actual = crate::analytics::norm_model(observed);
    crate::analytics::norm_model(requested) == actual
        || (kind == "claude"
            && CLAUDE_MODELS.iter().any(|(id, _)| *id == requested)
            && actual
                .strip_prefix("claude-")
                .and_then(|id| id.split_once('-'))
                .is_some_and(|(family, version)| family == requested && version.starts_with(|c: char| c.is_ascii_digit())))
}

/// `omp models --json` → models with their thinking levels.
pub fn parse_omp_models(v: &Value) -> Vec<ModelOpt> {
    let list = if v.is_array() { v } else { &v["models"] };
    list.as_array()
        .into_iter()
        .flatten()
        .filter(|x| x["kind"].as_str().is_none_or(|k| k == "chat"))
        .filter_map(|x| {
            let id = x["selector"].as_str()?.to_string();
            let efforts = x["thinking"].as_array().map(|a| a.iter().filter_map(|e| e.as_str().map(String::from)).collect()).unwrap_or_default();
            Some(ModelOpt { label: x["name"].as_str().unwrap_or(&id).to_string(), id, efforts })
        })
        .collect()
}

/// `codex debug models` → listed models with their reasoning levels.
pub fn parse_codex_models(v: &Value) -> Vec<ModelOpt> {
    v["models"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|x| x["visibility"].as_str().is_none_or(|s| s == "list"))
        .filter_map(|x| {
            let id = x["slug"].as_str()?.to_string();
            let efforts = x["supported_reasoning_levels"]
                .as_array()
                .map(|a| a.iter().filter_map(|e| e["effort"].as_str().map(String::from)).collect())
                .unwrap_or_default();
            Some(ModelOpt { label: x["display_name"].as_str().unwrap_or(&id).to_string(), id, efforts })
        })
        .collect()
}

/// `agy models` (`<id>\t<label>` lines, the level as an id suffix `-low|-medium|-high`) →
/// one entry per base model with its levels, in the listed order.
pub fn parse_agy_models(text: &str) -> Vec<ModelOpt> {
    let mut out: Vec<ModelOpt> = vec![];
    for line in text.lines() {
        let Some((id, label)) = line.split_once('\t') else { continue };
        let id = id.trim();
        if id.is_empty() || id.contains(' ') {
            continue;
        }
        let (base, level) = match id.rsplit_once('-') {
            Some((b, l)) if matches!(l, "low" | "medium" | "high" | "minimal" | "xhigh") => (b, Some(l)),
            _ => (id, None),
        };
        // "Gemini 4 Argon (Medium)" → "Gemini 4 Argon"
        let label = label.trim();
        let label = label.rsplit_once(" (").filter(|_| level.is_some()).map(|x| x.0).unwrap_or(label);
        match out.iter_mut().find(|m| m.id == base) {
            Some(m) => m.efforts.extend(level.map(String::from)),
            None => out.push(ModelOpt { id: base.to_string(), label: label.to_string(), efforts: level.map(String::from).into_iter().collect() }),
        }
    }
    out
}

/// Claude Code: its aliases, then full model ids seen in its sessions (analytics store).
fn claude_models() -> Vec<ModelOpt> {
    let efforts: Vec<String> = CLAUDE_EFFORTS.iter().map(|s| s.to_string()).collect();
    let mut v: Vec<ModelOpt> = CLAUDE_MODELS.iter().map(|(id, l)| ModelOpt { id: id.to_string(), label: l.to_string(), efforts: efforts.clone() }).collect();
    if let Ok(db) = crate::analytics::open_read() {
        if let Ok(mut st) = db.conn.prepare("SELECT model_raw FROM agent_turns WHERE agent_type = 'claude' AND model_raw LIKE 'claude-%' GROUP BY model_raw ORDER BY MAX(start_ts) DESC LIMIT 20") {
            for id in st.query_map([], |r| r.get::<_, String>(0)).into_iter().flatten().flatten() {
                if !v.iter().any(|m| m.id == id) {
                    v.push(ModelOpt { label: id.clone(), id, efforts: efforts.clone() });
                }
            }
        }
    }
    v
}

/// The harness's model list, kept 10 minutes (it runs the harness binary). Shared by the model
/// switch and the new-session dialog.
pub fn models_of(kind: &str) -> Vec<ModelOpt> {
    // a plan change (Antigravity Ultra models) changes the list with the same binary
    models_within(kind, 600_000)
}

/// The list as the harness gives it now (at most 5 s old): a provider signed in since the last
/// read, or missing from it, is in this one. The dialogs ask for it while showing the kept list.
pub fn models_fresh(kind: &str) -> Vec<ModelOpt> {
    models_within(kind, 5_000)
}

fn models_within(kind: &str, max_age_ms: i64) -> Vec<ModelOpt> {
    // kept until the harness binary changes (an update drops or adds models)
    static CACHE: LazyLock<Mutex<std::collections::HashMap<String, (i64, i64, Vec<ModelOpt>)>>> = LazyLock::new(Default::default);
    let bin = match kind {
        "antigravity" => "agy",
        k => k,
    };
    let bin_mt = crate::launch::find_bin(bin).and_then(|b| std::fs::canonicalize(b).ok()).map(|b| crate::util::mtime_ms(&b)).unwrap_or(0);
    if let Some((at, mt, v)) = CACHE.plock().get(kind) {
        if now_ms() - at < max_age_ms && *mt == bin_mt && !v.is_empty() {
            return v.clone();
        }
    }
    let run = |bin: &str, args: &[&str]| -> Option<Value> {
        let b = crate::launch::find_bin(bin)?;
        let o = crate::platform::timeout(20).arg(b).args(args).output().ok()?;
        serde_json::from_slice(&o.stdout).ok()
    };
    let v = match kind {
        "omp" => run("omp", &["models", "--json"]).map(|v| parse_omp_models(&v)).unwrap_or_default(),
        "codex" => run("codex", &["debug", "models"]).map(|v| parse_codex_models(&v)).unwrap_or_default(),
        "claude" => claude_models(),
        "antigravity" => crate::launch::find_bin("agy")
            .and_then(|b| crate::platform::timeout(20).arg(b).arg("models").output().ok())
            .map(|o| parse_agy_models(&String::from_utf8_lossy(&o.stdout)))
            .unwrap_or_default(),
        _ => vec![],
    };
    if !v.is_empty() {
        CACHE.plock().insert(kind.to_string(), (now_ms(), bin_mt, v.clone()));
    }
    v
}

fn caps(kind: &str) -> (bool, bool, bool, &'static str) {
    match kind {
        "omp" => (true, true, false, "Alt+P (session-only model switch) and /effort, this session only."),
        "claude" => (true, true, true, "/model and /effort; Claude Code also saves the choice as the default for new sessions."),
        "codex" => (true, true, false, "/model <model> --reasoning=<effort>, this session only."),
        _ => (false, false, false, "This harness has no command to change the model or effort of a running session; change it in the terminal."),
    }
}

/// Harnesses that run `/fast`, `/effort` and the model command at once while a turn runs, without
/// interrupting it (tested: omp 19.8, Claude Code 2.1.358).
pub fn mid_turn(kind: &str) -> bool {
    matches!(kind, "omp" | "claude")
}

/// `text` is a fast-mode command `kind` runs during a turn: it is no message, so it steers nothing.
pub fn mid_turn_command(kind: &str, text: &str) -> bool {
    mid_turn(kind) && matches!(text.trim(), "/fast on" | "/fast off")
}

/// `GET /api/agents/{name}/models`.
pub fn view(a: &Agent) -> Value {
    let (can_model, can_effort, persists, how) = caps(&a.agent_type);
    let u = crate::usage::view(a);
    let list = models_of(&a.agent_type);
    let models: Vec<Value> = list.iter().map(|m| json!({"id": m.id, "label": m.label, "efforts": m.efforts})).collect();
    // efforts of the current model (Claude aliases and unknown models: every level the harness has)
    let cur = u["model"].as_str().unwrap_or("");
    let efforts: Vec<String> = if !can_effort {
        vec![]
    } else {
        list.iter().find(|m| m.id == cur || cur.ends_with(&format!("/{}", m.id)) || cur.contains(&m.id)).map(|m| m.efforts.clone()).unwrap_or_else(|| {
            let mut all: Vec<String> = list.iter().flat_map(|m| m.efforts.clone()).collect();
            all.dedup();
            let mut seen = std::collections::HashSet::new();
            all.retain(|e| seen.insert(e.clone()));
            all
        })
    };
    json!({
        "harness": a.agent_type,
        "current": {"model": u["model"], "effort": u["thinking"]},
        "models": models, "efforts": efforts, "canSetModel": can_model, "canSetEffort": can_effort,
        "persistsDefault": persists, "how": how, "whileWorking": mid_turn(&a.agent_type),
    })
}

/// The keystrokes (one command line) for a change, after validating against the model list.
pub fn command(kind: &str, current_model: Option<&str>, model: Option<&str>, effort: Option<&str>, models: &[ModelOpt]) -> Result<Vec<String>, (u16, String)> {
    let (can_model, can_effort, _, how) = caps(kind);
    let bad = |m: String| Err((400, m));
    if model.is_none() && effort.is_none() {
        return bad("model or effort required".into());
    }
    if model.is_some() && !can_model {
        return Err((409, how.to_string()));
    }
    if effort.is_some() && !can_effort {
        return Err((409, how.to_string()));
    }
    let find = |id: &str| models.iter().find(|m| m.id == id);
    if let Some(m) = model {
        if find(m).is_none() {
            return bad(format!("unknown model {m}"));
        }
    }
    if let Some(e) = effort {
        // the effort must be one the (new or current) model offers; Claude aliases list them all
        let of = model.or(current_model).and_then(|m| find(m).or_else(|| models.iter().find(|x| m.ends_with(&x.id))));
        let ok = match of {
            Some(m) => m.efforts.iter().any(|x| x == e),
            None => models.iter().any(|m| m.efforts.iter().any(|x| x == e)),
        };
        if !ok {
            return bad(format!("effort {e} is not offered for this model"));
        }
    }
    Ok(match kind {
        // the model goes through the Alt+P picker (see `omp_switch`); only effort is a command
        "omp" => effort.map(|e| vec![format!("/effort {e}")]).unwrap_or_default(),
        "claude" => {
            let mut v = vec![];
            if let Some(m) = model {
                v.push(format!("/model {m}"));
            }
            if let Some(e) = effort {
                v.push(format!("/effort {e}"));
            }
            v
        }
        "codex" => {
            let m = model.or(current_model).ok_or((409, "current model unknown; choose a model too".to_string()))?;
            vec![match effort {
                Some(e) => format!("/model {m} --reasoning={e}"),
                None => format!("/model {m}"),
            }]
        }
        _ => return Err((409, how.to_string())),
    })
}

/// Lines of a session file added after byte `from`.
fn new_lines(path: &std::path::Path, from: u64) -> String {
    use std::io::{Read, Seek, SeekFrom};
    let mut s = String::new();
    if let Ok(mut f) = std::fs::File::open(path) {
        if f.seek(SeekFrom::Start(from)).is_ok() {
            let _ = f.read_to_string(&mut s);
        }
    }
    s
}

/// Did the harness confirm the change? omp: a `thinking_level_change` to the level; Claude
/// Code: its "Set model to …" / "Set effort level to <level>" command output, in the session or
/// (during a turn) only on screen, so `screen` must hold new lines only; Codex: "Model changed to
/// <model> <effort>" on screen.
pub fn confirmed(kind: &str, has_file: bool, appended: &str, screen: &str, model: Option<&str>, effort: Option<&str>) -> bool {
    match kind {
        // a session not written yet (no message so far) has no record: omp's own reply line
        "omp" => effort.is_some_and(|e| {
            appended.lines().filter_map(|l| serde_json::from_str::<Value>(l).ok()).any(|v| v["type"] == "thinking_level_change" && v["thinkingLevel"] == e)
                || (!has_file && screen.lines().any(|l| l.trim() == format!("Thinking set to {e}.")))
        }),
        "claude" => {
            let said = |s: &str| appended.contains(s) || screen.contains(s);
            model.is_none_or(|_| said("Set model to")) && effort.is_none_or(|e| said(&format!("Set effort level to {e}")))
        }
        "codex" => screen
            .lines()
            .any(|l| l.contains("Model changed to") && model.is_none_or(|m| l.contains(m)) && effort.is_none_or(|e| l.split_whitespace().any(|w| w == e))),
        _ => false,
    }
}

/// Claude Code asks before leaving a cached conversation's model ("Switch model?", first option
/// "Yes, switch to …"). Only with that option highlighted does Enter mean yes.
fn claude_switch_prompt(screen: &str) -> bool {
    screen.contains("Switch model?") && screen.lines().any(|l| l.trim_start().starts_with("❯ 1. Yes, switch to"))
}

/// The row omp's picker highlights (marked with U+F054), trimmed.
fn picker_highlight(screen: &str) -> Option<String> {
    let start = screen.find("Switch Model")?;
    screen[start..]
        .lines()
        .skip_while(|l| !l.contains('\u{f002}')) // the search line
        .skip(1)
        .find(|l| l.contains('\u{f054}'))
        // the id is the first word; wide panes add context size and price columns
        .and_then(|l| l.split('\u{f054}').nth(1)?.split_whitespace().next().map(String::from))
}

/// Did omp switch to `id`? A `model_change` record to it, or (session not written yet) the
/// status line naming it (`Claude Sonnet 4.5` shows as `Sonnet 4.5`).
pub fn omp_model_confirmed(has_file: bool, appended: &str, screen: &str, id: &str, label: &str) -> bool {
    if appended.lines().filter_map(|l| serde_json::from_str::<Value>(l).ok()).any(|v| v["type"] == "model_change" && v["model"] == id) {
        return true;
    }
    if has_file || screen.contains("Switch Model") {
        return false;
    }
    let status = screen.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("");
    let short = label.strip_prefix("Claude ").unwrap_or(label);
    !label.is_empty() && (status.contains(&format!(" {label} ")) || status.contains(&format!(" {short} ")))
}

/// The running omp has `/switch <model>` (session-only switch by id): its own executable, also
/// when replaced on disk since (`/proc/<pid>/exe`), defines the command.
fn omp_has_switch(pid: u32) -> bool {
    let Ok(b) = std::fs::read(format!("/proc/{pid}/exe")) else { return false };
    let has = |s: &[u8]| b.windows(s.len()).any(|w| w == s);
    has(b"name: \"switch\",") && has(b"Session-only model: ")
}

/// omp: `/switch <provider/id>`, confirmed by the session's `model_change` record or the status
/// line. Err when nothing changed (the caller then tries the picker).
fn omp_switch_command(h: &str, path: Option<&std::path::Path>, id: &str, label: &str) -> Result<(), (u16, String)> {
    let start = path.and_then(|p| std::fs::metadata(p).ok()).map(|m| m.len()).unwrap_or(0);
    crate::term::send_line(h, &format!("/switch {id}")).map_err(|e| (502, e))?;
    for _ in 0..15 {
        std::thread::sleep(Duration::from_millis(400));
        let appended = path.map(|p| new_lines(p, start)).unwrap_or_default();
        let screen = crate::term::screen(h).map(|v| v.join("\n")).unwrap_or_default();
        if omp_model_confirmed(path.is_some_and(|p| p.exists()), &appended, &screen, id, label) {
            return Ok(());
        }
        if screen.contains(&format!("Unknown model: {id}")) {
            return Err((404, format!("omp does not know the model {id}")));
        }
    }
    crate::term::snapshot(h, "omp-switch-unconfirmed");
    Err((502, format!("sent /switch {id} but no model change was confirmed")))
}

/// omp: open the session-only picker (Alt+P), type the id, check the highlighted row is
/// exactly it, Enter, confirm. Anything unexpected closes the picker and fails.
fn omp_switch(h: &str, path: Option<&std::path::Path>, id: &str, label: &str) -> Result<(), (u16, String)> {
    let screen = || crate::term::screen(h).map(|v| v.join("\n")).unwrap_or_default();
    let fail = |why: String| {
        // Esc clears the search first, then closes the picker
        for _ in 0..3 {
            if !screen().contains("Switch Model") {
                break;
            }
            let _ = crate::term::send_keys(h, &["Escape"]);
            std::thread::sleep(Duration::from_millis(300));
        }
        crate::term::snapshot(h, "omp-model-picker");
        Err((502, why))
    };
    let start = path.and_then(|p| std::fs::metadata(p).ok()).map(|m| m.len()).unwrap_or(0);
    // wait for the picker (up to 2 s); a key lost while omp redraws gets one more try
    let opened = |tries: u32| {
        for _ in 0..tries {
            std::thread::sleep(Duration::from_millis(200));
            if screen().contains("Session-only switch") {
                return true;
            }
        }
        false
    };
    crate::term::send_keys(h, &["M-p"]).map_err(|e| (502, e))?;
    if !opened(10) {
        let _ = crate::term::send_keys(h, &["Escape"]);
        std::thread::sleep(Duration::from_millis(300));
        crate::term::send_keys(h, &["M-p"]).map_err(|e| (502, e))?;
        if !opened(10) {
            return fail("omp's model picker did not open (Alt+P); nothing changed".into());
        }
    }
    crate::term::send_text(h, id).map_err(|e| (502, e))?;
    // the search filters as it goes: wait until the highlighted row settles on the id
    let mut sel = None;
    for _ in 0..10 {
        std::thread::sleep(Duration::from_millis(200));
        sel = picker_highlight(&screen());
        if sel.as_deref() == Some(id) {
            break;
        }
    }
    if sel.as_deref() != Some(id) {
        // keep the picker on the snapshot (closing first hid why)
        crate::term::snapshot(h, "omp-model-picker-open");
        return fail(match sel {
            Some(s) => format!("omp's picker highlighted {s}, not {id}; nothing changed"),
            None => format!("omp's picker shows no row for {id}; nothing changed"),
        });
    }
    crate::term::send_keys(h, &["Enter"]).map_err(|e| (502, e))?;
    for _ in 0..12 {
        std::thread::sleep(Duration::from_millis(400));
        let appended = path.map(|p| new_lines(p, start)).unwrap_or_default();
        if omp_model_confirmed(path.is_some_and(|p| p.exists()), &appended, &screen(), id, label) {
            return Ok(());
        }
    }
    crate::term::snapshot(h, "omp-model-unconfirmed");
    Err((502, format!("selected {id} in omp's picker but no model change was confirmed; check the terminal")))
}

/// `POST /api/agents/{name}/model {model?, effort?}`: type the command line(s) and confirm.
pub fn apply(a: &Agent, model: Option<&str>, effort: Option<&str>) -> Result<Value, (u16, String)> {
    let working = a.state == "working";
    if a.state == "asking" || (working && !mid_turn(&a.agent_type)) {
        return Err((409, format!("{} is {}; change the model when it is waiting", a.name, a.state)));
    }
    let h = a.handle.clone().ok_or((409, "agent has no terminal".to_string()))?;
    // the input box read now, not the last poll's draft (it may show a command sent since): typed
    // commands would join unsent text
    let read_box = || {
        crate::term::input_screen(&h)
            .map(|t| ("screen".to_string(), t))
            .or_else(|_| crate::term::tail(&h))
            .ok()
            .and_then(|(src, tail)| crate::threads::composer_text(&a.agent_type, &src, &tail))
    };
    let mut live = read_box();
    // a command sent just before (`/fast on`) leaves the box a moment later
    for _ in 0..4 {
        if live == Some(None) {
            break;
        }
        std::thread::sleep(Duration::from_millis(250));
        live = read_box();
    }
    match live {
        Some(None) => {}
        Some(Some(_)) => return Err((409, "the input box holds unsent text; send or clear it first".into())),
        None => return Err((409, "the input box could not be read; use the terminal".into())),
    }
    let cur = crate::usage::view(a);
    let lines = command(&a.agent_type, cur["model"].as_str(), model, effort, &models_of(&a.agent_type))?;
    let path = a.session_path.clone();
    let lk = crate::term::send_lock(&h);
    let _g = lk.plock();
    let mut how = "Alt+P";
    if let (Some(m), "omp") = (model, a.agent_type.as_str()) {
        let label = models_of("omp").into_iter().find(|x| x.id == m).map(|x| x.label).unwrap_or_default();
        // `/switch <id>` when this omp has it (exact, no picker); else the Alt+P picker
        let pid = crate::session::scan_procs().remove(&h).and_then(|v| v.into_iter().find(|p| p.kind == "omp")).map(|p| p.pid);
        how = match pid.filter(|p| omp_has_switch(*p)) {
            // the picker path sends Esc when it fails to open, which would interrupt a running turn
            None if working => return Err((409, format!("{} is working and its omp has no /switch; change the model when it is waiting", a.name))),
            Some(_) => match omp_switch_command(&h, path.as_deref(), m, &label) {
                Ok(()) => "/switch",
                Err((404, e)) => return Err((404, e)),
                Err(e) if working => return Err(e),
                Err(_) => omp_switch(&h, path.as_deref(), m, &label).map(|_| "Alt+P")?,
            },
            None => omp_switch(&h, path.as_deref(), m, &label).map(|_| "Alt+P")?,
        };
        if lines.is_empty() {
            return Ok(json!({"ok": true, "name": a.name, "model": model, "effort": effort, "sent": [how]}));
        }
    }
    let start = path.as_deref().and_then(|p| std::fs::metadata(p).ok()).map(|m| m.len()).unwrap_or(0);
    let claude = a.agent_type == "claude";
    let before = if claude { crate::term::screen(&h).unwrap_or_default() } else { vec![] };
    // Claude Code shows each reply in one line the next command replaces: collect them
    let mut seen = String::new();
    let read = |seen: &mut String| {
        let now = crate::term::screen(&h).unwrap_or_default();
        if !claude {
            return now.join("\n");
        }
        for l in now.iter().filter(|l| !before.contains(l)) {
            seen.push_str(l);
            seen.push('\n');
        }
        seen.clone()
    };
    for l in &lines {
        crate::term::send_line(&h, l).map_err(|e| (502, e))?;
        std::thread::sleep(Duration::from_millis(600));
        if claude && l.starts_with("/model ") {
            for _ in 0..5 {
                let now = crate::term::screen(&h).unwrap_or_default().join("\n");
                if claude_switch_prompt(&now) {
                    crate::term::send_keys(&h, &["Enter"]).map_err(|e| (502, e))?;
                    std::thread::sleep(Duration::from_millis(600));
                    break;
                }
                if now.contains("Set model to") {
                    break;
                }
                std::thread::sleep(Duration::from_millis(300));
            }
        }
        read(&mut seen);
    }
    for _ in 0..16 {
        std::thread::sleep(Duration::from_millis(500));
        let appended = path.as_deref().map(|p| new_lines(p, start)).unwrap_or_default();
        let screen = read(&mut seen);
        if confirmed(&a.agent_type, path.is_some(), &appended, &screen, model, effort) {
            let mut sent: Vec<String> = if model.is_some() && a.agent_type == "omp" { vec![how.into()] } else { vec![] };
            sent.extend(lines.iter().cloned());
            return Ok(json!({"ok": true, "name": a.name, "model": model, "effort": effort, "sent": sent}));
        }
    }
    crate::term::snapshot(&h, "model-change-unconfirmed");
    Err((502, format!("sent {lines:?} but {} did not confirm the change; check the terminal", a.agent_type)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mid_turn_changes_are_limited_to_known_harnesses_and_commands() {
        assert!(mid_turn_command("omp", "/fast on") && mid_turn_command("claude", " /fast off\n"));
        assert!(!mid_turn_command("codex", "/fast on") && !mid_turn_command("omp", "/fast on and fix the bug") && !mid_turn_command("omp", "go on"));
        // Claude Code 2.1.358 during a turn: the reply is on screen only
        assert!(confirmed("claude", true, "", "   Set model to Opus 5.6 and saved as your default for new sessions", Some("opus"), None));
        assert!(!confirmed("claude", true, "", "Set effort level to medium (saved", None, Some("high")));
        assert!(claude_switch_prompt("  Switch model?\n  ❯ 1. Yes, switch to Opus 5.6\n    2. No, go back"));
        assert!(!claude_switch_prompt("  Switch model?\n    1. Yes, switch to Opus 5.6\n  ❯ 2. No, go back"));
    }

    fn opts() -> Vec<ModelOpt> {
        vec![
            ModelOpt { id: "gpt-6-luna".into(), label: "Luna".into(), efforts: vec!["low".into(), "high".into()] },
            ModelOpt { id: "gpt-6-sol".into(), label: "Sol".into(), efforts: vec!["medium".into(), "xhigh".into()] },
        ]
    }

    #[test]
    fn commands_per_harness() {
        assert_eq!(command("codex", Some("gpt-6-sol"), Some("gpt-6-luna"), Some("high"), &opts()).unwrap(), vec!["/model gpt-6-luna --reasoning=high"]);
        assert_eq!(command("codex", Some("gpt-6-sol"), None, Some("xhigh"), &opts()).unwrap(), vec!["/model gpt-6-sol --reasoning=xhigh"]);
        assert_eq!(command("codex", Some("gpt-6-sol"), None, Some("low"), &opts()).unwrap_err().0, 400, "luna's effort on sol");
        assert_eq!(command("codex", None, Some("gpt-7"), None, &opts()).unwrap_err().0, 400, "unknown model");
        let omp = vec![ModelOpt { id: "anthropic/claude-haiku-4-5".into(), label: "H".into(), efforts: vec!["low".into(), "medium".into()] }];
        assert_eq!(command("omp", Some("anthropic/claude-haiku-4-5"), None, Some("low"), &omp).unwrap(), vec!["/effort low"]);
        assert!(command("omp", None, Some("anthropic/claude-haiku-4-5"), None, &omp).unwrap().is_empty(), "omp model: the Alt+P picker, no command line");
        assert_eq!(command("antigravity", None, None, Some("low"), &[]).unwrap_err().0, 409);
        let cl = models_of("claude");
        assert_eq!(command("claude", Some("claude-opus-5-5"), Some("sonnet"), Some("high"), &cl).unwrap(), vec!["/model sonnet", "/effort high"]);
        // no shell or key injection through the ids: only listed values pass
        assert_eq!(command("claude", None, Some("opus\n/exit"), None, &cl).unwrap_err().0, 400);
    }

    #[test]
    fn confirmations_come_from_the_harness() {
        let rec = r#"{"type":"thinking_level_change","thinkingLevel":"low","configured":"low"}"#;
        assert!(confirmed("omp", true, rec, "", None, Some("low")));
        assert!(!confirmed("omp", true, rec, "", None, Some("high")));
        assert!(!confirmed("omp", true, "", "Thinking set to low.", None, Some("low")), "with a session file, the record decides");
        assert!(confirmed("omp", false, "", " Thinking set to low.", None, Some("low")), "no file yet: the reply line");
        let cl = "<local-command-stdout>Set model to `Haiku 5.5` and saved as your default</local-command-stdout>\n<local-command-stdout>Set effort level to low (saved as your default for new sessions)";
        assert!(confirmed("claude", true, cl, "", Some("haiku"), Some("low")));
        assert!(!confirmed("claude", true, cl, "", Some("haiku"), Some("high")));
        let sc = "• Model changed to gpt-6-luna high for this session only";
        assert!(confirmed("codex", false, "", sc, Some("gpt-6-luna"), Some("high")));
        assert!(!confirmed("codex", false, "", sc, Some("gpt-6-sol"), None));
    }

    #[test]
    fn omp_picker_highlight_and_confirmation() {
        let screen = "╭─ Switch Model ─\n│  Session-only switch — role models stay unchanged\n│  \u{f002} > anthropic/claude-sonnet-4-5\n│\n│ \u{f054} anthropic/claude-sonnet-4-5          200k \u{e70f}  $3/15\n│   anthropic/claude-sonnet-4-5-20250929\n│ ↑/↓ models · \u{f0311} use for this session";
        assert_eq!(picker_highlight(screen).as_deref(), Some("anthropic/claude-sonnet-4-5"));
        assert_eq!(picker_highlight("no picker"), None);
        let rec = r#"{"type":"model_change","model":"openai-codex/gpt-6-luna"}"#;
        assert!(omp_model_confirmed(true, rec, "", "openai-codex/gpt-6-luna", "GPT-6 Luna"));
        assert!(!omp_model_confirmed(true, "", " · Sonnet 4.5 · ", "anthropic/claude-sonnet-4-5", "Claude Sonnet 4.5"), "a written session needs the record");
        assert!(omp_model_confirmed(false, "", "x\n ⟦⟧ · Sonnet 4.5 · ~/w · 17%", "anthropic/claude-sonnet-4-5", "Claude Sonnet 4.5"));
        assert!(!omp_model_confirmed(false, "", "x\n · Haiku 4.5 · ", "anthropic/claude-sonnet-4-5", "Claude Sonnet 4.5"));
    }

    #[test]
    fn model_lists_parse() {
        let o = parse_omp_models(
            &serde_json::json!([{"selector":"anthropic/claude-fable-5","name":"Claude Fable 5","kind":"chat","thinking":["low","high"]},{"selector":"x/embed","kind":"embedding"}]),
        );
        assert_eq!(o, vec![ModelOpt { id: "anthropic/claude-fable-5".into(), label: "Claude Fable 5".into(), efforts: vec!["low".into(), "high".into()] }]);
        let c = parse_codex_models(
            &serde_json::json!({"models":[{"slug":"gpt-6.1-sol","display_name":"GPT-6.1-Sol","visibility":"list","supported_reasoning_levels":[{"effort":"low"},{"effort":"max"}]},{"slug":"hidden","visibility":"hide"}]}),
        );
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].efforts, vec!["low", "max"]);
        let a = parse_agy_models("Fetching available models...\ngemini-4-argon-medium\tGemini 4 Argon (Medium)\ngemini-4-argon-high\tGemini 4 Argon (High)\ngpt-oss-120b-medium\tGPT-OSS 120B (Medium)\nplain-model\tPlain\n");
        assert_eq!(a.len(), 3);
        assert_eq!(
            (a[0].id.as_str(), a[0].label.as_str(), a[0].efforts.clone()),
            ("gemini-4-argon", "Gemini 4 Argon", vec!["medium".to_string(), "high".to_string()])
        );
        assert_eq!((a[2].id.as_str(), a[2].efforts.len()), ("plain-model", 0));
    }
}
