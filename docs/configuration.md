# Configuration

Two files in the config directory (Linux `$XDG_CONFIG_HOME/adash` or `~/.config/adash`; macOS `~/Library/Application Support/adash` unless `XDG_CONFIG_HOME` is set).

## config.toml

Machine settings, written with comments by `adash config init` (JSON Schema: [schema/config.schema.json](schema/config.schema.json); editors with taplo validate it). `adash config show` prints the effective values. A `config.yaml` from an earlier build is converted once and kept as `config.yaml.migrated`. Restart the service after editing (`systemctl --user restart adash` or `launchctl kickstart -k gui/$(id -u)/dev.adash.adash`).

| key | default | meaning |
|---|---|---|
| `port` | `7878` | HTTP port (`ADASH_PORT` wins) |
| `harnesses.<name>` | `true` | recognize omp / claude / codex / antigravity |
| `terminal.emulator` | `auto` | opened by "open terminal" when no tmux client is attached (`ADASH_TERMINAL` wins). `auto`: `$TERMINAL`, then the first installed of x-terminal-emulator, ghostty, kitty, wezterm, alacritty, foot, konsole, gnome-terminal, xfce4-terminal, xterm (macOS: Ghostty, iTerm, Terminal). When none is found the dashboard offers the `tmux -L adash attach -t <project>` command to copy |
| `terminal.tmux` | `tmux` | tmux binary |
| `notifications.backend` | `auto` | `notify-send`, `terminal-notifier`, `osascript` or `none` |
| `notifications.silenceHarness` | `true` | turn off the agents' own desktop notifications in adash terminals so each event notifies once, from adash: omp via `PI_NO_DESKTOP_NOTIFY=1` in the terminal environment, Claude Code via `--settings '{"preferredNotifChannel":"notifications_disabled"}'`, Codex via `-c tui.notifications=false`. Your config files are not changed and agents started outside adash keep their notifications. Antigravity has no documented switch |
| `notifications.stallMinutes` | `10` | a working agent whose screen, session file and CPU stay still this long is flagged as stalled; `0` turns it off |
| `open.editor` | unset | editor for code and text files opened from chat (e.g. `nvim`); terminal editors run in the terminal emulator, at the line when the link has `path:line`. Unset uses `$VISUAL` / `$EDITOR` when they name a real program, else the system opener. Right-click a file link for editor / default app / dashboard view |
| `open.editorInTerminal` | unset | run the editor inside a terminal emulator window; unset: yes for terminal editors (`nvim`, `vim`, `hx`, …), no for GUI editors |
| `open.markdownApp` | unset | app for Markdown files opened from chat |
| `retry.message` | unset | message that retries Claude Code, Codex and Antigravity after a provider error (they have no retry key). Unset: `continue` while the dashboard is in English, `계속 진행해` while it is in Korean (the language a browser last used, kept across restarts; before any browser visit, Korean when the system locale `LC_ALL` / `LC_MESSAGES` / `LANG` is Korean, else English). omp is retried with its F5 key |
| `review.script` | found | delivery script for review rounds (`adash review`); unset: `peer-agent-review/scripts/peer_review.py` under `~/.claude/skills`, `~/.agents/skills` or `~/.omp/agent/skills`. Any script with this interface works: `send -t REVIEWER --brief FILE --marker M --cwd DIR` (exit 0 once delivered) and `wait -t REVIEWER --marker M --cwd DIR --timeout S --settle S --out FILE` (exit 0 with the answer written to FILE, non-zero while it is not ready) |
| `review.reviewers` | `[]` | reviewers used when `--reviewers` is not given; empty: it must be given |
| `review.deny` | `[]` | independent reviewer exclusions (case-insensitive substrings). Matches script target names or native reviewer profile IDs, names and model selectors. This is not a list of allowed reviewers and does not apply to ordinary agent steps. Changing a default group does not edit it. |
| `launch.autoTrust` | `true` | agents started from the dashboard, or by an agent inside its own folder, accept their harness's "trust this folder?" screen (you chose the folder); `adash term new --no-trust` turns it off per launch. See [security.md](security.md) |
| `launch.defaults` | none | model and effort the new-session and attach dialogs start with, per harness: `omp = { model = "anthropic/claude-opus-5-5", effort = "medium" }`. Unset: the harness's own default (omp `config.yml` `modelRoles.default`, Claude Code `settings.json` `model`/`effortLevel`, Codex `config.toml` `model`/`model_reasoning_effort`, Antigravity `settings.json` `model`), else the first listed model. Set from **⋯ → Harness default models** |
| `sleep.enabled` | `true` | close agents that stayed done or idle for `sleep.afterHours` (gracefully; the session stays) and keep them on the board as **asleep**. A message, an answer, **Reopen**, an `adash tell` / `adash ask` (by name or the handle it had; `--no-wake` refuses), an `adash ask`/`reply` thread or a magi run reopens the same session first and waits up to 120 s for its input box. `adash ls --json` lists sleeping agents under `asleep`. Never slept: open questions, errors, sign-in or trust prompts, unsent drafts, unread answers, snoozed agents, open threads, pending restarts, a terminal a tmux client is showing, and agents pinned with **Keep awake**. Sleeping agents are not restored after a reboot. `adash sleep --dry-run` lists who would sleep |
| `sleep.afterHours` | `24` | hours done or idle before an agent sleeps |
| `sleep.perRound` | `0` | agents per harness put to sleep in one round (rounds run every 30 minutes); `0` = every one that is due |
| `restart.autoOutdated` | `false` | restart idle agents on the same session as soon as their harness was updated (`adash restart --outdated` does it on demand) |
| `reports.chrome` | unset | Chromium for PDF reports (searched on PATH when unset) |
| `magi.skill` | unset | SKILL.md of a multi-agent review skill; the magi feature is off when unset |
| `network.enabled`, `network.probes` | on, one URL per provider | provider reachability probes (HEAD/GET to the provider API hosts, no credentials) |
| `mobile.tailscale` | `true` | accept phones through `tailscale serve` |
| `theme.dark`, `theme.light` | `dark`, `catppuccin-latte` | themes a device uses until it picks its own ([themes.md](themes.md)) |
| `tasks.backend` | `morgen` when the credentials file exists, else `local` | where **My tasks** live: `clickup` or `morgen` (your tasks there, the same on every host) or `local` (`meta.yaml`). See [projects.md](projects.md#tasks-in-clickup) |
| `tasks.hostLabel` | short hostname | this host in the agent links recorded on tasks (`adash: host=<label> handle=… at=…`); give each machine its own label (`laptop`, `server`) |
| `tasks.refreshSecs` | `300` | seconds between list calls per host (Morgen minimum 60; ClickUp minimum 30, 60 suggested); the refresh button lists sooner, at most every 15 s |
| `tasks.credentials` | `~/.config/morgen-skill/credentials.json` | Morgen API key file (`{"api_key": "…"}`) |
| `tasks.timeZone` | unset | IANA time zone of due dates: sent with due dates written to Morgen (unset = floating); ClickUp due days are shown and written in it (unset = this machine's zone) |
| `tasks.clickupLists` | `[]` | ClickUp lists whose open tasks are shown (subtasks included); new tasks go to the first |
| `tasks.clickupUser` | none | ClickUp user id: only tasks assigned to it are shown, new tasks are assigned to it; unset shows every open task of the lists |
| `tasks.clickupCredentials` | `~/.config/clickup-cli/config.toml` | ClickUp token file (TOML, `[auth] token`) |
| `tasks.notifyCommand` | unset | argv run (30 s limit) with a JSON event on stdin when an agent attached to a ClickUp task on this host is attached, waits, fails or ends, e.g. `["ssh", "-o", "BatchMode=yes", "server", "~/.local/bin/notify-agent"]` ([projects.md](projects.md#tasks-in-clickup)) |
| `tasks.agentStatuses` | `{ working = "에이전트 작업 중", waiting = "검토 대기" }` | ClickUp status names of the two agent stages, matched without case; a name missing on the list is skipped and named in the pane's warning line. Example: `{ working = "in progress", waiting = "검토 대기" }` |
| `remote.peers` | none (off) | other adash hosts whose agents this dashboard shows: `[{ label = "laptop", socket = "~/.local/state/laptop-adash.sock" }]`. See [Agents of other hosts](#agents-of-other-hosts) |
| `remote.pollSecs` | `15` | seconds between agent lists per host |
| `workflow.suggestion.mode` | `adaptive` | how readily adash suggests workflows from your agents and workflow history: `off` (none), `conservative`, `adaptive` or `proactive`. A suggestion never runs by itself; each one waits for your approval |
| `workflow.suggestion.strategy` | `balanced` | what suggestions optimize: `balanced`, `speed`, `cost` or `quality` |
| `workflow.suggestion.preferExistingSessions` | `true` | reuse agents that are already open before proposing new ones |
| `workflow.suggestion.allowNewSessions` | `true` | suggestions may propose new sessions (started only after you approve) |
| `workflow.suggestion.maxParallel` | `4` | agents one suggested workflow runs at once, `1` to `32` |
| `workflow.suggestion.learnFromHistory` | `true` | learn from past suggestions and their outcomes; `false` uses the current state only |

The dashboard reads `[workflow.suggestion]` again whenever the file changes (no restart needed) and saves it keeping every other line; a save made from an older copy is refused as a revision conflict. An unknown key, a value outside the lists above or a `config.toml` that does not parse turns suggestions off until it is fixed, instead of falling back to the defaults.

### Agents of other hosts

Each adash sees only the agents in its own tmux server. With `[remote] peers`, the dashboard also lists the agents of other hosts, for example an always-on server showing the laptop's agents:

```toml
[remote]
peers = [{ label = "laptop", socket = "~/.local/state/laptop-adash.sock" }]
```

`socket` is a unix socket that takes one JSON line and answers one JSON line (`{"ok": true, "result": …}` or `{"ok": false, "error": "…"}`), for example one the laptop opens on the server with `ssh -R`, behind a small allowlisted relay that runs the laptop's own `adash` commands. adash sends `{"op":"ls"}` every `pollSecs` (10 s limit; an online peer turns `error` after 3 failed rounds in a row) and expects the agents as `adash ls --json --all` lists them; actions send `read`, `tell`, `answer` and `close` with the agent's terminal handle as `target`.

- The host's agents appear in their own group (`@laptop`), each with a host badge, keyed by host and handle (two hosts may use the same handle). `/api/state` carries them in `remote: {peers, agents}`, apart from `agents`: they never count in My turn and never reach notifications, sleep, close policies, ClickUp stages, analytics, the name registry or tmux on this host.
- On a host's agent you can view its screen, send a message (a held message offers **Send anyway**, which sends with `force`), answer an open question and close it (`GET /api/remote/{label}/{handle}/screen`, `POST …/send {text, force}`, `POST …/answer` with the same body as a local answer, `POST …/close`). Rename, model, restart, sleep, snooze, magi, attachments and key input are not offered; the chat shows its last answer.
- A missing socket or a refused connection means the host is offline (one line in the log when it changes). Its last list stays on the board greyed, under a notice "laptop offline since HH:MM"; screen, send, answer and close then answer 503.

## meta.yaml

Edited from the dashboard:

- projects: goal, impact, leverage, cost, deadline, note, hidden / archived ([projects.md](projects.md));
- your own tasks (with `tasks.backend = "local"`; the Morgen and ClickUp backends leave them on disk unshown);
- prompt-cache TTLs per harness, provider or model (`cacheTtl`): the countdown on each agent is the last activity plus this value, an estimate, not a time the provider reports. Defaults: omp and Claude Code with Anthropic 60 min, OpenAI 40 min (measured; OpenAI states no fixed TTL), z.ai 5 min, Antigravity 5 min (no measurement);
- `autoRetryOnNetworkRecovery` (default on): retry agents stopped by a network error once their provider is reachable again;
- the tailnet logins allowed on phones.

## Data

The data directory (Linux `~/.local/share/adash`, macOS `~/Library/Application Support/adash`) holds the analytics store, threads, uploads, reports and approved devices. The state directory (Linux `~/.local/state/adash`, macOS `~/Library/Application Support/adash/state`) holds the agent registry, sleep state, task caches and the last UI language. `XDG_DATA_HOME` and `XDG_STATE_HOME` move them. `adash uninstall-service` never deletes either.
