//! Recent activity of local agents, read on demand from their session files: the last task the
//! user gave, recent tool calls with the outcome the harness recorded, the files each agent
//! confirmed writing, and files two agents both wrote (inferred overlaps).
//!
//! READ-ONLY and incremental: a session file is read from where the previous call stopped (a
//! file seen for the first time from its last [`TAIL_BYTES`]), and only the last [`MAX_CALLS`]
//! tool calls per file are kept, so a poll costs the bytes appended since the last one.
//!
//! Trust rules:
//! - only agents with an exact (trusted) session mapping in a visible project take part; remote
//!   agents never enter the local snapshot;
//! - a write counts only when an edit/write tool (omp `edit`/`write`, Claude Code `Edit`/`Write`/
//!   `MultiEdit`/`NotebookEdit`, codex `apply_patch`) has a recorded successful result; failed,
//!   rejected or unanswered edits and shell commands that may write (`sed -i`, `>`) are tools,
//!   never writes;
//! - a test outcome is `passed`/`failed` only from the runner's summary line in the output or an
//!   exit status that belongs to the runner (no `|` without pipefail, `||` or `;` after it);
//!   otherwise `unknown`;
//! - paths are resolved against the agent's own working directory and canonicalized: `src/a.rs`
//!   in two worktrees is two files, a relative and an absolute spelling of one file is one file.
use crate::collect::{Agent, Snapshot};
use crate::transcript::{summary, text_parts, tool_ref, ts_of};
use crate::util::{truncate, JsonlPos, LockExt, Res};
use regex::Regex;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::io::{BufRead, Seek};
use std::path::{Component, Path, PathBuf};
use std::sync::{LazyLock, Mutex};

/// A session file seen for the first time is read from this many bytes before its end.
const TAIL_BYTES: u64 = 4 << 20;
/// Tool calls kept per session file.
const MAX_CALLS: usize = 300;
const SHOW_TOOLS: usize = 30;
const SHOW_WRITES: usize = 100;
const SHOW_ARTIFACTS: usize = 30;
/// Only writes this recent count towards an overlap.
const OVERLAP_WINDOW_MS: i64 = 24 * 3_600_000;
/// Output bytes (from the end) searched for a test runner's summary.
const OUTPUT_TAIL: usize = 8192;

const WRITE_TOOLS: &[&str] = &["edit", "write", "multiedit", "notebookedit", "apply_patch"];
const READ_TOOLS: &[&str] = &["read", "grep", "glob", "ls", "find", "ast_grep", "notebookread", "view", "read_file", "list_dir"];
const SHELL_TOOLS: &[&str] = &["bash", "shell", "exec_command", "local_shell", "shell_command"];
/// Folder names whose files are deliverables rather than sources.
const ARTIFACT_DIRS: &[&str] = &["outputs", "output", "results", "reports", "report", "plots", "figures", "artifacts"];

#[derive(Clone, Debug)]
struct Call {
    id: String,
    name: String,
    summary: String,
    /// write | read | test | shell | other
    kind: &'static str,
    /// path-like arguments, as written in the call
    paths: Vec<String>,
    /// files an edit/write tool targets, as written (or as the harness resolved them)
    targets: Vec<String>,
    /// working directory the call names for its relative paths (codex `workdir`)
    cwd: Option<String>,
    /// test run: whether the exit status is the runner's own
    exit_is_runner: bool,
    ts: i64,
    /// pending | ok | error | unknown; tests: pending | passed | failed | unknown
    status: &'static str,
    done_at: Option<i64>,
}

#[derive(Default)]
struct Acts {
    calls: VecDeque<Call>,
    /// the last task the user gave: (text, ts)
    task: Option<(String, i64)>,
}

#[derive(Default)]
struct FileAct {
    pos: JsonlPos,
    acts: Acts,
}

static FILES: LazyLock<Mutex<HashMap<PathBuf, FileAct>>> = LazyLock::new(Default::default);

static EXIT_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"(?:Exit code:|Process exited with code|"exit_code"\s*:)\s*(-?\d+)"#).unwrap());
static BACKGROUND_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)running in (?:the )?background|background job|returned a job id|proc://").unwrap());
static TEST_FAIL_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?m)test result: FAILED|^FAILED\b|\b[1-9]\d* failed\b|^FAIL\b|^--- FAIL|Tests?:\s+[1-9]\d* failed|error: test failed").unwrap()
});
static TEST_PASS_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)test result: ok\.|\b[1-9]\d* passed\b|^ok\s+\S+|Tests?:\s+[1-9]\d* passed|^OK\b|^PASS\b").unwrap());

/// The agent takes part: trusted session mapping, visible project, a session format with tool
/// results.
fn eligible(a: &Agent) -> bool {
    a.mapping_exact && !a.hidden && a.session_path.is_some() && matches!(a.agent_type.as_str(), "omp" | "claude" | "codex")
}

/// `{agents: [{name, handle, identity, project, state, task, tools, writes, artifacts}],
/// conflicts: [{path, agents, lastAt}]}` for every eligible agent, or only `agent` (name or
/// handle) and the overlaps it is part of.
pub fn view(snap: &Snapshot, agent: Option<&str>) -> Res<Value> {
    let want = match agent {
        Some(key) => {
            let a = crate::collect::find(&snap.agents, key).ok_or_else(|| format!("no agent {key}"))?;
            if a.hidden {
                return Err(format!("{}: its project is hidden", a.name));
            }
            if !eligible(a) {
                return Err(format!("{}: no trusted session record to read activity from", a.name));
            }
            Some(a.identity.clone())
        }
        None => None,
    };
    let agents: Vec<&Agent> = snap.agents.iter().filter(|a| eligible(a)).collect();
    let mut files = FILES.plock();
    let live: HashSet<&Path> = agents.iter().filter_map(|a| a.session_path.as_deref()).collect();
    files.retain(|p, _| live.contains(p.as_path()));
    let mut canon: HashMap<PathBuf, PathBuf> = HashMap::new();
    let mut out = vec![];
    // canonical path → [(agent name, identity, ts)]
    let mut writers: BTreeMap<PathBuf, Vec<(String, String, i64)>> = BTreeMap::new();
    for a in agents {
        let path = a.session_path.as_deref().expect("eligible agents have a session");
        let fa = files.entry(path.to_path_buf()).or_default();
        refresh(fa, &a.agent_type, path);
        let base = a.cwd.clone().unwrap_or_else(|| PathBuf::from(&a.worktree_path));
        let writes = confirmed_writes(&fa.acts, &base, &mut canon);
        for (p, ts) in writes.iter().filter(|(_, ts)| *ts >= snap.at - OVERLAP_WINDOW_MS) {
            writers.entry(p.clone()).or_default().push((a.name.clone(), a.identity.clone(), *ts));
        }
        if want.as_ref().is_some_and(|w| *w != a.identity) {
            continue;
        }
        let root = canonical(Path::new(&a.worktree_path), &mut canon);
        let artifacts: Vec<String> = writes
            .iter()
            .filter(|(p, _)| {
                !p.starts_with(&root) || p.strip_prefix(&root).is_ok_and(|r| r.components().any(|c| ARTIFACT_DIRS.iter().any(|d| c.as_os_str() == *d)))
            })
            .take(SHOW_ARTIFACTS)
            .map(|(p, _)| p.to_string_lossy().into_owned())
            .collect();
        let tools: Vec<Value> = fa
            .acts
            .calls
            .iter()
            .rev()
            .take(SHOW_TOOLS)
            .map(|c| {
                let cbase = c.cwd.as_deref().map(|d| lexical(&base, d)).unwrap_or_else(|| base.clone());
                let shown = if c.kind == "write" { &c.targets } else { &c.paths };
                let paths: Vec<String> = shown.iter().map(|p| lexical(&cbase, p).to_string_lossy().into_owned()).collect();
                json!({"name": c.name, "summary": c.summary, "ts": c.ts, "paths": paths, "status": c.status, "kind": c.kind})
            })
            .collect();
        out.push(json!({
            "name": a.name, "handle": a.handle, "identity": a.identity, "project": a.project, "state": a.state,
            "task": fa.acts.task.as_ref().map(|(text, ts)| json!({"text": text, "ts": ts})),
            "tools": tools,
            "writes": writes.iter().take(SHOW_WRITES).map(|(p, ts)| json!({"path": p.to_string_lossy(), "ts": ts})).collect::<Vec<_>>(),
            "artifacts": artifacts,
        }));
    }
    let mut conflicts: Vec<(i64, Value)> = writers
        .into_iter()
        .filter(|(_, w)| w.iter().map(|x| &x.1).collect::<HashSet<_>>().len() > 1)
        .filter(|(_, w)| want.as_ref().is_none_or(|id| w.iter().any(|x| x.1 == *id)))
        .map(|(p, w)| {
            let last = w.iter().map(|x| x.2).max().unwrap_or(0);
            let names: Vec<&String> = w.iter().map(|x| &x.0).collect();
            (last, json!({"path": p.to_string_lossy(), "agents": names, "lastAt": last}))
        })
        .collect();
    conflicts.sort_by_key(|c| std::cmp::Reverse(c.0));
    Ok(json!({"agents": out, "conflicts": conflicts.into_iter().map(|c| c.1).collect::<Vec<_>>()}))
}

/// Read what was appended to the session file since the last call.
fn refresh(fa: &mut FileAct, kind: &str, path: &Path) {
    if fa.pos.moved(path) {
        *fa = FileAct::default();
    }
    if fa.pos.offset == 0 {
        fa.pos.offset = tail_start(path);
    }
    let FileAct { pos, acts } = fa;
    pos.read(path, |_, line| {
        if let Ok(r) = serde_json::from_slice::<Value>(line) {
            ingest(kind, &r, acts);
        }
    });
}

/// Where a first read starts: 0, or the first line boundary in the last [`TAIL_BYTES`].
fn tail_start(path: &Path) -> u64 {
    let len = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    if len <= TAIL_BYTES {
        return 0;
    }
    let start = len - TAIL_BYTES;
    let Ok(mut f) = std::fs::File::open(path) else { return 0 };
    if f.seek(std::io::SeekFrom::Start(start)).is_err() {
        return 0;
    }
    let mut partial = Vec::new();
    match std::io::BufReader::new(f).read_until(b'\n', &mut partial) {
        Ok(n) => start + n as u64,
        Err(_) => 0,
    }
}

fn ingest(kind: &str, r: &Value, acts: &mut Acts) {
    let ts = ts_of(&r["timestamp"]).unwrap_or(0);
    match kind {
        "omp" => {
            if let Some((text, _)) = crate::transcript::omp_user(r) {
                set_task(acts, &text, ts);
                return;
            }
            if r["type"] != "message" {
                return;
            }
            let m = &r["message"];
            match m["role"].as_str() {
                Some("assistant") => {
                    for c in m["content"].as_array().into_iter().flatten().filter(|c| c["type"] == "toolCall") {
                        push_call(acts, c["id"].as_str().unwrap_or(""), c["name"].as_str().unwrap_or("tool"), &c["arguments"], ts);
                    }
                }
                Some("toolResult") => {
                    let d = &m["details"];
                    let ok = match d["exitCode"].as_i64() {
                        Some(code) => code == 0 && m["isError"] != true,
                        None => m["isError"] != true,
                    };
                    let output = text_parts(&m["content"], &["text"]);
                    finish(acts, m["toolCallId"].as_str().unwrap_or(""), Some(ok), &output, d["resolvedPath"].as_str(), ts);
                }
                _ => {}
            }
        }
        "claude" => {
            let m = &r["message"];
            match r["type"].as_str() {
                Some("assistant") => {
                    for c in m["content"].as_array().into_iter().flatten().filter(|c| c["type"] == "tool_use") {
                        push_call(acts, c["id"].as_str().unwrap_or(""), c["name"].as_str().unwrap_or("tool"), &c["input"], ts);
                    }
                }
                Some("user") => {
                    for c in m["content"].as_array().into_iter().flatten().filter(|c| c["type"] == "tool_result") {
                        let output = text_parts(&c["content"], &["text"]);
                        finish(acts, c["tool_use_id"].as_str().unwrap_or(""), Some(c["is_error"] != true), &output, None, ts);
                    }
                    if r["isMeta"] == true {
                        return;
                    }
                    let text = text_parts(&m["content"], &["text"]);
                    let text = match crate::transcript::claude_command(&text) {
                        Some((typed, _)) => typed,
                        None if text.trim_start().starts_with('<') || text.trim_start().starts_with("[Request interrupted") => return,
                        None => text,
                    };
                    set_task(acts, &text, ts);
                }
                _ => {}
            }
        }
        "codex" => {
            if r["type"] != "response_item" {
                return;
            }
            let p = &r["payload"];
            let id = p["call_id"].as_str().unwrap_or("");
            match p["type"].as_str() {
                Some("message") if p["role"] == "user" => {
                    let text = text_parts(&p["content"], &["input_text", "text"]);
                    // injected context (`<environment_context>`, `# AGENTS.md instructions …`) is not the user's task
                    if !text.trim_start().starts_with('<') && !text.trim_start().starts_with("# AGENTS.md instructions") {
                        set_task(acts, &text, ts);
                    }
                }
                Some("function_call") => {
                    let args = serde_json::from_str::<Value>(p["arguments"].as_str().unwrap_or("")).unwrap_or(Value::Null);
                    push_call(acts, id, p["name"].as_str().unwrap_or("tool"), &args, ts);
                }
                Some("custom_tool_call") => push_call(acts, id, p["name"].as_str().unwrap_or("tool"), &p["input"], ts),
                Some("local_shell_call") => {
                    let a = &p["action"];
                    push_call(acts, id, "local_shell", &json!({"command": a["command"], "workdir": a["working_directory"]}), ts);
                }
                Some("function_call_output" | "custom_tool_call_output") => {
                    let output = match &p["output"] {
                        Value::String(s) => s.clone(),
                        o => text_parts(o, &["input_text", "output_text", "text"]),
                    };
                    let patch = acts.calls.iter().rev().find(|c| c.id == id).is_some_and(|c| c.name == "apply_patch");
                    let ok = match EXIT_RE.captures(&output).and_then(|c| c[1].parse::<i64>().ok()) {
                        Some(code) => Some(code == 0),
                        None if patch && output.trim_start().starts_with("Success") => Some(true),
                        None if patch => Some(false),
                        None => None,
                    };
                    finish(acts, id, ok, &output, None, ts);
                }
                _ => {}
            }
        }
        _ => {}
    }
}

fn set_task(acts: &mut Acts, text: &str, ts: i64) {
    let t = text.trim();
    if !t.is_empty() {
        acts.task = Some((truncate(t, 600), ts));
    }
}

/// The command a shell tool runs (`command`/`cmd`, a string or an argv array; the script of
/// `["bash", "-lc", script]`).
fn command_of(args: &Value) -> String {
    let v = if args["command"].is_null() { &args["cmd"] } else { &args["command"] };
    match v {
        Value::String(s) => s.clone(),
        Value::Array(a) => {
            let argv: Vec<&str> = a.iter().filter_map(|x| x.as_str()).collect();
            match argv.as_slice() {
                [sh, flag, script] if matches!(sh.rsplit('/').next(), Some("bash" | "sh" | "zsh")) && matches!(*flag, "-c" | "-lc") => script.to_string(),
                _ => argv.join(" "),
            }
        }
        _ => String::new(),
    }
}

fn push_call(acts: &mut Acts, id: &str, name: &str, args: &Value, ts: i64) {
    let lname = name.to_ascii_lowercase();
    let s = summary(name, args);
    let paths = tool_ref(name, s.clone(), args).paths;
    let shell = SHELL_TOOLS.contains(&lname.as_str());
    let cmd = if shell { command_of(args) } else { String::new() };
    let patch_in_shell = shell && cmd.contains("*** Begin Patch");
    let targets = if WRITE_TOOLS.contains(&lname.as_str()) || patch_in_shell { write_targets(args, &cmd) } else { vec![] };
    let test = if shell && !patch_in_shell { test_run(&cmd) } else { None };
    let kind = if WRITE_TOOLS.contains(&lname.as_str()) || patch_in_shell {
        "write"
    } else if READ_TOOLS.contains(&lname.as_str()) {
        "read"
    } else if test.is_some() {
        "test"
    } else if shell {
        "shell"
    } else {
        "other"
    };
    let cwd = ["workdir", "cwd"].iter().find_map(|k| args[*k].as_str()).filter(|d| !d.is_empty()).map(String::from);
    acts.calls.push_back(Call {
        id: id.to_string(),
        name: name.to_string(),
        summary: s,
        kind,
        paths,
        targets,
        cwd,
        exit_is_runner: test.unwrap_or(false),
        ts,
        status: "pending",
        done_at: None,
    });
    while acts.calls.len() > MAX_CALLS {
        acts.calls.pop_front();
    }
}

/// Record a tool result. `ok`: the harness reported success (None: it did not say).
fn finish(acts: &mut Acts, id: &str, ok: Option<bool>, output: &str, resolved: Option<&str>, ts: i64) {
    if id.is_empty() {
        return;
    }
    let Some(c) = acts.calls.iter_mut().rev().find(|c| c.id == id) else { return };
    // a command the harness moved to the background has not finished
    let ok = ok.filter(|_| !(matches!(c.kind, "test" | "shell") && BACKGROUND_RE.is_match(output)));
    c.status = if c.kind == "test" {
        test_status(output, ok, c.exit_is_runner)
    } else {
        match ok {
            Some(true) => "ok",
            Some(false) => "error",
            None => "unknown",
        }
    };
    c.done_at = Some(ts);
    if let Some(p) = resolved.filter(|p| !p.is_empty() && c.targets.len() <= 1) {
        c.targets = vec![p.to_string()];
    }
}

fn test_status(output: &str, ok: Option<bool>, exit_is_runner: bool) -> &'static str {
    let mut from = output.len().saturating_sub(OUTPUT_TAIL);
    while !output.is_char_boundary(from) {
        from += 1;
    }
    let tail = &output[from..];
    if TEST_FAIL_RE.is_match(tail) {
        return "failed";
    }
    match (TEST_PASS_RE.is_match(tail), ok, exit_is_runner) {
        (_, Some(false), true) => "failed",
        (true, _, _) => "passed",
        (false, Some(true), true) => "passed",
        _ => "unknown",
    }
}

/// Files an edit/write call targets: `path`/`file_path`/`notebook_path`, omp `@@:open` lines,
/// apply_patch `*** Add|Update|Delete File:` / `*** Move to:` lines.
fn write_targets(args: &Value, cmd: &str) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    let mut add = |p: &str| {
        let p = p.trim();
        if !p.is_empty() && !out.iter().any(|x| x == p) {
            out.push(p.to_string());
        }
    };
    for k in ["path", "file_path", "notebook_path"] {
        if let Some(p) = args[k].as_str() {
            add(p);
        }
    }
    let scripts = [args.as_str(), args["input"].as_str(), args["patch"].as_str(), Some(cmd)];
    for s in scripts.into_iter().flatten() {
        for line in s.lines() {
            let line = line.replace('\u{200b}', "");
            let prefixes = ["@@:open ", "*** Add File: ", "*** Update File: ", "*** Delete File: ", "*** Move to: "];
            if let Some(p) = prefixes.iter().find_map(|pre| line.strip_prefix(pre)) {
                add(p);
            }
        }
    }
    out
}

/// A test run: Some(exit status is the runner's own) when a command segment starts a test
/// runner (after env assignments and wrappers like `timeout 60`, `uv run`, `python -m`).
fn test_run(cmd: &str) -> Option<bool> {
    let segs = segments(cmd);
    let last = segs.iter().rposition(|(s, _)| is_test_segment(s))?;
    let pipefail = cmd.contains("pipefail");
    Some(segs[last..].iter().all(|(_, conn)| matches!(*conn, "" | "&&") || (*conn == "|" && pipefail)))
}

/// Top-level command segments with the connector after each (`&&`, `||`, `;`, `|`, `&`, or ""
/// for the last); quotes are respected, empty segments dropped.
fn segments(cmd: &str) -> Vec<(String, &'static str)> {
    let mut out: Vec<(String, &'static str)> = vec![];
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut it = cmd.chars().peekable();
    let push = |cur: &mut String, conn: &'static str, out: &mut Vec<(String, &'static str)>| {
        if !cur.trim().is_empty() {
            out.push((cur.trim().to_string(), conn));
        }
        cur.clear();
    };
    while let Some(ch) = it.next() {
        if let Some(q) = quote {
            if ch == q {
                quote = None;
            }
            cur.push(ch);
            continue;
        }
        let conn = match ch {
            '\'' | '"' => {
                quote = Some(ch);
                cur.push(ch);
                continue;
            }
            '&' if it.peek() == Some(&'&') => {
                it.next();
                "&&"
            }
            '&' if cur.ends_with('>') || it.peek() == Some(&'>') => {
                cur.push(ch);
                continue;
            }
            '&' => "&",
            '|' if it.peek() == Some(&'|') => {
                it.next();
                "||"
            }
            '|' => "|",
            ';' | '\n' => ";",
            _ => {
                cur.push(ch);
                continue;
            }
        };
        push(&mut cur, conn, &mut out);
    }
    push(&mut cur, "", &mut out);
    if let Some(l) = out.last_mut() {
        l.1 = "";
    }
    out
}

fn is_test_segment(seg: &str) -> bool {
    let words: Vec<&str> = seg.split_whitespace().collect();
    let mut i = 0;
    while i < words.len() {
        let w = words[i];
        let bare = w.rsplit('/').next().unwrap_or(w);
        let assign = w.split_once('=').is_some_and(|(k, _)| !k.is_empty() && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'));
        if assign || matches!(bare, "env" | "time" | "nice" | "nohup" | "command" | "exec" | "npx" | "bunx" | "pnpx") {
            i += 1;
        } else if bare == "timeout" {
            i += 1;
            while i < words.len() && (words[i].starts_with('-') || words[i].chars().next().is_some_and(|c| c.is_ascii_digit())) {
                i += 1;
            }
        } else if (matches!(bare, "uv" | "poetry" | "pdm" | "hatch" | "pipenv" | "rye") && words.get(i + 1) == Some(&"run"))
            || (bare.starts_with("python") && words.get(i + 1) == Some(&"-m"))
        {
            i += 2;
        } else {
            break;
        }
    }
    let Some(first) = words.get(i).map(|w| w.rsplit('/').next().unwrap_or(*w)) else { return false };
    let rest: Vec<&str> = words[i + 1..].iter().copied().filter(|w| !w.starts_with('-') && !w.starts_with('+')).collect();
    match first {
        "pytest" | "py.test" | "jest" | "vitest" | "ctest" | "tox" | "nox" | "mocha" | "unittest" | "rspec" | "phpunit" => true,
        "cargo" => matches!(rest.first(), Some(&"test" | &"nextest")),
        "go" | "deno" | "bun" | "dotnet" | "mix" | "swift" | "zig" => rest.first() == Some(&"test"),
        "npm" | "pnpm" | "yarn" => rest.first() == Some(&"test") || (rest.first() == Some(&"run") && rest.get(1).is_some_and(|s| s.starts_with("test"))),
        "make" | "just" => rest.contains(&"test"),
        "julia" => seg.contains("runtests") || seg.contains("Pkg.test"),
        _ => false,
    }
}

/// Files the agent wrote with a recorded success, canonical, newest first.
fn confirmed_writes(acts: &Acts, base: &Path, canon: &mut HashMap<PathBuf, PathBuf>) -> Vec<(PathBuf, i64)> {
    let mut latest: HashMap<PathBuf, i64> = HashMap::new();
    for c in acts.calls.iter().filter(|c| c.kind == "write" && c.status == "ok") {
        let cbase = c.cwd.as_deref().map(|d| lexical(base, d)).unwrap_or_else(|| base.to_path_buf());
        for t in &c.targets {
            let p = canonical(&lexical(&cbase, t), canon);
            let ts = c.done_at.unwrap_or(c.ts);
            let e = latest.entry(p).or_insert(ts);
            *e = (*e).max(ts);
        }
    }
    let mut v: Vec<(PathBuf, i64)> = latest.into_iter().collect();
    v.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    v
}

/// `p` against `base` (`~/` is the home folder), `.` and `..` folded without touching the disk.
fn lexical(base: &Path, p: &str) -> PathBuf {
    let p = p.trim().trim_matches(|c: char| c == '"' || c == '\'' || c == '`');
    let joined = match p.strip_prefix("~/") {
        Some(rest) => crate::util::home().join(rest),
        None if Path::new(p).is_absolute() => PathBuf::from(p),
        None => base.join(p),
    };
    let mut out = PathBuf::new();
    for c in joined.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Symlinks resolved: the file itself, else its folder (a deleted file), else the lexical path.
fn canonical(p: &Path, canon: &mut HashMap<PathBuf, PathBuf>) -> PathBuf {
    if let Some(c) = canon.get(p) {
        return c.clone();
    }
    let c = std::fs::canonicalize(p).ok().or_else(|| Some(std::fs::canonicalize(p.parent()?).ok()?.join(p.file_name()?))).unwrap_or_else(|| p.to_path_buf());
    canon.insert(p.to_path_buf(), c.clone());
    c
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("adash-activity-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::canonicalize(&d).unwrap()
    }

    fn write_lines(path: &Path, lines: &[Value]) {
        let mut f = std::fs::OpenOptions::new().create(true).append(true).open(path).unwrap();
        for l in lines {
            writeln!(f, "{l}").unwrap();
        }
    }

    fn agent(name: &str, kind: &str, cwd: &Path, session: &Path) -> Agent {
        Agent {
            name: name.into(),
            handle: Some(format!("t_{name}")),
            agent_type: kind.into(),
            project: "demo".into(),
            worktree_path: cwd.to_string_lossy().into_owned(),
            cwd: Some(cwd.to_path_buf()),
            session_path: Some(session.to_path_buf()),
            mapping_exact: true,
            mapping_confidence: "exact",
            identity: session.to_string_lossy().into_owned(),
            state: "done".into(),
            decisions: Value::Null,
            ..Default::default()
        }
    }

    const T: &str = "2027-01-01T10:00:00.000Z";

    fn omp_call(id: &str, name: &str, args: Value) -> Value {
        json!({"type": "message", "timestamp": T, "message": {"role": "assistant", "content": [{"type": "toolCall", "id": id, "name": name, "arguments": args}]}})
    }

    fn omp_result(id: &str, name: &str, err: bool, text: &str) -> Value {
        json!({"type": "message", "timestamp": T, "message": {"role": "toolResult", "toolCallId": id, "toolName": name, "isError": err, "content": [{"type": "text", "text": text}], "details": {}}})
    }

    fn claude_call(id: &str, name: &str, input: Value) -> Value {
        json!({"type": "assistant", "timestamp": T, "message": {"content": [{"type": "tool_use", "id": id, "name": name, "input": input}]}})
    }

    fn claude_result(id: &str, err: bool, text: &str) -> Value {
        json!({"type": "user", "timestamp": T, "message": {"content": [{"type": "tool_result", "tool_use_id": id, "is_error": err, "content": text}]}})
    }

    fn snap(agents: Vec<Agent>) -> Snapshot {
        Snapshot { at: ts_of(&json!(T)).unwrap() + 60_000, agents, worktrees: vec![] }
    }

    fn tool<'a>(v: &'a Value, agent: &str, part: &str) -> &'a Value {
        let a = v["agents"].as_array().unwrap().iter().find(|a| a["name"] == agent).unwrap();
        a["tools"].as_array().unwrap().iter().find(|t| t["summary"].as_str().unwrap().contains(part)).unwrap()
    }

    fn write_paths(v: &Value, agent: &str) -> Vec<String> {
        let a = v["agents"].as_array().unwrap().iter().find(|a| a["name"] == agent).unwrap();
        a["writes"].as_array().unwrap().iter().map(|w| w["path"].as_str().unwrap().to_string()).collect()
    }

    /// Reads, rejected edits, unanswered writes and shell commands that may write are not writes.
    #[test]
    fn only_edits_with_a_recorded_success_are_writes() {
        let d = dir("confirmed");
        let w = d.join("repo");
        std::fs::create_dir_all(w.join("src")).unwrap();
        let s = d.join("s.jsonl");
        write_lines(
            &s,
            &[
                json!({"type": "message", "timestamp": T, "message": {"role": "user", "content": [{"type": "text", "text": "Fix the parser"}]}}),
                omp_call("1", "edit", json!({"input": "@@:open src/ok.rs\n@@:find\na\n@@:rep\nb"})),
                omp_result("1", "edit", false, "[src/ok.rs]"),
                omp_call("2", "edit", json!({"input": "@\u{200b}@:open src/rejected.rs\n@@:find\na"})),
                omp_result("2", "edit", true, "Operation 1 makes no change"),
                omp_call("3", "write", json!({"path": "src/pending.rs", "content": "x"})),
                omp_call("4", "read", json!({"path": "src/read.rs"})),
                omp_result("4", "read", false, "x"),
                omp_call("5", "bash", json!({"command": "sed -i s/a/b/ src/sed.rs"})),
                omp_result("5", "bash", false, ""),
            ],
        );
        let v = view(&snap(vec![agent("Ada", "omp", &w, &s)]), None).unwrap();
        assert_eq!(write_paths(&v, "Ada"), [w.join("src/ok.rs").to_string_lossy()]);
        assert_eq!(v["agents"][0]["task"]["text"], "Fix the parser");
        assert_eq!(tool(&v, "Ada", "rejected")["status"], "error");
        assert_eq!(tool(&v, "Ada", "write")["status"], "pending");
        let r = tool(&v, "Ada", "read");
        assert_eq!((r["kind"].as_str(), r["paths"][0].as_str()), (Some("read"), Some(w.join("src/read.rs").to_str().unwrap())));
        assert_eq!(tool(&v, "Ada", "bash")["kind"], "shell");
        assert!(v["conflicts"].as_array().unwrap().is_empty());
        // appended records are read incrementally; the result arriving later confirms the write
        write_lines(
            &s,
            &[omp_result("3", "write", false, "ok"), json!({"type": "message", "timestamp": T, "message": {"role": "user", "content": "Now the tests"}})],
        );
        let v = view(&snap(vec![agent("Ada", "omp", &w, &s)]), None).unwrap();
        assert_eq!(write_paths(&v, "Ada").len(), 2);
        assert_eq!(v["agents"][0]["task"]["text"], "Now the tests");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// The same relative path in two worktrees is two files; one file reached through a relative
    /// path, a `..` spelling and a symlinked worktree is one file.
    #[test]
    fn overlaps_use_canonical_worktree_paths() {
        let d = dir("overlap");
        let (w1, w2) = (d.join("w1"), d.join("w2"));
        for w in [&w1, &w2] {
            std::fs::create_dir_all(w.join("src")).unwrap();
            std::fs::write(w.join("src/a.rs"), "x").unwrap();
        }
        let link = d.join("w1-link");
        std::os::unix::fs::symlink(&w1, &link).unwrap();
        let edit = |s: &Path| write_lines(s, &[omp_call("e", "edit", json!({"input": "@@:open src/a.rs"})), omp_result("e", "edit", false, "ok")]);
        let (sa, sb, sc, sd) = (d.join("a.jsonl"), d.join("b.jsonl"), d.join("c.jsonl"), d.join("d.jsonl"));
        edit(&sa);
        edit(&sc);
        edit(&sd);
        let abs = format!("{}/src/../src/a.rs", w1.display());
        write_lines(&sb, &[claude_call("u1", "Edit", json!({"file_path": abs, "old_string": "x", "new_string": "y"})), claude_result("u1", false, "updated")]);
        let agents = vec![agent("Ada", "omp", &w1, &sa), agent("Bo", "claude", &w1, &sb), agent("Cy", "omp", &w2, &sc), agent("Di", "omp", &link, &sd)];
        let v = view(&snap(agents), None).unwrap();
        let c = v["conflicts"].as_array().unwrap();
        assert_eq!(c.len(), 1, "{v}");
        assert_eq!(c[0]["path"], std::fs::canonicalize(w1.join("src/a.rs")).unwrap().to_str().unwrap());
        assert_eq!(c[0]["agents"], json!(["Ada", "Bo", "Di"]));
        // one agent's view lists only its overlaps
        let v = view(&snap(vec![agent("Ada", "omp", &w1, &sa), agent("Cy", "omp", &w2, &sc)]), Some("Cy")).unwrap();
        assert!(v["conflicts"].as_array().unwrap().is_empty());
        assert_eq!(v["agents"].as_array().unwrap().len(), 1);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Hidden projects and guessed session mappings never show activity or overlaps.
    #[test]
    fn hidden_and_untrusted_agents_are_left_out() {
        let d = dir("trust");
        let w = d.join("w");
        std::fs::create_dir_all(&w).unwrap();
        let (sa, sb, sc) = (d.join("a.jsonl"), d.join("b.jsonl"), d.join("c.jsonl"));
        for s in [&sa, &sb, &sc] {
            write_lines(s, &[omp_call("e", "write", json!({"path": "notes.md"})), omp_result("e", "write", false, "ok")]);
        }
        let mut hidden = agent("Hid", "omp", &w, &sb);
        hidden.hidden = true;
        let mut guessed = agent("Gue", "omp", &w, &sc);
        guessed.mapping_exact = false;
        let agents = vec![agent("Ada", "omp", &w, &sa), hidden, guessed];
        let v = view(&snap(agents.clone()), None).unwrap();
        assert_eq!(v["agents"].as_array().unwrap().len(), 1);
        assert!(v["conflicts"].as_array().unwrap().is_empty());
        assert!(view(&snap(agents.clone()), Some("Hid")).is_err());
        assert!(view(&snap(agents), Some("Gue")).is_err());
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A test outcome comes from the runner's summary or its own exit status, nothing else.
    #[test]
    fn test_outcomes_only_where_recorded() {
        let d = dir("tests");
        let w = d.join("w");
        std::fs::create_dir_all(&w).unwrap();
        let s = d.join("s.jsonl");
        let runs = [
            ("1", "cargo test 2>&1 | tail -3", false, "test result: FAILED. 1 passed; 2 failed"),
            ("2", "cargo test | tail -3", false, "done"),
            ("3", "cd w && timeout 60 uv run pytest -q", true, "boom"),
            ("4", "grep -n 'cargo test' README.md", false, "12: cargo test"),
            ("5", "set -o pipefail; npm test | tee log", false, ""),
            ("6", "cargo nextest run || true", false, ""),
            ("7", "go test ./...", false, "Command running in background with ID: b1"),
        ];
        for (id, cmd, err, out) in runs {
            write_lines(&s, &[claude_call(id, "Bash", json!({"command": cmd})), claude_result(id, err, out)]);
        }
        let v = view(&snap(vec![agent("Ada", "claude", &w, &s)]), None).unwrap();
        let st = |p: &str| {
            (
                tool(&v, "Ada", &format!("Bash {p}"))["kind"].as_str().unwrap().to_string(),
                tool(&v, "Ada", &format!("Bash {p}"))["status"].as_str().unwrap().to_string(),
            )
        };
        assert_eq!(st("cargo test 2>&1"), ("test".into(), "failed".into()));
        assert_eq!(st("cargo test | tail"), ("test".into(), "unknown".into()));
        assert_eq!(st("cd w"), ("test".into(), "failed".into()));
        assert_eq!(st("grep"), ("shell".into(), "ok".into()));
        assert_eq!(st("set -o pipefail"), ("test".into(), "passed".into()));
        assert_eq!(st("cargo nextest"), ("test".into(), "unknown".into()));
        assert_eq!(st("go test"), ("test".into(), "unknown".into()));
        let _ = std::fs::remove_dir_all(&d);
    }

    /// codex: apply_patch targets resolve against the call's workdir; exit codes come from the output.
    #[test]
    fn codex_patches_and_exit_codes() {
        let d = dir("codex");
        let w = d.join("w");
        std::fs::create_dir_all(w.join("pkg")).unwrap();
        let s = d.join("s.jsonl");
        let item = |p: Value| json!({"type": "response_item", "timestamp": T, "payload": p});
        write_lines(
            &s,
            &[
                item(json!({"type": "message", "role": "user", "content": [{"type": "input_text", "text": "<environment_context>x</environment_context>"}]})),
                item(json!({"type": "message", "role": "user", "content": [{"type": "input_text", "text": "Add a flag"}]})),
                item(
                    json!({"type": "custom_tool_call", "call_id": "p1", "name": "apply_patch", "input": "*** Begin Patch\n*** Update File: pkg/a.py\n@@\n-a\n+b\n*** End Patch"}),
                ),
                item(json!({"type": "custom_tool_call_output", "call_id": "p1", "output": "Success. Updated the following files:\nM pkg/a.py"})),
                item(
                    json!({"type": "custom_tool_call", "call_id": "p2", "name": "apply_patch", "input": "*** Begin Patch\n*** Add File: pkg/b.py\n*** End Patch"}),
                ),
                item(json!({"type": "custom_tool_call_output", "call_id": "p2", "output": "apply_patch verification failed: no such file"})),
                item(json!({"type": "function_call", "call_id": "x1", "name": "exec_command", "arguments": "{\"cmd\":\"npm test\",\"workdir\":\"pkg\"}"})),
                item(json!({"type": "function_call_output", "call_id": "x1", "output": "Process exited with code 0\nOutput:\n"})),
                item(json!({"type": "function_call", "call_id": "x2", "name": "shell", "arguments": "{\"command\":[\"bash\",\"-lc\",\"cargo test -q\"]}"})),
                item(json!({"type": "function_call_output", "call_id": "x2", "output": "{\"output\":\"error[E0425]\",\"metadata\":{\"exit_code\":101}}"})),
            ],
        );
        let v = view(&snap(vec![agent("Cy", "codex", &w, &s)]), None).unwrap();
        assert_eq!(write_paths(&v, "Cy"), [w.join("pkg/a.py").to_string_lossy()]);
        assert_eq!(v["agents"][0]["task"]["text"], "Add a flag");
        assert_eq!(tool(&v, "Cy", "exec_command")["status"], "passed");
        let sh = tool(&v, "Cy", "cargo test -q");
        assert_eq!((sh["kind"].as_str(), sh["status"].as_str()), (Some("test"), Some("failed")));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn segments_keep_quotes_and_redirects() {
        assert_eq!(segments("a 'x|y' 2>&1 | b && c;"), [("a 'x|y' 2>&1".to_string(), "|"), ("b".into(), "&&"), ("c".into(), "")]);
    }
}
