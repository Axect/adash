//! Harness login screens: a terminal that waits for the user to sign in. Only phrases found in
//! the harnesses' own binaries are matched (Claude Code 2.1, Codex 0.164, Antigravity, omp), and
//! only on the last rows of the rendered screen, where a prompt waiting for input sits.
use serde_json::{json, Value};
use std::sync::LazyLock;

/// (harness, phrase, what it means). Matched case-sensitively, as the harness prints it, and only
/// for that harness (another agent's screen may quote these words).
const PHRASES: &[(&str, &str, &str)] = &[
    // Claude Code
    ("claude", "Please run /login", "Claude Code: sign in with /login"),
    ("claude", "Invalid API key", "Claude Code: invalid API key"),
    ("claude", "Paste code here", "Claude Code: paste the sign-in code"),
    ("claude", "Select login method", "Claude Code: choose a login method"),
    // Codex
    ("codex", "Please sign in again", "Codex: sign in again"),
    ("codex", "Couldn't load local sign-in", "Codex: sign in again"),
    // Antigravity
    ("antigravity", "You are not logged into Antigravity", "Antigravity: not signed in"),
    ("antigravity", "Authentication required. Please visit the URL to log in", "Antigravity: open the sign-in URL"),
    ("antigravity", "Log in with your Google account by pasting a code", "Antigravity: paste the sign-in code"),
    ("antigravity", "Sign-in timed out", "Antigravity: sign-in timed out"),
    ("antigravity", "You are currently not signed in", "Antigravity: not signed in"),
    ("antigravity", "Select login method", "Antigravity: choose a login method"),
    // omp
    ("omp", "signed out automatically. Run /login", "omp: sign in with /login"),
    ("omp", "Open this URL in your browser:", "omp: open the sign-in URL"),
    ("omp", "Paste the authorization code", "omp: paste the authorization code"),
];

static URL: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r#"https://[^\s"'<>`│]+"#).unwrap());
static CODE: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r"\b[A-Z0-9]{4,5}-[A-Z0-9]{4,5}\b").unwrap());

/// Rows of the screen to look at: the last 15 non-empty ones.
const ROWS: usize = 15;

/// A login prompt on the screen: {reason, phrase, url?, code?}.
pub fn detect(kind: &str, screen: &[String]) -> Option<Value> {
    let rows: Vec<&str> = screen.iter().map(|l| l.as_str()).filter(|l| !l.trim().is_empty()).collect();
    let tail = &rows[rows.len().saturating_sub(ROWS)..];
    let text = tail.join("\n");
    let (_, phrase, reason) = PHRASES.iter().find(|(k, p, _)| *k == kind && text.contains(p))?;
    let url = URL.find(&text).map(|m| m.as_str().trim_end_matches(['.', ',', ')']).to_string());
    let code = CODE.find(&text).map(|m| m.as_str().to_string());
    Some(json!({"reason": reason, "phrase": phrase, "url": url, "code": code}))
}

/// Keys the terminal view may send by name (anything else goes as literal text).
pub const KEYS: &[&str] = &["Enter", "Escape", "Up", "Down", "Left", "Right", "Tab", "BTab", "C-c", "BSpace", "Space", "PageUp", "PageDown"];

/// (harness, question) of the first-run "trust this folder?" screens, as found on real screens
/// and in the binaries (Antigravity, Claude Code). The accept option must read exactly
/// [`TRUST_YES`].
const TRUST: &[(&str, &str)] = &[("antigravity", "Do you trust the contents of this project?"), ("claude", "Is this a project you created or one you trust?")];
pub const TRUST_YES: &str = "Yes, I trust this folder";

// an option row: optional cursor, optional "1." number, then the label (only the two known
// labels are taken as options, so other numbered text on the screen is not)
static OPTION: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"^\s*(❯|›|>)?\s*(?:\d+\.\s+)?((?:Yes, I trust this folder|No, exit|No)\b.*?)\s*$").unwrap());

/// A trust screen: {question, options: [{n, label, selected}], yes, no} (yes/no = option index).
pub fn trust(kind: &str, screen: &[String]) -> Option<Value> {
    // Claude 2.1.358 shortened the question. Require the companion security line as
    // well: a bare question in an assistant answer must not trigger folder trust.
    let q = if kind == "claude"
        && screen.iter().any(|l| l.trim() == "Trust this folder?")
        && screen.iter().any(|l| l.trim().starts_with("Files here can run code without asking."))
    {
        "Trust this folder?"
    } else {
        TRUST.iter().find(|(k, q)| *k == kind && screen.iter().any(|l| l.contains(q)))?.1
    };
    let opts: Vec<(bool, String)> = screen.iter().filter_map(|l| OPTION.captures(l)).map(|c| (c.get(1).is_some(), c[2].to_string())).collect();
    let yes = opts.iter().position(|(_, l)| l.starts_with(TRUST_YES));
    let no = opts.iter().position(|(_, l)| l.starts_with("No"));
    Some(json!({
        "question": q, "yes": yes, "no": no,
        "options": opts.iter().enumerate().map(|(i, (s, l))| json!({"n": i, "label": l, "selected": s})).collect::<Vec<_>>(),
    }))
}

/// Arrow presses (`Up`/`Down` and how many) from the selected option to `target`.
pub fn moves(v: &Value, target: usize) -> Option<(&'static str, usize)> {
    let sel = v["options"].as_array()?.iter().position(|o| o["selected"] == true)?;
    Some(if target >= sel { ("Down", target - sel) } else { ("Up", sel - target) })
}

/// Input the harness took but holds until its turn ends, as its own screen says (phrases from
/// the binaries): (harness, phrase, tmux key that sends it now). omp shows its queue only in a
/// passing notice, so it is not listed.
const QUEUED: &[(&str, &str, &str)] = &[("antigravity", "to send immediately)", "M-m"), ("claude", "Press up to edit queued messages", "Enter")];

/// A held input on the screen's last rows: {phrase, sendNowKey}.
pub fn queued(kind: &str, screen: &[String]) -> Option<Value> {
    let rows: Vec<&str> = screen.iter().map(|l| l.as_str()).filter(|l| !l.trim().is_empty()).collect();
    let text = rows[rows.len().saturating_sub(ROWS)..].join("\n");
    let (_, p, k) = QUEUED.iter().find(|(h, p, _)| *h == kind && text.contains(p))?;
    Some(json!({"phrase": p, "sendNowKey": k}))
}

/// The turn was stopped by the user and the harness waits at an empty prompt: Antigravity prints
/// "Interrupted · What should Antigravity CLI do instead?" and leaves no finished model step, so
/// its conversation alone would still read as working.
pub fn interrupted(kind: &str, screen: &[String]) -> bool {
    if kind != "antigravity" {
        return false;
    }
    let rows: Vec<&str> = screen.iter().map(|l| l.as_str()).filter(|l| !l.trim().is_empty()).collect();
    let tail = &rows[rows.len().saturating_sub(ROWS)..];
    let stopped = tail.iter().any(|l| l.contains("Interrupted · What should Antigravity CLI do instead?"));
    // an empty input box: ">" alone or with agy's grey mode hint ("> Accept-edits mode: …
    // (shift+tab to cycle)", "> Auto mode: …", "> Plan mode: …")
    let empty_prompt = tail.iter().any(|l| {
        let t = l.trim();
        t == ">" || (t.starts_with("> ") && t.ends_with("(shift+tab to cycle)"))
    });
    stopped && empty_prompt
}

/// An omp selection box on the screen: a titled frame (`╭─ Title ──╮`) whose footer reads
/// "↑/↓ navigate · select · cancel". The tool-approval box ("Your agent wants to …"), and any other
/// box omp opens (e.g. "Spend a saved Claude rate-limit reset?"); omp's Ask form is not one.
/// {question (title), detail (text above the options), options [{n, label, desc, selected}],
/// dialog (not a tool approval)}.
pub fn approval(kind: &str, screen: &[String]) -> Option<Value> {
    if kind != "omp" {
        return None;
    }
    let top = screen.iter().rposition(|l| {
        let t = l.strip_prefix("╭─").map(|r| r.trim_start_matches('─').trim());
        t.is_some_and(|t| !t.is_empty() && !t.starts_with('╮') && !t.starts_with("Ask"))
    })?;
    let q = screen[top].trim_start_matches(['╭', '─', ' ']).trim_end_matches(['─', '╮', ' ']).trim().to_string();
    let body: Vec<&str> = screen[top + 1..]
        .iter()
        .take_while(|l| !l.starts_with('╰'))
        .filter_map(|l| l.strip_prefix('│'))
        .map(|l| l.trim_end().trim_end_matches('│').trim_end())
        .collect();
    let hint = body.iter().position(|l| l.contains("navigate"))?;
    let rows: Vec<&str> = body[..hint].iter().copied().filter(|l| !l.trim().is_empty()).collect();
    let marked = |l: &str| {
        let first = l.trim_start().chars().next().unwrap_or(' ');
        first == '>' || first == '❯' || ('\u{e000}'..='\u{f8ff}').contains(&first)
    };
    // the selected row sets the label column; rows starting there are options, deeper ones
    // describe the option above, rows before the first option are the detail
    let sel = rows.iter().position(|l| marked(l))?;
    let col = |l: &str| l.chars().take_while(|c| *c == ' ').count();
    let label_col = {
        let l = rows[sel];
        let lead = col(l);
        let after: String = l.chars().skip(lead + 1).collect();
        lead + 1 + after.chars().take_while(|c| *c == ' ').count()
    };
    let mut detail: Vec<String> = vec![];
    let mut opts: Vec<Value> = vec![];
    for (i, l) in rows.iter().enumerate() {
        if marked(l) || col(l) == label_col {
            let t = l.trim_start();
            let label = if marked(l) { t.chars().skip(1).collect::<String>().trim().to_string() } else { t.trim().to_string() };
            opts.push(json!({"n": opts.len(), "label": label, "desc": null, "selected": i == sel}));
        } else if col(l) > label_col && !opts.is_empty() {
            let last = opts.last_mut().unwrap();
            let d = last["desc"].as_str().map(|d| format!("{d} {}", l.trim())).unwrap_or_else(|| l.trim().to_string());
            last["desc"] = json!(d);
        } else if opts.is_empty() {
            detail.push(l.trim().to_string());
        }
    }
    (!opts.is_empty()).then(|| json!({"question": q, "detail": detail.join(" "), "options": opts, "dialog": !q.contains("Your agent wants")}))
}

/// agy's failed turn left at its prompt: a "⚠ …" line followed by "Error ID: …", then the empty
/// input box. {message, modelMissing, model?}.
pub fn agy_error(kind: &str, screen: &[String]) -> Option<Value> {
    if kind != "antigravity" {
        return None;
    }
    let rows: Vec<&str> = screen.iter().map(|l| l.as_str()).filter(|l| !l.trim().is_empty()).collect();
    let tail = &rows[rows.len().saturating_sub(ROWS)..];
    let id = tail.iter().rposition(|l| l.trim_start().starts_with("Error ID:"))?;
    let warn = tail[..id].iter().rposition(|l| l.trim_start().starts_with('⚠'))?;
    // only while it waits: below the error just the input box, its footer, or agy's
    // satisfaction survey; any other line is new output (agy went on)
    let quiet = |l: &str| {
        let t = l.trim_start_matches(['┃', '│', ' ']);
        t.is_empty()
            || t == ">"
            || t.starts_with("> Auto mode")
            || t.starts_with(['─', '?', '[', '╭', '╰', '━'])
            || t.starts_with("How's")
            || t.starts_with("Auto mode")
            || t.contains("[0] Skip")
    };
    if !tail[id + 1..].iter().all(|l| quiet(l)) {
        return None;
    }
    // the message may wrap onto the lines before "Error ID"
    let msg = tail[warn..id].iter().map(|l| l.trim()).collect::<Vec<_>>().join(" ").trim_start_matches('⚠').trim().to_string();
    // "model not found" also means "not available on this plan" (Antigravity Ultra-only models)
    let missing = msg.contains("model not found") || msg.contains("unknown model");
    let auth = msg.contains("UNAUTHENTICATED") || msg.contains("code 401") || msg.contains("invalid authentication credentials");
    Some(json!({"message": msg, "modelMissing": missing, "auth": auth}))
}

/// omp running without a model: its footer shows "no-model" (it started with a model the
/// provider's catalog lacks, e.g. a plan without it); every message then fails with "No model
/// selected" and stays in the input box. {message, modelMissing}.
pub fn omp_no_model(kind: &str, screen: &[String]) -> Option<Value> {
    if kind != "omp" {
        return None;
    }
    let rows: Vec<&str> = screen.iter().map(|l| l.as_str()).filter(|l| !l.trim().is_empty()).collect();
    let tail = &rows[rows.len().saturating_sub(4)..];
    if !tail.iter().any(|l| l.split(" · ").any(|seg| seg.trim().ends_with("no-model"))) {
        return None;
    }
    let wanted = rows.iter().rev().find_map(|l| {
        let t = l.trim();
        t.strip_prefix("Warning: Model \"").and_then(|r| r.strip_suffix("\" not found")).map(String::from)
    });
    let message = match &wanted {
        Some(m) => format!("Model \"{m}\" not found: omp has no model (No model selected)"),
        None => "No model selected: omp has no model".to_string(),
    };
    Some(json!({"message": message, "modelMissing": true, "model": wanted}))
}

/// omp's retry hint at the bottom of the screen (" F5 to retry", after a failed or cut turn):
/// {message}. Only in the last rows (the hint goes once the turn is retried).
pub fn omp_retry(kind: &str, screen: &[String]) -> Option<Value> {
    if kind != "omp" {
        return None;
    }
    let rows: Vec<&str> = screen.iter().map(|l| l.as_str()).filter(|l| !l.trim().is_empty()).collect();
    let tail = &rows[rows.len().saturating_sub(8)..];
    tail.iter().any(|l| l.contains("F5 to retry")).then(|| json!({"message": "retry available (F5)"}))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(lines: &[&str]) -> Vec<String> {
        lines.iter().map(|l| l.to_string()).collect()
    }

    #[test]
    fn login_prompts_are_found_on_the_last_rows_only() {
        let v = detect(
            "antigravity",
            &s(&["Authentication required. Please visit the URL to log in:", "https://accounts.google.com/o/oauth2/auth?client_id=x&state=y", "Enter code: "]),
        )
        .unwrap();
        assert_eq!(v["url"], "https://accounts.google.com/o/oauth2/auth?client_id=x&state=y");
        assert_eq!(v["reason"], "Antigravity: open the sign-in URL");
        let v = detect("claude", &s(&["  Session expired. Please run /login to sign in again.", "", "> "])).unwrap();
        assert!(v["url"].is_null());
        assert_eq!(
            detect("omp", &s(&["Go to https://example.com/device and enter WDJB-MJHT", "Paste the authorization code (or full redirect URL):"])).unwrap()
                ["code"],
            "WDJB-MJHT"
        );
        // an ordinary screen, or the phrase scrolled far up: nothing
        assert!(detect("omp", &s(&["> working", "done"])).is_none());
        let mut old = s(&["Please run /login"]);
        old.extend((0..20).map(|i| format!("line {i}")));
        assert!(detect("claude", &old).is_none());
        // another harness quoting the phrase (an omp agent discussing Claude Code): nothing
        assert!(detect("omp", &s(&["Please run /login"])).is_none());
    }

    #[test]
    fn trust_screens_and_the_way_to_the_option() {
        let agy = s(&[" Do you trust the contents of this project?", " /tmp/x", " > 1. No, exit", "   2. Yes, I trust this folder"]);
        let v = trust("antigravity", &agy).unwrap();
        assert_eq!((v["yes"].as_u64(), v["no"].as_u64()), (Some(1), Some(0)));
        assert_eq!(moves(&v, 1), Some(("Down", 1)));
        let claude = s(&["Quick safety check: Is this a project you created or one you trust?", " ❯ 1. Yes, I trust this folder", "   2. No, exit"]);
        let v = trust("claude", &claude).unwrap();
        assert_eq!((v["yes"].as_u64(), moves(&v, 0)), (Some(0), Some(("Down", 0))));
        assert!(trust("omp", &claude).is_none(), "only the harness's own screen");
        // the real screens (2026-11-08): no numbers
        let agy = s(&[
            "Do you trust the contents of this project?",
            "Antigravity CLI requires permission to read, edit, and execute files here.",
            "> Yes, I trust this folder",
            "  No, exit",
            "  ↑/↓ Navigate · enter Confirm",
        ]);
        let v = trust("antigravity", &agy).unwrap();
        assert_eq!((v["yes"].as_u64(), v["no"].as_u64(), moves(&v, 0)), (Some(0), Some(1), Some(("Down", 0))));
        let cc = s(&[
            " Quick safety check: Is this a project you created or one you trust? (Like your own code",
            " Security guide",
            " ❯ No, exit",
            "   Yes, I trust this folder",
            " Enter to confirm · Esc to cancel",
        ]);
        let v = trust("claude", &cc).unwrap();
        assert_eq!((v["yes"].as_u64(), moves(&v, 1)), (Some(1), Some(("Down", 1))));
        let mut current = s(&["Trust this folder?", "Files here can run code without asking. Learn more", "❯ No, exit", "  Yes, I trust this folder"]);
        assert_eq!(moves(&trust("claude", &current).unwrap(), 1), Some(("Down", 1)));
        current.remove(1);
        assert!(trust("claude", &current).is_none());
    }

    #[test]
    fn held_input_per_harness() {
        assert_eq!(queued("antigravity", &s(&["> working", "뭐하는중이야 (alt+m to send immediately)"])).unwrap()["sendNowKey"], "M-m");
        assert!(queued("claude", &s(&["(alt+m to send immediately)"])).is_none());
        assert_eq!(queued("claude", &s(&["  > follow up", "Press up to edit queued messages"])).unwrap()["sendNowKey"], "Enter");
    }

    #[test]
    fn agy_interrupted_at_an_empty_prompt() {
        let scr = s(&["  생각은 어때?", "  ⎿  Interrupted · What should Antigravity CLI do instead?", "────", ">", "────", "press ctrl+c again to exit"]);
        assert!(interrupted("antigravity", &scr));
        let typed = s(&["  ⎿  Interrupted · What should Antigravity CLI do instead?", "> next instruction"]);
        assert!(!interrupted("antigravity", &typed), "something typed: a new turn is coming");
        assert!(!interrupted("omp", &scr));
    }

    #[test]
    fn omp_config_change_approval() {
        let scr = s(&[
            "  \u{f12b7} Persisting browser.enabled=false",
            "╭─ 💾 Your agent wants to save `browser.enabled` to your config. ─────",
            "│",
            "│ false → false                    │",
            "│",
            "│    Always for this session",
            "│  \u{f054} Allow once",
            "│    Deny",
            "│",
            "│ ↑/↓ navigate  \u{f0311} select  \u{f12b7} cancel",
            "╰──────",
            " ⠇ 13h · Opus 5.5",
        ]);
        let v = approval("omp", &scr).unwrap();
        assert_eq!(v["detail"], "false → false");
        let labels: Vec<&str> = v["options"].as_array().unwrap().iter().map(|o| o["label"].as_str().unwrap()).collect();
        assert_eq!(labels, vec!["Always for this session", "Allow once", "Deny"]);
        assert_eq!(moves(&v, 2), Some(("Down", 1)));
        assert!(approval("claude", &scr).is_none());
    }

    // 2026-12-11: omp 19.4's reset offer swallowed a forced send (keys went into the box)
    #[test]
    fn omp_selection_dialog_is_read() {
        let scr: Vec<String> = include_str!("testdata/omp_reset_dialog.txt").lines().map(String::from).collect();
        let v = approval("omp", &scr).unwrap();
        assert_eq!(v["question"], "Spend a saved Claude rate-limit reset?");
        assert_eq!(v["dialog"], true);
        assert!(v["detail"].as_str().unwrap().contains("One full limit reset"));
        let o = v["options"].as_array().unwrap();
        assert_eq!(o.iter().map(|o| o["label"].as_str().unwrap()).collect::<Vec<_>>(), ["Not now", "Redeem once", "Always redeem", "Never redeem"]);
        assert_eq!(o[0]["selected"], true);
        assert_eq!(o[1]["desc"], "Redeem now without changing settings.");
        assert_eq!(moves(&v, 3), Some(("Down", 3)));
        // the tool approval stays an approval
        let a =
            approval("omp", &s(&["╭─ 💾 Your agent wants to save `x`. ──", "│ x", "│  \u{f054} Allow once", "│    Deny", "│ ↑/↓ navigate", "╰──"])).unwrap();
        assert_eq!(a["dialog"], false);
        // omp's Ask form and the input frame are not selection boxes
        assert!(approval("omp", &s(&["╭─ Ask · 1/2 ──", "│ \u{f054} A", "│ ↑/↓ navigate", "╰──"])).is_none());
        assert!(approval("omp", &s(&["╭──────────────╮", "│ > hi", "╰──────────────╯"])).is_none());
    }

    #[test]
    fn omp_without_a_model() {
        let scr = s(&[
            " Warning: Model \"openai-codex/gpt-6.3-astra\" not found",
            " Connected to MCP servers: slack.",
            "──────────",
            " 그럼 진행하자.",
            "──────────",
            " \u{f0d57} · \u{ec19} no-model · \u{f115} ~/Research · \u{e70f} 187K/? \u{f0068} · $9.76",
        ]);
        let v = omp_no_model("omp", &scr).unwrap();
        assert_eq!(v["model"], "openai-codex/gpt-6.3-astra");
        assert_eq!(v["modelMissing"], true);
        // a normal footer, another harness, or the word in conversation text: nothing
        let ok = s(&[" hello no-model talk", "──────────", " \u{f0d57} · \u{ec19} GPT-6.3 Astra · \u{f115} ~/Research"]);
        assert!(omp_no_model("omp", &ok).is_none());
        assert!(omp_no_model("claude", &scr).is_none());
    }

    #[test]
    fn agy_error_left_at_the_prompt() {
        let scr = s(&[
            "  write it to …",
            "⚠ failed to construct executor: unknown model key MODEL_PLACEHOLDER_M437: model not found",
            "Error ID: c6d43e52-87",
            "────",
            ">",
            "────",
            "? for shortcuts",
        ]);
        let v = agy_error("antigravity", &scr).unwrap();
        assert_eq!(v["modelMissing"], true);
        assert!(v["message"].as_str().unwrap().starts_with("failed to construct executor"));
        let typed = s(&["⚠ failed", "Error ID: x", "> next try"]);
        assert!(agy_error("antigravity", &typed).is_none());
        assert!(agy_error("omp", &scr).is_none());
    }

    #[test]
    fn agy_auth_error_under_a_survey() {
        let scr = s(&[
            "⚠ UNAUTHENTICATED (code 401): Request had invalid authentication credentials. Expected OAuth 2 access token,",
            "login cookie or other valid authentication credential.",
            "Error ID: 1b2c-33",
            "────",
            "How's the CLI experience so far? Your feedback helps us improve.",
            "[1] Good  [2] Fine  [3] Bad  [0] Skip",
            "────",
            ">",
            "? for shortcuts",
        ]);
        let v = agy_error("antigravity", &scr).unwrap();
        assert_eq!(v["auth"], true);
        assert!(v["message"].as_str().unwrap().ends_with("valid authentication credential."));
        // agy went on after the error: not waiting
        let moved = s(&["⚠ some error", "Error ID: x", "  Retrying the edit now", ">"]);
        assert!(agy_error("antigravity", &moved).is_none());
    }

    #[test]
    fn agy_interrupted_with_a_mode_hint() {
        let scr = s(&[
            "  ⎿  Interrupted · What should Antigravity CLI do instead?",
            "────",
            "> Accept-edits mode: file edits auto-approved (shift+tab to cycle)",
            "────",
            "? for shortcuts",
        ]);
        assert!(interrupted("antigravity", &scr));
        let typed = s(&["  ⎿  Interrupted · What should Antigravity CLI do instead?", "> keep going please"]);
        assert!(!interrupted("antigravity", &typed));
    }

    #[test]
    fn omp_retry_hint() {
        assert!(omp_retry("omp", &s(&["MCP finished with failures", " F5 to retry", "────", " status"])).is_some());
        assert!(omp_retry("omp", &s(&["old F5 to retry", "a", "b", "c", "d", "e", "f", "g", "h", "i"])).is_none());
    }
}
