use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub type Res<T> = Result<T, String>;

pub const DEFAULT_PORT: u16 = 7878;

pub fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

pub fn home() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/".into()))
}

pub fn state_dir() -> PathBuf {
    crate::platform::state_dir()
}

pub fn threads_dir() -> PathBuf {
    crate::platform::data_dir().join("threads")
}

pub fn meta_path() -> PathBuf {
    crate::platform::config_dir().join("meta.yaml")
}

/// Write via tmp file + rename so readers never see a partial file.
pub fn atomic_write(path: &Path, data: &[u8]) -> Res<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("mkdir {}: {e}", dir.display()))?;
    }
    // unique per call: two threads writing the same file must not share a temp file
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = path.with_file_name(format!(".{}.tmp{}-{n}", path.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default(), std::process::id()));
    std::fs::write(&tmp, data).map_err(|e| format!("write {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| format!("rename {}: {e}", path.display()))
}

/// Process output may carry NUL bytes, invalid UTF-8 and lone UTF-16 surrogate escapes
/// (text truncated between the halves of a `\udb80\udd4d` pair), all of which break serde_json.
pub fn sanitize(bytes: &[u8]) -> String {
    let cleaned: Vec<u8> = bytes.iter().copied().filter(|b| *b != 0).collect();
    fix_surrogates(&String::from_utf8_lossy(&cleaned))
}

/// Replace unpaired `\uD800`–`\uDFFF` escapes in JSON text with `\uFFFD`.
pub fn fix_surrogates(s: &str) -> String {
    let b = s.as_bytes();
    let hex4 = |i: usize| -> Option<u32> { s.get(i..i + 4).and_then(|h| u32::from_str_radix(h, 16).ok()) };
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    let mut last = 0;
    while i < b.len() {
        if b[i] == b'\\' {
            if b.get(i + 1) == Some(&b'u') {
                if let Some(u) = hex4(i + 2) {
                    if (0xD800..0xDC00).contains(&u) {
                        let low = (b.get(i + 6) == Some(&b'\\') && b.get(i + 7) == Some(&b'u')).then(|| hex4(i + 8)).flatten();
                        if low.is_some_and(|l| (0xDC00..0xE000).contains(&l)) {
                            i += 12;
                            continue;
                        }
                    }
                    if (0xD800..0xE000).contains(&u) {
                        out.push_str(&s[last..i]);
                        out.push_str("\\uFFFD");
                        i += 6;
                        last = i;
                        continue;
                    }
                }
            }
            i += 2; // skip any escaped char, incl. `\\`
            continue;
        }
        i += 1;
    }
    out.push_str(&s[last..]);
    out
}

pub fn first_line(s: &str, max: usize) -> String {
    let line = s.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("");
    truncate(line, max)
}

pub fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let mut t: String = s.chars().take(max).collect();
        t.push('…');
        t
    }
}

pub fn port() -> u16 {
    std::env::var("ADASH_PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(crate::config::get().port)
}

/// Minimal HTTP/1.1 client for talking to a running `adash serve`.
pub fn http(method: &str, path: &str, body: Option<&serde_json::Value>) -> Res<(u16, serde_json::Value)> {
    let addr = format!("127.0.0.1:{}", port());
    let mut s = TcpStream::connect_timeout(&addr.parse().unwrap(), Duration::from_millis(300)).map_err(|e| format!("connect {addr}: {e}"))?;
    s.set_read_timeout(Some(Duration::from_secs(60))).ok();
    let payload = body.map(|b| b.to_string()).unwrap_or_default();
    let path: String =
        path.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.~/".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect();
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nContent-Type: application/json\r\nX-Adash: 1\r\nContent-Length: {}\r\n\r\n{payload}",
        payload.len()
    );
    s.write_all(req.as_bytes()).map_err(|e| e.to_string())?;
    let mut buf = Vec::new();
    s.read_to_end(&mut buf).map_err(|e| e.to_string())?;
    parse_response(&mut buf)
}

fn parse_response(buf: &mut [u8]) -> Res<(u16, serde_json::Value)> {
    let end = buf.windows(4).position(|w| w == b"\r\n\r\n").ok_or("bad http response")?;
    let (head, rest) = buf.split_at_mut(end);
    let head = std::str::from_utf8(head).map_err(|_| "bad http headers")?;
    let code = head.split_whitespace().nth(1).and_then(|c| c.parse().ok()).ok_or("bad status")?;
    let chunked = head
        .lines()
        .any(|line| line.split_once(':').is_some_and(|(k, v)| k.eq_ignore_ascii_case("transfer-encoding") && v.trim().eq_ignore_ascii_case("chunked")));
    let body = &mut rest[4..];
    let body = if chunked { dechunk(body)? } else { body };
    let json = serde_json::from_slice(body).unwrap_or_else(|_| serde_json::Value::String(String::from_utf8_lossy(body).into_owned()));
    Ok((code, json))
}

// HTTP lengths count bytes. Strip framing in place before decoding any UTF-8:
// a single character can straddle two chunks.
fn dechunk(buf: &mut [u8]) -> Res<&[u8]> {
    let (mut read, mut written) = (0, 0);
    loop {
        let len = buf[read..].windows(2).position(|w| w == b"\r\n").ok_or("missing chunk size")?;
        let line = std::str::from_utf8(&buf[read..read + len]).map_err(|_| "invalid chunk header")?;
        let n = usize::from_str_radix(line.split(';').next().unwrap_or_default().trim(), 16).map_err(|_| "invalid chunk size")?;
        read += len + 2;
        if n == 0 {
            return Ok(&buf[..written]);
        }
        if n > buf.len() - read || !buf[read + n..].starts_with(b"\r\n") {
            return Err("truncated HTTP chunk".into());
        }
        buf.copy_within(read..read + n, written);
        read += n + 2;
        written += n;
    }
}

pub fn server_up() -> bool {
    let addr = format!("127.0.0.1:{}", port());
    TcpStream::connect_timeout(&addr.parse().unwrap(), Duration::from_millis(200)).is_ok()
}

/// "2026-10-28T05-55-25-977Z_<uuid>.jsonl" → epoch ms.
pub fn omp_file_created_ms(name: &str) -> Option<i64> {
    let ts = name.split('_').next()?;
    let ts = ts.strip_suffix('Z')?;
    // 2026-10-28T05-55-25-977
    let (date, time) = ts.split_once('T')?;
    let p: Vec<&str> = time.split('-').collect();
    if p.len() < 3 {
        return None;
    }
    let ms = p.get(3).copied().unwrap_or("0");
    let iso = format!("{date}T{}:{}:{}.{ms}Z", p[0], p[1], p[2]);
    chrono::DateTime::parse_from_rfc3339(&iso).ok().map(|d| d.timestamp_millis())
}

pub fn mtime_ms(p: &Path) -> i64 {
    std::fs::metadata(p).and_then(|m| m.modified()).ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_millis() as i64).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::fix_surrogates;

    #[test]
    fn workflow_response_splits_a_korean_character_at_the_server_chunk_boundary() {
        let answer = format!("{}한글", "a".repeat(8191 - r#"{"answer":""#.len()));
        let body = format!(r#"{{"answer":"{answer}"}}"#);
        let (first, last) = body.as_bytes().split_at(8192);
        let mut wire = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2000\r\n".to_vec();
        wire.extend_from_slice(first);
        wire.extend_from_slice(format!("\r\n{:x}\r\n", last.len()).as_bytes());
        wire.extend_from_slice(last);
        wire.extend_from_slice(b"\r\n0\r\n\r\n");
        let (code, result) = super::parse_response(&mut wire).unwrap();
        assert_eq!(code, 200);
        assert_eq!(result["answer"], answer);
    }

    #[test]
    fn broken_chunks_do_not_return_a_partial_answer() {
        for s in ["2\r\nok\r\n5\r\nno", "2\r\nok\r\n", "invalid\r\n", "ffffffffffffffff\r\n"] {
            assert!(super::dechunk(&mut s.as_bytes().to_vec()).is_err());
        }
        let mut plain = b"HTTP/1.1 409 Conflict\r\nContent-Length: 5\r\n\r\nstale".to_vec();
        assert_eq!(super::parse_response(&mut plain).unwrap(), (409, serde_json::json!("stale")));
    }

    #[test]
    fn lone_surrogates_become_replacement_and_pairs_survive() {
        // text truncated in the middle of a glyph pair
        let raw = r#"{"a":"x \udb80","b":"\udb80\udd4d ok","c":"\\udb80 literal","d":"\udd4d"}"#;
        let fixed = fix_surrogates(raw);
        let v: serde_json::Value = serde_json::from_str(&fixed).expect("parses after repair");
        assert_eq!(v["a"], "x \u{FFFD}");
        assert_eq!(v["b"], "\u{F014D} ok");
        assert_eq!(v["c"], "\\udb80 literal");
        assert_eq!(v["d"], "\u{FFFD}");
        assert!(serde_json::from_str::<serde_json::Value>(raw).is_err());
    }
}

/// East-Asian wide / fullwidth characters (two terminal columns).
pub fn is_wide(c: char) -> bool {
    matches!(c as u32,
        0x1100..=0x115F | 0x2E80..=0x303E | 0x3041..=0x33FF | 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xA000..=0xA4CF
        | 0xAC00..=0xD7A3 | 0xF900..=0xFAFF | 0xFE30..=0xFE4F | 0xFF00..=0xFF60 | 0xFFE0..=0xFFE6 | 0x1F300..=0x1F64F | 0x1F900..=0x1F9FF | 0x20000..=0x3FFFD)
}

/// Lock that survives a panic in another holder (poisoned mutex → take the data anyway), so one
/// panic does not turn every later request into a panic.
pub trait LockExt<T> {
    fn plock(&self) -> std::sync::MutexGuard<'_, T>;
}

impl<T> LockExt<T> for std::sync::Mutex<T> {
    fn plock(&self) -> std::sync::MutexGuard<'_, T> {
        self.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// Before saving a config file: if the file on disk exists but does not parse, keep a copy
/// (`<file>.bad-<ms>`) and refuse to save — defaults loaded after a parse error must never
/// overwrite the user's file.
pub fn guard_config(path: &std::path::Path, parses: impl Fn(&str) -> bool) -> Res<()> {
    let Ok(text) = std::fs::read_to_string(path) else { return Ok(()) };
    if text.trim().is_empty() || parses(&text) {
        return Ok(());
    }
    let bad = path.with_file_name(format!("{}.bad-{}", path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(), now_ms()));
    let _ = std::fs::copy(path, &bad);
    Err(format!("{} does not parse; not overwriting it (copy at {}). Fix or remove it.", path.display(), bad.display()))
}

#[cfg(test)]
mod guard_tests {
    #[test]
    fn unparseable_config_is_kept_and_not_overwritten() {
        let d = std::env::temp_dir().join(format!("adash-guard-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let f = d.join("meta.yaml");
        std::fs::write(&f, "projects: [unclosed").unwrap();
        let r = super::guard_config(&f, |t| serde_yaml::from_str::<serde_yaml::Value>(t).is_ok());
        assert!(r.is_err());
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "projects: [unclosed");
        assert!(std::fs::read_dir(&d).unwrap().flatten().any(|e| e.file_name().to_string_lossy().starts_with("meta.yaml.bad-")));
        std::fs::write(&f, "projects: {}").unwrap();
        assert!(super::guard_config(&f, |t| serde_yaml::from_str::<serde_yaml::Value>(t).is_ok()).is_ok());
        let _ = std::fs::remove_dir_all(&d);
    }
}

#[cfg(test)]
mod atomic_tests {
    #[test]
    fn concurrent_writes_never_tear_or_fail() {
        let f = std::env::temp_dir().join(format!("adash-aw-{}.json", std::process::id()));
        let hs: Vec<_> = (0..8)
            .map(|i| {
                let f = f.clone();
                std::thread::spawn(move || {
                    for _ in 0..50 {
                        super::atomic_write(&f, format!("{i}").repeat(1000).as_bytes()).unwrap();
                    }
                })
            })
            .collect();
        for h in hs {
            h.join().unwrap();
        }
        let t = std::fs::read_to_string(&f).unwrap();
        assert_eq!(t.len(), 1000);
        assert!(t.chars().all(|c| c == t.chars().next().unwrap()), "one writer's whole content");
        let _ = std::fs::remove_file(&f);
    }
}

/// Standard base64 (padding optional, whitespace ignored).
pub fn base64_decode(s: &str) -> Option<Vec<u8>> {
    let val = |c: u8| -> Option<u32> {
        Some(match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => return None,
        } as u32)
    };
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in s.bytes().filter(|c| !c.is_ascii_whitespace() && *c != b'=') {
        acc = (acc << 6) | val(c)?;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    Some(out)
}

/// Read position in a JSONL file that agents append to.
///
/// A line can be read torn: the writer's newline is already visible while bytes before it are
/// not yet (seen on btrfs with a large `write`), so a newline-terminated line that is not valid
/// JSON is left for the next round instead of being stepped over; after
/// [`JsonlPos::TORN_RETRIES`] rounds at the same place it is skipped and logged. The last bytes
/// before `offset` are remembered: a file that shrank or was rewritten under the reader starts
/// over.
#[derive(Default, Clone, Debug)]
pub struct JsonlPos {
    pub offset: u64,
    /// up to 64 bytes ending at `offset`, as last read
    sig: Vec<u8>,
    /// (offset, rounds) of a complete line that did not parse
    torn: (u64, u8),
}

impl JsonlPos {
    pub const TORN_RETRIES: u8 = 5;

    /// True when the reader must start over (the caller resets everything parsed from the
    /// file, including this position): the file is shorter than what was read, or the bytes
    /// before `offset` changed.
    pub fn moved(&self, path: &Path) -> bool {
        if self.offset == 0 {
            return false;
        }
        let len = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
        if len < self.offset {
            return true;
        }
        let mut now = vec![0u8; self.sig.len()];
        let ok = std::fs::File::open(path).and_then(|mut f| {
            use std::io::Seek;
            f.seek(std::io::SeekFrom::Start(self.offset - self.sig.len() as u64))?;
            f.read_exact(&mut now)
        });
        ok.is_err() || now != self.sig
    }

    /// Feed each new complete line (`offset of the line`, bytes without the newline) and move
    /// past it; stops at a partial last line or a torn one.
    pub fn read(&mut self, path: &Path, mut each: impl FnMut(u64, &[u8])) {
        let len = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
        if len <= self.offset {
            return;
        }
        let Ok(mut f) = std::fs::File::open(path) else { return };
        let mut buf = Vec::new();
        {
            use std::io::Seek;
            if f.seek(std::io::SeekFrom::Start(self.offset)).is_err() {
                return;
            }
        }
        if f.take(len - self.offset).read_to_end(&mut buf).is_err() {
            return;
        }
        let mut at = 0usize;
        while let Some(nl) = buf[at..].iter().position(|b| *b == b'\n') {
            let line = &buf[at..at + nl];
            let off = self.offset + at as u64;
            if !line.is_empty() && serde_json::from_slice::<serde::de::IgnoredAny>(line).is_err() {
                let rounds = if self.torn.0 == off { self.torn.1 + 1 } else { 1 };
                if rounds < Self::TORN_RETRIES {
                    self.torn = (off, rounds);
                    break;
                }
                eprintln!("adash: {}: skipping an unreadable line at byte {off} ({} bytes)", path.display(), line.len());
            } else if !line.is_empty() {
                each(off, line);
            }
            at += nl + 1;
        }
        if at > 0 {
            self.offset += at as u64;
            let keep = at.min(64);
            self.sig = buf[at - keep..at].to_vec();
        }
    }
}

#[cfg(test)]
mod jsonl_tests {
    use super::JsonlPos;
    use std::io::Write;

    fn lines(pos: &mut JsonlPos, p: &std::path::Path) -> Vec<String> {
        let mut out = vec![];
        pos.read(p, |_, l| out.push(String::from_utf8_lossy(l).into_owned()));
        out
    }

    /// 2026-11-04: an omp turn stayed "working" because its last line was read torn (newline
    /// visible, bytes before it not yet) and stepped over for good.
    #[test]
    fn partial_and_torn_lines_wait_rewrites_start_over() {
        let dir = std::env::temp_dir().join(format!("adash-jsonl-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("s.jsonl");
        let mut f = std::fs::OpenOptions::new().create(true).append(true).open(&p).unwrap();
        let mut pos = JsonlPos::default();
        f.write_all(b"{\"a\":1}\n{\"b\":").unwrap();
        assert_eq!(lines(&mut pos, &p), vec![r#"{"a":1}"#], "partial line waits");
        f.write_all(b"2}\n").unwrap();
        assert_eq!(lines(&mut pos, &p), vec![r#"{"b":2}"#], "the rest of it arrives");
        // torn: the newline is there, the middle is not yet (zeros)
        let body = br#"{"c":"done"}"#;
        let start = std::fs::metadata(&p).unwrap().len();
        f.write_all(&vec![0u8; body.len()]).unwrap();
        f.write_all(b"\n").unwrap();
        assert!(lines(&mut pos, &p).is_empty(), "torn line is not consumed");
        assert_eq!(pos.offset, start);
        let g = std::fs::OpenOptions::new().write(true).open(&p).unwrap();
        std::os::unix::fs::FileExt::write_all_at(&g, body, start).unwrap();
        assert_eq!(lines(&mut pos, &p), vec![r#"{"c":"done"}"#], "read once complete");
        // a line that never becomes valid is skipped after a few rounds
        f.write_all(b"not json\n{\"d\":4}\n").unwrap();
        let mut got = vec![];
        for _ in 0..JsonlPos::TORN_RETRIES {
            got.extend(lines(&mut pos, &p));
        }
        assert_eq!(got, vec![r#"{"d":4}"#]);
        assert!(!pos.moved(&p));
        // rewritten under the reader (same length or longer): start over
        let text = std::fs::read(&p).unwrap();
        let mut changed = text.clone();
        let n = changed.len();
        changed[n - 3] = b'5';
        std::fs::write(&p, &changed).unwrap();
        assert!(pos.moved(&p));
        std::fs::write(&p, b"{}\n").unwrap();
        assert!(pos.moved(&p), "shorter: start over");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
