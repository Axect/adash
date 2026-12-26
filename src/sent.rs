//! One delivery per dashboard message: a send carries the browser's `clientId`, and a repeat of it
//! (the phone lost the answer and tries again) gets the first result instead of typing twice.
//! Kept in `sent.json` for two days, so a restart of adash does not forget them.
use crate::util::{now_ms, LockExt};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

const KEEP_MS: i64 = 2 * 86_400_000;
/// A repeat waits this long for the first attempt still being typed.
const WAIT: Duration = Duration::from_secs(90);

type ApiRes = Result<(u16, Value), (u16, String)>;

#[derive(Clone, Serialize, Deserialize)]
struct Entry {
    at: i64,
    /// status and body once finished
    #[serde(default)]
    done: Option<(u16, Value)>,
    /// error message instead of a body
    #[serde(default)]
    failed: bool,
    /// started by this process (not read back from a file): its end will come
    #[serde(skip)]
    here: bool,
}

pub struct Sent {
    file: PathBuf,
    map: Mutex<Option<HashMap<String, Entry>>>,
    cv: Condvar,
}

/// The browser's id for a message (a UUID).
pub fn valid(id: &str) -> bool {
    (8..=64).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

impl Sent {
    pub fn new(file: PathBuf) -> Sent {
        Sent { file, map: Mutex::new(None), cv: Condvar::new() }
    }

    fn load(&self) -> HashMap<String, Entry> {
        std::fs::read_to_string(&self.file).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
    }

    fn save(&self, m: &HashMap<String, Entry>) {
        if let Err(e) = crate::util::atomic_write(&self.file, json!(m).to_string().as_bytes()) {
            eprintln!("adash: sent messages: {e}");
        }
    }

    /// Run `f` once per id; `(result, true)` when it is an earlier attempt's. `check` never sends:
    /// an unknown id answers `{delivered: false, held: "not_sent"}`.
    pub fn once(&self, id: &str, check: bool, wait: Duration, f: impl FnOnce() -> ApiRes) -> (ApiRes, bool) {
        let end = Instant::now() + wait;
        {
            let mut g = self.map.plock();
            loop {
                let m = g.get_or_insert_with(|| self.load());
                let Some(e) = m.get(id) else {
                    if check {
                        return (Ok((200, json!({"delivered": false, "held": "not_sent"}))), true);
                    }
                    let old = now_ms() - KEEP_MS;
                    m.retain(|_, e| e.at > old);
                    m.insert(id.into(), Entry { at: now_ms(), done: None, failed: false, here: true });
                    // on disk before anything is typed: a crash in between is "unknown", never a second send
                    self.save(m);
                    break;
                };
                match &e.done {
                    Some((c, v)) if e.failed => return (Err((*c, v.as_str().unwrap_or_default().to_string())), true),
                    Some((c, v)) => return (Ok((*c, v.clone())), true),
                    None => {}
                }
                let left = end.checked_duration_since(Instant::now()).filter(|d| !d.is_zero() && e.here);
                let Some(left) = left else {
                    return (Err((409, "보냈는지 확인할 수 없습니다. 대화를 확인한 뒤 필요하면 다시 보내세요".into())), true);
                };
                g = self.cv.wait_timeout(g, left).unwrap_or_else(|e| e.into_inner()).0;
            }
        }
        let r = f();
        let mut g = self.map.plock();
        let m = g.get_or_insert_with(|| self.load());
        if let Some(e) = m.get_mut(id) {
            e.failed = r.is_err();
            e.done = Some(match &r {
                Ok((c, v)) => (*c, v.clone()),
                Err((c, s)) => (*c, json!(s)),
            });
        }
        self.save(m);
        self.cv.notify_all();
        (r, false)
    }
}

/// `once` on the server's own store.
pub fn once(id: &str, check: bool, f: impl FnOnce() -> ApiRes) -> (ApiRes, bool) {
    static STORE: std::sync::LazyLock<Sent> = std::sync::LazyLock::new(|| Sent::new(crate::util::state_dir().join("sent.json")));
    STORE.once(id, check, WAIT, f)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn store(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("adash-sent-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d.join("sent.json")
    }

    const ID: &str = "0b6f2c1e-1111-4222-8333-444455556666";

    #[test]
    fn a_repeat_gets_the_first_result_also_after_a_restart() {
        let file = store("repeat");
        let n = AtomicUsize::new(0);
        let send = || {
            n.fetch_add(1, Ordering::SeqCst);
            Ok((200, json!({"delivered": true})))
        };
        let s = Sent::new(file.clone());
        assert_eq!(s.once(ID, true, WAIT, send).0.unwrap().1["held"], "not_sent", "a check never sends");
        assert!(!s.once(ID, false, WAIT, send).1);
        assert!(s.once(ID, false, WAIT, send).1);
        let again = Sent::new(file.clone());
        let (r, replay) = again.once(ID, false, WAIT, send);
        assert_eq!((r.unwrap().1["delivered"].as_bool(), replay, n.load(Ordering::SeqCst)), (Some(true), true, 1));
        // an error is an answer too
        let e = again.once("ffffffff-1", false, WAIT, || Err((404, "unknown agent X".into())));
        assert_eq!(again.once("ffffffff-1", false, WAIT, send).0, e.0);
        let _ = std::fs::remove_dir_all(file.parent().unwrap());
    }

    #[test]
    fn a_repeat_during_the_first_attempt_waits_for_it() {
        let file = store("wait");
        let s = std::sync::Arc::new(Sent::new(file.clone()));
        let (tx, rx) = std::sync::mpsc::channel();
        let a = s.clone();
        let first = std::thread::spawn(move || {
            a.once(ID, false, WAIT, || {
                tx.send(()).unwrap();
                std::thread::sleep(Duration::from_millis(80));
                Ok((200, json!({"delivered": true})))
            })
        });
        rx.recv().unwrap();
        let (r, replay) = s.once(ID, false, WAIT, || panic!("typed twice"));
        assert!(replay && r.unwrap().1["delivered"] == true);
        first.join().unwrap().0.unwrap();
        let _ = std::fs::remove_dir_all(file.parent().unwrap());
    }

    #[test]
    fn a_send_cut_by_a_crash_is_never_repeated() {
        let file = store("crash");
        crate::util::atomic_write(&file, json!({ID: {"at": now_ms()}}).to_string().as_bytes()).unwrap();
        let (r, _) = Sent::new(file.clone()).once(ID, false, WAIT, || panic!("typed again"));
        assert_eq!(r.unwrap_err().0, 409);
        let _ = std::fs::remove_dir_all(file.parent().unwrap());
        assert!(valid(ID) && !valid("a/b/c/d/e") && !valid("short"));
    }
}
