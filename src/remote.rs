//! Agents of other adash hosts (`[remote] peers`): each peer is a unix socket that answers one
//! JSON line with one JSON line (`{"op":"ls"}`, `read`, `tell`, `answer`, `close`; reply
//! `{"ok": true, "result": …}` or `{"ok": false, "error": "…"}`). A poller lists every peer's
//! agents; the dashboard shows them under `/api/state` `remote` and acts on them only through the
//! socket. They never enter the local snapshot, so notifications, sleep, close policies, task
//! stages, analytics, the name registry and tmux never see them.
use crate::config::RemotePeer;
use crate::util::{now_ms, LockExt};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

/// `ls` per peer: connect, ask and read within this.
pub const LS_TIMEOUT: Duration = Duration::from_secs(10);
/// An online peer turns `error` only after this many failed `ls` rounds in a row; one slow or dropped reply
/// (a busy laptop, a reconnecting tunnel) keeps it online with its last list. A missing socket is `offline` at once.
pub const ERROR_AFTER: u32 = 3;
const READ_TIMEOUT: Duration = Duration::from_secs(10);
const TELL_TIMEOUT: Duration = Duration::from_secs(60);
const CLOSE_TIMEOUT: Duration = Duration::from_secs(90);
/// answering a form drives the remote dialog step by step (up to ~2 minutes)
pub const ANSWER_TIMEOUT: Duration = Duration::from_secs(150);
/// largest reply read from a peer (an `ls` with long last messages)
const REPLY_CAP: u64 = 32 * 1024 * 1024;

#[derive(Debug, PartialEq)]
pub enum CallErr {
    /// socket missing or refusing: the peer is not connected (normal)
    Offline(String),
    /// the peer answered with an error, or the exchange failed
    Failed(String),
}

impl CallErr {
    /// HTTP status and message for the dashboard.
    pub fn http(self, label: &str) -> (u16, String) {
        match self {
            CallErr::Offline(_) => (503, format!("{label} is offline")),
            CallErr::Failed(e) => (502, format!("{label}: {e}")),
        }
    }
}

/// One request line to `socket`, one reply line back (`result` of an ok reply).
///
/// Nobody to talk to is `Offline`, however the OS reports it: a connect that fails for any reason but
/// permissions or a bad path (Linux says ECONNREFUSED for a socket file nobody listens on; other kernels differ),
/// a write the other end already closed, or a connection closed before any byte of a reply (`ssh -R` accepts on
/// the server and then cannot reach the laptop's socket). A peer that answers badly or late is `Failed`.
pub fn call(socket: &Path, req: &Value, timeout: Duration) -> Result<Value, CallErr> {
    use std::io::ErrorKind as K;
    let gone = |k: K| matches!(k, K::BrokenPipe | K::ConnectionReset | K::ConnectionAborted | K::NotConnected | K::UnexpectedEof);
    let mut s = UnixStream::connect(socket).map_err(|e| match e.kind() {
        K::PermissionDenied | K::InvalidInput => CallErr::Failed(format!("connect {}: {e}", socket.display())),
        _ => CallErr::Offline(e.to_string()),
    })?;
    let io = |e: std::io::Error| if gone(e.kind()) { CallErr::Offline(e.to_string()) } else { CallErr::Failed(e.to_string()) };
    // macOS refuses SO_RCVTIMEO/SO_SNDTIMEO with EINVAL once the peer has already closed the socket
    let opt = |e: std::io::Error| if e.kind() == K::InvalidInput { CallErr::Offline(format!("closed: {e}")) } else { io(e) };
    s.set_read_timeout(Some(timeout)).map_err(opt)?;
    s.set_write_timeout(Some(timeout)).map_err(opt)?;
    s.write_all(format!("{req}\n").as_bytes()).map_err(io)?;
    s.flush().map_err(io)?;
    let mut line = String::new();
    let n = BufReader::new((&s).take(REPLY_CAP)).read_line(&mut line).map_err(|e| match e.kind() {
        K::WouldBlock | K::TimedOut => CallErr::Failed(format!("no reply within {} s", timeout.as_secs())),
        _ => io(e),
    })?;
    if n == 0 {
        return Err(CallErr::Offline("closed without a reply".into()));
    }
    if line.trim().is_empty() {
        return Err(CallErr::Failed("empty reply".into()));
    }
    let v: Value = serde_json::from_str(line.trim()).map_err(|e| CallErr::Failed(format!("bad reply: {e}")))?;
    if v["ok"] == true {
        Ok(v["result"].clone())
    } else {
        Err(CallErr::Failed(v["error"].as_str().unwrap_or("request failed").to_string()))
    }
}

/// What the dashboard knows about one peer.
#[derive(Clone, Debug, Default)]
pub struct PeerState {
    /// `pending` (not asked yet) | `online` | `offline` | `error`
    pub state: &'static str,
    /// since when it is in that state (ms)
    pub since: i64,
    pub checked_at: i64,
    /// time of the last good list (ms; 0 = never)
    pub at: i64,
    pub error: Option<String>,
    /// last good list, one entry per handle
    pub agents: Vec<Value>,
    /// failed `ls` rounds in a row
    pub fails: u32,
}

/// Peer label → its state.
#[derive(Default)]
pub struct Board {
    pub peers: BTreeMap<String, PeerState>,
}

impl Board {
    /// Record one `ls` outcome; returns a log line when the peer's state changed (one line per
    /// change, so an offline laptop logs once, not every round).
    pub fn record(&mut self, label: &str, r: Result<Value, CallErr>, now: i64) -> Option<String> {
        let p = self.peers.entry(label.to_string()).or_insert_with(|| PeerState { state: "pending", since: now, ..Default::default() });
        let before = p.state;
        p.checked_at = now;
        match r {
            Ok(v) => {
                let Some(list) = v.as_array() else {
                    return self.record(label, Err(CallErr::Failed("ls reply is not a list".into())), now);
                };
                let mut seen = std::collections::HashSet::new();
                p.agents = list
                    .iter()
                    .filter(|a| a["hidden"] != true)
                    .filter(|a| a["handle"].as_str().is_some_and(|h| !h.is_empty() && seen.insert(h.to_string())))
                    .cloned()
                    .collect();
                p.at = now;
                p.state = "online";
                p.error = None;
                p.fails = 0;
            }
            Err(CallErr::Offline(_)) => {
                p.state = "offline";
                p.error = None;
                p.fails = 0;
            }
            Err(CallErr::Failed(e)) => {
                p.fails += 1;
                if before != "online" || p.fails >= ERROR_AFTER {
                    p.state = "error";
                    p.error = Some(e);
                }
            }
        }
        (p.state != before).then(|| {
            p.since = now;
            format!(
                "adash: remote {label}: {}{}",
                p.state,
                match p.state {
                    "online" => format!(" ({} agents)", p.agents.len()),
                    "error" => format!(" ({})", p.error.as_deref().unwrap_or("")),
                    _ => String::new(),
                }
            )
        })
    }

    /// `/api/state` `remote`: `{peers: [{label, state, since, checkedAt, at, error, agents}],
    /// agents: [...]}`. Each agent is the peer's own record plus `host` (label), `remote: true`,
    /// `remoteKey` (`label/handle`, unique across hosts) and `stale` (the peer is not online, so
    /// this is its last known state).
    pub fn view(&self) -> Value {
        let peers: Vec<Value> = self
            .peers
            .iter()
            .map(|(l, p)| json!({"label": l, "state": p.state, "since": p.since, "checkedAt": p.checked_at, "at": p.at, "error": p.error, "agents": p.agents.len()}))
            .collect();
        let mut agents = vec![];
        for (l, p) in &self.peers {
            for a in &p.agents {
                let mut a = a.clone();
                let h = a["handle"].as_str().unwrap_or("").to_string();
                a["host"] = json!(l);
                a["remote"] = json!(true);
                a["remoteKey"] = json!(key(l, &h));
                a["stale"] = json!(p.state != "online");
                agents.push(a);
            }
        }
        json!({"peers": peers, "agents": agents})
    }

    /// The last known record of `handle` on peer `label`.
    pub fn agent(&self, label: &str, handle: &str) -> Option<&Value> {
        self.peers.get(label)?.agents.iter().find(|a| a["handle"] == handle)
    }
}

/// Remote agents are keyed by host and handle (handles of two hosts may be equal).
pub fn key(label: &str, handle: &str) -> String {
    format!("{label}/{handle}")
}

pub static BOARD: LazyLock<Mutex<Board>> = LazyLock::new(Default::default);

fn peers() -> &'static [RemotePeer] {
    &crate::config::get().remote.peers
}

pub fn enabled() -> bool {
    !peers().is_empty()
}

fn socket_of(label: &str) -> Option<PathBuf> {
    peers().iter().find(|p| p.label == label).map(|p| crate::config::expand(&p.socket))
}

/// One `ls` round for one peer.
pub fn poll(p: &RemotePeer) {
    let r = call(&crate::config::expand(&p.socket), &json!({"op": "ls"}), LS_TIMEOUT);
    if let Some(line) = BOARD.plock().record(&p.label, r, now_ms()) {
        eprintln!("{line}");
    }
}

/// Poll every peer each `pollSecs` (nothing when no peer is configured).
pub fn spawn_poller() {
    if !enabled() {
        return;
    }
    let every = Duration::from_secs(crate::config::get().remote.poll_secs.max(2));
    std::thread::spawn(move || loop {
        for p in peers() {
            if let Err(e) = std::panic::catch_unwind(|| poll(p)) {
                eprintln!("adash: remote {} poll panicked: {e:?}", p.label);
            }
        }
        std::thread::sleep(every);
    });
}

/// List one peer again soon (after an action), off the request thread.
fn repoll(label: &str) {
    if let Some(p) = peers().iter().find(|p| p.label == label).cloned() {
        std::thread::spawn(move || poll(&p));
    }
}

/// `/api/state` `remote` (None when no peer is configured).
pub fn state_view() -> Option<Value> {
    enabled().then(|| BOARD.plock().view())
}

/// Put the remote view beside the local document's lists (never into them).
pub fn merge(state: &mut Value, view: Option<Value>) {
    if let Some(v) = view {
        state["remote"] = v;
    }
}

/// A peer's socket and the agent's last record, or 404 for an unknown peer or handle.
pub fn target(label: &str, handle: &str) -> Result<(PathBuf, Value), (u16, String)> {
    let sock = socket_of(label).ok_or((404, format!("unknown remote host {label}")))?;
    let a = BOARD.plock().agent(label, handle).cloned().ok_or((404, format!("no agent {handle} on {label}")))?;
    Ok((sock, a))
}

/// `op read`: the screen as `{handle, host, text}` (`adash term read` prints `{"lines": [...]}`).
pub fn screen(sock: &Path, handle: &str, lines: u32) -> Result<Value, CallErr> {
    let r = call(sock, &json!({"op": "read", "target": handle, "lines": lines.clamp(1, 80)}), READ_TIMEOUT)?;
    let raw = r.as_str().map(String::from).unwrap_or_else(|| r.to_string());
    let text = match serde_json::from_str::<Value>(&raw) {
        Ok(v) if v["lines"].is_array() => v["lines"].as_array().unwrap().iter().map(|l| l.as_str().unwrap_or("")).collect::<Vec<_>>().join("\n"),
        _ => raw,
    };
    Ok(json!({"handle": handle, "text": text}))
}

/// `op tell`: the dashboard's send result. A message the peer held (draft, working …) comes back
/// as `{delivered: false, held}` so the dashboard offers to send it anyway (`force`).
pub fn tell(sock: &Path, handle: &str, text: &str, force: bool) -> Result<Value, CallErr> {
    match call(sock, &json!({"op": "tell", "target": handle, "text": text, "force": force}), TELL_TIMEOUT) {
        Ok(r) => {
            let out = r.as_str().map(String::from).unwrap_or_else(|| r.to_string());
            // "sent to NAME (mode line, file …)"
            let mode = out.split("(mode ").nth(1).map(|m| m.split([',', ')']).next().unwrap_or("").trim().to_string()).filter(|m| !m.is_empty());
            Ok(json!({"delivered": true, "mode": mode.unwrap_or_else(|| "line".into()), "remote": true, "output": out.trim()}))
        }
        // "held (draft: …): not sent to NAME; retry with --force"
        Err(CallErr::Failed(e)) if e.trim_start().starts_with("held (") => {
            let inner = e.trim_start().trim_start_matches("held (");
            let reason = inner.split([':', ')']).next().unwrap_or("").trim().to_string();
            let detail = inner.split_once(": ").map(|x| x.1.split("): ").next().unwrap_or("").trim().to_string()).filter(|d| !d.is_empty());
            Ok(json!({"delivered": false, "held": reason, "detail": detail, "remote": true}))
        }
        Err(e) => Err(e),
    }
}

/// `op answer`: the remote answer result (`adash answer` prints it as JSON).
pub fn answer(sock: &Path, handle: &str, body: &Value) -> Result<Value, CallErr> {
    let r = call(sock, &json!({"op": "answer", "target": handle, "body": body}), ANSWER_TIMEOUT)?;
    Ok(match r.as_str() {
        Some(s) => serde_json::from_str(s).unwrap_or_else(|_| json!({"ok": true, "output": s.trim()})),
        None => r,
    })
}

/// `op close`.
pub fn close(sock: &Path, handle: &str) -> Result<Value, CallErr> {
    let r = call(sock, &json!({"op": "close", "target": handle}), CLOSE_TIMEOUT)?;
    Ok(json!({"ok": true, "remote": true, "output": r.as_str().map(|s| s.trim().to_string()).unwrap_or_else(|| r.to_string())}))
}

/// `/api/remote/{label}/{handle}/{screen|send|close}` (answers run as jobs in the server).
pub fn route(post: bool, label: &str, handle: &str, action: &str, j: &Value, query: &str) -> Result<(u16, Value), (u16, String)> {
    let (sock, _) = target(label, handle)?;
    let r = act(&sock, post, label, handle, action, j, query);
    if post && r.is_ok() {
        repoll(label);
    }
    r
}

/// One action on a known peer agent (`route` after the peer and handle were checked).
fn act(sock: &Path, post: bool, label: &str, handle: &str, action: &str, j: &Value, query: &str) -> Result<(u16, Value), (u16, String)> {
    let r = match (post, action) {
        (false, "screen") => {
            let lines = query.split('&').filter_map(|kv| kv.split_once('=')).find(|(k, _)| *k == "lines").and_then(|(_, v)| v.parse().ok()).unwrap_or(80);
            screen(sock, handle, lines).map(|mut v| {
                v["host"] = json!(label);
                v
            })
        }
        (true, "send") => {
            if j["images"].as_array().is_some_and(|a| !a.is_empty()) || j["files"].as_array().is_some_and(|a| !a.is_empty()) {
                return Err((400, "attachments are not sent to agents on another host".into()));
            }
            let text = j["text"].as_str().unwrap_or("");
            if text.trim().is_empty() {
                return Err((400, "empty message".into()));
            }
            tell(sock, handle, text, j["force"] == true)
        }
        (true, "close") => close(sock, handle),
        _ => return Err((405, format!("{action} is not available for agents on another host"))),
    };
    r.map(|v| (200, v)).map_err(|e| e.http(label))
}

/// After an answer job: list the peer again.
pub fn answered(label: &str) {
    repoll(label);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;

    /// A fake peer: answers each connection with `reply(request)` and records the requests.
    fn fake(name: &str, reply: impl Fn(&Value) -> String + Send + 'static) -> (PathBuf, std::sync::mpsc::Receiver<Value>) {
        let dir = std::env::temp_dir().join(format!("adash-remote-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let sock = dir.join("peer.sock");
        let l = UnixListener::bind(&sock).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for c in l.incoming() {
                let Ok(mut c) = c else { return };
                let mut line = String::new();
                BufReader::new(&c).read_line(&mut line).unwrap();
                let req: Value = serde_json::from_str(&line).unwrap();
                let out = reply(&req);
                let _ = tx.send(req);
                let _ = c.write_all(format!("{out}\n").as_bytes());
            }
        });
        (sock, rx)
    }

    fn agent(name: &str, handle: &str) -> Value {
        json!({"name": name, "handle": handle, "state": "waiting", "project": "p"})
    }

    #[test]
    fn ok_reply_gives_its_result_and_the_request_goes_out_as_one_line() {
        let (sock, rx) = fake("ok", |_| json!({"ok": true, "result": [agent("A", "t_1"), agent("B", "t_2")]}).to_string());
        let r = call(&sock, &json!({"op": "ls"}), LS_TIMEOUT).unwrap();
        assert_eq!(r.as_array().unwrap().len(), 2);
        assert_eq!(rx.recv().unwrap(), json!({"op": "ls"}));
        let _ = std::fs::remove_dir_all(sock.parent().unwrap());
    }

    #[test]
    fn error_reply_is_a_failure_and_a_missing_or_dead_socket_is_offline() {
        let (sock, _rx) = fake("err", |_| json!({"ok": false, "error": "unknown op"}).to_string());
        assert_eq!(call(&sock, &json!({"op": "x"}), LS_TIMEOUT), Err(CallErr::Failed("unknown op".into())));
        let missing = sock.with_file_name("missing.sock");
        assert!(matches!(call(&missing, &json!({"op": "ls"}), LS_TIMEOUT), Err(CallErr::Offline(_))));
        // a socket file left behind with nobody listening (ssh -R gone)
        let dead = sock.with_file_name("dead.sock");
        drop(UnixListener::bind(&dead).unwrap());
        let r = call(&dead, &json!({"op": "ls"}), LS_TIMEOUT);
        assert!(matches!(r, Err(CallErr::Offline(_))), "dead socket: {r:?}");
        // a listener that accepts and closes without answering (ssh -R up, laptop side gone)
        let mute = sock.with_file_name("mute.sock");
        let l = UnixListener::bind(&mute).unwrap();
        let t = std::thread::spawn(move || drop(l.accept()));
        let r = call(&mute, &json!({"op": "ls"}), LS_TIMEOUT);
        t.join().unwrap();
        assert!(matches!(r, Err(CallErr::Offline(_))), "closed without reply: {r:?}");
        let _ = std::fs::remove_dir_all(sock.parent().unwrap());
    }

    #[test]
    fn offline_is_logged_once_and_keeps_the_last_list_as_stale() {
        let mut b = Board::default();
        let line = b.record("laptop", Ok(json!([agent("A", "t_1"), agent("B", "t_2")])), 1000);
        assert_eq!(line.as_deref(), Some("adash: remote laptop: online (2 agents)"));
        assert!(b.record("laptop", Ok(json!([agent("A", "t_1"), agent("B", "t_2")])), 2000).is_none());
        assert!(b.record("laptop", Err(CallErr::Offline("gone".into())), 3000).is_some());
        assert!(b.record("laptop", Err(CallErr::Offline("gone".into())), 4000).is_none(), "one line per state change");
        let v = b.view();
        assert_eq!(v["peers"][0]["state"], "offline");
        assert_eq!((v["peers"][0]["since"].as_i64(), v["peers"][0]["at"].as_i64()), (Some(3000), Some(2000)));
        assert_eq!(v["agents"].as_array().unwrap().len(), 2);
        assert!(v["agents"].as_array().unwrap().iter().all(|a| a["stale"] == true && a["remote"] == true && a["host"] == "laptop"));
    }

    #[test]
    fn an_online_peer_survives_two_failed_rounds_and_turns_error_on_the_third() {
        let mut b = Board::default();
        b.record("laptop", Ok(json!([agent("A", "t_1")])), 1000);
        let slow = || Err(CallErr::Failed("no reply within 10 s".into()));
        assert!(b.record("laptop", slow(), 2000).is_none());
        assert!(b.record("laptop", slow(), 3000).is_none());
        assert_eq!(b.view()["peers"][0]["state"], "online", "two slow rounds keep the last list");
        assert_eq!(b.record("laptop", slow(), 4000).as_deref(), Some("adash: remote laptop: error (no reply within 10 s)"));
        assert!(b.record("laptop", Ok(json!([agent("A", "t_1")])), 5000).is_some());
        assert!(b.record("laptop", slow(), 6000).is_none(), "a good round resets the count");
    }

    #[test]
    fn agents_are_keyed_by_host_and_handle() {
        let mut b = Board::default();
        // the same handle on two hosts, a duplicate and a handle-less entry on one, a hidden one
        b.record("laptop", Ok(json!([agent("A", "t_1"), agent("A2", "t_1"), {"name": "X"}, {"name": "H", "handle": "t_9", "hidden": true}])), 1);
        b.record("desk", Ok(json!([agent("A", "t_1")])), 1);
        let v = b.view();
        let keys: Vec<&str> = v["agents"].as_array().unwrap().iter().map(|a| a["remoteKey"].as_str().unwrap()).collect();
        assert_eq!(keys, ["desk/t_1", "laptop/t_1"]);
        assert_eq!(b.agent("laptop", "t_1").unwrap()["name"], "A");
        assert!(b.agent("laptop", "t_9").is_none() && b.agent("other", "t_1").is_none());
    }

    #[test]
    fn remote_agents_stay_out_of_the_local_snapshot_and_its_counts() {
        // the notifier, sleep, close policies, task stages, analytics and the name registry read
        // the collector snapshot; the remote list only joins /api/state beside its agents
        let snap = crate::collect::Snapshot::default();
        let local = json!([{"name": "Q", "handle": "t_1", "state": "done"}]);
        let mut st = json!({"agents": local, "counts": crate::state::counts(&snap, &[]), "queue": []});
        let before = st.clone();
        merge(&mut st, None);
        assert_eq!(st, before, "no peers configured: /api/state unchanged");
        let mut b = Board::default();
        b.record("laptop", Ok(json!([{"name": "Q", "handle": "t_1", "state": "asking", "needsHuman": true}])), 1);
        merge(&mut st, Some(b.view()));
        assert_eq!((&st["agents"], &st["counts"], &st["queue"]), (&before["agents"], &before["counts"], &before["queue"]));
        assert_eq!(st["counts"]["asking"], 0);
        assert_eq!(st["remote"]["agents"][0]["remoteKey"], "laptop/t_1");
    }

    #[test]
    fn actions_send_the_right_ops() {
        let (sock, rx) = fake("ops", |r| {
            let result = match r["op"].as_str().unwrap() {
                "read" => json!("{\"lines\": [\"$ omp\", \"> hi\"]}"),
                "tell" if r["force"] == true => json!("sent to A (mode paste)\n"),
                "tell" => return json!({"ok": false, "error": "held (draft: unsent text): not sent to A; retry with --force"}).to_string(),
                "answer" => json!("{\"ok\": true, \"verified\": true}"),
                "close" => json!("closed A\n"),
                _ => json!(null),
            };
            json!({"ok": true, "result": result}).to_string()
        });
        assert_eq!(screen(&sock, "t_1", 500).unwrap()["text"], "$ omp\n> hi");
        assert_eq!(rx.recv().unwrap(), json!({"op": "read", "target": "t_1", "lines": 80}));
        let held = tell(&sock, "t_1", "hello", false).unwrap();
        assert_eq!((held["delivered"].clone(), held["held"].clone(), held["detail"].clone()), (json!(false), json!("draft"), json!("unsent text")));
        assert_eq!(rx.recv().unwrap(), json!({"op": "tell", "target": "t_1", "text": "hello", "force": false}));
        let sent = tell(&sock, "t_1", "hello", true).unwrap();
        assert_eq!((sent["delivered"].clone(), sent["mode"].clone()), (json!(true), json!("paste")));
        assert_eq!(rx.recv().unwrap()["force"], true);
        let body = json!({"answers": [{"id": "q1", "optionIndex": 0}]});
        assert_eq!(answer(&sock, "t_1", &body).unwrap()["verified"], true);
        assert_eq!(rx.recv().unwrap(), json!({"op": "answer", "target": "t_1", "body": body}));
        assert_eq!(close(&sock, "t_1").unwrap()["output"], "closed A");
        assert_eq!(rx.recv().unwrap(), json!({"op": "close", "target": "t_1"}));
        let _ = std::fs::remove_dir_all(sock.parent().unwrap());
    }

    #[test]
    fn endpoints_forward_only_their_op_and_report_an_offline_peer() {
        let (sock, rx) = fake("route", |r| {
            let result = if r["op"] == "read" { json!("{\"lines\": [\"ok\"]}") } else { json!("sent to A (mode line)") };
            json!({"ok": true, "result": result}).to_string()
        });
        let (code, v) = act(&sock, false, "laptop", "t_1", "screen", &json!({}), "lines=5").unwrap();
        assert_eq!((code, v["text"].as_str(), v["host"].as_str()), (200, Some("ok"), Some("laptop")));
        assert_eq!(rx.recv().unwrap(), json!({"op": "read", "target": "t_1", "lines": 5}));
        let (_, v) = act(&sock, true, "laptop", "t_1", "send", &json!({"text": "hi", "force": true}), "").unwrap();
        assert_eq!(v["delivered"], true);
        assert_eq!(rx.recv().unwrap(), json!({"op": "tell", "target": "t_1", "text": "hi", "force": true}));
        // nothing goes out for what a remote agent does not offer
        assert_eq!(act(&sock, true, "laptop", "t_1", "rename", &json!({}), "").unwrap_err().0, 405);
        assert_eq!(act(&sock, true, "laptop", "t_1", "send", &json!({"text": "x", "images": ["/a.png"]}), "").unwrap_err().0, 400);
        assert!(rx.try_recv().is_err());
        let gone = sock.with_file_name("gone.sock");
        assert_eq!(act(&gone, true, "laptop", "t_1", "close", &json!({}), ""), Err((503, "laptop is offline".to_string())));
        // a host that is not configured (or a handle it did not list) is never reached
        assert_eq!(route(true, "laptop", "t_1", "close", &json!({}), "").unwrap_err().0, 404);
        let _ = std::fs::remove_dir_all(sock.parent().unwrap());
    }
}
