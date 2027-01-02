<h1 align="center">
  <img src="docs/media/logo.svg" alt="adash" width="160">
</h1>

<h3 align="center">Your agents aren't the bottleneck. You are.</h3>

<p align="center">
  A local dashboard for omp, Claude Code, Codex and Antigravity that shows which agent is waiting on you.
</p>

<p align="center">
  <a href="https://github.com/Axect/adash/actions/workflows/ci.yml"><img src="https://github.com/Axect/adash/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="https://crates.io/crates/adash"><img src="https://img.shields.io/crates/v/adash.svg" alt="crates.io"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-Apache--2.0-blue.svg" alt="License: Apache-2.0"></a>
</p>

<p align="center"><a href="#try-it-in-30-seconds">Try it</a> · <a href="#quick-start">Quick start</a> · <a href="#harness-support">Harness support</a> · <a href="#defaults-that-act-on-their-own">Defaults</a> · <a href="#documentation">Documentation</a></p>

![adash core loop with demo data](docs/media/demo.gif)

*Demo data: open the agent at the top of My turn, answer its question in the browser, press `]` for the next one, then retry an error.*

adash puts every coding agent that needs you (an open question, a provider error, an answer you have not read) in one queue in your browser, where you can read the conversation and reply. It shows the agents running in its own tmux server (`tmux -L adash`, with its own `tmux.conf`; your `~/.tmux.conf` and your harness configs are not touched), and you can still attach to them from any terminal with `tmux -L adash attach`. Agents started in other terminals are not shown; [resume them inside adash](#bring-an-existing-session-in).

## Try it in 30 seconds

Download the archive for your platform (Linux or macOS, x86_64 or aarch64) from [Releases](https://github.com/Axect/adash/releases), unpack it and run the demo:

```sh
tar xzf adash-v*-*.tar.gz
./adash-v*/adash demo         # http://127.0.0.1:7879, built-in sample data with simulated activity
cargo install adash --locked  # or build from source instead; compiles for a few minutes
```

Building from source needs Rust 1.87 or newer, a C toolchain and OpenSSL development files discoverable by the build (typically through `pkg-config`).

The demo needs neither tmux nor an installed agent; it reads nothing from your machine and sends nothing anywhere.

## The core loop

1. **Queue.** My turn ranks the agents waiting on you: open questions (a harness question during a turn, or a "Decisions" list at the end of an answer), then provider errors, then unread answers whose prompt cache is estimated to expire within 2 minutes, then other unread answers, then other waits (held agent-to-agent relays, deliveries blocked by a draft, a harness's own approval or sign-in screen that you answer in its terminal; an `ask` permission request is a question and comes first); within each group, board order. Snoozed agents and agents whose subagents still work stay out of My turn. (`adash ls` and `/api/state` `queue` also hold your tasks and review threads, ordered by open question, ★ score, then wait time.)
2. **Answer or retry in the browser.** Questions and end-of-answer decisions share one card: pick an option (several for a multi-choice item) or type your own; a question is answered in the agent at once, a decision fills its numbered line in the input box for you to send; a provider error has a one-click **Retry** (omp's F5, the retry message for the other harnesses); **Continue** only puts the retry message in the input box for you to edit and send.
3. **Next.** `]` and `[` move to the next and previous agent in the queue; `e` marks an answer read.

![The board: agents grouped by project, a 24-hour timeline, and each agent's current state](docs/media/board-light-1600.png)

*The board: agents by project on the left, what each did over the last 24 hours in the middle, its current state on the right.*

## Harness support

| Feature | omp | Claude Code | Codex CLI | Antigravity |
|---|---|---|---|---|
| State (working / waiting / done) | ✓ | ✓ | ✓ | ✓ |
| Conversation view | ✓ | ✓ | ✓ | ✓ |
| Questions (answer from the dashboard) | ✓ (`ask`) | ✓ (`AskUserQuestion`) | — | — |
| Provider error detection | ✓ | ✓ | ✓ | ✓ |
| Retry after an error | F5 (its retry key) | message `continue` | message `continue` | message `continue` |
| Usage (context, cost, limits) | ✓ | context, tokens, limits | context, tokens, limits | limits |
| Change model / effort from the dashboard | both | both | both | — |
| Slash commands / skills menu | ✓ | ✓ | ✓ | ✓ |
| `@` file references | `@path` | `@path` | plain path | plain path |
| Side questions (`/btw`) | ✓ | — | — | — |
| Close / reopen on the same session | ✓ | ✓ | ✓ | ✓ |
| Analytics ingest | ✓ | ✓ | ✓ | ✓ |
| Tested version | 18.13–19.4 | 2.1 | 0.16x | 1.4–1.5 |

The retry message is `continue` while the dashboard is in English and `계속 진행해` while it is in Korean (before any browser visit, the system locale decides); `[retry] message` in `config.toml` sets your own. Limits are the provider's 5-hour and weekly windows in the top bar, read from `omp usage` when omp reports that provider, else from `claude -p /usage`, Codex's session files or `agy -p /usage` (none of these calls a model). `adash harnesses` lists the enabled harnesses and the tested versions. Session formats are not stable APIs: when a harness changes its format, the affected view falls back (for example, the chat shows the terminal screen) instead of failing.

## Quick start

You need tmux 3.0 or newer and at least one harness: [omp](https://github.com/can1357/oh-my-pi), Claude Code, Codex CLI or Antigravity (`agy`). You also need `curl`: provider reachability checks (on by default), Morgen and ClickUp, and phone notifications run through it. Optional: Chromium or Chrome (PDF reports), `notify-send` / `terminal-notifier` (desktop notifications), Tailscale (phone access), the `openssl` CLI (phone-notification keys), `zstd` (compressed backups).

```sh
adash config init             # optional: writes a commented config.toml
adash install-service         # starts the tmux server and the dashboard as per-user services
xdg-open http://127.0.0.1:7878   # macOS: open
```

The dashboard opens in your browser's language (Korean or English); switch it in **⋯ → Display settings**.

`install-service` writes systemd user units on Linux (`~/.config/systemd/user/adash-tmux.service`, `adash.service`) and launchd agents on macOS (`~/Library/LaunchAgents/dev.adash.adash-tmux.plist`, `dev.adash.adash.plist`). The tmux server is its own service, so restarting or upgrading the dashboard never ends your agents.

Start agents with **New session** in the dashboard, or from a terminal:

```sh
adash term new --cwd ~/work/my-project --command "claude"
tmux -L adash attach -t my-project      # the project's terminals, directly
```

### Bring an existing session in

Resume it inside adash, then close the old terminal:

```sh
adash term new --cwd ~/work/my-project --command "claude --resume"   # picker
adash term new --cwd ~/work/my-project --command "codex resume"      # picker
adash term new --cwd ~/work/my-project --command "omp --resume"      # picker
adash term new --cwd ~/work/my-project --command "agy --conversation <id>"
```

### Uninstall

Stopping the dashboard and stopping its tmux server are different: the tmux server holds your agents.

```sh
adash uninstall-service           # stop and remove the dashboard service; agents keep running
adash uninstall-service --tmux    # also the tmux server: ends every agent terminal (asks first)
cargo uninstall adash             # or delete the binary
```

Uninstalling leaves your local files in place. To remove adash's local config, data and state, delete `~/.config/adash`, `~/.local/share/adash` and `~/.local/state/adash` on Linux (task caches, ClickUp agent tracking, sleep and the agent registry live in the last), or `~/Library/Application Support/adash` on macOS. If you set `XDG_CONFIG_HOME`, `XDG_DATA_HOME` or `XDG_STATE_HOME`, use the `adash` directory under each configured path.

## Defaults that act on their own

| What | Default | Key |
|---|---|---|
| Agents stopped by a network error are retried once their provider is reachable again | on | `autoRetryOnNetworkRecovery` in `meta.yaml` |
| Agents started from the dashboard (or by an agent in its own folder) accept the harness's "trust this folder?" prompt | on | `launch.autoTrust` |
| Agents done or idle for 24 hours are closed and shown as asleep; a message reopens the same session; **Keep awake** exempts an agent | on | `sleep.enabled`, `sleep.afterHours` |
| **My tasks** come from Morgen when `~/.config/morgen-skill/credentials.json` exists (listed at most every 5 minutes; ↻ refreshes now), or from ClickUp with `tasks.backend = "clickup"` | on with credentials | `tasks.backend`, `tasks.refreshSecs`, `tasks.clickupLists` |
| adash sends the notifications; the agents' own desktop notifications (omp, Claude Code, Codex) are turned off in its terminals | on | `notifications.silenceHarness` |

See [docs/configuration.md](docs/configuration.md) for every setting.

## Privacy

adash binds to `127.0.0.1` and keeps its data on your machine. Its own network use is limited to provider reachability checks (HEAD/GET to provider API hosts, no credentials), usage queries run through your installed harnesses, the Morgen or ClickUp task API when **My tasks** uses one (your API key or token, sent only to `api.morgen.so` / `api.clickup.com`; with Morgen, an attached agent's host and terminal handle are written into the task description; with ClickUp, an attached agent's host, terminal handle and, when it finishes a turn or hits an error, up to 1,500 characters of its last message or error text are posted as task comments that anyone who can read the task sees), and, if you set it up, phone access through `tailscale serve` with Web Push to approved phones. It types only into agents in its own tmux server: when you send something, when a thread between agents you started delivers, and through the defaults above. Your agents keep their own network behavior. See [docs/security.md](docs/security.md).

## More

- **Conversation**: Markdown, math, Mermaid and images from the session file; slash commands, `@` file completion and file attachments up to 100 MB.
- **Decisions**: when an agent ends its answer with a `## Decisions` list, each `label: A / B / C` item becomes a row of buttons.
- **Prompt cache**: an estimated countdown per agent (last activity plus a per-harness TTL; not a time the provider reports).
- **Agent-to-agent**: `adash ask` / `adash reply` threads that never type into an agent that is working, asking, or has unsent text.
- **Usage and analytics**: context, cost and tokens per session, a SQLite store of every session (`adash stats`, search), weekly and monthly HTML/PDF reports.
- **Phone**: the dashboard through `tailscale serve`, with per-device approval.
- **Projects and themes**: hide, close and archive projects ([docs/projects.md](docs/projects.md)); 42 themes or your terminal's colors ([docs/themes.md](docs/themes.md)); English and Korean UI.
- **My tasks in Morgen**: with `[tasks] backend = "morgen"` the tasks pane shows your open Morgen tasks (the same list on every host running adash), ticks, adds and edits them in Morgen, and **Attach agent** starts an agent on a task in a folder you pick; the task's description records which host and terminal it runs in, so every host shows the link ([docs/projects.md](docs/projects.md#your-tasks)).
- **My tasks in ClickUp**: set `tasks.backend = "clickup"`, add at least one list ID to `tasks.clickupLists` and configure a ClickUp token; the pane shows every open task in those lists, subtasks included, with its status and a link (`tasks.clickupUser` keeps only one assignee's tasks). When you attach an agent, adash posts its host and terminal handle to the task; when the agent finishes a turn or hits an error, it also posts up to 1,500 characters of the agent's last message or error text, visible to anyone who can read the task's comments. The task moves through two agent stages as the agent works and waits (`tasks.agentStatuses`; the default names are Korean, e.g. set `{ working = "in progress", waiting = "review" }`); comments follow the dashboard's language. An optional `tasks.notifyCommand` hook runs on each change ([docs/projects.md](docs/projects.md#tasks-in-clickup)).

## Workflows and reviewer groups

The chat card shows who would do each task, the model, parallel stages, approval points and alternatives. **Approve and run** starts the displayed plan after checking the original turn and assignments again. **Edit plan** opens the staged editor and requires another preview. **Just proceed** declines the plan and sends a single follow-up to the original session, without replaying the request, assigning workers or waiving any requested checks. The decision is saved before sending. If delivery is uncertain, check the session: retries, other tabs and server restarts cannot send a second follow-up. Expand the original response to inspect the JSON.

**Automatic suggestions.** Use **Send** in a local session's dashboard chat. A simple question goes straight to the agent. For a request like “Review both options independently, then ask me before making changes”, adash can append a planning instruction to that turn. The same agent decides whether to answer normally or suggest a plan. The suggestion needs neither a second model nor an extension. Only a matching reply from the original session can create a card. Closing adash before the reply discards the pending request for a suggestion.

**No card?** A newly opened terminal may need a first exchange before adash can verify its transcript. Finish login or folder trust in the terminal yourself. If the session is busy, has an unfinished draft or cannot be verified, adash skips automatic planning. Use **Plan tasks** on the board to plan manually. These checks apply to omp, Claude Code, Codex and Antigravity. For Codex, adash uses `--no-daemon` when available so the terminal owns its transcript. If you start Codex by hand, use `codex --no-daemon` on versions with a shared server. A guessed match by folder is not enough.

Choose **⋯ → Automatic suggestions** to change frequency and strategy, cap concurrency or disable new sessions. Off keeps manual planning available. Adaptive uses the last 30 decisions and outcomes for similar work. Turning off history stops recording and using feedback. The feedback table stores event types, run IDs, task categories and timestamps, not conversations. `adash flow feedback RUN_ID accepted|edited|rejected|succeeded|failed|cancelled` records a matching observed event idempotently; it cannot approve or execute anything.

For direct terminal chat, `adash flow protocol --harness omp|claude|codex|antigravity` prints an optional instruction for that harness. It does not modify your rules. In a trusted terminal the agent can use `adash flow propose --auto --body JSON` to submit a staged candidate for the current request. The server checks the originating session, applies the operator's policy and optimizes before registering a proposal. Commands, job traffic and simple replies are not candidates.

Choose **Open session** on a workflow step to visit its verified agent. Return using the workflow bar or Esc. Resolving a pending question or finishing the step brings you back automatically unless you have an unfinished draft or are using another view.

**Worker groups.** The project board groups agents as soon as a workflow starts, including existing sessions and planned workers. Expand the row to see individual timelines. A session shared by concurrent runs has one interactive row and a reference in the other runs. Unread replies remain in **My turn**. Questions, errors and drafts stay visible even when folded.

A new session launched by a workflow belongs to it. Once a job has been dispatched, existing sessions stay together after completion or cancellation, including reviewers that were still waiting. A new run takes priority. Starting a separate conversation after the run returns that session to the regular list. Pin or promote a worker to keep it separate. The organizer lets you choose a permanent grouping instead. None of these display changes grants permission to put borrowed sessions to sleep early.

Use **Archive** on a finished workflow's board row, list entry or detail header. Expand **Archived workflows** on the board or choose **Workflows → Archived** and **Restore** to bring it back. Neither action closes sessions or changes results. Workers that still need your attention remain visible.

With automatic sleep enabled, dedicated workers become eligible on a sleep pass after both the successful run and the worker have been idle for 30 minutes. Drafts, unread answers, questions and unresolved work take priority. Successful groups fold into the archive after 24 hours. You can link a failed workflow to a later recovery in the same folder without retrying it or changing its recorded outcome.

Select **Plan tasks** on the board, or write a message in a local agent's chat and select **Plan** instead of **Send**. Ask for a plan in your own words, or assign tasks directly. For example, ask two agents to check a draft independently, then ask a third to summarize disagreements. Tasks in the same stage can run together. The next stage gets the previous stage's results. Add a question or approval wherever you want the work to stop for you.

Requesting a plan sends the request and a roster to the selected agent. It does not schedule any of the suggested tasks. Open the dashboard's pending item to edit the plan. Both paths show you the actual recipients, prompts and folder before you start. Existing sessions must be in that folder. A profile starts a new session. For YAML or more complex dependencies, use the advanced editor.

**New agent** in a task lets you pick a harness, model and effort without saving a profile. **Split duplicates into fresh sessions** keeps the first task on its existing agent and gives the rest independent sessions, not copies of the conversation. These sessions open only after approval. Insert a task, question, approval or verification followed by approval between stages. The next agent receives both the work and the check.

Completed tasks show a summary while later steps are still running. Ask the original session about a result, or request a new plan from that conversation. A branch leaves the previous workflow alone. To replace remaining work, pause a staged run first and wait for any active jobs to finish. Review and approve the new plan separately. A question alone never authorizes a change.

At a checkpoint, read the reported decision, scope, checks and supporting files above the buttons. These are the agent's claims, not a verdict inferred from a successful job. For confirmed blocks, answer in the workflow once the original worker is idle. **Reply and continue** sends the decision back to that session, not a blind retry.

An agent that already has a plan can submit it directly for editing with `adash flow propose FILE [--cwd DIR]` or `--body JSON`. Use handles from `adash term list` or a saved `profile` ID instead of `agent`. The file is JSON, not executable workflow source:

```json
{"name":"Check draft","stages":[[{"type":"agent","agent":"t_1234","prompt":"List unsupported claims."}],[{"type":"question","prompt":"Which claims should we revise?"}]]}
```

Open **⋯ → Reviewer settings**. Add a profile for each reviewer, choose a harness, model and effort, and save a group. Two profiles can use the same model with different instructions. Set a default group or assign groups to projects. **Request group review** lets you change the roster for one request. The number of reviewers and the number allowed to run at once are separate.

A native review copies one file (up to 16 MiB) into the local data directory. Each reviewer gets its own terminal, without automatic folder trust. The group, roles and model choices stay with that run. If a reviewer needs access, answer the trust or login prompt in its terminal. The next round uses a new copy and carries each reviewer's previous findings. Before accepting a result, adash checks that the original and the copy still match. A request for changes is a valid review result, not a failed agent. Existing script-based **Review rounds** are separate.

```sh
adash reviewer list
adash reviewer resolve --project example
adash flow review README.md --group research
adash flow ls
adash flow explain RUN_ID
adash flow events RUN_ID
```

An agent row can also use `"launch":{"harness":"omp","model":"provider/model","effort":"medium"}` instead of `agent` or `profile`. Set `"verify":true` for read-only verification subject to reviewer exclusions.

For advice without dispatch, use `adash flow context --cwd DIR` to see verified sessions and available profiles. `adash flow optimize FILE` and `adash flow alternatives FILE` accept the staged JSON format with optional `role` and `model` constraints instead of a fixed target. Mark independent work by grouping tasks in one stage. Declare `resources` with explicit `read` and `write` file lists (`"write":[]` for read-only work). Unknown writes, conflicts and shared sessions force serialization. A `review` row requests the project or default reviewer roster, or a separate eligible reviewer if no group is configured. This is a task assignment, not a frozen-file verdict. Optional top-level `policy` keys are `maxParallel` (1 to 32), `allowNewSessions`, `preferExistingSessions` and `strategy` (`balanced`, `speed`, `cost`, `quality`). The recommendation is `direct`, `workflow` or `blocked`. Only the returned `plan` is a proposal; review it before submitting it.

**Workflows** also has a visual editor and accepts YAML. Start with a directory under your home folder. A workflow only runs while `adash serve` is running, on that host. `adash flow plan FILE` checks a definition without starting any agents; `adash flow run FILE` starts it. Both take `--cwd DIR` and repeated `--input key=value`. Example:

```yaml
apiVersion: adash/v1
name: Review a draft
policy: {max_parallel: 2, max_attempts: 2}
steps:
  - id: check
    type: review
    file: README.md
    reviewers: {group: research}
  - id: signoff
    type: approval
    needs: [check]
    when: {eq: ["$check.outcome", accepted]}
    prompt: "Is this revision ready?"
```

- `needs` names prerequisites. `when.eq` compares a direct prerequisite's result field or status to a value. `join` supports `all`, `all_settled`, `any_success`, `first_success` and `quorum` (set `quorum` to an integer). An early join does not kill other workers.
- `agent` takes a `prompt` and either `agent` (an existing agent's exact name or handle) or `profile` (a dedicated new session). Put paths under `resources: {read: [...], write: [...]}` to reserve them across participating jobs. This does not lock files against other tools. `observe` follows an existing working agent and requires confirmation of its answer.
- `wait` takes `seconds`; `notify` takes `message`; `question` and `approval` take `prompt`. `snapshot` copies a `file`, `validate` checks a file and an optional `sha256`. `condition` evaluates `test: {eq: [...]}` into `matched`. `map` expands `steps` for a list of `items`, `repeat` requires `max_iterations` and `until: {eq: [...]}`, and `subworkflow` groups nested `steps`. The expanded graph is bounded at 512 steps.
- Workers use `adash job accept ATTEMPT` and `adash job submit ATTEMPT --result FILE` (a nonempty JSON object, up to 64 KiB). `adash` must be on the worker's PATH. The brief includes the attempt ID. `job block` and `job fail` take `--reason TEXT`. Codex workers instead submit `{"adashJob":"ATTEMPT","result":{...}}` as their entire final answer, without needing network access to the dashboard. adash checks the session, latest user request, attempt ID and result format. A finished turn alone is not a successful submission.
- Pause stops new dispatches, not already running agents. Cancel stops the workflow, not terminal processes. If delivery is uncertain, check the worker before manually retrying. Retrying can repeat external actions. Use the dashboard to confirm approvals. Only run workflows and profiles you trust; a prompt can ask an agent to run commands. Like the rest of adash, these controls are **not a sandbox against processes running as your user**.
- **Activity inspector** shows recorded tool activity and potential overlapping edits, not a complete filesystem audit. **Dependencies** distinguishes requests from workflow prerequisites. Use **While away** to catch up, or type `>` in the command palette to find actions.

## Platforms

| Platform | Status |
|---|---|
| Linux x86_64 / aarch64 | supported (systemd user services, `/proc`, `notify-send`); release binaries need glibc 2.28 or newer (Debian 10, Ubuntu 20.04, RHEL 8 and later) and no OpenSSL library |
| macOS x86_64 / aarch64 | built and unit-tested in CI; not yet run on a real Mac (launchd, `sysctl`/`lsof`, `osascript`/`terminal-notifier`). Release binaries need macOS 11 or newer on Apple silicon, 10.12 on Intel, and no Homebrew libraries. Reports welcome |
| Windows | not supported natively; WSL2 untested |

## Limitations

- Agents must run inside adash's tmux server.
- Harness session formats change without notice; see the tested versions.
- The UI is made for desktop browsers (1280 px and wider) and phones (360 px and wider).

## Documentation

- [docs/configuration.md](docs/configuration.md): every setting, `meta.yaml`, data
- [docs/architecture.md](docs/architecture.md): data sources, poll loop, transcript mapping, analytics store, agent-to-agent protocol
- [docs/security.md](docs/security.md): threat model and guards
- [docs/analytics.md](docs/analytics.md): analytics schema and queries
- [docs/themes.md](docs/themes.md): theme files, tokens and importing your terminal's colors
- [docs/projects.md](docs/projects.md): project settings, hide / close / archive, your tasks
- [CONTRIBUTING.md](CONTRIBUTING.md), [SECURITY.md](SECURITY.md), [CHANGELOG.md](CHANGELOG.md)

## License

Apache-2.0. See [LICENSE](LICENSE) and [NOTICE](NOTICE) (bundled KaTeX, markdown-it, markdown-it-texmath and Mermaid are MIT).
