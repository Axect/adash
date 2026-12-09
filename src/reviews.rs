//! Review rounds: one file (or brief) checked by reviewer agents round after round. Each round
//! writes a brief, sends it to every reviewer through the peer-agent-review script (the one
//! delivery path; `[review] script`), and collects each answer: a verdict on the first line
//! (수락 / 수정 필요) and the numbered required findings. The next round's brief carries the last
//! findings and the commits made since. `<data>/reviews/<id>/review.json`.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::Command;

/// `[review] reviewers`: the reviewers used when none are named (targets of the delivery script).
pub fn default_reviewers() -> Vec<String> {
    crate::config::get().review.reviewers.clone()
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct Answer {
    pub marker: String,
    /// "sent" | "failed" | "answered"
    pub status: String,
    pub error: Option<String>,
    /// "accept" | "changes" | "unclear"
    pub verdict: Option<String>,
    pub findings: Vec<String>,
    pub file: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct Round {
    pub n: u32,
    pub brief: String,
    pub started_at: i64,
    /// HEAD of the reviewed folder when the round started
    pub commit: Option<String>,
    pub answers: std::collections::BTreeMap<String, Answer>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct Review {
    pub id: String,
    pub file: String,
    pub cwd: String,
    pub note: Option<String>,
    pub reviewers: Vec<String>,
    pub created_at: i64,
    pub rounds: Vec<Round>,
}

fn root() -> PathBuf {
    if cfg!(test) {
        return std::env::temp_dir().join(format!("adash-test-reviews-{}", std::process::id()));
    }
    crate::platform::data_dir().join("reviews")
}

fn dir(id: &str) -> PathBuf {
    root().join(id)
}

impl Review {
    pub fn load(id: &str) -> Option<Review> {
        serde_json::from_str(&std::fs::read_to_string(dir(id).join("review.json")).ok()?).ok()
    }
    pub fn save(&self) -> Result<(), String> {
        let d = dir(&self.id);
        std::fs::create_dir_all(&d).map_err(|e| e.to_string())?;
        crate::util::atomic_write(&d.join("review.json"), serde_json::to_string_pretty(self).unwrap_or_default().as_bytes()).map_err(|e| e.to_string())
    }
    pub fn all() -> Vec<Review> {
        let mut v: Vec<Review> =
            std::fs::read_dir(root()).into_iter().flatten().flatten().filter_map(|e| Review::load(&e.file_name().to_string_lossy())).collect();
        v.sort_by_key(|r| std::cmp::Reverse(r.created_at));
        v
    }
    /// Done when the last round has an answer from everyone and all accepted.
    pub fn accepted(&self) -> bool {
        self.rounds.last().is_some_and(|r| !r.answers.is_empty() && r.answers.values().all(|a| a.verdict.as_deref() == Some("accept")))
    }
}

/// The verdict on the first non-empty line, and the numbered required findings (top-level
/// `1.` items before an optional / 선택 section).
pub fn parse_answer(text: &str) -> (String, Vec<String>) {
    let first = text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("");
    let f = first.trim_matches(|c: char| c == '*' || c == '#' || c.is_whitespace());
    let verdict = if f.contains("수정 필요") || f.to_lowercase().contains("changes needed") {
        "changes"
    } else if f.starts_with("수락") || f.to_lowercase().starts_with("accept") {
        "accept"
    } else {
        "unclear"
    };
    let re = regex::Regex::new(r"^(\d+)[.)]\s+(.+)$").unwrap();
    let mut out = vec![];
    for l in text.lines().skip_while(|l| l.trim().is_empty()).skip(1) {
        let t = l.trim_end();
        let h = t.trim_start_matches('#').trim().to_lowercase();
        if (t.starts_with('#') || t.starts_with("**")) && (h.contains("선택") || h.contains("optional")) {
            break;
        }
        if let Some(c) = re.captures(t) {
            out.push(c[2].trim().to_string());
        }
    }
    (verdict.into(), out)
}

fn git(cwd: &str, args: &[&str]) -> Option<String> {
    let o = Command::new("git").arg("-C").arg(cwd).args(args).output().ok()?;
    o.status.success().then(|| String::from_utf8_lossy(&o.stdout).trim().to_string())
}

/// The brief of round `n`: what to review, how to answer, and from round 2 on the previous
/// findings and the commits since.
pub fn brief(r: &Review, n: u32) -> String {
    let mut b = format!("# Review round {n}\n\nReview `{}` (folder `{}`).\n", r.file, r.cwd);
    if let Some(note) = r.note.as_deref().filter(|s| !s.trim().is_empty()) {
        b.push_str(&format!("\n{note}\n"));
    }
    b.push_str(
        "\nAnswer format: the first line is exactly `수락` (accept) or `수정 필요` (changes needed). \
         Then the required findings as a numbered list (`1. …`), each with its evidence (file and line, quote). \
         Optional suggestions go under a heading `## 선택` after them.\n",
    );
    if let Some(prev) = r.rounds.last() {
        b.push_str(&format!("\n## Round {} findings\n", prev.n));
        for (who, a) in &prev.answers {
            b.push_str(&format!("\n### {who}: {}\n", a.verdict.as_deref().unwrap_or("no answer")));
            for (i, f) in a.findings.iter().enumerate() {
                b.push_str(&format!("{}. {f}\n", i + 1));
            }
        }
        if let Some(c) = &prev.commit {
            let log = git(&r.cwd, &["log", "--oneline", &format!("{c}..HEAD")]).unwrap_or_default();
            b.push_str(&format!("\n## Commits since round {}\n\n```\n{}\n```\n", prev.n, if log.is_empty() { "(none)" } else { &log }));
        }
        b.push_str("\nCheck whether each finding is resolved, then judge the file again.\n");
    }
    b
}

/// `[review] script`, else the peer-agent-review skill's script where the harnesses install it.
pub fn script() -> Option<PathBuf> {
    if let Some(s) = crate::config::get().review.script.as_deref().filter(|s| !s.is_empty()) {
        return Some(PathBuf::from(s.replacen('~', &crate::util::home().to_string_lossy(), 1)));
    }
    let h = crate::util::home();
    [
        ".claude/skills/peer-agent-review/scripts/peer_review.py",
        ".agents/skills/peer-agent-review/scripts/peer_review.py",
        ".omp/agent/skills/peer-agent-review/scripts/peer_review.py",
    ]
    .iter()
    .map(|p| h.join(p))
    .find(|p| p.exists())
}

/// Reviewers must be named (`--reviewers` or `[review] reviewers`) and contain no `[review] deny`
/// substring (case-insensitive).
pub fn check_reviewers(v: &[String], deny: &[String]) -> Result<(), String> {
    if v.is_empty() {
        return Err("no reviewers: pass --reviewers or set [review] reviewers".into());
    }
    for r in v {
        let l = r.to_lowercase();
        if let Some(d) = deny.iter().find(|d| !d.is_empty() && l.contains(&d.to_lowercase())) {
            return Err(format!("reviewer {r} is refused by [review] deny ({d})"));
        }
    }
    Ok(())
}

fn marker(id: &str, n: u32, who: &str) -> String {
    format!("review {id} r{n} {who}")
}

/// Start the next round: write its brief and send it to every reviewer (runs the script; call
/// from a worker thread).
pub fn start_round(id: &str) -> Result<Review, String> {
    let mut r = Review::load(id).ok_or_else(|| format!("unknown review {id}"))?;
    let sc = script().ok_or("peer-agent-review script not found; set [review] script")?;
    let n = r.rounds.last().map_or(1, |x| x.n + 1);
    let text = brief(&r, n);
    let bp = dir(id).join(format!("round{n}-brief.md"));
    std::fs::write(&bp, &text).map_err(|e| e.to_string())?;
    let mut round = Round {
        n,
        brief: bp.to_string_lossy().into(),
        started_at: crate::util::now_ms(),
        commit: git(&r.cwd, &["rev-parse", "--short", "HEAD"]),
        ..Default::default()
    };
    // saved before and after each reviewer: a send can take a minute (a reviewer is launched)
    r.rounds.push(round.clone());
    r.save()?;
    for who in r.reviewers.clone() {
        let m = marker(id, n, &who);
        let o = Command::new("python3").arg(&sc).args(["send", "-t", &who, "--brief"]).arg(&bp).args(["--marker", &m, "--cwd", &r.cwd]).output();
        let a = match o {
            Ok(o) if o.status.success() => Answer { marker: m, status: "sent".into(), ..Default::default() },
            Ok(o) => Answer {
                marker: m,
                status: "failed".into(),
                error: Some(String::from_utf8_lossy(&o.stderr).trim().chars().take(300).collect()),
                ..Default::default()
            },
            Err(e) => Answer { marker: m, status: "failed".into(), error: Some(e.to_string()), ..Default::default() },
        };
        round.answers.insert(who, a);
        *r.rounds.last_mut().unwrap() = round.clone();
        r.save()?;
    }
    Ok(r)
}

/// Collect the answers of the last round that finished (`wait` with a short timeout: a turn
/// still running stays "sent").
pub fn collect(id: &str) -> Option<Review> {
    let mut r = Review::load(id)?;
    let sc = script()?;
    let cwd = r.cwd.clone();
    let rid = r.id.clone();
    let round = r.rounds.last_mut()?;
    let mut changed = false;
    for (who, a) in round.answers.iter_mut().filter(|(_, a)| a.status == "sent") {
        let out = dir(&rid).join(format!("round{}-{who}.md", round.n));
        let ok = Command::new("python3")
            .arg(&sc)
            .args(["wait", "-t", who, "--marker", &a.marker, "--cwd", &cwd, "--timeout", "3", "--settle", "5", "--out"])
            .arg(&out)
            .output()
            .is_ok_and(|o| o.status.success());
        if ok {
            if let Ok(t) = std::fs::read_to_string(&out) {
                let (v, f) = parse_answer(&t);
                a.verdict = Some(v);
                a.findings = f;
                a.file = Some(out.to_string_lossy().into());
                a.status = "answered".into();
                changed = true;
            }
        }
    }
    if changed {
        let _ = r.save();
    }
    Some(r)
}

/// A new review (no round yet).
pub fn create(file: &str, cwd: &str, reviewers: Vec<String>, note: Option<String>) -> Result<Review, String> {
    check_reviewers(&reviewers, &crate::config::get().review.deny)?;
    let home = crate::util::home();
    let file = file.strip_prefix("~/").map(|r| home.join(r).to_string_lossy().into_owned()).unwrap_or_else(|| file.to_string());
    let cwd = cwd.strip_prefix("~/").map(|r| home.join(r).to_string_lossy().into_owned()).unwrap_or_else(|| cwd.to_string());
    let cwd = cwd.as_str();
    let path = Path::new(&file);
    let abs = if path.is_absolute() { path.to_path_buf() } else { Path::new(cwd).join(path) };
    if !abs.exists() {
        return Err(format!("{} not found", abs.display()));
    }
    let now = crate::util::now_ms();
    let id = format!("R{}", chrono::Local::now().format("%Y%m%d-%H%M%S"));
    let r = Review { id, file: abs.to_string_lossy().into(), cwd: cwd.to_string(), note, reviewers, created_at: now, rounds: vec![] };
    r.save()?;
    Ok(r)
}

pub fn view(r: &Review) -> Value {
    json!({"id": r.id, "file": r.file, "cwd": r.cwd, "reviewers": r.reviewers, "createdAt": r.created_at, "accepted": r.accepted(), "rounds": r.rounds})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verdict_and_required_findings_are_read_from_the_answer() {
        let a = "**수정 필요**\n\n근거를 봤습니다.\n\n1. README 30행: 경로가 틀림\n2. CHANGELOG 항목 없음\n   (커밋 abc)\n\n## 선택\n1. 문장 다듬기\n";
        let (v, f) = parse_answer(a);
        assert_eq!(v, "changes");
        assert_eq!(f, ["README 30행: 경로가 틀림", "CHANGELOG 항목 없음"]);
        assert_eq!(parse_answer("수락\n\n## 선택\n1. x").0, "accept");
        assert_eq!(parse_answer("Accept.\n").0, "accept");
        assert_eq!(parse_answer("Looks fine overall").0, "unclear");
    }

    #[test]
    fn reviewers_follow_the_config_deny_list() {
        let deny = vec!["codex".to_string(), "Sol".to_string()];
        assert!(check_reviewers(&["alpha".into(), "beta".into()], &deny).is_ok());
        assert!(check_reviewers(&["my-codex".into()], &deny).is_err());
        assert!(check_reviewers(&["sol-2".into()], &deny).is_err(), "case-insensitive substring");
        assert!(check_reviewers(&["codex".into()], &[]).is_ok(), "nothing is refused by default");
        assert!(check_reviewers(&[], &deny).is_err(), "reviewers must be named");
    }

    #[test]
    fn the_next_brief_carries_the_last_findings() {
        let mut r = Review { id: "R1".into(), file: "/w/README.md".into(), cwd: "/nonexistent".into(), reviewers: vec!["alpha".into()], ..Default::default() };
        assert!(brief(&r, 1).contains("`수락`"));
        let mut round = Round { n: 1, ..Default::default() };
        round.answers.insert("alpha".into(), Answer { verdict: Some("changes".into()), findings: vec!["fix path".into()], ..Default::default() });
        r.rounds.push(round);
        let b = brief(&r, 2);
        assert!(b.contains("## Round 1 findings") && b.contains("### alpha: changes") && b.contains("1. fix path"));
        assert!(!r.accepted());
    }
}
