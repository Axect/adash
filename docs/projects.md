# Projects and your tasks

Agents are grouped by project: the git worktree (or folder) they run in. Projects need no setup; open **Project settings** in the dashboard menu to give one a goal and a priority, and to keep a short list of your own tasks. Everything here is stored in `meta.yaml` in the config directory.

## Project settings

| field | values | meaning |
|---|---|---|
| `goal` | text | what the project is for; shown on the project's header |
| `impact` | 1–5, default 3 | how much finishing it matters |
| `leverage` | 1–5, default 3 | how much your attention moves it (an answer from you unblocks a lot) |
| `cost` | 1–5, default 3 | how much of your attention it takes |
| `deadline` | date or empty | shown next to the project |
| `note` | text | free notes |
| `paths` | folders | extra folders that belong to the project (agents started there join it) |

### ★ score

```
★ = (impact + 2 × leverage) / cost
```

Leverage counts twice: the score favours projects where a little of your time unblocks a lot. With every field at its default the score is 3 for all projects, so the board hides ★ until at least one project differs; then each project header shows its score (hover for the calculation).

### Where the score is used

- **"Missed first" sort**: project groups are ordered by `(unread answers + 2 × open questions) × ★`, so an unanswered question in a high-★ project comes first. Inside a group, open questions and errors lead, then unread answers and other waiting agents, oldest first.
- **"Recent interaction" sort** (the default) ignores ★: groups follow your last message.
- **My-turn queue** (`/api/state.queue`, `adash ls --json`): open questions first, then by the project's ★, then by how long they have waited.

### Bottleneck

The **Bottleneck** mark goes to the project whose agents are, added together, waiting on you longest right now. It is measured from waiting time only; project settings do not change it.

## Hide, close, archive

From a project's header menu:

- **Hide** for an hour, for today, or until you show it again. Its agents keep working; they leave your queue, counts and notifications. A bar at the top lists hidden projects.
- **Close all** stops every agent of the project. Agents that are working, asking, or have unsent text in their input box are listed for confirmation first.
- **Archive** closes all its agents and hides the project for good, remembering the sessions that were open. A project with no running agents (only closed sessions left on the board) can be archived too; nothing is closed then.
- **Restore** (in the archived projects list) shows an archived project again; **Reopen all** starts its remembered sessions again on the same session files.

Nothing here deletes session files or analytics.

## Your tasks

**My tasks** is a short list of things only you can do (send a form, call someone, review a draft), each with an optional project and due date. Open tasks appear in the my-turn queue next to the agents waiting on you, ordered by their project's ★; tick one off when it is done.

### Tasks in Morgen

With `[tasks] backend = "morgen"` (the default when `~/.config/morgen-skill/credentials.json` holds `{"api_key": "…"}`), **My tasks** is your open Morgen task list instead, the same on every machine that runs adash. Tasks kept in `meta.yaml` stay on disk but are not shown.

- **Fields**: the project is the text of a leading `[TAG]` in the title (adding a task with a project writes that tag), the due date is Morgen's due day (and time, unless it is the start or end of the day). Ticking closes or reopens the task in Morgen; adding creates one (a due date means the end of that day, sent with `tasks.timeZone` when set, else floating).
- **The list** is read with one `GET /v3/tasks/list` at most every `tasks.refreshSecs` (300 s) per host, cached in the state directory (`morgen_tasks.json`, shared by the service and `adash ls`). Writes update the cached entry instead of listing again. **↻ Refresh** lists now (at most every 15 s). Morgen allows 100 points per 15 minutes and a list costs 10. A 429 answer stops every list call until its `Retry-After`; other failures retry after 60 s, doubling up to the refresh period. While Morgen cannot be read the pane says why (rate limit, rejected key, unreachable) above the last list it received; it never falls back to the local tasks.
- **Attach agent** (per task): pick a folder (known project folders are suggested), a harness and optional extra instructions. adash starts the harness there in a terminal named after the task, with the title, the description and your extra text as its first message, then appends one line to the task's description:

  ```
  adash: host=<tasks.hostLabel> handle=<terminal handle> at=<UTC time>
  ```

  Lines are only ever appended. A link from this host shows the agent's name and state and opens its chat; a link from another host shows `host · handle`. From a terminal: `adash task attach <ID> --cwd DIR [--harness omp] [--project P] [--extra TEXT]`; `adash task list` prints the tasks with their ids.
- **In the queue**: Morgen tasks due today or earlier join the my-turn queue (local tasks join whenever they are open).

### Tasks in ClickUp

With `[tasks] backend = "clickup"`, **My tasks** is the open tasks of `tasks.clickupLists` assigned to `tasks.clickupUser`, subtasks included, read with the token in `~/.config/clickup-cli/config.toml` (`[auth] token`). Fields, ticking, adding, **↻ Refresh**, the error card and the queue work as for Morgen, plus:

- **Fields**: each task shows its ClickUp status and a ↗ link to it (`status`, `statusType`, `url` in `humanTasks`); `id` is the ClickUp task id. Tasks in a closed- or done-type status (`completed`, `done`, `cancelled`) are finished and not listed. Due days are shown and written in `tasks.timeZone` (a date alone is the end of that day). Ticking sets `완료` when the list has it, else its closed-type status (never a done-type one); unticking sets `to do`, else the list's open-type status.
- **Stages**: `to do` → working → waiting → closed. The two agent stages are `tasks.agentStatuses` (default `{ working = "에이전트 작업 중", waiting = "검토 대기" }`), matched without case; for a list that already has `in progress`, set `agentStatuses = { working = "in progress", waiting = "검토 대기" }` and add `검토 대기` to the list. While a configured stage is missing on the list, adash leaves the status alone (comments still go out) and the pane shows a warning line naming it. A task in a closed- or done-type status is never moved.
- **Attach agent** starts the agent as for Morgen, then posts a comment whose first line is

  ```
  🤖 adash: host=<tasks.hostLabel> handle=<terminal handle> at=<UTC time, +00:00>
  ```

  (the harness and folder follow on a second line) and moves the task to the working stage. Every host reads these comments, only for tasks in one of the two agent stages, when the task changed or after 10 minutes, at most 5 per list per refresh.
- **While the agent works**, the adash on the host that owns its terminal moves the task, once per change:

  | the agent | status | comment | `notifyCommand` event |
  |---|---|---|---|
  | attached | working | `🤖 adash: …` | `attached` |
  | ends its turn or waits for you, after working | waiting | `🙋 <agent> 답 대기` and its last message (up to 1500 characters) | `waiting` |
  | stops on an error | waiting | `⚠️ <agent> 오류: <error>` | `error` |
  | works again | working | none | none |
  | its terminal is gone (1 minute without it; 10 minutes after the attach if never seen) | unchanged | `🛑 <agent> 종료` | `gone` |

  What was last reported per terminal is kept in `clickup_agents.json` in the state directory, so a restart never posts a comment twice; a failed call is tried again on the next poll.
- **`tasks.notifyCommand`** runs in the background with one JSON object on stdin, `{"event", "taskId", "taskTitle", "taskUrl", "host", "handle", "agentName", "snippet"}` (`snippet` at most 1500 characters: the last message, the error, or the first prompt on `attached`). Failures and timeouts (30 s) are logged.
- **Rate**: ClickUp allows 100 requests per minute per token, shared by everything you run with it. Per host, one list call every `tasks.refreshSecs` (60 suggested), the lists' statuses every 10 minutes, and comment reads as above; these background reads stop at 20 per minute per adash process. A 429 holds every call until its `X-RateLimit-Reset`.
