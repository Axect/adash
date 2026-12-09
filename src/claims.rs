//! Report vs commit check: an answer that names commit ids, and files it says it changed, is
//! compared with git in the agent's folder. A commit that does not exist, or a named file that
//! none of the named commits touches ("CHANGELOG에 넣었습니다" with no CHANGELOG change), shows
//! as a warning on the answer. Results are cached per (folder, answer).

use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::Path;
use std::process::Command;
use std::sync::{LazyLock, Mutex};

static HEX: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r"(?:`([0-9a-f]{7,40})`|(?-u:\b)([0-9a-f]{7,12})(?-u:\b))").unwrap());
static FILE: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r"(?i)(?-u:\b)((?:[A-Za-z0-9_.-]+/)*[A-Za-z0-9_.-]+\.(?:md|rs|js|ts|py|toml|json|ya?ml|css|html|tex|typ|sh)|CHANGELOG|README)(?-u:\b)")
        .unwrap()
});
/// Words that claim a change on the same line.
static CHANGED: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r"(?i)넣었|추가했|고쳤|바꿨|갱신|수정했|반영|지웠|커밋|\b(?:added|updated|changed|fixed|edited|wrote|removed|committed)\b").unwrap()
});

/// Commit ids the text names: backticked hex, or bare 7–12 hex with a digit and a letter.
pub fn commit_ids(text: &str) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for c in HEX.captures_iter(text) {
        let id = c.get(1).or(c.get(2)).unwrap().as_str();
        let mixed = id.chars().any(|c| c.is_ascii_digit()) && id.chars().any(|c| c.is_ascii_alphabetic());
        if (c.get(1).is_some() || mixed) && !out.iter().any(|x| x == id) {
            out.push(id.to_string());
        }
    }
    out
}

/// Files the text says it changed: named on a line with a change word or a commit id.
pub fn claimed_files(text: &str) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for l in text.lines() {
        if !CHANGED.is_match(l) && commit_ids(l).is_empty() {
            continue;
        }
        for c in FILE.captures_iter(l) {
            let f = c[1].to_string();
            if !out.contains(&f) {
                out.push(f);
            }
        }
    }
    out
}

fn git(cwd: &Path, args: &[&str]) -> Option<String> {
    let o = Command::new("git").arg("-C").arg(cwd).args(args).output().ok()?;
    o.status.success().then(|| String::from_utf8_lossy(&o.stdout).into_owned())
}

/// `{missing: [id], untouched: [{file, commits}]}` when the answer and git disagree; None when
/// they agree, the answer names no commit of this folder's repository (it may be about another),
/// or the folder is not a git repository.
pub fn check(cwd: &Path, text: &str) -> Option<Value> {
    let ids = commit_ids(text);
    if ids.is_empty() {
        return None;
    }
    // the agent's folder, else a repository right next to it or inside it (an agent in a
    // coordination folder reporting on a sibling repository)
    let has = |d: &Path| ids.iter().any(|id| git(d, &["cat-file", "-e", &format!("{id}^{{commit}}")]).is_some());
    let near = || {
        let mut v: Vec<std::path::PathBuf> = vec![];
        for base in [Some(cwd), cwd.parent()].into_iter().flatten() {
            for e in std::fs::read_dir(base).into_iter().flatten().flatten().take(200) {
                if e.path().join(".git").exists() {
                    v.push(e.path());
                }
            }
        }
        v
    };
    let repo = if git(cwd, &["rev-parse", "--git-dir"]).is_some() && has(cwd) { Some(cwd.to_path_buf()) } else { near().into_iter().find(|d| has(d)) };
    let repo = repo?;
    check_in(&repo, &ids, text)
}

fn check_in(cwd: &Path, ids: &[String], text: &str) -> Option<Value> {
    let tracked = git(cwd, &["ls-files"]).unwrap_or_default();
    let mut missing = vec![];
    let mut touched: Vec<String> = vec![];
    let mut found = vec![];
    for id in ids {
        if git(cwd, &["cat-file", "-e", &format!("{id}^{{commit}}")]).is_none() {
            missing.push(id.clone());
            continue;
        }
        found.push(id.clone());
        touched.extend(git(cwd, &["show", "--name-only", "--format=", id]).unwrap_or_default().lines().map(String::from));
    }
    // none of the ids is here: the answer is about another repository
    if found.is_empty() {
        return None;
    }
    let untouched: Vec<Value> = {
        claimed_files(text)
            .into_iter()
            .filter(|f| {
                let hit = |p: &str| p == f || p.ends_with(&format!("/{f}")) || p.starts_with(&format!("{f}.")) || p.contains(&format!("/{f}."));
                tracked.lines().any(hit) && !touched.iter().any(|p| hit(p))
            })
            .map(|f| json!({"file": f, "commits": found}))
            .collect()
    };
    (!missing.is_empty() || !untouched.is_empty()).then(|| json!({"missing": missing, "untouched": untouched}))
}

static CACHE: LazyLock<Mutex<HashMap<(String, u64), Option<Value>>>> = LazyLock::new(Default::default);

pub fn cached(cwd: &Path, text: &str) -> Option<Value> {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut h);
    let key = (cwd.to_string_lossy().into_owned(), h.finish());
    if let Some(v) = CACHE.lock().unwrap_or_else(|e| e.into_inner()).get(&key) {
        return v.clone();
    }
    let v = check(cwd, text);
    let mut c = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if c.len() > 500 {
        c.clear();
    }
    c.insert(key, v.clone());
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_and_claimed_files_are_read_from_the_answer() {
        let t = "푸시했습니다: `e8b0bd1`.\nCHANGELOG `Unreleased`에 세 항목을 추가했습니다.\nREADME.md 는 그대로 둡니다.\nsee issue 1234567";
        assert_eq!(commit_ids(t), ["e8b0bd1"]);
        assert_eq!(claimed_files(t), ["CHANGELOG"]);
        assert!(commit_ids("2026-12-08 deadline, 1234567 tokens").is_empty());
    }

    // 2026-12-08: a report said CHANGELOG entries were in e8b0bd1; they were not
    #[test]
    fn a_named_file_missing_from_the_commit_is_flagged() {
        let d = std::env::temp_dir().join(format!("adash-claims-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let g = |a: &[&str]| assert!(Command::new("git").arg("-C").arg(&d).args(a).output().unwrap().status.success(), "{a:?}");
        g(&["init", "-q"]);
        std::fs::write(d.join("CHANGELOG.md"), "x\n").unwrap();
        std::fs::write(d.join("main.rs"), "x\n").unwrap();
        g(&["add", "-A"]);
        g(&["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-qm", "a"]);
        std::fs::write(d.join("main.rs"), "y\n").unwrap();
        g(&["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-qam", "b"]);
        let head = git(&d, &["rev-parse", "--short", "HEAD"]).unwrap().trim().to_string();
        let bad = check(&d, &format!("`{head}`로 푸시했고 CHANGELOG에 넣었습니다.")).unwrap();
        assert_eq!(bad["untouched"][0]["file"], "CHANGELOG");
        assert!(check(&d, &format!("`{head}`: main.rs 고쳤습니다.")).is_none());
        assert_eq!(check(&d, &format!("`{head}`, `deadbee` 푸시함")).unwrap()["missing"][0], "deadbee");
        // no id of this repository: another repository's report, no warning
        assert!(check(&d, "`deadbee` 푸시함").is_none());
        let _ = std::fs::remove_dir_all(&d);
    }
}
