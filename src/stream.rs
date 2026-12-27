//! `/api/events`: the board state pushed to browsers (server-sent events).
//!
//! A stream starts with `hello`, then either the whole state (`full`) or, when the browser names a
//! version this server still knows (`?since=`), only the changes after it; from then on only
//! changes (`patch`), and `hb` when nothing changed for a few seconds, so a dead link is told from
//! a quiet one. One hub per UI language builds the state once for every open page.
use crate::util::LockExt;
use flate2::{write::GzEncoder, Compression};
use serde_json::{json, Map, Value};
use std::collections::{HashSet, VecDeque};
use std::io::Write;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// Rebuilt at least this often while a page listens (a nudge rebuilds at once).
const REBUILD: Duration = Duration::from_secs(3);
/// Nudges closer together than this share one rebuild.
const SETTLE: Duration = Duration::from_millis(120);
/// Longest silence on an open stream (the browser calls the link slow after 10 s).
const HEARTBEAT: Duration = Duration::from_secs(4);
/// How often the conversation a page shows is looked at.
const TALK: Duration = Duration::from_millis(300);
/// Changes kept for pages that come back.
const KEEP: usize = 400;
/// Fields that name an array's items, in order of preference.
const KEYS: [&str; 4] = ["identity", "remoteKey", "id", "name"];

// ---------- patches ----------

/// The field that names every item of both arrays uniquely.
fn key_of(a: &[Value], b: &[Value]) -> Option<&'static str> {
    if a.is_empty() || b.is_empty() {
        return None;
    }
    let unique = |v: &[Value], k: &str| {
        let mut seen = HashSet::new();
        v.iter().all(|x| x[k].as_str().is_some_and(|s| seen.insert(s)))
    };
    KEYS.into_iter().find(|k| unique(a, k) && unique(b, k))
}

/// What turns `a` into `b` (None: nothing). `{"=": v}` replaces; `{"o": {k: patch}, "x": [k]}`
/// changes and removes fields; `{"k": field, "i": {id: patch}, "n": [ids]}` changes the items of an
/// array named by `field` (`n`, the new order, only when it differs).
pub fn diff(a: &Value, b: &Value) -> Option<Value> {
    if a == b {
        return None;
    }
    match (a, b) {
        (Value::Object(x), Value::Object(y)) => {
            let mut set = Map::new();
            for (k, v) in y {
                match x.get(k) {
                    Some(old) => {
                        if let Some(p) = diff(old, v) {
                            set.insert(k.clone(), p);
                        }
                    }
                    None => {
                        set.insert(k.clone(), json!({"=": v}));
                    }
                }
            }
            let gone: Vec<&String> = x.keys().filter(|k| !y.contains_key(*k)).collect();
            Some(if gone.is_empty() { json!({"o": set}) } else { json!({"o": set, "x": gone}) })
        }
        (Value::Array(x), Value::Array(y)) => {
            let Some(k) = key_of(x, y) else { return Some(json!({"=": b})) };
            let id = |v: &Value| v[k].as_str().unwrap_or_default().to_string();
            let old: std::collections::HashMap<String, &Value> = x.iter().map(|v| (id(v), v)).collect();
            let mut items = Map::new();
            for v in y {
                let i = id(v);
                match old.get(&i) {
                    Some(o) => {
                        if let Some(p) = diff(o, v) {
                            items.insert(i, p);
                        }
                    }
                    None => {
                        items.insert(i, json!({"=": v}));
                    }
                }
            }
            let mut p = json!({"k": k, "i": items});
            if !x.iter().map(id).eq(y.iter().map(id)) {
                p["n"] = json!(y.iter().map(id).collect::<Vec<_>>());
            }
            Some(p)
        }
        _ => Some(json!({"=": b})),
    }
}

// ---------- hub ----------

#[derive(Default)]
struct Inner {
    seq: u64,
    state: Option<Arc<Value>>,
    /// (version it leads to, patch from the version before), contiguous up to `seq`
    patches: VecDeque<(u64, Arc<str>)>,
    subs: usize,
    running: bool,
    /// `state` was built while someone listens (not left over from an earlier page)
    fresh: bool,
    nudged: bool,
}

type Build = Box<dyn Fn() -> Option<Value> + Send + Sync>;

pub struct Hub {
    inner: Mutex<Inner>,
    cv: Condvar,
    build: Build,
    /// this server run and language: versions of another run mean nothing here
    epoch: String,
}

pub enum Next {
    Full(u64, Arc<Value>),
    Patches(Vec<(u64, Arc<str>)>),
    Quiet,
}

impl Hub {
    pub fn new(epoch: String, build: Build) -> Arc<Hub> {
        Arc::new(Hub { inner: Mutex::default(), cv: Condvar::new(), build, epoch })
    }

    /// The version a browser names, when it is one of this hub.
    fn version(&self, since: &str) -> Option<u64> {
        since.rsplit_once('.').filter(|(e, _)| *e == self.epoch).and_then(|(_, n)| n.parse().ok())
    }

    fn resumes(&self, have: u64) -> bool {
        let i = self.inner.plock();
        have == i.seq || (have < i.seq && i.patches.front().is_some_and(|p| p.0 <= have + 1))
    }

    fn id(&self, seq: u64) -> String {
        format!("{}.{seq}", self.epoch)
    }

    pub fn nudge(&self) {
        let mut i = self.inner.plock();
        if i.running {
            i.nudged = true;
            self.cv.notify_all();
        }
    }

    fn put(&self, v: Value) {
        let old = self.inner.plock().state.clone();
        // only the loop thread writes `state`: diffing outside the lock is safe
        let patch = old.as_ref().map(|o| diff(o, &v));
        let mut i = self.inner.plock();
        match patch {
            Some(None) => {}
            Some(Some(p)) => {
                i.seq += 1;
                let s = i.seq;
                i.patches.push_back((s, p.to_string().into()));
                if i.patches.len() > KEEP {
                    i.patches.pop_front();
                }
                i.state = Some(Arc::new(v));
            }
            None => {
                i.seq += 1;
                i.state = Some(Arc::new(v));
            }
        }
        i.fresh = true;
        self.cv.notify_all();
    }

    fn run(self: Arc<Self>) {
        loop {
            self.inner.plock().nudged = false;
            let t0 = Instant::now();
            // a failed build keeps the last state; the next round tries again
            if let Ok(Some(v)) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (self.build)())) {
                self.put(v);
            }
            let mut i = self.inner.plock();
            while !i.nudged && i.subs > 0 {
                let Some(left) = REBUILD.checked_sub(t0.elapsed()).filter(|d| !d.is_zero()) else { break };
                i = self.cv.wait_timeout(i, left).unwrap_or_else(|e| e.into_inner()).0;
            }
            if i.subs == 0 {
                i.running = false;
                i.fresh = false;
                return;
            }
            let nudged = i.nudged;
            drop(i);
            if nudged {
                std::thread::sleep(SETTLE);
            }
        }
    }

    fn join(self: &Arc<Self>) -> Member {
        let mut i = self.inner.plock();
        i.subs += 1;
        if !i.running {
            i.running = true;
            let h = self.clone();
            std::thread::spawn(move || h.run());
        }
        Member(self.clone())
    }

    /// What a page at version `have` misses, waiting up to `wait` for something new.
    fn next(&self, have: Option<u64>, wait: Duration) -> Next {
        let end = Instant::now() + wait;
        let mut i = self.inner.plock();
        loop {
            if let Some(st) = i.state.clone().filter(|_| i.fresh && have != Some(i.seq)) {
                if let Some(h) = have.filter(|h| *h < i.seq && i.patches.front().is_some_and(|p| p.0 <= *h + 1)) {
                    return Next::Patches(i.patches.iter().filter(|p| p.0 > h).cloned().collect());
                }
                return Next::Full(i.seq, st);
            }
            let Some(left) = end.checked_duration_since(Instant::now()).filter(|d| !d.is_zero()) else { return Next::Quiet };
            i = self.cv.wait_timeout(i, left).unwrap_or_else(|e| e.into_inner()).0;
        }
    }
}

struct Member(Arc<Hub>);

impl Drop for Member {
    fn drop(&mut self) {
        self.0.inner.plock().subs -= 1;
        self.0.cv.notify_all();
    }
}

// ---------- wire ----------

/// HTTP/1.1 chunks, gzipped as one stream when the browser takes it (each event is flushed, and
/// later events compress against the earlier ones).
struct Wire<W: Write> {
    out: W,
    gz: Option<GzEncoder<Vec<u8>>>,
}

impl<W: Write> Wire<W> {
    fn open(mut out: W, gzip: bool) -> std::io::Result<Self> {
        let enc = if gzip { "Content-Encoding: gzip\r\nVary: Accept-Encoding\r\n" } else { "" };
        write!(
            out,
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream; charset=utf-8\r\nCache-Control: no-store\r\nX-Accel-Buffering: no\r\n{enc}Transfer-Encoding: chunked\r\n\r\n"
        )?;
        Ok(Wire { out, gz: gzip.then(|| GzEncoder::new(Vec::new(), Compression::new(5))) })
    }

    fn event(&mut self, name: &str, data: &str) -> std::io::Result<()> {
        // JSON on one line: no newline can end the event early
        let ev = format!("event: {name}\ndata: {data}\n\n");
        match &mut self.gz {
            Some(g) => {
                g.write_all(ev.as_bytes())?;
                g.flush()?;
                let b = std::mem::take(g.get_mut());
                chunk(&mut self.out, &b)
            }
            None => chunk(&mut self.out, ev.as_bytes()),
        }
    }

    fn close(mut self) {
        if let Some(b) = self.gz.take().and_then(|g| g.finish().ok()) {
            let _ = chunk(&mut self.out, &b);
        }
        let _ = self.out.write_all(b"0\r\n\r\n").and_then(|()| self.out.flush());
    }
}

fn chunk(out: &mut impl Write, b: &[u8]) -> std::io::Result<()> {
    if b.is_empty() {
        return Ok(()); // an empty chunk would end the body
    }
    write!(out, "{:x}\r\n", b.len())?;
    out.write_all(b)?;
    out.write_all(b"\r\n")?;
    out.flush()
}

/// Serve one page until it goes away or `allowed` turns false (its device was revoked). `talk`
/// names the agent whose conversation the page shows when it grew (`talk`: the page reads it).
pub fn serve(hub: &Arc<Hub>, out: impl Write, gzip: bool, since: Option<&str>, allowed: impl Fn() -> bool, mut talk: impl FnMut() -> Option<String>) {
    let _member = hub.join();
    let mut have = since.and_then(|s| hub.version(s));
    let Ok(mut w) = Wire::open(out, gzip) else { return };
    let mut send = || -> std::io::Result<()> {
        // resume: only changes follow (the browser need not wait for a whole state)
        w.event("hello", &json!({"resume": have.is_some_and(|h| hub.resumes(h))}).to_string())?;
        let mut spoke = Instant::now();
        while allowed() {
            if let Some(name) = talk() {
                w.event("talk", &json!({"agent": name}).to_string())?;
                spoke = Instant::now();
            }
            match hub.next(have, TALK) {
                Next::Full(seq, v) => {
                    w.event("full", &format!("{{\"id\":{},\"state\":{v}}}", json!(hub.id(seq))))?;
                    have = Some(seq);
                    spoke = Instant::now();
                }
                Next::Patches(ps) => {
                    for (seq, p) in ps {
                        w.event("patch", &format!("{{\"id\":{},\"base\":{},\"p\":{p}}}", json!(hub.id(seq)), json!(hub.id(seq - 1))))?;
                        have = Some(seq);
                    }
                    spoke = Instant::now();
                }
                Next::Quiet if spoke.elapsed() >= HEARTBEAT => {
                    w.event("hb", "{}")?;
                    spoke = Instant::now();
                }
                Next::Quiet => {}
            }
        }
        Ok(())
    };
    if send().is_ok() {
        w.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    /// The browser's `patch` (web/sync.js), to check the round trip.
    fn apply(old: &Value, p: &Value) -> Value {
        if let Some(v) = p.get("=") {
            return v.clone();
        }
        if let Some(k) = p["k"].as_str() {
            let arr = old.as_array().unwrap();
            let mut by: std::collections::HashMap<String, Value> = arr.iter().map(|v| (v[k].as_str().unwrap().into(), v.clone())).collect();
            for (id, q) in p["i"].as_object().unwrap() {
                let n = apply(by.get(id).unwrap_or(&Value::Null), q);
                by.insert(id.clone(), n);
            }
            let order: Vec<String> = match p["n"].as_array() {
                Some(n) => n.iter().map(|x| x.as_str().unwrap().into()).collect(),
                None => arr.iter().map(|v| v[k].as_str().unwrap().into()).collect(),
            };
            return order.iter().map(|i| by[i].clone()).collect();
        }
        let mut o = old.as_object().cloned().unwrap_or_default();
        for (k, q) in p["o"].as_object().unwrap() {
            let n = apply(old.get(k).unwrap_or(&Value::Null), q);
            o.insert(k.clone(), n);
        }
        for k in p["x"].as_array().into_iter().flatten() {
            o.remove(k.as_str().unwrap());
        }
        Value::Object(o)
    }

    #[test]
    fn patches_rebuild_the_new_state() {
        let a = json!({"at": 1, "gone": true, "agents": [{"identity": "a", "text": "long text", "n": 1}, {"identity": "b", "n": 1}], "tags": ["x"], "r": {"agents": []}});
        let cases = [
            json!({"at": 2, "gone": true, "agents": [{"identity": "a", "text": "long text", "n": 2}, {"identity": "b", "n": 1}], "tags": ["x"], "r": {"agents": []}}),
            json!({"at": 1, "agents": [{"identity": "b", "n": 1}, {"identity": "c", "n": 3}], "tags": [], "r": {"agents": [{"id": "1"}]}}),
            // no unique name for every item: the array is replaced whole
            json!({"at": null, "gone": {"k": 1}, "agents": [{"identity": "a"}, {"identity": "a"}], "tags": ["x", "y"], "r": null}),
            json!({"at": 1, "gone": true, "agents": [], "tags": ["x"], "r": {"agents": []}}),
        ];
        for b in &cases {
            assert_eq!(&apply(&a, &diff(&a, b).unwrap()), b);
            assert_eq!(&apply(b, &diff(b, &a).unwrap()), &a);
        }
        assert!(diff(&a, &a).is_none());
        let small = diff(&a, &cases[0]).unwrap().to_string();
        assert!(!small.contains("long text"), "an unchanged field is not sent again: {small}");
    }

    fn counting_hub() -> (Arc<Hub>, Arc<AtomicU64>) {
        let n = Arc::new(AtomicU64::new(1));
        let m = n.clone();
        (Hub::new("e".into(), Box::new(move || Some(json!({"n": m.load(Ordering::SeqCst)})))), n)
    }

    #[test]
    fn a_page_that_comes_back_gets_only_what_it_missed() {
        let (hub, n) = counting_hub();
        let member = hub.join();
        let wait = Duration::from_secs(2);
        let Next::Full(first, _) = hub.next(None, wait) else { panic!("a new page gets the whole state") };
        n.store(2, Ordering::SeqCst);
        hub.nudge();
        let Next::Patches(p) = hub.next(Some(first), wait) else { panic!("a known version gets patches") };
        assert_eq!((p.len(), p[0].0), (1, first + 1));
        // nobody listens: the loop ends; the next page still resumes from the version it had
        drop(member);
        let t0 = Instant::now();
        while hub.inner.plock().running && t0.elapsed() < wait {
            std::thread::sleep(Duration::from_millis(5));
        }
        n.store(3, Ordering::SeqCst);
        let _again = hub.join();
        let Next::Patches(p) = hub.next(Some(first), wait) else { panic!("resumed") };
        assert_eq!(p.iter().map(|x| x.0).collect::<Vec<_>>(), vec![first + 1, first + 2]);
        assert!(matches!(hub.next(Some(first + 2), Duration::from_millis(20)), Next::Quiet));
        assert!(matches!(hub.next(Some(99), wait), Next::Full(..)), "a version from the future is unknown");
        assert_eq!((hub.version("e.7"), hub.version("other.7"), hub.version("junk")), (Some(7), None, None));
    }

    #[test]
    fn a_refused_page_stops_getting_the_board() {
        let (hub, _) = counting_hub();
        let asked = AtomicU64::new(0);
        let mut buf = Vec::new();
        // approved for the first event, revoked before the next
        serve(&hub, &mut buf, false, None, || asked.fetch_add(1, Ordering::SeqCst) == 0, || None);
        let s = String::from_utf8(buf).unwrap();
        assert_eq!((s.matches("event: full").count(), s.matches("event: ").count()), (1, 2), "hello and one state: {s}");
        assert!(s.ends_with("0\r\n\r\n"), "the body is ended, so the browser sees the close");
        assert_eq!(hub.inner.plock().subs, 0);
    }

    #[test]
    fn a_page_hears_that_its_conversation_grew() {
        let (hub, _) = counting_hub();
        let (rounds, mut said) = (AtomicU64::new(0), 0);
        let mut buf = Vec::new();
        let talk = || {
            said += 1;
            (said == 2).then(|| "A \"b\"".to_string())
        };
        serve(&hub, &mut buf, false, None, || rounds.fetch_add(1, Ordering::SeqCst) < 4, talk);
        let s = String::from_utf8(buf).unwrap();
        assert_eq!(s.matches("event: talk\ndata: {\"agent\":\"A \\\"b\\\"\"}").count(), 1, "{s}");
        assert!(!s.contains("event: hb"), "looking at the conversation is not a sign of life every time: {s}");
    }

    #[test]
    fn the_wire_is_chunked_and_each_gzip_event_is_readable_at_once() {
        for gzip in [false, true] {
            let mut buf = Vec::new();
            let mut w = Wire::open(&mut buf, gzip).unwrap();
            w.event("hello", "{}").unwrap();
            w.event("full", "{\"id\":\"e.1\"}").unwrap();
            // not closed: what arrived so far must already decode
            drop(w);
            let at = buf.windows(4).position(|x| x == b"\r\n\r\n").unwrap() + 4;
            let (mut rest, mut body) = (&buf[at..], Vec::new());
            while !rest.is_empty() {
                let e = rest.windows(2).position(|x| x == b"\r\n").unwrap();
                let n = usize::from_str_radix(std::str::from_utf8(&rest[..e]).unwrap(), 16).unwrap();
                body.extend_from_slice(&rest[e + 2..e + 2 + n]);
                rest = &rest[e + 4 + n..];
            }
            let text = if gzip {
                let mut d = flate2::write::GzDecoder::new(Vec::new());
                d.write_all(&body).unwrap();
                d.flush().unwrap();
                String::from_utf8(d.get_ref().clone()).unwrap()
            } else {
                String::from_utf8(body).unwrap()
            };
            assert_eq!(text, "event: hello\ndata: {}\n\nevent: full\ndata: {\"id\":\"e.1\"}\n\n");
        }
    }
}
