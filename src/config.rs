//! Machine configuration: `config.toml` in the config directory (Linux
//! `$XDG_CONFIG_HOME/adash` or `~/.config/adash`; macOS `~/Library/Application Support/adash`
//! unless `XDG_CONFIG_HOME` is set). Every key is optional. `adash config init` writes a
//! commented default; `adash config path` prints where it is read from.
//!
//! Project data (projects, local tasks, cache TTL table, phone logins) stays in
//! `meta.yaml`, which the dashboard edits.
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default, rename_all = "camelCase")]
pub struct Config {
    /// HTTP port (env `ADASH_PORT` wins).
    pub port: u16,
    /// Agent harnesses adash looks for; a disabled one is never matched to a terminal.
    pub harnesses: BTreeMap<String, bool>,
    pub terminal: Terminal,
    pub notifications: Notifications,
    pub open: Open,
    pub reports: Reports,
    pub magi: Magi,
    pub network: Network,
    pub mobile: Mobile,
    pub launch: Launch,
    pub restart: Restart,
    pub retry: RetryCfg,
    #[serde(skip_serializing_if = "ReviewCfg::is_default")]
    pub review: ReviewCfg,
    pub sleep: Sleep,
    pub theme: ThemeDefaults,
    pub tasks: Tasks,
    /// other adash hosts whose agents this dashboard shows (off when no peer is listed)
    #[serde(skip_serializing_if = "Remote::is_default")]
    pub remote: Remote,
    pub workflow: Workflow,
}

/// `[workflow]`: native workflows.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct Workflow {
    /// `[workflow.suggestion]`: automatic workflow suggestions (each one waits for approval)
    pub suggestion: Suggestion,
}

/// How adash suggests workflows. Read through [`suggestion`], written through
/// [`save_suggestion`]; both refuse a policy that does not validate (no fallback to enabled).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct Suggestion {
    /// `off` | `conservative` | `adaptive` | `proactive`
    pub mode: String,
    /// `balanced` | `speed` | `cost` | `quality`
    pub strategy: String,
    /// reuse open agents before proposing new ones
    pub prefer_existing_sessions: bool,
    /// suggestions may propose new sessions (started only after approval)
    pub allow_new_sessions: bool,
    /// agents one suggested workflow runs at once (1..=32)
    pub max_parallel: usize,
    /// learn from past suggestions and their outcomes; false = current state only
    pub learn_from_history: bool,
}

impl Default for Suggestion {
    fn default() -> Self {
        Suggestion {
            mode: "adaptive".into(),
            strategy: "balanced".into(),
            prefer_existing_sessions: true,
            allow_new_sessions: true,
            max_parallel: 4,
            learn_from_history: true,
        }
    }
}

pub const SUGGESTION_MODES: [&str; 4] = ["off", "conservative", "adaptive", "proactive"];
pub const SUGGESTION_STRATEGIES: [&str; 4] = ["balanced", "speed", "cost", "quality"];
pub const SUGGESTION_MAX_PARALLEL: usize = 32;
pub(crate) const SUGGESTION_KEYS: [&str; 6] = ["mode", "strategy", "preferExistingSessions", "allowNewSessions", "maxParallel", "learnFromHistory"];

impl Suggestion {
    /// Err names the first value outside its range.
    pub fn validate(&self) -> crate::util::Res<()> {
        if !SUGGESTION_MODES.contains(&self.mode.as_str()) {
            return Err(format!("workflow.suggestion.mode {:?} is not one of {}", self.mode, SUGGESTION_MODES.join(", ")));
        }
        if !SUGGESTION_STRATEGIES.contains(&self.strategy.as_str()) {
            return Err(format!("workflow.suggestion.strategy {:?} is not one of {}", self.strategy, SUGGESTION_STRATEGIES.join(", ")));
        }
        if !(1..=SUGGESTION_MAX_PARALLEL).contains(&self.max_parallel) {
            return Err(format!("workflow.suggestion.maxParallel {} is outside 1..={SUGGESTION_MAX_PARALLEL}", self.max_parallel));
        }
        Ok(())
    }
}

/// `[remote]`: agents of other adash hosts, listed through a unix socket per peer.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct Remote {
    /// `[{ label = "laptop", socket = "~/.local/state/laptop-adash.sock" }]`
    pub peers: Vec<RemotePeer>,
    /// seconds between agent lists per peer
    #[serde(alias = "poll_secs")]
    pub poll_secs: u64,
}

impl Default for Remote {
    fn default() -> Self {
        Remote { peers: vec![], poll_secs: 15 }
    }
}

impl Remote {
    fn is_default(&self) -> bool {
        *self == Remote::default()
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct RemotePeer {
    /// shown on the peer's agents and in their keys (`label/handle`)
    pub label: String,
    /// unix socket answering `{"op": …}` lines (a leading `~/` is expanded)
    pub socket: String,
}

/// Your tasks ("내 할 일"): local (`meta.yaml`), Morgen or ClickUp (one list for every host).
#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default, rename_all = "camelCase")]
pub struct Tasks {
    /// `clickup` | `morgen` | `local`; unset: morgen when its credentials file exists, else local
    pub backend: Option<String>,
    /// this host in the task link lines (`adash: host=<label> …`); unset: the short hostname
    #[serde(alias = "host_label")]
    pub host_label: Option<String>,
    /// seconds between list calls (minimum 60 for Morgen, 30 for ClickUp); the refresh button lists sooner
    #[serde(alias = "refresh_secs")]
    pub refresh_secs: u64,
    /// Morgen credentials (`{"api_key": "…"}`); unset: ~/.config/morgen-skill/credentials.json
    pub credentials: Option<String>,
    /// IANA time zone of due dates written from adash (and of ClickUp due days); unset: floating
    /// for Morgen, this machine's zone for ClickUp
    #[serde(alias = "time_zone")]
    pub time_zone: Option<String>,
    /// ClickUp lists whose open tasks are listed (new tasks go to the first)
    #[serde(alias = "clickup_lists", deserialize_with = "ids")]
    pub clickup_lists: Vec<String>,
    /// ClickUp user the listed tasks are assigned to (and new tasks get)
    #[serde(alias = "clickup_user", deserialize_with = "id")]
    pub clickup_user: String,
    /// ClickUp token file (TOML, `[auth] token`); unset: ~/.config/clickup-cli/config.toml
    #[serde(alias = "clickup_credentials")]
    pub clickup_credentials: Option<String>,
    /// program run with a JSON event on stdin when an attached agent waits, fails, ends or is attached
    #[serde(alias = "notify_command")]
    pub notify_command: Vec<String>,
    /// ClickUp status names of the two agent stages (matched without case)
    #[serde(alias = "agent_statuses")]
    pub agent_statuses: AgentStatuses,
}

/// `[tasks] agentStatuses = { working = "…", waiting = "…" }`
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(default)]
pub struct AgentStatuses {
    /// the status of a task while its agent works
    pub working: String,
    /// the status of a task whose agent ended its turn, waits for you or stopped on an error
    pub waiting: String,
}

impl Default for AgentStatuses {
    fn default() -> Self {
        AgentStatuses { working: "에이전트 작업 중".into(), waiting: "검토 대기".into() }
    }
}

impl Default for Tasks {
    fn default() -> Self {
        Tasks {
            backend: None,
            host_label: None,
            refresh_secs: 300,
            credentials: None,
            time_zone: None,
            clickup_lists: vec![],
            clickup_user: String::new(),
            clickup_credentials: None,
            notify_command: Vec::new(),
            agent_statuses: AgentStatuses::default(),
        }
    }
}

/// A ClickUp id written as a string or a number.
#[derive(Deserialize)]
#[serde(untagged)]
enum Id {
    S(String),
    N(u64),
}

impl Id {
    fn text(self) -> String {
        match self {
            Id::S(s) => s.trim().to_string(),
            Id::N(n) => n.to_string(),
        }
    }
}

fn id<'de, D: serde::Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    Ok(Id::deserialize(d)?.text())
}

fn ids<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<String>, D::Error> {
    Ok(Vec::<Id>::deserialize(d)?.into_iter().map(Id::text).filter(|s| !s.is_empty()).collect())
}

/// Review rounds (`adash review`).
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct ReviewCfg {
    /// the delivery script for briefs (peer-agent-review interface); unset: found under the harnesses' skills
    pub script: Option<String>,
    /// reviewers used when `--reviewers` is not given (none: it must be given)
    pub reviewers: Vec<String>,
    /// reviewer names refused (case-insensitive substrings)
    pub deny: Vec<String>,
}

impl ReviewCfg {
    fn is_default(&self) -> bool {
        *self == ReviewCfg::default()
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct RetryCfg {
    /// message sent to retry Claude Code, Codex and Antigravity after an error (they have no
    /// retry key); unset = "continue" with an English UI, "계속 진행해" with a Korean one
    pub message: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default, rename_all = "camelCase")]
pub struct Sleep {
    /// close agents that sat done/idle for `afterHours` (the session stays; a message reopens it)
    pub enabled: bool,
    pub after_hours: u32,
    /// agents put to sleep per harness in one round (every 30 min); 0 = all that are due
    pub per_round: u32,
}

impl Default for Sleep {
    fn default() -> Self {
        Sleep { enabled: true, after_hours: 24, per_round: 0 }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct Restart {
    /// restart idle agents on the same session as soon as their harness was updated
    pub auto_outdated: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default, rename_all = "camelCase")]
pub struct Launch {
    /// Agents the dashboard starts accept their harness's "trust this folder?" screen (you chose
    /// the folder); per launch it can be turned off.
    pub auto_trust: bool,
    /// Per-harness model and effort the launch dialogs start with (`omp = { model = "…", effort = "…" }`);
    /// a harness not named here uses its own default.
    pub defaults: BTreeMap<String, LaunchDefault>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct LaunchDefault {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
}

impl Default for Launch {
    fn default() -> Self {
        Launch { auto_trust: true, defaults: BTreeMap::new() }
    }
}

/// Themes a device uses until it picks its own (per device, in the browser).
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct ThemeDefaults {
    /// unset: dark (adash dark)
    pub dark: Option<String>,
    /// unset: catppuccin-latte
    pub light: Option<String>,
}

impl ThemeDefaults {
    pub fn dark(&self) -> &str {
        self.dark.as_deref().unwrap_or("dark")
    }
    pub fn light(&self) -> &str {
        self.light.as_deref().unwrap_or("catppuccin-latte")
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default, rename_all = "camelCase")]
pub struct Terminal {
    /// Emulator opened by "open terminal" when no tmux client is attached (env `ADASH_TERMINAL`
    /// wins). `auto`: `$TERMINAL`, then the first installed of x-terminal-emulator, ghostty,
    /// kitty, wezterm, alacritty, foot, konsole, gnome-terminal, xfce4-terminal, xterm (macOS:
    /// Ghostty, iTerm, Terminal). A value may carry extra arguments ("kitty --single-instance").
    pub emulator: String,
    /// tmux binary.
    pub tmux: String,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default, rename_all = "camelCase")]
pub struct Notifications {
    /// auto | notify-send | terminal-notifier | osascript | none
    pub backend: String,
    /// turn off the agents' own desktop notifications in adash terminals (adash notifies once)
    pub silence_harness: bool,
    /// minutes a working agent may show no change (session, screen, CPU) before "응답 없음"; 0 = off
    pub stall_minutes: u32,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct Open {
    /// App for Markdown files opened from chat (e.g. `typora`; macOS: an app name such as
    /// `Typora`). Unset: the system default (`xdg-open` / `open`).
    pub markdown_app: Option<String>,
    /// Editor for code and text files opened from chat (e.g. `nvim`). Unset: `$VISUAL`, then
    /// `$EDITOR` when they name a real program; else the system opener.
    pub editor: Option<String>,
    /// Run the editor inside a terminal window; unset: yes for terminal editors (nvim, vim, hx…)
    pub editor_in_terminal: Option<bool>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct Reports {
    /// Chromium-family browser for PDF reports. Unset: searched on PATH (and in /Applications).
    pub chrome: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct Magi {
    /// SKILL.md of a multi-agent review skill named in magi instructions. Unset: the magi
    /// button and `POST /api/magi` are off.
    pub skill: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default, rename_all = "camelCase")]
pub struct Network {
    /// Probe provider reachability and hold adash-initiated sends while unreachable.
    pub enabled: bool,
    /// provider → URL probed (any HTTP answer after TLS = reachable).
    pub probes: BTreeMap<String, String>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default, rename_all = "camelCase")]
pub struct Mobile {
    /// Accept requests that arrive through `tailscale serve` (phone access with device approval).
    pub tailscale: bool,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            port: crate::util::DEFAULT_PORT,
            harnesses: ["omp", "claude", "codex", "antigravity"].iter().map(|h| (h.to_string(), true)).collect(),
            terminal: Terminal::default(),
            notifications: Notifications::default(),
            open: Open::default(),
            reports: Reports::default(),
            magi: Magi::default(),
            network: Network::default(),
            mobile: Mobile::default(),
            launch: Launch::default(),
            restart: Restart::default(),
            retry: RetryCfg::default(),
            review: ReviewCfg::default(),
            sleep: Sleep::default(),
            theme: ThemeDefaults::default(),
            tasks: Tasks::default(),
            remote: Remote::default(),
            workflow: Workflow::default(),
        }
    }
}

impl Default for Terminal {
    fn default() -> Self {
        Terminal { emulator: "auto".into(), tmux: "tmux".into() }
    }
}

impl Default for Notifications {
    fn default() -> Self {
        Notifications { backend: "auto".into(), silence_harness: true, stall_minutes: 10 }
    }
}

impl Default for Network {
    fn default() -> Self {
        Network { enabled: true, probes: crate::network::PROVIDERS.iter().map(|(p, u)| (p.to_string(), u.to_string())).collect() }
    }
}

impl Default for Mobile {
    fn default() -> Self {
        Mobile { tailscale: true }
    }
}

impl Config {
    pub fn harness_enabled(&self, kind: &str) -> bool {
        self.harnesses.get(kind).copied().unwrap_or(true)
    }
}

pub fn path() -> PathBuf {
    crate::platform::config_dir().join("config.toml")
}

/// `config.yaml` → `config.toml` in `dir` (commented, same values); the old file is kept as
/// `config.yaml.migrated`. `Ok(None)`: nothing to convert (no YAML, or TOML already there).
/// A YAML that does not parse is an error and nothing is written.
pub fn migrate_yaml_in(dir: &std::path::Path) -> Result<Option<Config>, String> {
    let (old, new) = (dir.join("config.yaml"), dir.join("config.toml"));
    if new.exists() || !old.exists() {
        return Ok(None);
    }
    let text = std::fs::read_to_string(&old).map_err(|e| format!("{}: {e}", old.display()))?;
    let c: Config = serde_yaml::from_str(&text).map_err(|e| format!("{} does not parse ({e}); fix it or remove it, then retry", old.display()))?;
    let out = config_text(&c);
    // the TOML must read back as the same settings before the YAML is moved aside
    let back: Config = toml::from_str(&out).map_err(|e| format!("converted config does not parse ({e}); {} left unchanged", old.display()))?;
    if !same(&c, &back) {
        return Err(format!("converted config differs from {}; left unchanged", old.display()));
    }
    crate::util::atomic_write(&new, out.as_bytes()).map_err(|e| format!("writing {}: {e}", new.display()))?;
    let kept = old.with_file_name("config.yaml.migrated");
    std::fs::rename(&old, &kept).map_err(|e| format!("keeping {} as {}: {e}", old.display(), kept.display()))?;
    eprintln!("adash: converted {} to {} (old file kept as {})", old.display(), new.display(), kept.display());
    Ok(Some(c))
}

/// Same effective settings (an omitted harness means enabled).
fn same(a: &Config, b: &Config) -> bool {
    let norm = |c: &Config| {
        let mut v = serde_json::to_value(c).unwrap_or_default();
        v["harnesses"] = serde_json::json!(["omp", "claude", "codex", "antigravity"].map(|h| c.harness_enabled(h)));
        v
    };
    norm(a) == norm(b)
}

static CONFIG: LazyLock<Config> = LazyLock::new(|| {
    if cfg!(test) {
        return Config::default();
    }
    match migrate_yaml_in(&crate::platform::config_dir()) {
        Ok(Some(c)) => return c,
        Ok(None) => {}
        Err(e) => {
            eprintln!("adash: {e}; using defaults");
            return Config::default();
        }
    }
    match std::fs::read_to_string(path()) {
        Ok(t) => toml::from_str(&t).unwrap_or_else(|e| {
            eprintln!("adash: {}: {e}; using defaults", path().display());
            Config::default()
        }),
        Err(_) => Config::default(),
    }
});

/// The configuration, read once per process.
/// `[launch.defaults]` read from the file now (the dashboard edits it while running).
pub fn launch_defaults() -> BTreeMap<String, LaunchDefault> {
    if cfg!(test) {
        return BTreeMap::new();
    }
    std::fs::read_to_string(path())
        .ok()
        .and_then(|t| toml::from_str::<Config>(&t).ok())
        .map(|c| c.launch.defaults)
        .unwrap_or_else(|| get().launch.defaults.clone())
}

pub fn get() -> &'static Config {
    &CONFIG
}

/// `config.toml` the live readers and writers use; tests never reach the real one.
fn live_path() -> PathBuf {
    if cfg!(test) {
        return std::env::temp_dir().join(format!("adash-config-test-{}", std::process::id())).join("config.toml");
    }
    path()
}

/// Exclusive write lock on `config.toml`: a process mutex plus `flock` beside the file, held
/// while a writer reads, checks and replaces it, so no edit is lost to a concurrent one.
struct WriteLock {
    _process: std::sync::MutexGuard<'static, ()>,
    #[cfg(unix)]
    _file: std::fs::File,
}

fn write_lock(p: &Path) -> crate::util::Res<WriteLock> {
    static PROCESS: Mutex<()> = Mutex::new(());
    let process = PROCESS.lock().unwrap_or_else(|e| e.into_inner());
    #[cfg(unix)]
    {
        use std::os::unix::io::AsRawFd;
        let dir = p.parent().ok_or("config path has no directory")?;
        std::fs::create_dir_all(dir).map_err(|e| format!("mkdir {}: {e}", dir.display()))?;
        let lp = dir.join(format!(".{}.lock", p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()));
        let f = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(&lp).map_err(|e| format!("opening {}: {e}", lp.display()))?;
        // SAFETY: flock on a descriptor owned by `f`, which outlives the lock (closing it releases it)
        if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX) } != 0 {
            return Err(format!("locking {}: {}", lp.display(), std::io::Error::last_os_error()));
        }
        Ok(WriteLock { _process: process, _file: f })
    }
    #[cfg(not(unix))]
    {
        let _ = p;
        Ok(WriteLock { _process: process })
    }
}

/// Text of `config.toml`, or the commented default when it does not exist yet.
fn read_or_default(p: &Path) -> crate::util::Res<String> {
    match std::fs::read_to_string(p) {
        Ok(t) => Ok(t),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(default_text()),
        Err(e) => Err(format!("{}: {e}", p.display())),
    }
}

/// `[workflow.suggestion]` of `config.toml` text: the whole file must parse, the table may hold
/// only its known keys and the values must validate.
fn suggestion_from_text(text: &str) -> crate::util::Res<Suggestion> {
    let c: Config = toml::from_str(text).map_err(|e| e.to_string())?;
    let raw: toml::Table = toml::from_str(text).map_err(|e| e.to_string())?;
    if let Some(w) = raw.get("workflow") {
        let w = w.as_table().ok_or("workflow must be a table")?;
        if let Some(s) = w.get("suggestion") {
            let s = s.as_table().ok_or("workflow.suggestion must be a table")?;
            if let Some(k) = s.keys().find(|k| !SUGGESTION_KEYS.contains(&k.as_str())) {
                return Err(format!("workflow.suggestion: unknown key {k} (known: {})", SUGGESTION_KEYS.join(", ")));
            }
        }
    }
    c.workflow.suggestion.validate()?;
    Ok(c.workflow.suggestion)
}

/// File identity of `config.toml`: None while it does not exist.
type Stamp = Option<(u64, Option<std::time::SystemTime>, u64, u64)>;

fn stamp(p: &Path) -> crate::util::Res<Stamp> {
    match std::fs::metadata(p) {
        Ok(m) => {
            #[cfg(unix)]
            let (dev, ino) = {
                use std::os::unix::fs::MetadataExt;
                (m.dev(), m.ino())
            };
            #[cfg(not(unix))]
            let (dev, ino) = (0, 0);
            Ok(Some((m.len(), m.modified().ok(), dev, ino)))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: {e}", p.display())),
    }
}

type SuggestionCache = Mutex<Option<(PathBuf, Stamp, crate::util::Res<Suggestion>)>>;
static SUGGESTION: SuggestionCache = Mutex::new(None);

fn suggestion_in(p: &Path) -> crate::util::Res<Suggestion> {
    let st = stamp(p)?;
    let mut cache = SUGGESTION.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((cp, cs, v)) = cache.as_ref() {
        if cp == p && *cs == st && st.is_some() {
            return v.clone();
        }
    }
    let v = match st {
        None => Ok(Suggestion::default()),
        Some(_) => std::fs::read_to_string(p)
            .map_err(|e| format!("{}: {e}", p.display()))
            .and_then(|t| suggestion_from_text(&t).map_err(|e| format!("{}: {e}", p.display()))),
    };
    *cache = Some((p.to_path_buf(), st, v.clone()));
    v
}

/// `[workflow.suggestion]` as the file says now (the dashboard edits it while running), cached
/// by the file's identity and modification time. Err when the file or the policy is invalid:
/// callers must then suggest nothing.
pub fn suggestion() -> crate::util::Res<Suggestion> {
    suggestion_in(&live_path())
}

/// Replace `[workflow.suggestion]` with `next`, keeping every other line, when the file still
/// holds `expected` (else `revision conflict: …` and nothing is written).
pub fn save_suggestion(expected: &Suggestion, next: &Suggestion) -> crate::util::Res<Suggestion> {
    save_suggestion_in(&live_path(), expected, next)
}

fn save_suggestion_in(p: &Path, expected: &Suggestion, next: &Suggestion) -> crate::util::Res<Suggestion> {
    next.validate()?;
    let _lock = write_lock(p)?;
    let text = read_or_default(p)?;
    let current = suggestion_from_text(&text).map_err(|e| format!("{}: {e}", p.display()))?;
    if current != *expected {
        return Err(format!(
            "revision conflict: workflow.suggestion changed since it was read (now mode {}, strategy {}, maxParallel {}); reload and retry",
            current.mode, current.strategy, current.max_parallel
        ));
    }
    if current == *next {
        return Ok(current);
    }
    let before: Config = toml::from_str(&text).map_err(|e| format!("{}: {e}", p.display()))?;
    let lines = [
        ("mode", q(&next.mode)),
        ("strategy", q(&next.strategy)),
        ("preferExistingSessions", next.prefer_existing_sessions.to_string()),
        ("allowNewSessions", next.allow_new_sessions.to_string()),
        ("maxParallel", next.max_parallel.to_string()),
        ("learnFromHistory", next.learn_from_history.to_string()),
    ];
    // reversed: keys missing from the table are inserted right under its header
    let out = lines.iter().rev().fold(text, |t, (k, v)| set_line(&t, "workflow.suggestion", k, Some(format!("{k} = {v}"))));
    let after: Config = toml::from_str(&out).map_err(|e| format!("edited config does not parse ({e}); left unchanged"))?;
    let mut expect = before;
    expect.workflow.suggestion = next.clone();
    if !same(&expect, &after) || suggestion_from_text(&out).as_ref() != Ok(next) {
        return Err("editing config.toml would change other settings; left unchanged".into());
    }
    crate::util::atomic_write(p, out.as_bytes())?;
    Ok(next.clone())
}

pub const SCHEMA_URL: &str = "https://raw.githubusercontent.com/Axect/adash/main/docs/schema/config.schema.json";

fn q(s: &str) -> String {
    toml::Value::String(s.to_string()).to_string()
}

/// Commented `config.toml` holding the values of `c` (unset optional keys stay commented).
pub fn config_text(c: &Config) -> String {
    let d = Config::default();
    let opt = |key: &str, v: &Option<String>, example: &str| match v {
        Some(x) => format!("{key} = {}\n", q(x)),
        None => format!("# {key} = {}\n", q(example)),
    };
    let harnesses: String = ["omp", "claude", "codex", "antigravity"].iter().map(|h| format!("{h} = {}\n", c.harness_enabled(h))).collect();
    let probes: String = c.network.probes.iter().map(|(k, v)| format!("{} = {}\n", q(k), q(v))).collect();
    let _ = d;
    format!(
        "#:schema {SCHEMA_URL}\n\
         # adash configuration. Every key is optional; delete what you do not change.\n\
         # Project data (projects, tasks, cache TTLs, phone logins) lives in meta.yaml.\n\
         \n\
         # HTTP port of the dashboard (env ADASH_PORT wins).\n\
         port = {port}\n\
         \n\
         # Agent harnesses to recognize. A disabled harness is never matched to a terminal.\n\
         [harnesses]\n{harnesses}\
         \n\
         [terminal]\n\
         # opened by \"open terminal\" when no tmux client is attached (env ADASH_TERMINAL wins);\n\
         # auto = $TERMINAL, then the first installed of x-terminal-emulator, ghostty, kitty, wezterm,\n\
         # alacritty, foot, konsole, gnome-terminal, xfce4-terminal, xterm (macOS: Ghostty, iTerm, Terminal)\n\
         emulator = {emu}\n\
         tmux = {tmux}\n\
         \n\
         [notifications]\n\
         # auto | notify-send | terminal-notifier | osascript | none\n\
         backend = {backend}\n\
         # turn off omp / Claude Code / Codex desktop notifications in adash terminals, so each\n\
         # event notifies once (from adash); agents outside adash keep theirs\n\
         silenceHarness = {silence}\n\
         # minutes a working agent may show no change (session, screen, CPU) before it is flagged; 0 = off\n\
         stallMinutes = {stall}\n\
         \n\
         [open]\n\
         # app for Markdown files opened from chat; unset = system default\n\
         {md}\
         # editor for code and text files opened from chat; unset = $VISUAL / $EDITOR, else system default\n\
         {editor}\
         \n\
         [reports]\n\
         # Chromium-family browser for PDF reports; unset = search PATH\n\
         {chrome}\
         \n\
         [magi]\n\
         # SKILL.md of a multi-agent review skill; unset = magi feature off\n\
         {skill}\
         \n\
         [network]\n\
         # probe providers and hold automatic sends while they are unreachable\n\
         enabled = {net}\n\
         \n\
         [network.probes]\n{probes}\
         \n\
         [mobile]\n\
         # accept phones through `tailscale serve` (each device needs approval)\n\
         tailscale = {ts}\n\
         \n\
         [launch]\n\
         # agents started from the dashboard accept the harness's \"trust this folder?\" screen\n\
         autoTrust = {autotrust}\n\
         \n\
         [launch.defaults]\n\
         # model and effort the launch dialogs start with, per harness (unset: the harness's own default)\n\
         # omp = {{ model = \"anthropic/claude-opus-5-5\", effort = \"medium\" }}\n\
         \n\
         [restart]\n\
         # restart idle agents (same session) as soon as their harness was updated\n\
         autoOutdated = {autoout}\n\
         \n\
         [retry]\n\
         # message that retries Claude Code, Codex and Antigravity after an error (no retry key);\n\
         # unset: \"continue\" with an English UI, \"계속 진행해\" with a Korean one\n\
         {retrymsg}\
         \n\
         [sleep]\n\
         # close agents idle (done) longer than afterHours; a message, an answer or \"다시 열기\" reopens them\n\
         enabled = {sleepon}\n\
         afterHours = {sleeph}\n\
         # per harness per round (every 30 min); 0 = every agent that is due\n\
         perRound = {sleepn}\n\
         \n\
         [theme]\n\
         # themes a device uses until it picks its own (`adash theme list`)\n\
         {tdark}\
         {tlight}\
         \n\
         [tasks]\n\
         # your tasks: \"clickup\" or \"morgen\" (one list for every host, read and written through their API)\n\
         # or \"local\" (meta.yaml); unset = morgen when its credentials file exists, else local\n\
         {tbackend}\
         # this host in the agent links recorded on a task (adash: host=<label> handle=… at=…); unset = hostname\n\
         {thost}\
         # seconds between list calls (the refresh button lists sooner). Morgen: min 60 (100 points per\n\
         # 15 min, a list costs 10); ClickUp: min 30, 60 suggested (100 requests per minute per token)\n\
         refreshSecs = {trefresh}\n\
         # Morgen API key file ({{\"api_key\": \"…\"}}); unset = ~/.config/morgen-skill/credentials.json\n\
         {tcreds}\
         # IANA time zone of due dates; unset = floating (Morgen) / this machine's zone (ClickUp)\n\
         {ttz}\
         # ClickUp: lists to show (new tasks go to the first), the user they are assigned to, token file\n\
         clickupLists = [{tlists}]\n\
         clickupUser = {tuser}\n\
         {tccreds}\
         # ClickUp statuses of a task while its agent works and once it waits for you (matched without\n\
         # case; a status missing on the list is skipped), e.g. {{ working = \"in progress\", waiting = \"검토 대기\" }}\n\
         agentStatuses = {{ working = {twork}, waiting = {twait} }}\n\
         # run with a JSON event on stdin when an agent attached to a ClickUp task waits, fails, ends or\n\
         # is attached: {{\"event\", \"taskId\", \"taskTitle\", \"taskUrl\", \"host\", \"handle\", \"agentName\", \"snippet\"}}\n\
         {tnotify}\
         \n\
         [remote]\n\
         # agents of other adash hosts, each listed through a unix socket (`ls`, `read`, `tell`, `answer`,\n\
         # `close`); shown with the host's label and acted on only through that socket. Unset = off\n\
         {rpeers}\
         # seconds between agent lists per host (default 15)\n\
         {rpoll}\
         \n\
         [workflow.suggestion]\n\
         # workflows adash suggests from your agents and workflow history; each one waits for your approval\n\
         # off | conservative | adaptive | proactive\n\
         mode = {wmode}\n\
         # balanced | speed | cost | quality\n\
         strategy = {wstrategy}\n\
         # reuse agents that are already open before proposing new ones\n\
         preferExistingSessions = {wexisting}\n\
         # suggestions may propose new sessions (started only after you approve)\n\
         allowNewSessions = {wnew}\n\
         # agents one suggested workflow runs at once (1 to 32)\n\
         maxParallel = {wpar}\n\
         # learn from past suggestions and their outcomes; false = the current state only\n\
         learnFromHistory = {whist}\n",
        port = c.port,
        emu = q(&c.terminal.emulator),
        tmux = q(&c.terminal.tmux),
        backend = q(&c.notifications.backend),
        silence = c.notifications.silence_harness,
        stall = c.notifications.stall_minutes,
        md = opt("markdownApp", &c.open.markdown_app, "typora"),
        editor = opt("editor", &c.open.editor, "nvim"),
        chrome = opt("chrome", &c.reports.chrome, "/usr/bin/chromium"),
        skill = opt("skill", &c.magi.skill, "~/skills/magi-research/SKILL.md"),
        net = c.network.enabled,
        ts = c.mobile.tailscale,
        autotrust = c.launch.auto_trust,
        autoout = c.restart.auto_outdated,
        retrymsg = opt("message", &c.retry.message, "continue"),
        sleepon = c.sleep.enabled,
        sleeph = c.sleep.after_hours,
        sleepn = c.sleep.per_round,
        tdark = opt("dark", &c.theme.dark, "dark"),
        tlight = opt("light", &c.theme.light, "catppuccin-latte"),
        tbackend = opt("backend", &c.tasks.backend, "morgen"),
        thost = opt("hostLabel", &c.tasks.host_label, "laptop"),
        trefresh = c.tasks.refresh_secs,
        tcreds = opt("credentials", &c.tasks.credentials, "~/.config/morgen-skill/credentials.json"),
        ttz = opt("timeZone", &c.tasks.time_zone, "Asia/Shanghai"),
        tlists = c.tasks.clickup_lists.iter().map(|l| q(l)).collect::<Vec<_>>().join(", "),
        tuser = q(&c.tasks.clickup_user),
        tccreds = opt("clickupCredentials", &c.tasks.clickup_credentials, "~/.config/clickup-cli/config.toml"),
        tnotify = if c.tasks.notify_command.is_empty() {
            "# notifyCommand = [\"ssh\", \"-o\", \"BatchMode=yes\", \"server\", \"~/.local/bin/notify-agent\"]\n".to_string()
        } else {
            format!("notifyCommand = [{}]\n", c.tasks.notify_command.iter().map(|a| q(a)).collect::<Vec<_>>().join(", "))
        },
        twork = q(&c.tasks.agent_statuses.working),
        twait = q(&c.tasks.agent_statuses.waiting),
        rpeers = if c.remote.peers.is_empty() {
            "# peers = [{ label = \"laptop\", socket = \"~/.local/state/laptop-adash.sock\" }]\n".to_string()
        } else {
            format!(
                "peers = [{}]\n",
                c.remote.peers.iter().map(|p| format!("{{ label = {}, socket = {} }}", q(&p.label), q(&p.socket))).collect::<Vec<_>>().join(", ")
            )
        },
        rpoll = if c.remote.is_default() { "# pollSecs = 15\n".to_string() } else { format!("pollSecs = {}\n", c.remote.poll_secs) },
        wmode = q(&c.workflow.suggestion.mode),
        wstrategy = q(&c.workflow.suggestion.strategy),
        wexisting = c.workflow.suggestion.prefer_existing_sessions,
        wnew = c.workflow.suggestion.allow_new_sessions,
        wpar = c.workflow.suggestion.max_parallel,
        whist = c.workflow.suggestion.learn_from_history,
    )
}

/// Set `[theme] dark|light = name` in `config.toml`, keeping every other line (the file is
/// created from the commented template when missing). The result must parse with the other
/// settings unchanged.
pub fn set_theme_default(dark: bool, name: &str) -> Result<std::path::PathBuf, String> {
    set_theme_default_in(&path(), dark, name)
}

/// `section` / `key` set to `line` (None removes it) in `config.toml` text, every other line kept.
fn set_line(text: &str, section: &str, key: &str, line: Option<String>) -> String {
    let mut lines: Vec<String> = text.lines().map(String::from).collect();
    let head = format!("[{section}]");
    match lines.iter().position(|l| l.trim() == head) {
        Some(i) => {
            let end = lines.iter().skip(i + 1).position(|l| l.trim_start().starts_with('[')).map_or(lines.len(), |n| i + 1 + n);
            let live = |j: usize| {
                let t = lines[j].trim_start();
                t.starts_with(key) && t[key.len()..].trim_start().starts_with('=')
            };
            match ((i + 1..end).find(|&j| live(j)), line) {
                (Some(j), Some(l)) => lines[j] = l,
                (Some(j), None) => {
                    lines.remove(j);
                }
                (None, Some(l)) => lines.insert(i + 1, l),
                (None, None) => {}
            }
        }
        None => {
            if let Some(l) = line {
                lines.push(String::new());
                lines.push(head);
                lines.push(l);
            }
        }
    }
    lines.join("\n") + "\n"
}

/// Set (or with neither model nor effort, remove) `[launch.defaults] <harness>` in `config.toml`.
pub fn set_launch_default(harness: &str, d: &LaunchDefault) -> Result<std::path::PathBuf, String> {
    set_launch_default_in(&path(), harness, d)
}

fn set_launch_default_in(p: &std::path::Path, harness: &str, d: &LaunchDefault) -> Result<std::path::PathBuf, String> {
    if !matches!(harness, "omp" | "claude" | "codex" | "antigravity") {
        return Err(format!("unknown harness {harness}"));
    }
    let _lock = write_lock(p)?;
    let text = read_or_default(p)?;
    let before: Config = toml::from_str(&text).map_err(|e| format!("{}: {e}", p.display()))?;
    let parts: Vec<String> = [("model", &d.model), ("effort", &d.effort)].iter().filter_map(|(k, v)| v.as_ref().map(|v| format!("{k} = {}", q(v)))).collect();
    let line = (!parts.is_empty()).then(|| format!("{harness} = {{ {} }}", parts.join(", ")));
    let out = set_line(&text, "launch.defaults", harness, line);
    let after: Config = toml::from_str(&out).map_err(|e| format!("edited config does not parse ({e}); left unchanged"))?;
    let mut expect = before.clone();
    if d.model.is_some() || d.effort.is_some() {
        expect.launch.defaults.insert(harness.to_string(), d.clone());
    } else {
        expect.launch.defaults.remove(harness);
    }
    if !same(&expect, &after) {
        return Err("editing config.toml would change other settings; left unchanged".into());
    }
    crate::util::atomic_write(p, out.as_bytes()).map_err(|e| e.to_string())?;
    Ok(p.to_path_buf())
}

fn set_theme_default_in(p: &std::path::Path, dark: bool, name: &str) -> Result<std::path::PathBuf, String> {
    let p = p.to_path_buf();
    let _lock = write_lock(&p)?;
    let text = read_or_default(&p)?;
    let before: Config = toml::from_str(&text).map_err(|e| format!("{}: {e}", p.display()))?;
    let key = if dark { "dark" } else { "light" };
    let line = format!("{key} = {}", q(name));
    let mut lines: Vec<String> = text.lines().map(String::from).collect();
    let start = lines.iter().position(|l| l.trim() == "[theme]");
    match start {
        Some(i) => {
            let end = lines.iter().skip(i + 1).position(|l| l.trim_start().starts_with('[')).map_or(lines.len(), |n| i + 1 + n);
            let k = (i + 1..end).find(|&j| {
                let t = lines[j].trim_start().trim_start_matches('#').trim_start();
                t.starts_with(key) && t[key.len()..].trim_start().starts_with('=')
            });
            match k {
                Some(j) => lines[j] = line,
                None => lines.insert(i + 1, line),
            }
        }
        None => {
            lines.push(String::new());
            lines.push("[theme]".into());
            lines.push(line);
        }
    }
    let out = lines.join("\n") + "\n";
    let after: Config = toml::from_str(&out).map_err(|e| format!("edited config does not parse ({e}); left unchanged"))?;
    let mut expect = before.clone();
    if dark {
        expect.theme.dark = Some(name.to_string());
    } else {
        expect.theme.light = Some(name.to_string());
    }
    if !same(&expect, &after) {
        return Err("editing config.toml would change other settings; left unchanged".into());
    }
    crate::util::atomic_write(&p, out.as_bytes()).map_err(|e| e.to_string())?;
    Ok(p)
}

/// Commented default `config.toml`.
pub fn default_text() -> String {
    config_text(&Config::default())
}

/// JSON Schema of `config.toml`.
pub fn schema() -> serde_json::Value {
    use serde_json::json;
    let s = |d: &str| json!({"type": "string", "description": d});
    let mut schema = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "title": "adash config.toml",
        "type": "object",
        "additionalProperties": false,
        "properties": {
            "port": {"type": "integer", "minimum": 1, "maximum": 65535, "description": "HTTP port (env ADASH_PORT wins)"},
            "harnesses": {"type": "object", "additionalProperties": false, "properties": {"omp": {"type": "boolean"}, "claude": {"type": "boolean"}, "codex": {"type": "boolean"}, "antigravity": {"type": "boolean"}}},
            "terminal": {"type": "object", "additionalProperties": false, "properties": {"emulator": s("auto, or an emulator command such as ghostty / \"kitty --single-instance\""), "tmux": s("tmux binary")}},
            "notifications": {"type": "object", "additionalProperties": false, "properties": {"backend": {"enum": ["auto", "notify-send", "terminal-notifier", "osascript", "none"]}, "silenceHarness": {"type": "boolean"}, "stallMinutes": {"type": "integer", "minimum": 0}}},
            "open": {"type": "object", "additionalProperties": false, "properties": {"markdownApp": s("app for Markdown files opened from chat"), "editor": s("editor for code and text files opened from chat"), "editorInTerminal": {"type": "boolean"}}},
            "reports": {"type": "object", "additionalProperties": false, "properties": {"chrome": s("Chromium-family browser for PDF reports")}},
            "magi": {"type": "object", "additionalProperties": false, "properties": {"skill": s("SKILL.md of a multi-agent review skill; unset = magi off")}},
            "network": {"type": "object", "additionalProperties": false, "properties": {"enabled": {"type": "boolean"}, "probes": {"type": "object", "additionalProperties": {"type": "string", "format": "uri"}}}},
            "mobile": {"type": "object", "additionalProperties": false, "properties": {"tailscale": {"type": "boolean"}}},
            "launch": {"type": "object", "additionalProperties": false, "properties": {"autoTrust": {"type": "boolean"}, "defaults": {"type": "object", "description": "model and effort the launch dialogs start with, per harness (omp, claude, codex, antigravity)", "additionalProperties": {"type": "object", "additionalProperties": false, "properties": {"model": s("model id from the launch catalog"), "effort": s("effort level")}}}}},
            "restart": {"type": "object", "additionalProperties": false, "properties": {"autoOutdated": {"type": "boolean"}}},
            "review": {"type": "object", "additionalProperties": false, "properties": {"script": s("delivery script for review briefs, peer-agent-review interface (default: found under ~/.claude, ~/.agents or ~/.omp skills)"), "reviewers": {"type": "array", "items": {"type": "string"}, "description": "reviewers used when --reviewers is not given (default none)"}, "deny": {"type": "array", "items": {"type": "string"}, "description": "reviewer names refused, case-insensitive substrings (default none)"}}},
            "retry": {"type": "object", "additionalProperties": false, "properties": {"message": s("message that retries harnesses without a retry key; unset = \"continue\" (English UI) / \"계속 진행해\" (Korean UI)")}},
            "sleep": {"type": "object", "additionalProperties": false, "properties": {"enabled": {"type": "boolean"}, "afterHours": {"type": "integer", "minimum": 1}, "perRound": {"type": "integer", "minimum": 0}}},
            "theme": {"type": "object", "additionalProperties": false, "properties": {"dark": s("theme for dark mode (default dark, adash dark)"), "light": s("theme for light mode (default catppuccin-latte)")}},
            "tasks": {"type": "object", "additionalProperties": false, "properties": {
                "backend": {"enum": ["clickup", "morgen", "local"], "description": "your tasks: clickup or morgen (one list for every host) or local (meta.yaml); unset = morgen when its credentials file exists"},
                "hostLabel": s("this host in the agent links recorded on tasks; unset = short hostname"),
                "refreshSecs": {"type": "integer", "minimum": 30, "description": "seconds between list calls (default 300; Morgen min 60, ClickUp min 30, 60 suggested)"},
                "credentials": s("Morgen credentials file {\"api_key\": …}; unset = ~/.config/morgen-skill/credentials.json"),
                "timeZone": s("IANA time zone of due dates; unset = floating (Morgen) / this machine's zone (ClickUp)"),
                "clickupLists": {"type": "array", "items": {"type": ["string", "integer"]}, "description": "ClickUp lists whose open tasks are shown; new tasks go to the first (default none)"},
                "clickupUser": {"type": ["string", "integer"], "description": "ClickUp user id the listed tasks are assigned to (default none: every open task of the lists)"},
                "clickupCredentials": s("ClickUp token file (TOML, [auth] token); unset = ~/.config/clickup-cli/config.toml"),
                "notifyCommand": {"type": "array", "items": {"type": "string"}, "description": "argv run with a JSON event on stdin when an agent attached to a ClickUp task waits, fails, ends or is attached"},
                "agentStatuses": {"type": "object", "additionalProperties": false, "description": "ClickUp status names of the agent stages, matched without case (default { working = \"에이전트 작업 중\", waiting = \"검토 대기\" }), e.g. { working = \"in progress\", waiting = \"검토 대기\" }", "properties": {
                    "working": s("status while the agent works (default 에이전트 작업 중)"),
                    "waiting": s("status once the agent ended its turn, waits for you or stopped on an error (default 검토 대기)")
                }}
            }},
            "remote": {"type": "object", "additionalProperties": false, "properties": {
                "peers": {"type": "array", "description": "other adash hosts whose agents this dashboard shows; unset = off", "items": {"type": "object", "additionalProperties": false, "required": ["label", "socket"], "properties": {
                    "label": s("host label shown on its agents (e.g. laptop)"),
                    "socket": s("unix socket answering one JSON line per request (~/ expanded)")
                }}},
                "pollSecs": {"type": "integer", "minimum": 2, "description": "seconds between agent lists per host (default 15)"}
            }}
        }
    });
    schema["properties"]["workflow"] = json!({"type": "object", "additionalProperties": false, "properties": {
                "suggestion": {"type": "object", "additionalProperties": false, "description": "automatic workflow suggestions; each one waits for your approval", "properties": {
                    "mode": {"enum": SUGGESTION_MODES, "description": "how readily workflows are suggested (default adaptive; off = none)"},
                    "strategy": {"enum": SUGGESTION_STRATEGIES, "description": "what suggestions optimize (default balanced)"},
                    "preferExistingSessions": {"type": "boolean", "description": "reuse open agents before proposing new ones (default true)"},
                    "allowNewSessions": {"type": "boolean", "description": "suggestions may propose new sessions, started only after approval (default true)"},
                    "maxParallel": {"type": "integer", "minimum": 1, "maximum": SUGGESTION_MAX_PARALLEL, "description": "agents one suggested workflow runs at once (default 4)"},
                    "learnFromHistory": {"type": "boolean", "description": "learn from past suggestions and their outcomes; false = current state only (default true)"}
                }}
    }});
    schema
}

/// Expand a leading `~/`.
pub fn expand(p: &str) -> PathBuf {
    match p.strip_prefix("~/") {
        Some(r) => crate::util::home().join(r),
        None => PathBuf::from(p),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn default_text_parses_back_to_the_defaults() {
        let c: super::Config = toml::from_str(&super::default_text()).unwrap();
        assert_eq!(c.port, super::Config::default().port);
        assert!(c.harness_enabled("omp") && c.network.enabled && c.magi.skill.is_none());
        assert_eq!(c.network.probes.len(), crate::network::PROVIDERS.len());
        let partial: super::Config = toml::from_str("[harnesses]\ncodex = false\n[notifications]\nbackend = \"none\"\n").unwrap();
        assert!(!partial.harness_enabled("codex") && partial.harness_enabled("claude"));
        assert_eq!(partial.notifications.backend, "none");
    }

    #[test]
    fn remote_peers_parse_round_trip_and_stay_out_of_show_when_unset() {
        let d = super::Config::default();
        assert!(d.remote.peers.is_empty() && d.remote.poll_secs == 15);
        assert!(!toml::to_string(&d).unwrap().contains("remote"), "config show unchanged without [remote]");
        let c: super::Config =
            toml::from_str("[remote]\npeers = [{ label = \"laptop\", socket = \"~/.local/state/laptop-adash.sock\" }]\npoll_secs = 30\n").unwrap();
        assert_eq!((c.remote.peers[0].label.as_str(), c.remote.poll_secs), ("laptop", 30));
        assert_eq!(super::expand(&c.remote.peers[0].socket), crate::util::home().join(".local/state/laptop-adash.sock"));
        let back: super::Config = toml::from_str(&super::config_text(&c)).unwrap();
        assert_eq!(back.remote, c.remote);
        assert!(toml::to_string(&c).unwrap().contains("pollSecs = 30"));
        assert!(toml::from_str::<super::Config>("[remote]\npeers = [{ label = \"x\" }]\n").is_err(), "a peer needs its socket");
    }

    #[test]
    fn yaml_values_survive_the_toml_conversion() {
        let yaml =
            "port: 7900\nterminal:\n  emulator: ghostty\nopen:\n  markdownApp: typora\nmagi:\n  skill: ~/skills/magi/SKILL.md\nharnesses:\n  codex: false\n";
        let c: super::Config = serde_yaml::from_str(yaml).unwrap();
        let back: super::Config = toml::from_str(&super::config_text(&c)).unwrap();
        assert!(super::same(&c, &back));
        assert_eq!((back.port, back.terminal.emulator.as_str(), back.open.markdown_app.as_deref()), (7900, "ghostty", Some("typora")));
        assert!(!back.harness_enabled("codex"));
    }

    #[test]
    fn shipped_schemas_match_the_code() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("docs/schema");
        let read = |f: &str| serde_json::from_str::<serde_json::Value>(&std::fs::read_to_string(dir.join(f)).unwrap()).unwrap();
        assert_eq!(read("config.schema.json"), super::schema(), "run `adash config schema > docs/schema/config.schema.json`");
        assert_eq!(read("theme.schema.json"), crate::theme::schema(), "run `adash theme schema > docs/schema/theme.schema.json`");
    }

    #[test]
    fn yaml_migration_converts_once_and_refuses_broken_files() {
        let dir = std::env::temp_dir().join(format!("adash-cfg-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("config.yaml"), "terminal:\n  emulator: ghostty\n").unwrap();
        let c = super::migrate_yaml_in(&dir).unwrap().unwrap();
        assert_eq!(c.terminal.emulator, "ghostty");
        assert!(dir.join("config.toml").exists() && dir.join("config.yaml.migrated").exists() && !dir.join("config.yaml").exists());
        assert!(super::migrate_yaml_in(&dir).unwrap().is_none(), "second run converts nothing");
        std::fs::remove_file(dir.join("config.toml")).unwrap();
        std::fs::write(dir.join("config.yaml"), "terminal: [unclosed\n").unwrap();
        assert!(super::migrate_yaml_in(&dir).is_err());
        assert!(!dir.join("config.toml").exists(), "a broken YAML must not be hidden behind a default TOML");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn dotted_probe_names_stay_one_key() {
        let c: super::Config =
            serde_yaml::from_str("network:\n  probes:\n    x.ai: https://example.com/\n    \"odd \\\"name\\\"\": https://example.org/\n").unwrap();
        let back: super::Config = toml::from_str(&super::config_text(&c)).unwrap();
        assert!(super::same(&c, &back));
        assert_eq!(back.network.probes.get("x.ai").map(String::as_str), Some("https://example.com/"));
    }

    #[test]
    fn theme_default_edit_keeps_every_other_line() {
        let dir = std::env::temp_dir().join(format!("adash-theme-default-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("config.toml");
        let mut c = super::Config::default();
        c.terminal.emulator = "ghostty".into();
        std::fs::write(&p, super::config_text(&c) + "# my own note\n").unwrap();
        super::set_theme_default_in(&p, true, "ghostty-dracula").unwrap();
        let text = std::fs::read_to_string(&p).unwrap();
        let back: super::Config = toml::from_str(&text).unwrap();
        assert_eq!((back.theme.dark(), back.theme.light()), ("ghostty-dracula", "catppuccin-latte"));
        assert_eq!(back.terminal.emulator, "ghostty");
        assert!(text.contains("# my own note") && text.matches("dark = ").count() == 1, "{text}");
        // a file without a [theme] table gets one appended
        std::fs::write(&p, "port = 7900\n").unwrap();
        super::set_theme_default_in(&p, false, "nord").unwrap();
        let back: super::Config = toml::from_str(&std::fs::read_to_string(&p).unwrap()).unwrap();
        assert_eq!((back.port, back.theme.light()), (7900, "nord"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn scratch(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("adash-suggest-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("config.toml")
    }

    #[test]
    fn suggestion_defaults_are_written_and_read_back() {
        let d = super::Suggestion::default();
        assert_eq!((d.mode.as_str(), d.strategy.as_str(), d.max_parallel), ("adaptive", "balanced", 4));
        assert!(d.prefer_existing_sessions && d.allow_new_sessions && d.learn_from_history);
        assert_eq!(super::suggestion_from_text(&super::default_text()), Ok(d.clone()));
        assert_eq!(super::suggestion_from_text("port = 7900\n"), Ok(d.clone()), "an absent table means the defaults");
        let p = scratch("missing");
        assert_eq!(super::suggestion_in(&p), Ok(d), "no file yet: defaults");
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
    }

    #[test]
    fn invalid_suggestion_policy_fails_closed() {
        for bad in [
            "[workflow.suggestion]\nmode = \"always\"\n",
            "[workflow.suggestion]\nstrategy = \"cheap\"\n",
            "[workflow.suggestion]\nmaxParallel = 0\n",
            "[workflow.suggestion]\nmaxParallel = 33\n",
            "[workflow.suggestion]\nmaxParallel = -1\n",
            "[workflow.suggestion]\nmode = 1\n",
            "[workflow.suggestion]\nmax_parallel = 8\n",
            "[workflow]\nsuggestion = \"adaptive\"\n",
            "[workflow.suggestion\n",
        ] {
            assert!(super::suggestion_from_text(bad).is_err(), "{bad}");
        }
        let ok = super::suggestion_from_text("[workflow.suggestion]\nmode = \"off\"\nmaxParallel = 32\n").unwrap();
        assert_eq!((ok.mode.as_str(), ok.max_parallel, ok.strategy.as_str()), ("off", 32, "balanced"));
        let p = scratch("invalid");
        std::fs::write(&p, "[workflow.suggestion]\nmode = \"always\"\n").unwrap();
        assert!(super::suggestion_in(&p).is_err(), "an invalid file is never read as the enabled default");
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
    }

    #[test]
    fn suggestion_save_keeps_other_settings_and_refuses_stale_writes() {
        let p = scratch("save");
        let mut c = super::Config::default();
        c.terminal.emulator = "ghostty".into();
        c.theme.dark = Some("nord".into());
        std::fs::write(&p, super::config_text(&c) + "\n[review]\n# keep me\ndeny = [\"bad-reviewer\"]\n").unwrap();
        super::set_launch_default_in(&p, "omp", &super::LaunchDefault { model: Some("m".into()), effort: Some("high".into()) }).unwrap();
        let before: super::Config = toml::from_str(&std::fs::read_to_string(&p).unwrap()).unwrap();
        assert_eq!(before.launch.defaults.len(), 1);
        let d = super::Suggestion::default();
        assert_eq!(super::suggestion_in(&p), Ok(d.clone()));
        let next = super::Suggestion { mode: "proactive".into(), strategy: "quality".into(), max_parallel: 12, allow_new_sessions: false, ..d.clone() };
        assert_eq!(super::save_suggestion_in(&p, &d, &next), Ok(next.clone()));
        let out = std::fs::read_to_string(&p).unwrap();
        let after: super::Config = toml::from_str(&out).unwrap();
        assert_eq!(after.workflow.suggestion, next);
        assert_eq!((after.terminal.emulator.as_str(), after.theme.dark()), ("ghostty", "nord"));
        assert_eq!(after.launch.defaults, before.launch.defaults);
        assert_eq!(after.review.deny, vec!["bad-reviewer".to_string()]);
        assert!(out.contains("# keep me") && out.contains("# off | conservative | adaptive | proactive") && out.matches("mode = ").count() == 1, "{out}");
        assert_eq!(super::suggestion_in(&p), Ok(next.clone()), "the cache follows the new file");
        // a writer holding the old revision loses
        let e = super::save_suggestion_in(&p, &d, &super::Suggestion { mode: "off".into(), ..d.clone() }).unwrap_err();
        assert!(e.starts_with("revision conflict"), "{e}");
        // an invalid next policy is refused and nothing is written
        assert!(super::save_suggestion_in(&p, &next, &super::Suggestion { max_parallel: 0, ..next.clone() }).is_err());
        assert!(super::save_suggestion_in(&p, &next, &super::Suggestion { strategy: "cheap".into(), ..next.clone() }).is_err());
        assert_eq!(std::fs::read_to_string(&p).unwrap(), out);
        // the theme and launch writers keep the policy
        super::set_theme_default_in(&p, false, "latte").unwrap();
        super::set_launch_default_in(&p, "codex", &super::LaunchDefault { model: Some("x".into()), effort: None }).unwrap();
        assert_eq!(super::suggestion_in(&p), Ok(next.clone()));
        // an outside edit is seen without a restart
        std::fs::write(&p, "[workflow.suggestion]\nmode = \"conservative\"\n").unwrap();
        assert_eq!(super::suggestion_in(&p).map(|s| s.mode), Ok("conservative".to_string()));
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
    }

    #[test]
    fn suggestion_save_appends_the_table_in_key_order() {
        let p = scratch("append");
        std::fs::write(&p, "port = 7900\n").unwrap();
        let d = super::Suggestion::default();
        let next = super::Suggestion { learn_from_history: false, ..d.clone() };
        super::save_suggestion_in(&p, &d, &next).unwrap();
        let out = std::fs::read_to_string(&p).unwrap();
        let keys: Vec<&str> = out.lines().skip_while(|l| l.trim() != "[workflow.suggestion]").skip(1).filter_map(|l| l.split(" = ").next()).collect();
        assert_eq!(keys, super::SUGGESTION_KEYS);
        assert!(out.starts_with("port = 7900\n"));
        assert_eq!(super::suggestion_in(&p), Ok(next));
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
    }
}
