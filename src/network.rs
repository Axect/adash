//! Provider reachability (the network or VPN may come up after adash and the agents start).
//! Probes the hosts the agents talk to, the same way they connect (their proxy variables, if
//! any). Hosts:
//! - anthropic `https://api.anthropic.com/v1/models` (omp anthropic, claude)
//! - openai `https://chatgpt.com/backend-api/` (omp `openai-codex` and codex use the ChatGPT backend)
//! - google `https://cloudcode-pa.googleapis.com/` (Antigravity's Cloud Code endpoint)
//! - zai `https://api.z.ai/api/anthropic/v1/models` (omp z.ai models, models.yml baseUrl)
//!
//! Any HTTP status after a TLS handshake is reachable; a 403 "Request not allowed" or an
//! `unsupported_country` body is `blocked`; DNS/TCP/TLS failure or timeout is `down`.
use crate::util::{now_ms, LockExt};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::sync::{LazyLock, Mutex};

pub const PROVIDERS: &[(&str, &str)] = &[
    ("anthropic", "https://api.anthropic.com/v1/models"),
    ("openai", "https://chatgpt.com/backend-api/"),
    ("google", "https://cloudcode-pa.googleapis.com/"),
    ("zai", "https://api.z.ai/api/anthropic/v1/models"),
];

#[derive(Clone, Debug, PartialEq)]
pub struct Probe {
    pub provider: String,
    pub state: &'static str, // ok | blocked | down
    pub latency_ms: Option<u64>,
    pub checked_at: i64,
    pub error: Option<String>,
    /// when the provider left "ok" (0 while ok)
    pub since: i64,
}

/// A state a provider must hold before it counts (a flap shorter than this is not shown or
/// acted on).
pub const HOLD_MS: i64 = 30_000;

/// A loss is notified only after it lasted this long (2026-12-24: home Wi-Fi IPv6/DNS blips of
/// 30-60 s made every fresh probe fail while open connections kept working).
pub const ALERT_MS: i64 = 120_000;

#[derive(Default)]
pub struct Net {
    pub probes: HashMap<String, Probe>,
    /// provider → (state seen, first seen) while it differs from the shown state
    pub pending: HashMap<String, (&'static str, i64)>,
    /// provider → times its shown state changed (the last hour)
    pub flips: HashMap<String, Vec<i64>>,
    /// providers whose loss was notified (their recovery is notified too)
    pub alerted: HashSet<String>,
    pub since: i64,
    /// test-only: provider → URL override (unroutable address); notifications/retries off
    pub test_override: HashMap<String, String>,
}

pub static NET: LazyLock<Mutex<Net>> = LazyLock::new(Default::default);

/// curl exit code, HTTP status and the first bytes of the body → state, error.
pub fn classify(exit: i32, status: u16, body: &str) -> (&'static str, Option<String>) {
    if exit != 0 || status == 0 {
        let why = match exit {
            6 => "DNS resolution failed",
            7 => "connection failed",
            28 => "timed out",
            35 | 60 => "TLS handshake failed",
            _ => "no response",
        };
        return ("down", Some(format!("{why} (curl {exit})")));
    }
    let b = body.to_ascii_lowercase();
    if b.contains("unsupported_country") || (status == 403 && b.contains("request not allowed")) {
        return ("blocked", Some(format!("HTTP {status}: provider refuses this network")));
    }
    ("ok", None)
}

/// Proxy variables of a live agent process (agents connect with them, so the probe does too).
fn agent_proxy_env() -> Vec<(String, String)> {
    let procs = crate::session::scan_procs();
    let Some(p) = procs.values().flatten().next() else { return vec![] };
    ["HTTPS_PROXY", "https_proxy", "HTTP_PROXY", "http_proxy", "ALL_PROXY", "all_proxy", "NO_PROXY", "no_proxy"]
        .iter()
        .filter_map(|k| crate::session::env_of(p.pid, k).map(|v| (k.to_string(), v)))
        .collect()
}

/// One probe; a failure is checked once more with a longer limit before it counts (a slow DNS
/// answer during a router blip is not an outage).
fn probe_one(provider: &str, url: &str, env: &[(String, String)]) -> Probe {
    let p = probe_once(provider, url, env, 5);
    if p.state == "down" {
        probe_once(provider, url, env, 10)
    } else {
        p
    }
}

fn probe_once(provider: &str, url: &str, env: &[(String, String)], max_s: u32) -> Probe {
    let t0 = std::time::Instant::now();
    let mut cmd = std::process::Command::new("curl");
    let max = max_s.to_string();
    cmd.args(["-sS", "--max-time", &max, "-r", "0-2047", "-o", "-", "-w", "\n%{http_code}", url]);
    // exactly the agents' proxy setting: none unless they have one
    for k in ["HTTPS_PROXY", "https_proxy", "HTTP_PROXY", "http_proxy", "ALL_PROXY", "all_proxy", "NO_PROXY", "no_proxy"] {
        cmd.env_remove(k);
    }
    for (k, v) in env {
        cmd.env(k, v);
    }
    let out = cmd.output();
    let ms = t0.elapsed().as_millis() as u64;
    let (exit, status, body) = match out {
        Ok(o) => {
            let text = String::from_utf8_lossy(&o.stdout).into_owned();
            let (body, code) = text.rsplit_once('\n').unwrap_or(("", text.as_str()));
            (o.status.code().unwrap_or(-1), code.trim().parse::<u16>().unwrap_or(0), body.to_string())
        }
        Err(e) => (-1, 0, e.to_string()),
    };
    let (state, error) = classify(exit, status, &body);
    Probe { provider: provider.into(), state, latency_ms: (state != "down").then_some(ms), checked_at: now_ms(), error, since: 0 }
}

/// Transitions of one probe round: (provider, old state, new state).
/// (provider, old state, new state, when it left "ok" before this round; 0 if it was ok)
pub type Change = (String, &'static str, &'static str, i64);

/// Merge a round of probes; returns the state changes (first round: none). A new state counts
/// only once it has held for `HOLD_MS`; until then the provider keeps its shown state (its
/// latency, error and check time are updated).
pub fn apply(net: &mut Net, round: Vec<Probe>) -> Vec<Change> {
    let mut changes = vec![];
    for mut p in round {
        let prev = net.probes.get(&p.provider).cloned();
        if let Some(o) = &prev {
            if o.state != p.state {
                let first = match net.pending.get(&p.provider) {
                    Some((s, t)) if *s == p.state => *t,
                    _ => p.checked_at,
                };
                if p.checked_at - first < HOLD_MS {
                    net.pending.insert(p.provider.clone(), (p.state, first));
                    let mut keep = o.clone();
                    keep.checked_at = p.checked_at;
                    net.probes.insert(p.provider.clone(), keep);
                    continue;
                }
                // it held: count it from when it was first seen
                p.checked_at = first.max(o.checked_at.min(first));
            }
        }
        net.pending.remove(&p.provider);
        p.since = match (&prev, p.state) {
            (_, "ok") => 0,
            (Some(o), _) if o.state != "ok" => o.since,
            _ => p.checked_at,
        };
        if let Some(o) = &prev {
            if o.state != p.state {
                changes.push((p.provider.clone(), o.state, p.state, o.since));
                let f = net.flips.entry(p.provider.clone()).or_default();
                f.retain(|t| p.checked_at - t < 3_600_000);
                f.push(p.checked_at);
            }
        }
        net.probes.insert(p.provider.clone(), p);
    }
    let overall = overall(net);
    if overall == "ok" {
        net.since = 0;
    } else if net.since == 0 {
        net.since = now_ms();
    }
    changes
}

/// Providers whose loss has now lasted `ALERT_MS` and was not notified yet (marked notified).
pub fn due_alerts(net: &mut Net, now: i64) -> Vec<String> {
    let mut due: Vec<String> = net
        .probes
        .values()
        .filter(|p| p.state != "ok" && p.since > 0 && now - p.since >= ALERT_MS && !net.alerted.contains(&p.provider))
        .map(|p| p.provider.clone())
        .collect();
    due.sort_by_key(|p| PROVIDERS.iter().position(|x| x.0 == p));
    net.alerted.extend(due.iter().cloned());
    due
}

/// Of the providers that came back, those whose loss had been notified (unmarked).
pub fn recovered_alerts(net: &mut Net, back: &[String]) -> Vec<String> {
    back.iter().filter(|p| net.alerted.remove(p.as_str())).cloned().collect()
}

pub fn overall(net: &Net) -> &'static str {
    let n = net.probes.len();
    let ok = net.probes.values().filter(|p| p.state == "ok").count();
    if n == 0 || ok == n {
        "ok"
    } else if ok == 0 {
        "down"
    } else {
        "partial"
    }
}

/// One probe round (all providers, in parallel).
pub fn check() -> Vec<Change> {
    let env = agent_proxy_env();
    let overrides = NET.plock().test_override.clone();
    let round: Vec<Probe> = std::thread::scope(|s| {
        let probes = &crate::config::get().network.probes;
        let hs: Vec<_> = probes
            .iter()
            .map(|(p, url)| {
                let p = p.as_str();
                let url = overrides.get(p).cloned().unwrap_or_else(|| url.to_string());
                let env = &env;
                s.spawn(move || probe_one(p, &url, env))
            })
            .collect();
        hs.into_iter().filter_map(|h| h.join().ok()).collect()
    });
    apply(&mut NET.plock(), round)
}

pub fn view() -> Value {
    let n = NET.plock();
    let mut ps: Vec<&Probe> = n.probes.values().collect();
    ps.sort_by_key(|p| PROVIDERS.iter().position(|x| x.0 == p.provider));
    json!({
        "state": overall(&n),
        "since": (n.since > 0).then_some(n.since),
        "providers": ps.iter().map(|p| {
            let now = now_ms();
            let flips = n.flips.get(&p.provider).map_or(0, |f| f.iter().filter(|t| now - **t < 3_600_000).count());
            json!({"provider": p.provider, "state": p.state, "latencyMs": p.latency_ms, "checkedAt": p.checked_at, "error": p.error, "since": (p.since > 0).then_some(p.since), "changesLastHour": flips})
        }).collect::<Vec<_>>(),
        "test": !n.test_override.is_empty(),
    })
}

/// Provider an agent talks to (model prefix first, then harness).
pub fn provider_of(agent_type: &str, model: Option<&str>) -> Option<&'static str> {
    let m = model.unwrap_or("").to_ascii_lowercase();
    if m.starts_with("zai/") || m.contains("glm") {
        return Some("zai");
    }
    if m.starts_with("openai") || m.contains("gpt") || m.contains("codex") {
        return Some("openai");
    }
    if m.starts_with("google") || m.contains("gemini") {
        return Some("google");
    }
    if m.starts_with("anthropic/") || m.contains("claude") {
        return Some("anthropic");
    }
    match agent_type {
        "claude" => Some("anthropic"),
        "codex" => Some("openai"),
        "antigravity" => Some("google"),
        "omp" => Some("anthropic"),
        _ => None,
    }
}

/// The agent's provider is not reachable now (adash-initiated sends wait).
pub fn held(agent_type: &str, model: Option<&str>) -> bool {
    let Some(p) = provider_of(agent_type, model) else { return false };
    NET.plock().probes.get(p).is_some_and(|x| x.state != "ok")
}

pub fn agent_held(a: &crate::collect::Agent) -> bool {
    held(&a.agent_type, a.model.as_deref())
}

/// A provider error that a working network fixes (not auth, quota or a bad request).
pub fn network_class(status: Option<i64>, message: &str) -> bool {
    let m = message.to_ascii_lowercase();
    if matches!(status, Some(401 | 429 | 400 | 404 | 413 | 422))
        || m.contains("rate limit")
        || m.contains("quota")
        || m.contains("usage limit")
        || m.contains("invalid")
        || m.contains("refresh token")
    {
        return false;
    }
    matches!(status, Some(500..=599))
        || (status == Some(403) && (m.contains("request not allowed") || m.contains("unsupported_country")))
        || [
            "connection",
            "econnreset",
            "socket",
            "timed out",
            "timeout",
            "dns",
            "enotfound",
            "getaddrinfo",
            "tls",
            "certificate",
            "network",
            "stream stalled",
            "fetch failed",
            "unsupported_country",
        ]
        .iter()
        .any(|k| m.contains(k))
}

/// omp retries provider errors itself: for this long after the error, a new record is expected
/// and the agent counts as retrying, not stopped.
pub const SELF_RETRY_MS: i64 = 180_000;

/// An error the harness is still retrying on its own (omp, a transient class, recent).
pub fn self_retrying(agent_type: &str, e: &crate::session::ErrInfo, now: i64) -> bool {
    agent_type == "omp" && now - e.at < SELF_RETRY_MS && (network_class(e.status, &e.message) || matches!(e.status, Some(429 | 529)))
}

/// A network-class error the harness left standing while its provider has been reachable for a
/// while: adash retries it once (the recovery event may have happened before the error, or no
/// probe ever saw the outage).
pub fn stale_network_error(e: &crate::session::ErrInfo, provider_ok: bool, now: i64) -> bool {
    provider_ok && now - e.at >= SELF_RETRY_MS && network_class(e.status, &e.message)
}

/// Next probe interval: 10 s while anything is down/blocked or a change is being confirmed,
/// else 30 s.
pub fn interval_s() -> u64 {
    let n = NET.plock();
    if overall(&n) == "ok" && n.pending.is_empty() {
        30
    } else {
        10
    }
}

pub fn display(p: &str) -> &'static str {
    match p {
        "anthropic" => "Anthropic",
        "openai" => "OpenAI",
        "google" => "Google",
        "zai" => "z.ai",
        _ => "?",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn probe(p: &str, state: &'static str, at: i64) -> Probe {
        Probe { provider: p.into(), state, latency_ms: None, checked_at: at, error: None, since: 0 }
    }

    #[test]
    fn classify_reachable_blocked_down() {
        assert_eq!(classify(0, 401, r#"{"type":"error"}"#).0, "ok", "any status from the API host is reachable");
        assert_eq!(classify(0, 403, r#"{"error":{"type":"forbidden","message":"Request not allowed"}}"#).0, "blocked");
        assert_eq!(classify(0, 403, r#"{"error":{"code":"unsupported_country_region_territory"}}"#).0, "blocked");
        assert_eq!(classify(6, 0, "").0, "down");
        assert_eq!(classify(28, 0, "").0, "down");
    }

    #[test]
    fn transitions_and_overall_state() {
        let mut n = Net::default();
        let h = HOLD_MS;
        assert!(apply(&mut n, vec![probe("anthropic", "ok", 1), probe("openai", "ok", 1)]).is_empty());
        assert!(apply(&mut n, vec![probe("anthropic", "ok", 2), probe("openai", "blocked", 2)]).is_empty());
        let ch = apply(&mut n, vec![probe("anthropic", "ok", 2 + h), probe("openai", "blocked", 2 + h)]);
        assert_eq!(ch, vec![("openai".to_string(), "ok", "blocked", 0)]);
        assert_eq!(overall(&n), "partial");
        assert_eq!(n.probes["openai"].since, 2);
        apply(&mut n, vec![probe("anthropic", "down", 3 * h), probe("openai", "down", 3 * h)]);
        apply(&mut n, vec![probe("anthropic", "down", 4 * h), probe("openai", "down", 4 * h)]);
        assert_eq!((overall(&n), n.probes["openai"].since), ("down", 2), "since stays at the first failure");
        apply(&mut n, vec![probe("anthropic", "ok", 5 * h), probe("openai", "ok", 5 * h)]);
        let ch = apply(&mut n, vec![probe("anthropic", "ok", 6 * h), probe("openai", "ok", 6 * h)]);
        assert_eq!(ch.len(), 2);
        assert!(ch.contains(&("openai".to_string(), "down", "ok", 2)), "recovery carries when it went down");
        assert_eq!((overall(&n), n.since), ("ok", 0));
    }

    // 2026-12-09: ~2,000 state changes in 30 days, most shorter than one probe; a state counts
    // after it held 30 s
    #[test]
    fn short_flaps_do_not_count() {
        let mut n = Net::default();
        apply(&mut n, vec![probe("anthropic", "ok", 0)]);
        assert!(apply(&mut n, vec![probe("anthropic", "down", 30_000)]).is_empty());
        assert_eq!(n.probes["anthropic"].state, "ok", "shown state unchanged while unconfirmed");
        assert!(apply(&mut n, vec![probe("anthropic", "ok", 40_000)]).is_empty(), "back before the hold: no change at all");
        assert!(n.pending.is_empty());
        assert!(apply(&mut n, vec![probe("anthropic", "down", 50_000)]).is_empty());
        assert!(apply(&mut n, vec![probe("anthropic", "down", 60_000)]).is_empty());
        let ch = apply(&mut n, vec![probe("anthropic", "down", 80_000)]);
        assert_eq!(ch, vec![("anthropic".to_string(), "ok", "down", 0)]);
        assert_eq!(n.probes["anthropic"].since, 50_000, "down since it was first seen");
        assert_eq!(n.flips["anthropic"].len(), 1);
    }

    // 2026-12-24: 30-60 s IPv6/DNS blips on home Wi-Fi raised "network down" every day or two
    #[test]
    fn a_loss_is_notified_after_two_minutes_and_its_recovery_only_then() {
        let mut n = Net::default();
        apply(&mut n, vec![probe("anthropic", "ok", 0), probe("openai", "ok", 0)]);
        apply(&mut n, vec![probe("anthropic", "down", 10_000), probe("openai", "ok", 10_000)]);
        apply(&mut n, vec![probe("anthropic", "down", 40_000), probe("openai", "ok", 40_000)]);
        assert_eq!(n.probes["anthropic"].state, "down");
        assert!(due_alerts(&mut n, 60_000).is_empty(), "down for 50 s: no notification");
        let ch = {
            apply(&mut n, vec![probe("anthropic", "ok", 70_000), probe("openai", "ok", 70_000)]);
            apply(&mut n, vec![probe("anthropic", "ok", 100_000), probe("openai", "ok", 100_000)])
        };
        assert_eq!(ch.len(), 1);
        assert!(recovered_alerts(&mut n, &["anthropic".into()]).is_empty(), "never notified: no recovery notice");

        apply(&mut n, vec![probe("openai", "blocked", 200_000), probe("anthropic", "ok", 200_000)]);
        apply(&mut n, vec![probe("openai", "blocked", 230_000), probe("anthropic", "ok", 230_000)]);
        assert!(due_alerts(&mut n, 300_000).is_empty());
        assert_eq!(due_alerts(&mut n, 320_000), vec!["openai".to_string()]);
        assert!(due_alerts(&mut n, 330_000).is_empty(), "notified once");
        assert_eq!(recovered_alerts(&mut n, &["openai".into()]), vec!["openai".to_string()]);
        assert!(n.alerted.is_empty());
    }

    fn err(status: i64, msg: &str, at: i64) -> crate::session::ErrInfo {
        crate::session::ErrInfo { status: Some(status), message: msg.into(), provider: Some("anthropic".into()), model: None, at }
    }

    // 2026-12-09: three 403s in a row, then omp's own retry succeeded two minutes later; the
    // board showed ERR for those minutes
    #[test]
    fn omp_retrying_on_its_own_is_not_stopped() {
        let e = err(403, "Request not allowed", 1_000);
        assert!(self_retrying("omp", &e, 1_000 + 60_000));
        assert!(!self_retrying("omp", &e, 1_000 + SELF_RETRY_MS));
        assert!(!self_retrying("claude", &e, 2_000));
        assert!(!self_retrying("omp", &err(401, "token expired", 1_000), 2_000));
    }

    // 2026-12-07: a 403 after a background result was left standing for 12 hours
    #[test]
    fn a_standing_403_is_retried_once_the_provider_is_reachable() {
        let e = err(403, "Request not allowed", 0);
        assert!(stale_network_error(&e, true, SELF_RETRY_MS));
        assert!(!stale_network_error(&e, false, SELF_RETRY_MS), "provider still blocked");
        assert!(!stale_network_error(&e, true, 1_000), "omp may still retry");
        assert!(!stale_network_error(&err(429, "Rate limit reached", 0), true, SELF_RETRY_MS));
    }

    #[test]
    fn only_network_errors_are_retried() {
        assert!(network_class(None, "Connection error."));
        assert!(network_class(None, "ECONNRESET: The socket connection was closed unexpectedly"));
        assert!(network_class(Some(403), "Request not allowed"));
        assert!(network_class(Some(503), "Service unavailable"));
        assert!(!network_class(Some(429), "Rate limit reached"));
        assert!(!network_class(Some(401), "Your access token could not be refreshed"));
        assert!(!network_class(Some(400), "invalid_request_error"));
        assert_eq!(provider_of("omp", Some("openai-codex/gpt-5.5")), Some("openai"));
        assert_eq!(provider_of("omp", Some("zai/glm-5.1")), Some("zai"));
        assert_eq!(provider_of("claude", None), Some("anthropic"));
    }
}
