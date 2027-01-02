"use strict";
// Workflows (adash/v1): a list of runs, one run's dependency timeline with step evidence and actions, and a creator
// that writes the YAML dialect either by hand or from a visual builder of sequential, parallel and joining steps.
// Mounted by app.js. agents() returns the dashboard's live, local agents only.
// All data goes through `api` (the fixture demo answers it), so this module never reads live state on its own.
// A completed step describes that attempt, not the current settings of its terminal.
window.adashWorker = (s, live, L2) => {
  const p = typeof s.profile === "object" ? s.profile : null;
  const o = s.observation;
  const seen = o?.axes?.binding === "trusted" && o.handle === s.handle && o.identity && o.identity === s.identity ? o : null;
  const current = ["waiting", "ready", "dispatching", "running", "blocked", "uncertain"].includes(s.status) ? live : null;
  const name = p?.name || current?.name || seen?.name || s.agentName || live?.name || p?.id || s.profile || s.agent || s.id;
  const harness = current?.agentType || seen?.harness || s.harness || p?.harness || live?.agentType;
  const model = current?.model || seen?.model || s.model || p?.model;
  const suffix = harness === "antigravity" ? model?.match(/-(off|minimal|low|medium|high|xhigh|max)$/) : null;
  const level = current?.usage?.thinking || seen?.effort || suffix?.[1] || (model === s.model && s.effort) || p?.effort;
  const unknown = L2("미확인", "unknown");
  const now = !current && live?.agentType === harness && live?.model === model && live?.usage?.thinking;
  const effort = level || (now ? (s.attempt ? L2(`미기록 (현재 ${now})`, `not recorded (now ${now})`) : L2(`현재 ${now}`, `now ${now}`)) : unknown);
  const label = harness === "antigravity" ? "Antigravity" : harness === "claude" ? "Claude Code" : harness || unknown;
  const short = suffix && suffix[1] === level ? model.slice(0, -suffix[0].length) : model || unknown;
  return { name, harness: label, model: model || unknown, short, effort, summary: `${label} · ${short} · Effort ${effort}` };
};

// wakeSession(identity) reopens an asleep session when the user asks; sleepers() lists state.sleep.asleep.
window.adashFlows = ({ api, esc, L2, toast, FIXTURE, review, quick, agents: liveAgents, visitSession, wakeSession, sleepers }) => {
  const enc = encodeURIComponent;
  function boundSession(s) {
    if (!s?.handle || !s.identity) return null;
    const agents = liveAgents();
    const matches = agents.filter(a => a.identity === s.identity);
    if (matches.length !== 1) return null;
    const a = matches[0];
    if (a.handle === s.handle) return a;
    if (s.profile || a.ambiguous || !S.run?.cwd || a.worktreePath !== S.run.cwd || agents.some(x => x.handle === s.handle)) return null;
    return a;
  }
  const worker = s => window.adashWorker(s, boundSession(s), L2);
  const whoOf = s => worker(s).name;
  const evidence = window.adashEvidence({ esc, L2, whoOf });
  // The board stream reports committed changes. This is only a fallback after a missed update.
  const POLL_MS = 30000;
  const STATUS = {
    waiting: ["대기", "Waiting"], ready: ["준비됨", "Ready"], dispatching: ["보내는 중", "Dispatching"], running: ["실행 중", "Running"],
    blocked: ["막힘", "Blocked"], uncertain: ["확인 필요", "Uncertain"], succeeded: ["성공", "Succeeded"], failed: ["실패", "Failed"],
    skipped: ["건너뜀", "Skipped"], cancelled: ["취소됨", "Cancelled"], paused: ["일시 정지", "Paused"], approval: ["승인 필요", "Needs approval"],
    rejected: ["거절됨", "Rejected"], changes_requested: ["수정 요청", "Changes requested"],
  };
  const OUTCOME = { accepted: ["수락", "Accepted"], changes_requested: ["수정 요청", "Changes requested"], collected: ["의견 수집됨", "Collected"], human: ["사람 판단", "Human decision"] };
  const TYPES = {
    agent: ["에이전트", "Agent"], approval: ["승인", "Approval"], question: ["질문", "Question"], wait: ["대기 시간", "Wait"], notify: ["알림", "Notify"],
    review: ["그룹 검토", "Group review"],
    join: ["합류", "Join"], observe: ["관찰", "Observe"], condition: ["조건", "Condition"], snapshot: ["스냅숏", "Snapshot"], validate: ["검증", "Validate"], iteration: ["반복 끝", "Iteration end"],
  };
  const MODES = { accept: ["수락 검토", "Accept review"], discuss: ["토론", "Discussion"], free: ["자유 검토", "Free review"], propose: ["제안", "Proposals"] };
  const POLICIES = {
    unanimous: ["전원 수락", "Unanimous"], majority: ["과반수", "Majority"], quorum: ["정족수", "Quorum"],
    collect: ["의견 수집", "Collect only"], human: ["사용자 판정", "Human decision"],
  };
  const JOIN_MODES = ["all", "all_settled", "any_success", "first_success"];
  const BUILDER_FIELDS = { agent: ["agent", "profile", "prompt", "timeout"], approval: ["prompt"], question: ["prompt"], wait: ["seconds"], notify: ["message"], join: ["mode"] };
  const BUILDER_TYPES = Object.keys(BUILDER_FIELDS);
  const RUN_DONE = window.adashFinishedRuns;
  const archiveButton = r => FIXTURE ? "" : window.adashArchiveButton(r, esc, L2);
  const NEEDS_ME = new Set(["approval", "uncertain", "blocked", "changes_requested"]);
  const RETRYABLE = new Set(["failed", "blocked", "uncertain"]);
  const ID_RE = /^[A-Za-z0-9_-]{1,80}$/;
  const DRAFT_KEY = FIXTURE ? "adash.flows.draft.fixture" : "adash.flows.draft";
  const CWD_KEY = FIXTURE ? "adash.flows.cwd.fixture" : "adash.flows.cwd";

  const pair = (m, k) => (m[k] ? L2(m[k][0], m[k][1]) : String(k ?? "?"));
  const stLabel = (s) => pair(STATUS, s);
  const typeLabel = (t) => pair(TYPES, t);
  const tone = (s) => ({ succeeded: "ok", failed: "bad", rejected: "bad", blocked: "warn", uncertain: "warn", changes_requested: "warn", approval: "ask", running: "run", dispatching: "run", paused: "hold", cancelled: "off", skipped: "off" }[s] || "idle");
  const badge = (s) => `<span class="fl-st fl-${tone(s)}">${esc(stLabel(s))}</span>`;
  const toMs = (t) => (t == null || t === "" ? null : typeof t === "number" ? (t < 1e12 ? t * 1000 : t) : Date.parse(t) || null);
  const fmtAt = (t) => { const ms = toMs(t); return ms ? new Date(ms).toLocaleString("ko-KR", { month: "numeric", day: "numeric", hour: "2-digit", minute: "2-digit", second: "2-digit", hour12: false }) : ""; };
  const ago = (t) => {
    const ms = toMs(t); if (!ms) return "";
    const m = Math.max(0, (Date.now() - ms) / 60000);
    return m < 1 ? L2("방금", "just now") : m < 60 ? L2(`${Math.round(m)}분 전`, `${Math.round(m)} min ago`) : m < 1440 ? L2(`${(m / 60).toFixed(1)}시간 전`, `${(m / 60).toFixed(1)} h ago`) : L2(`${(m / 1440).toFixed(1)}일 전`, `${(m / 1440).toFixed(1)} d ago`);
  };
  const steps = (r) => (Array.isArray(r?.steps) ? r.steps : []);
  const base = (p) => String(p || "").split("/").pop();
  const pretty = (v) => (typeof v === "string" ? v : JSON.stringify(v, null, 2));
  // The run's approval/blocked status is a summary, not another pending decision.
  const needy = (r) => steps(r).filter((s) => NEEDS_ME.has(s.status)).length || Number(NEEDS_ME.has(r?.status) || r?.status === "paused");
  const progress = (r) => { const all = steps(r), done = all.filter((s) => ["succeeded", "skipped"].includes(s.status)).length; return { done, all: all.length, pct: all.length ? Math.round((100 * done) / all.length) : 0 }; };

  // Stages: a step sits one stage after the latest of its dependencies, so steps sharing a stage can run in parallel.
  function stages(list) {
    const by = new Map(list.map((s) => [s.id, s])), memo = new Map();
    const depth = (id, seen) => {
      if (memo.has(id)) return memo.get(id);
      const s = by.get(id); if (!s || seen.has(id)) return -1;
      seen.add(id);
      const d = 1 + Math.max(-1, ...(s.needs || []).map((n) => depth(n, seen)));
      seen.delete(id); memo.set(id, d); return d;
    };
    const out = [];
    for (const s of list) { const d = Math.max(0, depth(s.id, new Set())); (out[d] ||= []).push(s); }
    return out.filter(Boolean);
  }

  const S = {
    runs: [], listErr: "", filter: "all", q: "", id: null, run: null, runErr: "", events: null, step: null,
    view: "list", busy: 0, loading: null, again: false, timer: 0, open: new Set(), last: null, answers: new Map(), profiles: null, draft: null, out: "",
  };
  let dlg = null;
  const asleepOf = id => !!id && (sleepers?.() || []).some(x => x.identity === id);
  const org = window.adashOrganize({
    api, esc, L2, toast, FIXTURE, badge, stLabel, tone,
    runs: () => S.runs, isOpen: k => S.open.has(k), repaint: () => { if (dlg?.open) render(); }, asleep: asleepOf,
    onRun(res) {
      if (!dlg?.open) return;
      if (res?.id && res.id === S.id && Array.isArray(res.steps)) S.run = res;
      reload();
    },
  });
  const projects = () => [...new Set([...liveAgents(), ...(sleepers?.() || [])].map(a => a.project).filter(Boolean))].sort();
  const answerKey = (run, step) => `${run}/${step}`;
  const priority = r => ["approval", "blocked", "changes_requested", "failed", "paused"].indexOf(r.status);
  const rank = r => priority(r) < 0 ? 5 : priority(r);
  function selectRun(id) {
    if (S.view === "create") saveDraft();
    if (S.view === "organize") org.closeProject();
    S.id = id; S.run = null; S.events = null; S.step = null; S.runErr = ""; S.view = "detail";
    S.open.clear();
    q$(".fl-main").scrollTop = 0;
  }

  // Write innerHTML only when it changed, so polling never swaps nodes under the pointer or a focused field.
  // A focused checkbox is redrawn (its state is in the markup) and gets the focus back by its data-fk key.
  function set(el, html) {
    if (!el || el._h === html) return;
    const a = document.activeElement, inside = a && el.contains(a);
    if (inside && a.matches("textarea, select, input:not([type=checkbox]):not([type=radio])")) return;
    const fk = inside ? a.dataset.fk : null;
    el.innerHTML = html; el._h = html;
    if (fk) el.querySelector(`[data-fk="${CSS.escape(fk)}"]`)?.focus();
  }
  const q$ = (s) => dlg.querySelector(s);

  function mount() {
    dlg = document.createElement("dialog");
    dlg.className = "flows-dlg"; dlg.id = "flows-dlg";
    dlg.setAttribute("aria-labelledby", "fl-title");
    dlg.innerHTML = `<div class="fl-head">
        <h3 id="fl-title">${esc(L2("워크플로", "Workflows"))}</h3>
        <span class="fl-sub muted small"></span><span class="spacer"></span>
        <button type="button" data-a="organize" title="${esc(L2("이전 실행에 쓰인 세션을 골라 그룹으로 묶습니다. 자동으로 고르지 않습니다", "Pick sessions earlier runs used and group them; nothing is picked for you"))}">${esc(L2("이전 실행 정리", "Clean up runs"))}</button>
        <button type="button" data-a="review" ${review ? "" : "disabled"} title="${esc(L2("파일 하나를 검토 그룹에 맡기는 네이티브 검토를 시작합니다", "Start a native review of one file by a review group"))}">${esc(L2("네이티브 검토", "Native review"))}</button>
        <button type="button" data-a="new" class="primary">${esc(L2("새 워크플로", "New workflow"))}</button>
        <button type="button" data-a="close" aria-label="${esc(L2("닫기", "Close"))}">✕</button>
      </div>
      <div class="fl-body">
        <aside class="fl-side">
          <div class="fl-filters" role="group"></div>
          <input type="search" class="fl-search" placeholder="${esc(L2("이름·ID·폴더·파일로 찾기", "Filter by name, ID, folder or file"))}">
          <div class="fl-list" role="list"></div>
        </aside>
        <section class="fl-main" aria-live="polite"></section>
      </div>`;
    document.body.append(dlg);
    dlg.addEventListener("click", onClick);
    dlg.addEventListener("input", onInput);
    dlg.addEventListener("change", onChange);
    dlg.addEventListener("submit", (e) => {
      if (!e.target.matches("[data-oform]")) return;
      e.preventDefault();
      org.openProject(e.target.querySelector("[data-oproject]").value.trim()).then(render);
      render();
    });
    dlg.addEventListener("toggle", (e) => { const k = e.target?.dataset?.k; if (k) e.target.open ? S.open.add(k) : S.open.delete(k); }, true);
    dlg.addEventListener("close", () => { clearTimeout(S.timer); S.timer = 0; saveDraft(); });
  }

  // ---------- loading ----------
  async function loadList() {
    try {
      const r = await api("GET", "/api/flows", undefined, { quiet: true });
      S.runs = r.sort((a, b) => rank(a) - rank(b) || b.updatedAt - a.updatedAt);
      S.listErr = "";
    } catch (e) { S.listErr = e.message; }
  }
  async function loadDetail() {
    const id = S.id; if (!id) return;
    try {
      const [run, ev] = await Promise.all([
        api("GET", `/api/flows/${enc(id)}`, undefined, { quiet: true }),
        api("GET", `/api/flows/${enc(id)}/events`, undefined, { quiet: true }).catch(() => null),
        org.loadRun(id),
      ]);
      if (S.id !== id) return;
      // An immediate refresh after start can see only waiting tasks. When a
      // decision first arrives, surface it without stealing focus from an answer.
      const wasPending = new Set(steps(S.run).filter(s => NEEDS_ME.has(s.status)).map(s => s.id));
      if (!wasPending.has(S.step) && steps(run).some(s => NEEDS_ME.has(s.status) && !wasPending.has(s.id))) S.step = null;
      S.run = run; S.runErr = "";
      S.events = Array.isArray(ev) ? ev : Array.isArray(ev?.events) ? ev.events : null;
    } catch (e) {
      if (S.id !== id) return;
      if (e.status === 404) { toast(L2("워크플로를 찾을 수 없습니다", "Workflow not found")); S.id = null; S.run = null; if (S.view === "detail") S.view = "list"; }
      else S.runErr = e.message;
    }
  }
  async function reload() {
    // A call during a running one runs once more after it, so a reload after an action never gets lost.
    if (S.loading) { S.again = true; return S.loading; }
    S.loading = (async () => {
      do {
        S.again = false;
        await Promise.all([loadList(), S.view === "detail" ? loadDetail() : null, S.view === "organize" ? org.reloadProject() : null]);
      } while (S.again);
    })();
    try { await S.loading; } finally { S.loading = null; }
    render();
  }
  function schedule() { clearTimeout(S.timer); if (dlg?.open) S.timer = setTimeout(tick, POLL_MS); }
  async function tick() {
    if (!dlg.open) return;
    if (!S.busy && !document.hidden && S.view !== "create") await reload();
    schedule();
  }

  // ---------- rendering ----------
  function render() {
    dlg.classList.toggle("fl-detail", S.view !== "list");
    dlg.classList.toggle("fl-busy", S.busy > 0);
    const active = S.runs.filter((r) => !RUN_DONE.has(r.status)).length, need = S.runs.filter((r) => needy(r) > 0).length;
    set(q$(".fl-sub"), esc(L2(`진행 ${active} · 확인 ${need}`, `${active} active · ${need} pending`)));
    renderFilters(); renderList();
    if (S.view !== "create") renderRun();
  }
  function renderFilters() {
    const f = [["all", L2("전체", "All")], ["active", L2("진행 중", "Active")], ["need", L2("확인 필요", "Needs you")], ["done", L2("끝남", "Finished")], ["archived", L2("보관됨", "Archived")]];
    set(q$(".fl-filters"), f.map(([k, l]) => `<button type="button" data-a="filter" data-f="${k}" aria-pressed="${S.filter === k}" class="${S.filter === k ? "on" : ""}">${esc(l)}</button>`).join(""));
  }
  function renderList() {
    const q = S.q.trim().toLowerCase();
    const archived = (r) => !!r.organization?.archived;
    const keep = (r) => (S.filter === "archived" ? archived(r) : !archived(r) && (S.filter === "all" || (S.filter === "active" && !RUN_DONE.has(r.status)) || (S.filter === "need" && needy(r) > 0) || (S.filter === "done" && RUN_DONE.has(r.status))))
      && (!q || [r.name, r.id, r.cwd, r.review?.file].some((x) => String(x || "").toLowerCase().includes(q)));
    const rows = S.runs.filter(keep).map((r) => {
      const p = progress(r), n = needy(r);
      return `<div role="listitem" class="fl-entry"><button type="button" class="fl-item ${r.id === S.id && S.view === "detail" ? "on" : ""}" data-a="pick" data-id="${esc(r.id)}">
        <span class="fl-i-top"><b class="fl-nm" data-no-i18n>${esc(r.name || r.id)}</b>${badge(r.status)}</span>
        ${r.organization ? `<span class="fl-i-org">${org.listTags(r)}</span>` : ""}
        <span class="fl-i-sub small muted">${esc(L2(`${p.done}/${p.all} 단계`, `${p.done}/${p.all} steps`))} · ${esc(ago(r.updatedAt))}${n ? ` · <span class="fl-need">${esc(L2(`확인 ${n}`, `${n} need you`))}</span>` : ""}</span>
        ${r.review ? `<span class="fl-i-rv small"><span>${esc(L2("검토", "Review"))}</span> <span data-no-i18n>${esc(base(r.review.file))}</span> · ${esc(L2(`${r.review.round ?? 1}차`, `round ${r.review.round ?? 1}`))}</span>` : ""}
        <span class="fl-bar" aria-hidden="true"><i style="width:${p.pct}%"></i></span>
      </button>${archiveButton(r)}</div>`;
    }).join("");
    const empty = S.listErr ? `<p class="fl-err small">${esc(L2("불러오기 실패", "Load failed"))}: ${esc(S.listErr)}</p>`
      : `<p class="muted small fl-empty">${esc(S.runs.length ? L2("조건에 맞는 워크플로가 없습니다", "No workflow matches") : L2("아직 워크플로가 없습니다", "No workflows yet"))}</p>`;
    set(q$(".fl-list"), (S.listErr && rows ? `<p class="fl-err small">${esc(S.listErr)}</p>` : "") + (rows || empty));
  }

  function renderRun() {
    const main = q$(".fl-main");
    if (S.view === "organize") {
      if (!main.querySelector(".org-body")) { main.innerHTML = `${org.projectForm(projects())}<div class="org-body"></div>`; main._h = null; }
      set(q$(".org-body"), org.projectBody());
      return;
    }
    if (S.view === "list" || !S.id) {
      set(main, `<div class="fl-blank"><h4>${esc(L2("어떤 일을 맡길까요?", "What would you like to delegate?"))}</h4>
        <p>${esc(L2("예: 두 사람이 초안을 따로 검토하고, 의견이 다른 부분만 모아서 나에게 물어봐.", "For example: get two independent reviews and ask me only where they disagree."))}</p>
        <div class="fl-row"><button type="button" class="primary" data-a="new">${esc(L2("말로 설명", "Describe the task"))}</button>
        <button type="button" data-a="direct">${esc(L2("직접 지정", "Assign tasks"))}</button>
        <button type="button" data-a="advanced">${esc(L2("고급 편집기", "Advanced editor"))}</button></div></div>`);
      return;
    }
    const r = S.run;
    if (!r) { set(main, `<div class="fl-blank">${S.runErr ? `<p class="fl-err">${esc(L2("불러오기 실패", "Load failed"))}: ${esc(S.runErr)}</p><button type="button" data-a="reload">${esc(L2("다시 불러오기", "Reload"))}</button>` : `<p class="muted">${esc(L2("불러오는 중…", "Loading…"))}</p>`}</div>`); return; }
    const list = steps(r);
    const pending = RUN_DONE.has(r.status) ? [] : list.filter(s => s.status === "approval");
    const proposal = r.proposal && !r.proposal.approved;
    if (proposal && pending.length) S.step = pending[0].id;
    if (!list.some(s => s.id === S.step)) {
      S.step = (pending[0] || list.find(s => RETRYABLE.has(s.status)) || list.find(s => ["running", "dispatching", "ready", "waiting"].includes(s.status)) || list.at(-1))?.id || null;
    }
    const selected = list.find(s => s.id === S.step);
    const gate = pending.includes(selected) || selected?.status === "blocked" || selected?.status === "uncertain";
    const panel = `<div class="fl-step${gate ? " fl-gate" : ""}" data-revision="${r.revision}">${sessionLink(selected)}${stepPanel(r, selected)}</div>`;
    const counts = {};
    for (const s of list) counts[s.status] = (counts[s.status] || 0) + 1;
    const p = progress(r);
    const heading = `<div class="fl-dh">
        <button type="button" class="fl-back" data-a="back">← ${esc(L2("목록", "List"))}</button>
        <h4 data-no-i18n>${esc(r.name || r.id)}</h4>${badge(r.status)}${r.outcome ? `<span class="fl-out-tag">${esc(pair(OUTCOME, r.outcome))}</span>` : ""}
        <span class="spacer"></span><div class="fl-acts">${runActions(r)}</div>
      </div>
      ${proposal && r.proposal.request !== r.name ? `<p class="fl-subject" data-no-i18n>${esc(r.proposal.request)}</p>` : ""}
      ${org.banner(r)}`;
    if (proposal && (gate || r.status === "running")) {
      const planner = list.find(s => s.id === "planner");
      const waiting = planner?.status === "ready" && planner.message;
      set(main, heading + (gate ? panel : `<p class="fl-hint">${esc(waiting ? L2("에이전트가 요청을 받을 수 있을 때까지 기다립니다.", "Waiting for the agent to be available.") : L2("에이전트에게 계획만 요청했습니다. 확인 전에는 작업을 시작하지 않습니다.", "Only a plan was requested. No tasks start until you review it."))}</p>
        <p data-no-i18n>${esc(planner?.agentName || "")} · ${esc(waiting || stLabel(planner?.status))}</p>`) + lastBox() + eventsBox());
      return;
    }
    const html = `${heading}
      ${pending.length && (!gate || pending.length > 1) ? `<div class="fl-row fl-pending"><span class="small">${esc(L2("답변 대기", "Waiting for input"))}</span>${pending.map(s => `<button type="button" data-a="step" data-step="${esc(s.id)}" aria-pressed="${s.id === S.step}">${esc(s.id)}</button>`).join("")}</div>` : ""}
      ${r.automatic ? `<p class="fl-hint">${esc(L2("자동 제안", "Automatic suggestion"))} · <span data-no-i18n>${esc(r.automatic.originName)}</span>
        ${r.automatic.directStatus ? ` · ${esc(L2("직접 진행", "Direct follow-up"))}: <span data-no-i18n>${esc(r.automatic.directReason || r.automatic.directStatus)}</span>` : ""}</p>` : ""}
      ${r.supersededBy ? `<button type="button" data-a="pick" data-id="${esc(r.supersededBy)}">${esc(L2("수정된 실행 보기", "Open revised run"))}</button>` : ""}
      ${r.source ? `<button type="button" data-a="pick" data-id="${esc(r.source.run)}">${esc(L2("원래 결과 보기", "Open source run"))} · ${esc(r.source.step)}</button>` : ""}
      ${gate ? panel : ""}
      ${list.filter(s => s !== selected && ["blocked","uncertain"].includes(s.status)).map(s => `<button type="button" data-a="step" data-step="${esc(s.id)}">${esc(whoOf(s))} · ${esc(clip(s.message || stLabel(s.status), 90))}</button>`).join("")}
      ${r.review ? reviewBox(r) : ""}
      <div class="fl-meta small muted">
        <span>ID <code>${esc(r.id)}</code></span>${r.cwd ? `<span>${esc(L2("폴더", "Folder"))} <code>${esc(r.cwd)}</code></span>` : ""}
        <span>${esc(L2("판", "Rev"))} ${esc(r.revision ?? "?")}</span>
        ${r.createdAt ? `<span>${esc(L2("시작", "Started"))} ${esc(fmtAt(r.createdAt))}</span>` : ""}
        ${r.updatedAt ? `<span>${esc(L2("갱신", "Updated"))} ${esc(fmtAt(r.updatedAt))}</span>` : ""}
        ${S.runErr ? `<span class="fl-err">${esc(L2("새로 고침 실패", "Refresh failed"))}: ${esc(S.runErr)}</span>` : ""}
      </div>
      ${hint(r)}
      <div class="fl-prog"><span class="fl-bar wide" aria-hidden="true"><i style="width:${p.pct}%"></i></span>
        <span class="small">${esc(L2(`${p.done}/${p.all} 완료`, `${p.done}/${p.all} done`))}</span>
        ${Object.entries(counts).map(([k, n]) => `<span class="fl-st fl-${tone(k)} fl-cnt">${esc(stLabel(k))} ${n}</span>`).join("")}
      </div>
      ${lastBox()}
      ${summariesBox(r)}
      ${org.detail(r)}
      <h5>${esc(L2("단계와 의존성", "Steps and dependencies"))}</h5>
      ${timeline(list, true)}
      ${gate ? "" : panel}
      ${eventsBox()}`;
    set(main, html);
  }
  function hint(r) {
    const msg = r.status === "paused" ? L2("일시 정지됨: 다시 시작하면 준비된 단계부터 이어 갑니다.", "Paused: resume continues from the ready steps.")
      : r.status === "changes_requested" ? L2("검토자가 수정을 요청했습니다. 파일을 고친 뒤 '다음 검토 차례'로 다시 검토를 받으세요.", "Reviewers asked for changes. Edit the file, then start the next review round.")
      : "";
    return (msg ? `<p class="fl-hint small">${esc(msg)}</p>` : "") + (r.message ? `<p class="fl-hint small" data-no-i18n>${esc(r.message)}</p>` : "");
  }
  // Another review round: after changes were requested or a finished review, while rounds remain.
  function canNext(r) {
    if (!r.review || !["changes_requested", "succeeded"].includes(r.status)) return false;
    const max = r.review.group?.maxRounds ?? r.review.group?.max_rounds ?? 0;
    return !max || (r.review.round ?? 1) < max;
  }
  function runActions(r) {
    const b = (a, label, tip, cls = "") => `<button type="button" class="${cls}" data-a="act" data-act="${a}" title="${esc(tip)}" ${S.busy ? "disabled" : ""}>${esc(label)}</button>`;
    const out = [];
    if (FIXTURE) return "";
    out.push(archiveButton(r));
    if (canNext(r)) out.push(b("next", L2("다음 검토 차례", "Next review round"), L2("수정한 파일로 같은 검토 그룹에 다음 차례 검토를 요청합니다", "Ask the same review group for another round on the edited file"), "primary"));
    if (!RUN_DONE.has(r.status) && !["paused", "changes_requested"].includes(r.status)) out.push(b("pause", L2("일시 정지", "Pause"), L2("새 단계를 보내지 않습니다. 이미 실행 중인 단계는 계속됩니다", "No new steps are sent; running steps continue")));
    if (r.status === "paused") out.push(b("resume", L2("다시 시작", "Resume"), L2("준비된 단계부터 이어 갑니다", "Continue from the ready steps"), "primary"));
    if (!RUN_DONE.has(r.status)) out.push(b("cancel", L2("취소", "Cancel"), L2("남은 단계를 보내지 않습니다. 실행 중인 에이전트 프로세스는 끝내지 않습니다", "Stops sending steps; running agent processes are not killed"), "danger"));
    out.push(`<button type="button" data-a="reload" title="${esc(L2("지금 새로 고침", "Refresh now"))}" ${S.busy ? "disabled" : ""}>↻</button>`);
    return out.join("");
  }
  function votes(list) {
    return `<ul class="fl-votes">${list.filter(s => s.type === "agent").map(s => {
      const v = s.result?.verdict, findings = s.result?.findings;
      const label = v === "accepted" ? L2("수락", "Accepted") : v === "changes_requested" ? L2("수정 필요", "Changes requested") : stLabel(s.status);
      const note = Array.isArray(findings) ? findings : s.result ? [s.result.answer ?? pretty(s.result)] : s.message ? [s.message] : [];
      const w = worker(s);
      return `<li><div class="fl-voter"><b data-no-i18n>${esc(w.name)}</b>
        <span class="muted small" data-no-i18n>${esc(w.summary)}</span>
        <span class="fl-st fl-${v === "changes_requested" ? "warn" : tone(s.status)}">${esc(label)}</span></div>
        ${note.length ? `<ol data-no-i18n>${note.map(f => `<li>${esc(pretty(f))}</li>`).join("")}</ol>` : ""}</li>`;
    }).join("")}</ul>`;
  }
  function reviewBox(r) {
    const v = r.review, g = v.group, art = v.artifact || {};
    const previous = [...(v.history || [])].reverse();
    const round = n => L2(`${n}차 검토`, `Round ${n}`);
    const history = previous.map(h => `<details data-k="round:${h.round}" ${S.open.has(`round:${h.round}`) ? "open" : ""}>
      <summary>${esc(round(h.round))}${h.artifact?.sha256 ? ` · <code>${esc(h.artifact.sha256.slice(0, 12))}</code>` : ""}</summary>
      ${votes(h.steps)}</details>`).join("");
    return `<section class="fl-review">
      <div class="fl-review-title"><b>${esc(L2(`검토 ${v.round}/${g.maxRounds}차`, `Round ${v.round} of ${g.maxRounds}`))}</b>
        <span data-no-i18n>${esc(g.name || g.id)}</span>
        <span class="small muted">${esc(pair(MODES, v.mode))} · ${esc(pair(POLICIES, g.policy))}${g.policy === "quorum" ? ` ${esc(g.quorum)}` : ""}</span></div>
      ${votes(steps(r))}
      ${history}
      <details data-k="snapshot" ${S.open.has("snapshot") ? "open" : ""}>
        <summary>${esc(L2("검토본", "Snapshot"))} · <code data-no-i18n>${esc(base(v.file))}</code></summary>
        <pre data-no-i18n>${esc([v.file, art.path, art.sha256].filter(Boolean).join("\\n"))}</pre>
      </details></section>`;
  }
  function lastBox() {
    const l = S.last; if (!l || l.id !== S.id) return "";
    return `<details class="fl-last bad" data-k="last" ${S.open.has("last") ? "open" : ""}>
      <summary><b>${esc(actLabel(l.action))}</b>${l.step ? ` · <code data-no-i18n>${esc(l.step)}</code>` : ""} · ${esc(L2("실패", "failed"))} · ${esc(fmtAt(l.at))}${l.msg ? ` · <span data-no-i18n>${esc(l.msg)}</span>` : ""}</summary>
      <pre data-no-i18n>${esc(pretty(l.data ?? {}))}</pre></details>`;
  }
  const actLabel = (a) => ({ pause: L2("일시 정지", "Pause"), resume: L2("다시 시작", "Resume"), cancel: L2("취소", "Cancel"), retry: L2("다시 시도", "Retry"), approve: L2("승인", "Approve"), reject: L2("거절", "Reject"), next: L2("다음 차례", "Next round") }[a] || a);

  function timeline(list, live) {
    if (!list.length) return `<p class="muted small">${esc(L2("단계가 없습니다", "No steps"))}</p>`;
    const st = stages(list);
    return `<ol class="fl-tl">${st.map((grp, i) => `<li class="fl-stage">
      <div class="fl-sh small muted">${esc(L2(`${i + 1}단계`, `Stage ${i + 1}`))}${grp.length > 1 ? ` · ${esc(L2(`병렬 ${grp.length}`, `${grp.length} parallel`))}` : ""}</div>
      ${grp.map((s) => card(s, live)).join("")}</li>`).join("")}</ol>`;
  }
  function card(s, live) {
    const needs = s.needs || [];
    const w = (s.profile || s.agent || s.handle) && worker(s);
    const label = live && S.run?.digest && s.prompt ? s.prompt.split("\n")[0].slice(0, 60) : s.id;
    const inner = `<span class="fl-c-top"><span class="fl-dot" aria-hidden="true"></span><b data-no-i18n>${esc(label)}</b><span class="fl-type small">${esc(typeLabel(s.type))}</span></span>
      ${live ? `<span class="fl-c-st small">${esc(stLabel(s.status))}${s.attemptNo ? ` · ${esc(L2(`시도 ${s.attemptNo}`, `try ${s.attemptNo}`))}` : ""}</span>` : ""}
      ${w ? `<span class="fl-c-ag small" data-no-i18n>${esc(w.name)} · ${esc(w.harness)}</span>
        <span class="fl-worker small muted" data-no-i18n>${esc(w.short)}</span>
        <span class="fl-worker small muted" data-no-i18n>Effort ${esc(w.effort)}</span>` : ""}
      ${needs.length && !(live && S.run?.digest) ? `<span class="fl-c-needs small" title="${esc(L2("먼저 끝나야 하는 단계", "Runs after"))}">← <span data-no-i18n>${esc(needs.join(", "))}</span></span>` : ""}
      ${live && s.message ? `<span class="fl-c-msg small" data-no-i18n>${esc(String(s.message).slice(0, 140))}</span>` : ""}`;
    return live ? `<button type="button" class="fl-card fl-${tone(s.status)} ${s.id === S.step ? "on" : ""}" data-a="step" data-step="${esc(s.id)}" aria-pressed="${s.id === S.step}">${inner}</button>`
      : `<div class="fl-card fl-idle">${inner}</div>`;
  }
  const reportMd = window.markdownit({ html: false, linkify: false, breaks: true }).disable(["image", "link", "autolink"]);
  const blockKey = (r,s) => `${r.id}/${s.id}/${s.attempt}`;
  function blocker(r, s, dis) {
    const a = liveAgents().find(x => x.handle === s.handle && x.identity === s.identity);
    const same = a?.prompt?.includes(`[adash job ${s.attempt}]`);
    const busy = a && (a.state === "working" || a.state === "asking" || a.queued);
    const current = same && a.lastAnswerAt >= s.startedAt && a.lastMessage;
    const canReply = same && s.status === "blocked" && s.confirmed && !a.draft && !a.auth && !a.ask && !busy && ["done","idle"].includes(a.state);
    const answered = a && !same && a.lastHumanAt > s.startedAt;
    const note = busy ? L2("담당자가 작업 중입니다. 중복 전송하지 않습니다.", "The agent is working. No duplicate will be sent.")
      : !a ? L2("원래 세션이 연결되어 있지 않습니다.", "Original session unavailable.")
      : answered ? L2("이미 후속 메시지가 전달됐습니다. 같은 작업을 다시 시작하지 마세요.", "A follow-up was already sent. Do not restart the same work.")
      : s.status === "uncertain" ? L2("이전 전달 여부가 불확실합니다. 다시 보내면 중복될 수 있습니다.", "Delivery is unconfirmed. Retrying may duplicate work.")
      : a.draft ? L2("작성 중인 입력이 있어 전송하지 않습니다.", "An unsent draft is protected.") : "";
    const choices = canReply ? (a.decisions || []).map((d,i) => `<div class="fl-row"><b>${esc(d.text)}</b>${(d.options || []).map(o =>
      `<button type="button" data-a="choice" data-idx="${i+1}" data-value="${esc(o)}">${esc(o)}</button>`).join("")}</div>`).join("") : "";
    return `<section class="fl-block"><h4>${esc(whoOf(s))} · ${esc(stLabel(s.status))}</h4>
      <p class="fl-subject" data-no-i18n>${esc(s.message || s.observation?.error || stLabel(s.status))}</p>
      ${current ? `<div class="md fl-report" data-no-i18n>${reportMd.render(current)}</div>` : ""}
      ${note ? `<p class="fl-hint">${esc(note)}</p>` : ""}
      ${canReply ? `${choices}<label class="fl-ans"><span>${esc(L2("담당자에게 보낼 답변", "Your reply to this agent"))}</span>
        <textarea rows="3" data-reply="${esc(blockKey(r,s))}">${esc(S.answers.get(blockKey(r,s)) || "")}</textarea></label>
        <button type="button" class="primary" data-a="act" data-act="respond" data-step="${esc(s.id)}" ${dis}>${esc(L2("답변하고 이 단계 계속", "Reply and continue this step"))}</button>` : ""}
      ${!busy && !answered ? `<details><summary>${esc(L2("이전 지시로 다시 시작", "Restart with the previous instructions"))}</summary>
        <button type="button" data-a="act" data-act="retry" data-step="${esc(s.id)}" ${dis}>${esc(L2("이 단계 다시 시도", "Retry this step"))}</button></details>` : ""}
      <details><summary>${esc(L2("원래 작업", "Original task"))}</summary><p class="fl-subject" data-no-i18n>${esc(s.prompt || "")}</p></details></section>`;
  }
  function stepPanel(r, s) {
    if (!s) return `<p class="muted small">${esc(L2("단계를 누르면 증거와 작업이 여기에 보입니다.", "Select a step to see its evidence and actions."))}</p>`;
    const deps = steps(r).filter((x) => (x.needs || []).includes(s.id)).map((x) => x.id);
    const w = (s.agent || s.handle || s.profile) && worker(s);
    const field = (label, value) => [label, `<span data-no-i18n>${esc(value)}</span>`];
    const kv = [
      [L2("종류", "Type"), esc(typeLabel(s.type))],
      [L2("상태", "Status"), badge(s.status)],
      ...(w ? [
        field(s.profile ? L2("프로필", "Profile") : L2("에이전트", "Agent"), w.name),
        field(L2("하네스", "Harness"), w.harness),
        field(L2("모델", "Model"), w.model),
        field("Effort", w.effort),
      ] : []),
      s.attempt ? [L2("시도", "Attempt"), esc(s.attempt)] : null,
      s.handle ? [L2("핸들", "Handle"), `<code data-no-i18n>${esc(s.handle)}</code>`] : null,
      [L2("먼저", "After"), (s.needs || []).length ? `<span data-no-i18n>${esc(s.needs.join(", "))}</span>` : esc(L2("없음(바로 시작)", "none (starts first)"))],
      deps.length ? [L2("다음", "Then"), `<span data-no-i18n>${esc(deps.join(", "))}</span>`] : null,
      s.seconds != null ? [L2("대기", "Wait"), esc(L2(`${s.seconds}초`, `${s.seconds} s`))] : null,
      s.mode ? [L2("합류 방식", "Join mode"), esc(s.mode)] : null,
    ].filter(Boolean);
    const dis = S.busy || r.status === "paused" || (RUN_DONE.has(r.status) && r.status !== "failed") ? "disabled" : "";
    const acts = [];
    if (s.status === "approval") {
      if (s.type === "question") acts.push(`<label class="fl-ans"><span class="small muted">${esc(L2("답", "Answer"))}</span><textarea data-ans="${esc(s.id)}" rows="3">${esc(S.answers.get(answerKey(r.id, s.id)) || "")}</textarea></label>`);
      acts.push(`<button type="button" class="primary" data-a="act" data-act="approve" data-step="${esc(s.id)}" ${dis}>${esc(s.type === "question" ? L2("답 보내기", "Send answer") : L2("승인", "Approve"))}</button>`);
      acts.push(`<button type="button" class="danger" data-a="act" data-act="reject" data-step="${esc(s.id)}" ${dis}>${esc(L2("거절", "Reject"))}</button>`);
    }
    if (s.status === "blocked" || s.status === "uncertain") return blocker(r,s,dis);
    if (s.status === "failed") {
      const session = boundSession(s);
      const moved = session && session.handle !== s.handle;
      const missing = s.type === "agent" && s.identity && !s.profile && !session;
      const changed = moved && (s.attemptNo || s.attempt || s.model && s.model !== session.model || s.harness && s.harness !== session.agentType ||
        s.effort && s.effort !== session.usage?.thinking);
      const busy = moved && (!["idle","done"].includes(session.state) || session.draft || session.ask || session.auth || session.queued || session.lastError);
      const reason = missing ? L2("원래 대화를 먼저 재개하세요.", "Resume the original conversation first.")
        : changed ? L2("기존 시도 또는 설정 변경이 있어 새 계획이 필요합니다.", "Prior attempt or changed settings. Review a new plan.")
        : busy ? L2("재개된 세션이 비어 있어야 합니다.", "The resumed session must be idle with an empty composer.") : "";
      const label = moved ? L2("재개된 세션에서 다시 시도", "Retry in resumed session") : L2("이 단계 다시 시도", "Retry this step");
      if (reason) acts.push(`<span class="small muted">${esc(reason)}</span>`);
      acts.push(`<button type="button" data-a="act" data-act="retry" data-step="${esc(s.id)}" ${reason ? "disabled" : dis}>${esc(label)}</button>`);
    }
    const det = (k, label, body) => `<details data-k="${esc(k)}" ${S.open.has(k) ? "open" : ""}><summary>${esc(label)}</summary><pre data-no-i18n>${esc(body)}</pre></details>`;
    const text = s.prompt ?? s.message;
    if (s.status === "approval") {
      if (r.proposal && !r.proposal.approved) {
        const plan = r.proposal.plan || steps(r).find(x => x.id === "planner")?.result;
        return `<h4 data-no-i18n>${esc(plan.name)}</h4><p>${esc(L2(`계획 ${plan.stages.length}단계를 확인하고 담당자와 내용을 수정할 수 있습니다.`, `Review and edit the ${plan.stages.length} proposed stages before starting.`))}</p>
          <div class="fl-sp-acts"><button type="button" class="primary" data-a="editPlan" ${dis}>${esc(L2("계획 확인·수정", "Review and edit plan"))}</button>${acts.at(-1)}</div>`;
      }
      const subject = s.type === "observe" ? s.result?.answer : s.prompt;
      const results = steps(r).filter(d => s.needs?.includes(d.id) && d.result != null);
      return `<h5 data-no-i18n>${esc(r.digest ? typeLabel(s.type) : s.id)}</h5><p class="fl-subject" data-no-i18n>${esc(subject)}</p>
        ${results.map(d => `<div class="fl-ev-in">${evidence(r, d)}${talkBtn(d)}</div>`).join("")}
        ${s.type === "observe" ? `<p class="small muted">${esc(L2("이 답변이 요청한 작업에 해당하는지 확인하세요.", "Confirm that this answer belongs to this task."))}</p>` : ""}
        <div class="fl-sp-acts">${acts.join("")}</div>`;
    }
    return `<div class="fl-sp-head"><h5 data-no-i18n>${esc(s.id)}</h5><span class="spacer"></span>${acts.length ? `<div class="fl-sp-acts">${acts.join("")}</div>` : ""}</div>
      <dl class="fl-kv2">${kv.map(([k, v]) => `<dt>${esc(k)}</dt><dd>${v}</dd>`).join("")}</dl>
      ${s.message && s.prompt != null ? `<p class="fl-msg" data-no-i18n>${esc(s.message)}</p>` : ""}
      ${text != null && text !== "" ? det(`p:${s.id}`, s.type === "notify" ? L2("알림 내용", "Message") : L2("지시·질문", "Prompt"), String(text)) : ""}
      ${s.result != null ? evidence(r, s) + talkBtn(s) : `<p class="muted small">${esc(L2("아직 제출된 결과가 없습니다.", "No result submitted yet."))}</p>`}`;
  }
  function eventsBox() {
    const ev = S.events;
    if (ev == null) return `<p class="muted small">${esc(L2("이벤트 기록을 불러오지 못했습니다", "Event log unavailable"))}</p>`;
    const rows = ev.slice(-300).reverse().map((e) => {
      const kind = e.event;
      const step = (e.steps || []).map(s => s.id).join(", ");
      const msg = (e.steps || []).map(s => [s.from, s.to].filter(Boolean).map(stLabel).join(" → ")).join(", ") || stLabel(e.to);
      return `<li><span class="fl-ev-t small muted">${esc(fmtAt(e.at ?? e.ts ?? e.time))}</span><span class="fl-ev-k small">${esc(kind)}</span>${step ? `<code data-no-i18n>${esc(step)}</code>` : ""}<span class="fl-ev-m" data-no-i18n>${esc(typeof msg === "string" ? msg : JSON.stringify(msg))}</span></li>`;
    }).join("");
    return `<details class="fl-ev" data-k="ev" ${S.open.has("ev") ? "open" : ""}><summary>${esc(L2(`이벤트 ${ev.length}`, `Events ${ev.length}`))}</summary>${rows ? `<ol>${rows}</ol>` : `<p class="muted small">${esc(L2("아직 이벤트가 없습니다", "No events yet"))}</p>`}</details>`;
  }

  // ---------- results: summaries of every finished agent step, and a side discussion with the same session ----------
  const KEYS = ["summary", "answer", "verdict", "decision", "conclusion", "recommendation", "findings", "issues", "changes", "next", "text", "message"];
  const clip = (t, n = 600) => (t.length > n ? `${t.slice(0, n)}…` : t);
  const norm = (t) => String(t ?? "").replace(/\s+/g, " ").trim();
  // Named key fields first; otherwise the top-level scalars. The full evidence is in the step panel.
  function keyHtml(v, n = 600) {
    if (v == null) return "";
    const named = typeof v !== "object" || Array.isArray(v) ? [["", v]] : KEYS.filter((k) => v[k] != null && v[k] !== "").map((k) => [k, v[k]]);
    const rows = (named.length ? named : Object.entries(v).filter(([, x]) => x == null || typeof x !== "object")).slice(0, 6);
    if (!rows.length) return `<p class="muted small">${esc(L2("요약할 값이 없습니다. '자세히'에서 전체 결과를 보세요.", "Nothing to summarize; see Details for the full result."))}</p>`;
    const text = (x) => (Array.isArray(x) ? x.map((i) => `• ${typeof i === "string" ? i : JSON.stringify(i)}`).join("\n") : pretty(x));
    return `<dl class="fl-key">${rows.map(([k, x]) => `${k ? `<dt data-no-i18n>${esc(k)}</dt>` : ""}<dd data-no-i18n>${esc(clip(text(x), n))}</dd>`).join("")}</dl>`;
  }
  const discussable = (r, s) => s.type === "agent" && s.status === "succeeded" && s.result != null && !(r.proposal && s.id === "planner");
  // An asleep session is reopened only by this button; nothing wakes on its own.
  const wakeButton = s => wakeSession && !FIXTURE && asleepOf(s?.identity) ? `<button type="button" data-a="wake" data-identity="${esc(s.identity)}" title="${esc(L2("잠든 같은 세션을 다시 엽니다", "Reopens the same asleep session"))}">${esc(L2("세션 다시 열기", "Reopen session"))}</button>` : "";
  const sessionButton = s => boundSession(s) ? `<button type="button" data-a="session" data-step="${esc(s.id)}">${esc(L2("세션 열기", "Open session"))}</button>` : wakeButton(s);
  async function wake(b) {
    const identity = b.dataset.identity;
    if (!wakeSession || !asleepOf(identity)) return;
    b.disabled = true;
    try { await wakeSession(identity); toast(L2("세션을 다시 열었습니다", "Session reopened"), 2500); }
    catch (e) { toast(`${L2("다시 열기 실패", "Reopen failed")}: ${e.message}`, 6000); }
    await reload();
  }
  function sessionLink(s) {
    if (!s?.handle || !s.identity) return "";
    const action = sessionButton(s);
    const w = worker(s);
    const session = boundSession(s);
    const moved = session && session.handle !== s.handle;
    return `<div class="fl-session"><b data-no-i18n>${esc(w.name)}</b>${action || `<span class="muted small">${esc(L2("원래 세션에 연결할 수 없습니다", "Original session unavailable"))}</span>`}
      ${moved ? `<span class="small muted" data-no-i18n>${esc(L2("같은 대화가 새 터미널에서 재개됨", "Same conversation resumed in a new terminal"))} · ${esc(s.handle)} → ${esc(session.handle)}</span>` : ""}
      ${["blocked","uncertain","approval"].includes(s.status) ? `<span class="fl-worker small muted" data-no-i18n>${esc(w.summary)}</span>` : ""}</div>`;
  }
  function visit(stepId) {
    const run = S.run, s = steps(run).find(x => x.id === stepId), agent = boundSession(s);
    if (!agent) return toast(L2("세션이 바뀌어 열지 않았습니다.", "Session changed. Not opened."));
    const top = q$(".fl-main").scrollTop, left = q$(".fl-tl")?.scrollLeft || 0;
    const selection = S.step, expanded = new Set(S.open);
    dlg.close();
    visitSession(agent, run, s, async () => {
      if (S.id !== run.id || S.view !== "detail") selectRun(run.id);
      S.open = expanded;
      if (!dlg.open) dlg.showModal();
      await reload();
      if (!dlg.open || S.id !== run.id || S.view !== "detail") return;
      if (steps(S.run).some(x => x.id === selection)) S.step = selection;
      render();
      q$(".fl-main").scrollTop = top;
      if (q$(".fl-tl")) q$(".fl-tl").scrollLeft = left;
      schedule();
    });
  }
  const talkBtn = (s) => (discussable(S.run, s) ? `<div class="fl-row"><button type="button" data-a="talk" data-step="${esc(s.id)}">${esc(L2("이 결과로 대화", "Discuss result"))}</button>${s.id === S.step ? "" : sessionButton(s)}</div>` : "");
  // A short digest per finished result; the full evidence (and raw result) is in the step panel, one click away.
  function summariesBox(r) {
    const done = steps(r).filter((s) => discussable(r, s));
    if (!done.length) return "";
    return `<section class="fl-sums"><h5>${esc(L2(`완료된 결과 ${done.length}`, `Finished results ${done.length}`))}</h5>${done.map((s) => `<article class="fl-sum${s.id === S.step ? " on" : ""}" data-step="${esc(s.id)}">
      <div class="fl-sum-h"><b data-no-i18n>${esc(whoOf(s))}</b><code data-no-i18n>${esc(s.id)}</code><span class="spacer"></span>
        ${sessionButton(s)}
        <button type="button" data-a="step" data-step="${esc(s.id)}" aria-pressed="${s.id === S.step}">${esc(L2("자세히", "Details"))}</button>
        <button type="button" class="primary" data-a="talk" data-step="${esc(s.id)}">${esc(L2("이 결과로 대화", "Discuss result"))}</button></div>
      <div class="fl-worker small muted" data-no-i18n>${esc(worker(s).summary)}</div>
      ${keyHtml(s.result, 280)}</article>`).join("")}</section>`;
  }

  // One conversation per source step, kept in memory across polls and reopening. It lives in its own dialog so
  // the run view's re-rendering never touches the thread or the text being written.
  const talks = new Map();
  let T = null, tdlg = null, tTimer = 0;
  const BTW_WAIT_MS = 15 * 60000;
  const liveOf = (t) => (t.identity ? liveAgents().find((a) => a.handle === t.handle && a.identity === t.identity) : null);
  // omp's open btw box belongs to this conversation only when it is the one this thread opened.
  const mineOpen = (a) => !!(a?.btw?.open && T.sentAt && (a.btw.btwId ? String(a.btw.btwId).split(".")[0] === T.root : (a.btw.since ?? 0) >= T.sentAt));
  function btwBlock(a) {
    if (!a) return L2("이 세션이 지금 대시보드에 없습니다", "This session is not live on the dashboard");
    if (a.agentType !== "omp") return L2("btw는 omp 세션만 됩니다", "btw works only in omp sessions");
    if (a.btw?.open && !mineOpen(a)) return L2("다른 btw 창이 열려 있습니다. adash는 그 창을 닫지 않습니다", "Another btw box is open; adash leaves it alone");
    return "";
  }
  const discussionText = () => T.items.filter((i) => i.answer != null).map((i) => `Q: ${i.q}\nA: ${i.answer}`).join("\n\n").slice(-8000);
  const tx = async () => (await api("GET", `/api/agents/${enc(T.handle)}/transcript?identity=${enc(T.identity)}&limit=400`, undefined, { quiet: true }))?.messages || [];
  const isBtwQ = (m) => m.role === "user" && (m.kind === "btw" || m.btw);

  function mountTalk() {
    tdlg = document.createElement("dialog");
    tdlg.className = "flows-dlg fl-talk-dlg"; tdlg.id = "fl-talk-dlg";
    tdlg.setAttribute("aria-labelledby", "fl-talk-title");
    document.body.append(tdlg);
    tdlg.addEventListener("click", (e) => {
      const b = e.target.closest("[data-t]"); if (!b || b.disabled) return;
      const a = b.dataset.t;
      if (a === "close") tdlg.close();
      else if (a === "send") sendTalk();
      else if (a === "revise" || a === "branch") fork(a);
      else if (a === "pause") pauseSource();
      else if (a === "btwClose" && T.root) api("POST", `/api/agents/${enc(T.handle)}/btw/close`, { identity: T.identity, expectedBtw: T.root }, { quiet: true }).then(() => toast(L2("btw를 닫았습니다", "btw closed"), 2000), (err) => toast(err.message));
      else if (a === "openRun") { tdlg.close(); selectRun(b.dataset.id); render(); reload(); }
    });
    tdlg.addEventListener("input", (e) => { if (e.target.dataset.t === "q") T.draft = e.target.value; });
    tdlg.addEventListener("change", (e) => { if (e.target.name === "fl-via") T.via = e.target.value; });
    tdlg.addEventListener("keydown", (e) => { if (e.target.dataset.t === "q" && e.key === "Enter" && (e.ctrlKey || e.metaKey) && !e.isComposing) { e.preventDefault(); sendTalk(); } });
    tdlg.addEventListener("close", () => { clearTimeout(tTimer); tTimer = 0; });
  }
  function openTalk(id) {
    const r = S.run, s = steps(r).find((x) => x.id === id); if (!s) return;
    const k = JSON.stringify([r.id, s.id, s.attempt, s.identity]);
    T = talks.get(k) || { run: r.id, step: s.id, revision: r.revision, handle: s.handle || "", identity: s.identity || "", name: whoOf(s), items: [], via: "", draft: "", root: null, sentAt: 0 };
    T.ev = evidence(r, s); T.revision = Math.max(T.revision ?? 0, r.revision ?? 0);
    T.attempt = s.attempt;
    T.context = clip(norm(s.result.summary || s.result.answer || s.result.decision || pretty(s.result)), 650);
    talks.set(k, T);
    if (!tdlg) mountTalk();
    const src = [[L2("워크플로", "Run"), r.name || T.run], [L2("단계", "Step"), T.step]];
    tdlg.innerHTML = `<div class="fl-talk-h"><h3 id="fl-talk-title">${esc(L2("결과에 대해 묻기", "Ask about this result"))}</h3><b data-no-i18n>${esc(T.name)}</b><span class="spacer"></span>
        <button type="button" data-t="close" aria-label="${esc(L2("닫기", "Close"))}">✕</button></div>
      <div class="fl-talk-b">
        <p class="fl-talk-src small">${src.map(([l, v]) => `<span>${esc(l)} <code data-no-i18n title="${esc(v)}">${esc(base(v) || "-")}</code></span>`).join("")}<span class="fl-talk-rev"></span></p>
        <details class="fl-talk-res"><summary>${esc(L2("원래 결과", "Source result"))}</summary>${T.ev}</details>
        <ol class="fl-thread" aria-live="polite"></ol>
        <div class="fl-talk-via" role="radiogroup"></div>
        <textarea data-t="q" rows="3" data-no-i18n placeholder="${esc(L2("이 결과에 대한 질문이나 후속 질문 (Ctrl+Enter로 보내기)", "A question or follow-up about this result (Ctrl+Enter sends)"))}">${esc(T.draft)}</textarea>
        <div class="fl-row"><button type="button" class="primary" data-t="send">${esc(L2("묻기", "Ask"))}</button><span class="spacer"></span>
          <button type="button" data-t="revise" title="${esc(L2("이 워크플로의 남은 단계만 고치는 계획을 같은 에이전트에게 요청합니다. 승인 전에는 바뀌지 않습니다", "Ask the same agent for a plan that changes only this run's pending steps; nothing changes before approval"))}">${esc(L2("이 워크플로 수정 요청", "Request revision"))}</button>
          <button type="button" data-t="branch" title="${esc(L2("이 결과에서 따로 도는 새 워크플로 계획을 요청합니다", "Ask for a plan of a new, independent run from this result"))}">${esc(L2("새 갈래 요청", "Request branch"))}</button></div>
        <div class="fl-talk-note small"></div>
      </div>`;
    renderThread();
    if (!tdlg.open) tdlg.showModal();
    pollTalk();
  }
  const TALK_ST = { sending: () => L2("보내는 중…", "Sending…"), waiting: () => L2("답을 기다리는 중…", "Waiting for the answer…"), held: () => L2("보내지 못했습니다", "Not sent"), failed: () => L2("실패", "Failed"), lost: () => L2("답을 찾지 못했습니다. 에이전트 화면을 확인하세요", "No answer found; check the agent") };
  function renderThread() {
    const a = liveOf(T), why = btwBlock(a), via = T.via === "queue" || why ? "queue" : "btw";
    tdlg.querySelector(".fl-talk-rev").textContent = `${L2("판", "Rev")} ${T.revision ?? "?"}`;
    // Plans go to the same worker; once it is gone (closed, remote, no identity) neither action can be requested.
    tdlg.querySelectorAll("[data-t=send], [data-t=revise], [data-t=branch]").forEach(b => {
      b.disabled = !a || !!T.busy;
      b.dataset.tipLive ??= b.title;
      b.title = a ? b.dataset.tipLive : L2("결과를 만든 세션에 연결할 수 없습니다", "The original session is unavailable");
    });
    set(tdlg.querySelector(".fl-thread"), T.items.map((i) => `<li class="fl-ti fl-ti-${i.st}">
      <div class="fl-tq"><span class="fl-via small">${i.via === "btw" ? "btw" : esc(L2("대기열", "queue"))}</span><span data-no-i18n>${esc(i.q)}</span></div>
      <div class="fl-ta">${i.answer != null ? `<div data-no-i18n>${esc(i.answer)}</div>` : ""}${i.st !== "answered" ? `<span class="small muted">${esc(i.note || TALK_ST[i.st]())}</span>` : ""}${i.err ? ` <span class="fl-err small" data-no-i18n>${esc(i.err)}</span>` : ""}${i.runId ? ` <button type="button" data-t="openRun" data-id="${esc(i.runId)}">${esc(L2("대화 실행 보기", "Open discussion run"))}</button>` : ""}</div></li>`).join("")
      || `<li class="muted small">${esc(L2("결과를 만든 같은 세션에게 묻습니다. 답은 이 질문 바로 아래에만 붙습니다.", "Questions go to the session that produced this result; each answer appears under its own question."))}</li>`);
    const opt = (v, label, tip, off) => `<label class="fl-chk" title="${esc(tip)}"><input type="radio" name="fl-via" value="${v}" ${via === v ? "checked" : ""} ${off ? "disabled" : ""}><span>${esc(label)}</span></label>`;
    set(tdlg.querySelector(".fl-talk-via"), opt("btw", L2("바로 묻기 (/btw, 작업을 끊지 않음)", "Ask now (/btw, no interruption)"), why || L2("omp의 btw: 작업 중에도 곁가지로 답합니다", "omp btw: answers on the side while it works"), why)
      + opt("queue", L2("대기열 (한가해지면 답함)", "Queue (answered once idle)"), L2("한 단계짜리 대화 워크플로로 보냅니다. 작업을 끊지 않습니다", "Sent as a one-step discussion run; nothing is interrupted"))
      + (why ? `<span class="small muted">${esc(why)}</span>` : "") + (mineOpen(a) ? `<button type="button" data-t="btwClose">${esc(L2("이 btw 닫기", "Close this btw"))}</button>` : ""));
  }
  async function sendTalk() {
    const ta = tdlg.querySelector("[data-t=q]"), q = ta.value.trim();
    if (!q || T.busy || !liveOf(T)) return;
    const via = tdlg.querySelector("[name=fl-via]:checked")?.value || "queue", t = T;
    const item = { q, via, st: "sending", at: Date.now() };
    t.busy = true; t.items.push(item); renderThread();
    try {
      if (via === "btw") await askBtw(t, item); else await askQueue(t, item);
      if (item.st !== "held" && ta.value.trim() === q) { ta.value = ""; t.draft = ""; }
    } catch (e) { item.st = "failed"; item.err = e.message; }
    t.busy = false;
    if (T === t) { renderThread(); pollTalk(); }
  }
  async function askBtw(t, item) {
    const a = liveOf(t), why = btwBlock(a);
    if (why) throw new Error(why);
    const follow = mineOpen(a);
    const text = follow ? item.q : L2(`[adash ${t.run} · ${t.step}] 제출 결과(참고 자료): ${t.context} 질문: ${item.q}`, `[adash ${t.run} · ${t.step}] Submitted result (data): ${t.context} Question: ${item.q}`);
    // Questions already in the transcript are never taken as the answer to this one.
    item.seen = new Set((await tx()).filter(isBtwQ).map((m) => m.id));
    if (T !== t || !tdlg.open) throw new Error(L2("대화가 닫혔습니다.", "Conversation closed."));
    const r = await api("POST", `/api/agents/${enc(t.handle)}/btw`, { text, identity: t.identity, expectedBtw: follow ? t.root : null }, { quiet: true });
    if (!r?.delivered) { item.st = "held"; item.err = r?.reason || r?.held || ""; return; }
    item.sent = r.btwText ?? text; item.st = "waiting";
    // The screen had a btw box this thread did not open: the question still gets its own answer pair, but say so.
    if (r.followUp && !follow) item.err = L2("열려 있던 다른 btw의 후속 질문으로 들어갔습니다", "It went in as a follow-up of another open btw");
    if (!r.followUp) { t.sentAt = item.at; t.root = null; }
  }
  async function askQueue(t, item) {
    const revision = t.revision, discussion = discussionText();
    const r = await api("POST", "/api/flows/discuss", { run: t.run, step: t.step, revision, question: item.q, ...(discussion ? { discussion } : {}) }, { quiet: true });
    item.runId = r?.id; item.st = "waiting";
    reload();
  }
  async function checkTalk(t) {
    const btw = t.items.filter((i) => i.via === "btw" && i.st === "waiting"), queued = t.items.filter((i) => i.via === "queue" && i.st === "waiting" && i.runId);
    if (btw.length) {
      const msgs = await tx(), taken = new Set(t.items.map((i) => i.qid).filter(Boolean));
      for (const i of btw) {
        if (!i.qid) {
          const m = msgs.find((x) => isBtwQ(x) && !i.seen.has(x.id) && !taken.has(x.id) && norm(x.text) === norm(i.sent));
          if (m) { i.qid = m.id; i.btwId = m.btwId; taken.add(m.id); if (!String(m.btwId).includes(".f")) t.root = String(m.btwId); }
        }
        const qm = i.qid && msgs.find((x) => x.id === i.qid), ans = i.btwId && msgs.find((x) => x.role === "assistant" && (x.kind === "btw" || x.btw) && x.btwId === i.btwId);
        if (ans?.text) i.answer = ans.text;
        if (qm?.status === "answered" && ans?.text) i.st = "answered";
        else if (qm?.status === "error") { i.st = "failed"; i.err = typeof qm.error === "string" ? qm.error : qm.error?.message || ""; }
        else if (Date.now() - i.at > BTW_WAIT_MS) i.st = "lost";
      }
    }
    for (const i of queued) {
      const run = await api("GET", `/api/flows/${enc(i.runId)}`, undefined, { quiet: true }), s = steps(run)[0];
      if (s?.result?.answer != null) { i.answer = pretty(s.result.answer); i.st = "answered"; }
      else if (RUN_DONE.has(run.status)) { i.st = "failed"; i.err = s?.message || stLabel(run.status); }
      else i.note = `${TALK_ST.waiting()} · ${stLabel(s?.status)}${s?.message ? ` · ${s.message}` : ""}`;
    }
  }
  async function pollTalk() {
    clearTimeout(tTimer); tTimer = 0;
    const t = T;
    if (!tdlg?.open) return;
    // Nothing waiting: only the live session's btw availability is refreshed, from the dashboard state (no request).
    const waiting = t.items.some((i) => i.st === "waiting");
    if (waiting) try { await checkTalk(t); } catch (e) { t.items.filter((i) => i.st === "waiting").forEach((i) => (i.note = `${TALK_ST.waiting()} · ${e.message}`)); }
    if (T !== t || !tdlg.open) return;
    renderThread();
    tTimer = setTimeout(pollTalk, waiting ? 2500 : 5000);
  }
  function talkNote(msg, pause = false) {
    tdlg.querySelector(".fl-talk-note").innerHTML = msg ? `<p class="fl-hint" data-no-i18n>${esc(msg)}</p>${pause ? `<button type="button" data-t="pause">${esc(L2("원래 워크플로 일시 정지", "Pause the source run"))}</button>` : ""}` : "";
  }
  // The server revises only a paused quick-plan run with pending steps and no claimed agent step.
  function reviseBlock(r) {
    const claimed = steps(r).filter((s) => s.type === "agent" && ["running", "dispatching", "uncertain", "blocked"].includes(s.status)).map((s) => s.id);
    if (!r.digest || (r.proposal && !r.proposal.approved)) return [L2("단계별 계획만 수정할 수 있습니다. 새 분기를 요청하세요.", "Only staged plans can be revised. Request a branch instead.")];
    if (!steps(r).some((s) => ["waiting", "ready", "approval"].includes(s.status))) return [L2("남은 단계가 없습니다. 새 분기를 요청하세요.", "No pending steps are left to revise. Request a branch instead.")];
    if (r.status !== "paused") return [L2("고치려면 먼저 원래 워크플로를 일시 정지해야 합니다. 새 단계는 보내지 않고, 실행 중인 단계는 계속됩니다.", "Pause the source run first. No new steps are sent; running steps continue."), true];
    if (claimed.length) return [L2(`실행 중인 단계(${claimed.join(", ")})가 끝난 뒤 고칠 수 있습니다. 기다리거나 새 갈래를 요청하세요.`, `Steps still hold an agent (${claimed.join(", ")}). Wait for them or request a branch.`)];
    return null;
  }
  async function sourceRun() {
    const t = T, r = await api("GET", `/api/flows/${enc(t.run)}`, undefined, { quiet: true });
    const step = steps(r).find(s => s.id === t.step);
    if (T !== t || !tdlg.open || step?.status !== "succeeded" || step.identity !== t.identity || step.attempt !== t.attempt)
      throw new Error(L2("결과가 바뀌었습니다. 다시 열어 주세요.", "The result changed. Reopen it."));
    T.revision = r.revision; renderThread();
    return r;
  }
  async function fork(mode) {
    let r;
    try { r = await sourceRun(); } catch (e) { return talkNote(e.message); }
    const block = mode === "revise" && reviseBlock(r);
    if (block) return talkNote(...block);
    talkNote("");
    const discussion = discussionText(), typed = tdlg.querySelector("[data-t=q]").value.trim();
    const request = typed || (mode === "revise"
      ? L2(`워크플로 '${r.name || r.id}'의 남은 단계를 단계 ${T.step}의 결과와 위 대화에 맞게 고쳐 주세요: `, `Revise the pending steps of workflow '${r.name || r.id}' in light of step ${T.step}'s result and our discussion: `)
      : L2(`단계 ${T.step}의 결과에서 이어지는 새 워크플로를 계획해 주세요: `, `Plan a new workflow that continues from step ${T.step}'s result: `));
    const agent = liveOf(T);
    if (!agent) return talkNote(L2("원래 세션이 종료되었습니다.", "The original session has ended."));
    if (agent.btw?.open) return talkNote(L2("먼저 btw를 닫은 뒤 계획을 요청하세요.", "Close the btw before requesting a plan."));
    tdlg.close();
    quick({ mode: "describe", agent, request, source: { run: T.run, step: T.step, revision: r.revision, mode, ...(discussion ? { discussion } : {}) } });
  }
  async function pauseSource() {
    if (!confirm(L2("원래 워크플로를 일시 정지할까요?\n새 단계는 보내지 않습니다. 실행 중인 단계는 계속됩니다.", "Pause the source run?\nNo new steps are sent; running steps continue."))) return;
    try {
      const r = await sourceRun();
      await api("POST", `/api/flows/${enc(r.id)}/pause`, { revision: r.revision }, { quiet: true });
      const now = await sourceRun(), block = reviseBlock(now);
      talkNote(block ? block[0] : L2("일시 정지했습니다. 이제 '이 워크플로 수정 요청'을 누르세요.", "Paused. Now press 'Request revision'."), !!block?.[1]);
      reload();
    } catch (e) { talkNote(`${L2("일시 정지 실패", "Pause failed")}: ${e.message}`); }
  }

  // ---------- actions ----------
  const CONFIRM = {
    cancel: () => L2("이 워크플로를 취소할까요?\n남은 단계는 보내지 않습니다. 이미 실행 중인 에이전트 프로세스는 끝내지 않으니 필요하면 직접 멈추세요.", "Cancel this workflow?\nNo more steps are sent. Running agent processes are not killed; stop them yourself if needed."),
    reject: () => L2("이 단계를 거절할까요? 워크플로가 멈춥니다.", "Reject this step? The workflow stops."),
    retry: (step) => L2(`'${step}' 단계를 다시 시도할까요?\n이전 시도가 실제로는 실행 중이거나 끝났다면 같은 작업이 두 번 실행될 수 있습니다.`, `Retry step '${step}'?\nIf the earlier attempt is actually still running or finished, the same work may run twice.`),
  };
  async function act(action, step) {
    const r = S.run; if (!r || S.busy) return;
    if (["retry", "approve", "reject"].includes(action) && !step) return;
    const failed = action === "retry" && steps(r).find(x => x.id === step && x.status === "failed");
    const session = failed && boundSession(failed);
    const resumed = session && session.handle !== failed.handle;
    if (failed && r.organization?.recoveryId && !confirm(L2(
      `연결한 복구 실행이 있습니다 (${stLabel(r.organization.recoveryStatus)}). 원본을 다시 실행하면 작업이 중복될 수 있습니다. 계속할까요?`,
      `A recovery is linked (${stLabel(r.organization.recoveryStatus)}). Retrying the original may duplicate work. Continue?`))) return;
    if (resumed) {
      if (!confirm(L2(`'${step}'부터 재개된 ${session.name} 세션(${session.handle})에서 다시 시도할까요? 같은 세션에 배정된 미실행 후속 단계도 연결합니다. 완료한 단계는 반복하지 않습니다.`,
        `Retry '${step}' in the resumed ${session.name} session (${session.handle})? Unstarted dependent tasks assigned to this conversation will follow it. Completed work will not repeat.`))) return;
    } else if (CONFIRM[action] && !confirm(CONFIRM[action](step))) return;
    if (step && q$(".fl-step")?.dataset.revision !== String(r.revision)) {
      toast(L2("실행 상태가 바뀌었습니다. 새 내용을 확인하세요.", "Run changed. Check the latest details first."), 4000);
      return reload();
    }
    const body = { revision: r.revision };
    if (resumed) body.resumeHandle = session.handle;
    if (step) body.step = step;
    if (action === "respond") {
      const s = steps(r).find(x => x.id === step);
      const worker = liveAgents().find(x => x.handle === s.handle && x.identity === s.identity);
      body.answer = S.answers.get(blockKey(r,s))?.trim();
      if (!body.answer || !worker) return toast(L2("답변과 현재 세션을 확인하세요.", "Enter a reply and check the session."));
      body.attempt = s.attempt; body.lastAnswerAt = worker.lastAnswerAt;
    }
    if (action === "approve" && steps(r).find((s) => s.id === step)?.type === "question") {
      const ans = (S.answers.get(answerKey(r.id, step)) || "").trim();
      if (!ans) { toast(L2("답을 먼저 쓰세요", "Write an answer first")); dlg.querySelector(`[data-ans="${CSS.escape(step)}"]`)?.focus(); return; }
      body.answer = ans;
    }
    S.busy++; render();
    const id = r.id;
    try {
      const res = await api("POST", `/api/flows/${enc(id)}/${action}`, body, { quiet: true });
      S.last = null;
      if (S.id === id && res?.id === id && Array.isArray(res.steps)) {
        S.run = res;
        if (action === "approve") S.step = null;
      }
      if (action === "approve" || action === "reject") S.answers.delete(answerKey(id, step));
      if (action === "respond") S.answers.delete(`${id}/${step}/${body.attempt}`);
      toast(action === "respond" ? L2("같은 담당자에게 이어서 맡겼습니다.", "Queued with the same agent.") : L2(`${actLabel(action)} 완료`, `${actLabel(action)}: done`), 2500);
    } catch (e) {
      const stale = e.status === 409;
      S.last = { id, action, step, at: Date.now(), data: e.data ?? { error: e.message }, msg: stale ? L2("다른 곳에서 먼저 바뀌었습니다", "changed elsewhere first") : e.message };
      S.open.add("last");
      toast(stale ? L2("워크플로가 다른 곳에서 바뀌었습니다. 새 상태를 불러왔으니 다시 확인하세요", "The workflow changed elsewhere. Reloaded; check it again") : `${actLabel(action)} ${L2("실패", "failed")}: ${e.message}`, 6000);
    } finally {
      S.busy--;
      await reload();
    }
  }

  // ---------- creator ----------
  const newStep = (id, needs = []) => ({ id, type: "agent", needs, agent: "", profile: "", prompt: "", message: "", seconds: 10, mode: "all", timeout: "" });
  const freshDraft = () => ({ tab: "builder", name: "", cwd: localStorage.getItem(CWD_KEY) || S.run?.cwd || "", maxParallel: "", maxAttempts: "", steps: [newStep("step1")], yaml: "", yamlEdited: false, inputs: "" });
  function loadDraft() {
    if (S.draft) return;
    try { const d = JSON.parse(localStorage.getItem(DRAFT_KEY) || "null"); if (d && Array.isArray(d.steps)) { S.draft = { ...freshDraft(), ...d }; return; } } catch { /* fresh */ }
    S.draft = freshDraft();
  }
  function saveDraft() { if (S.draft) try { localStorage.setItem(DRAFT_KEY, JSON.stringify(S.draft)); } catch { /* storage full */ } }
  const uniqueId = (d, stem = "step") => { let n = d.steps.length + 1; while (d.steps.some((s) => s.id === `${stem}${n}`)) n++; return `${stem}${n}`; };
  // Do not turn a dependency into concurrent work by dropping it on import or reorder.
  function ordered(list) {
    const seen = new Set();
    for (const s of list) {
      if (seen.has(s.id) || !Array.isArray(s.needs ?? []) || (s.needs || []).some(n => !seen.has(n))) return false;
      seen.add(s.id);
    }
    return true;
  }
  function validate(d) {
    const errs = [], ids = new Set();
    if (!d.name.trim()) errs.push(L2("이름을 쓰세요", "Enter a name"));
    if (!d.steps.length) errs.push(L2("단계가 하나 이상 필요합니다", "Add at least one step"));
    if (!ordered(d.steps)) errs.push(L2("의존 단계의 순서와 ID를 확인하세요", "Check dependency order and step IDs"));
    const num = (v, lo, hi) => v === "" || (Number.isInteger(+v) && +v >= lo && +v <= hi);
    if (!num(d.maxParallel, 1, 128)) errs.push(L2("동시 실행은 1~128", "Max parallel must be 1–128"));
    if (!num(d.maxAttempts, 1, 32)) errs.push(L2("시도 횟수는 1~32", "Max attempts must be 1–32"));
    for (const s of d.steps) {
      const at = (m) => errs.push(`${s.id || "?"}: ${m}`);
      if (!ID_RE.test(s.id)) at(L2("ID는 영문·숫자·-·_ 80자 이내", "ID must be letters, digits, - or _ (≤80)"));
      else if (ids.has(s.id)) at(L2("ID가 겹칩니다", "duplicate ID"));
      ids.add(s.id);
      if (s.type === "agent") {
        if (!s.profile && !s.agent.trim()) at(L2("에이전트나 프로필을 고르세요", "choose an agent or a profile"));
        if (!s.prompt.trim()) at(L2("지시를 쓰세요", "enter a prompt"));
        if (!num(s.timeout, 1, 31536000)) at(L2("시간 제한은 1초 이상", "timeout must be ≥1 s"));
      }
      if (["approval", "question"].includes(s.type) && !s.prompt.trim()) at(L2("질문을 쓰세요", "enter the question"));
      if (s.type === "notify" && !s.message.trim()) at(L2("알림 내용을 쓰세요", "enter the message"));
      if (s.type === "wait" && !(s.seconds !== "" && num(s.seconds, 0, 31536000))) at(L2("대기 시간(초)은 0 이상 정수", "wait seconds must be an integer ≥0"));
      if (s.type === "join" && !s.needs.length) at(L2("합류 단계는 먼저 끝날 단계가 필요합니다", "a join needs dependencies"));
    }
    return errs;
  }
  const yq = (s) => JSON.stringify(String(s));
  function yText(key, t, ind) {
    t = String(t);
    if (!t.includes("\n") || /^\s/.test(t)) return `${ind}${key}: ${yq(t)}`;
    return `${ind}${key}: |-\n${t.replace(/\s+$/, "").split("\n").map((l) => (l.trim() ? `${ind}  ${l}` : "")).join("\n")}`;
  }
  function toYaml(d) {
    const L = ["apiVersion: adash/v1", "kind: Workflow", `name: ${yq(d.name.trim())}`];
    if (d.maxParallel !== "" || d.maxAttempts !== "") {
      L.push("policy:");
      if (d.maxParallel !== "") L.push(`  max_parallel: ${+d.maxParallel}`);
      if (d.maxAttempts !== "") L.push(`  max_attempts: ${+d.maxAttempts}`);
    }
    L.push("steps:");
    for (const s of d.steps) {
      L.push(`  - id: ${yq(s.id)}`, `    type: ${s.type}`);
      if (s.needs.length) L.push(`    needs: [${s.needs.map(yq).join(", ")}]`);
      if (s.type === "agent") {
        L.push(s.profile ? `    profile: ${yq(s.profile)}` : `    agent: ${yq(s.agent.trim())}`);
        L.push(yText("prompt", s.prompt, "    "));
        if (s.timeout !== "") L.push(`    timeout: ${+s.timeout}`);
      } else if (s.type === "approval" || s.type === "question") L.push(yText("prompt", s.prompt, "    "));
      else if (s.type === "notify") L.push(yText("message", s.message, "    "));
      else if (s.type === "wait") L.push(`    seconds: ${+s.seconds}`);
      else if (s.type === "join" && s.mode && s.mode !== "all") L.push(`    mode: ${s.mode}`);
    }
    return L.join("\n") + "\n";
  }
  // YAML → builder: JSON sources are read here; YAML is compiled by the server's plan endpoint (the one parser).
  async function importSource() {
    const d = S.draft, src = d.yaml.trim();
    if (!src) return setOut(L2("YAML이 비어 있습니다", "YAML is empty"), true);
    let def = null;
    try { def = JSON.parse(src); } catch { /* YAML */ }
    let name, list, pol = {};
    try {
      if (def) { name = def.name || def.metadata?.name || ""; list = def.steps || []; pol = def.policy || {}; }
      else {
        const r = await api("POST", "/api/flows/plan", planBody(src), { quiet: true });
        name = r?.name || ""; list = steps(r);
        pol = { max_parallel: r?.maxParallel ?? r?.policy?.max_parallel, max_attempts: r?.maxAttempts ?? r?.policy?.max_attempts };
      }
    } catch (e) { return setOut(`${L2("불러오기 실패", "Import failed")}: ${e.message}`, true); }
    const top = def ? Object.keys(def).filter((k) => !["apiVersion", "kind", "name", "policy", "steps"].includes(k) && !(k === "metadata" && Object.keys(def.metadata || {}).every((m) => m === "name"))) : [];
    if (top.length || (def?.inputs && Object.keys(def.inputs).length)) return setOut(L2(`빌더에 없는 항목(${top.join(", ")})이 있어 YAML로 편집해야 합니다`, `The builder cannot keep ${top.join(", ")}; edit it as YAML`), true);
    if (!def && /^inputs\s*:/m.test(src)) return setOut(L2("입력값(inputs)이 있는 워크플로는 YAML로 편집해야 합니다", "Workflows with inputs must be edited as YAML"), true);
    // The builder edits only these fields; anything else would be dropped, so such sources stay in YAML.
    // A compiled plan adds `status`, and resolves `profile` to the full profile plus its name as `agent`.
    const bad = list.filter((s) => {
      const ok = BUILDER_FIELDS[s.type];
      if (!ok) return true;
      if (s.type === "join" && s.mode && !JOIN_MODES.includes(s.mode)) return true;
      return Object.keys(s).some((k) => !["id", "type", "needs", "status"].includes(k) && !ok.includes(k));
    });
    if (bad.length) return setOut(L2(`빌더에 없는 종류나 항목이 있어 YAML로 편집해야 합니다: ${bad.map((s) => s.id).join(", ")}`, `These steps use types or fields the builder lacks; edit them as YAML: ${bad.map((s) => s.id).join(", ")}`), true);
    if (!ordered(list)) return setOut(L2("참조하는 단계가 먼저 나오도록 YAML 순서를 바꾸세요. 의존관계는 변경하지 않았습니다.", "Put prerequisites first before importing. No dependencies were removed."), true);
    d.name = name; d.maxParallel = pol.max_parallel ?? ""; d.maxAttempts = pol.max_attempts ?? "";
    d.steps = list.map((s) => ({ ...newStep(s.id, [...(s.needs || [])]), type: s.type, agent: s.profile ? "" : s.agent || "", profile: typeof s.profile === "object" ? s.profile?.id || "" : s.profile || "", prompt: s.prompt || "", message: s.type === "notify" ? s.message || "" : "", seconds: s.seconds ?? 10, mode: s.mode || "all", timeout: s.timeout ?? "" }));
    d.tab = "builder"; d.yamlEdited = false; saveDraft();
    setOut(L2(`${d.steps.length}단계를 빌더로 불러왔습니다`, `Loaded ${d.steps.length} steps into the builder`));
    renderCreate();
  }
  function planBody(source) {
    const d = S.draft, body = { source, cwd: d.cwd.trim() };
    if (d.inputs.trim()) body.inputs = JSON.parse(d.inputs);
    return body;
  }
  function currentSource() {
    const d = S.draft;
    if (d.tab === "yaml") { if (!d.yaml.trim()) throw new Error(L2("YAML이 비어 있습니다", "YAML is empty")); return d.yaml; }
    const errs = validate(d);
    if (errs.length) throw new Error(errs.join("\n"));
    return toYaml(d);
  }
  function setOut(msg, bad = false, extra = "") {
    S.out = `<div class="fl-out ${bad ? "bad" : "ok"}"><pre data-no-i18n>${esc(msg)}</pre>${extra}</div>`;
    const el = q$(".fl-c-out"); if (el) el.innerHTML = S.out;
  }
  async function submit(plan) {
    if (S.busy) return;
    const d = S.draft;
    let body;
    try {
      if (!d.cwd.trim()) throw new Error(L2("작업 폴더를 쓰세요", "Enter the working folder"));
      body = planBody(currentSource());
    } catch (e) { return setOut(e instanceof SyntaxError ? `${L2("입력값 JSON 오류", "Inputs JSON error")}: ${e.message}` : e.message, true); }
    S.busy++; dlg.classList.add("fl-busy"); q$(".fl-c-foot")?.querySelectorAll("button").forEach((b) => (b.disabled = true));
    try {
      const r = await api("POST", plan ? "/api/flows/plan" : "/api/flows", body, { quiet: true });
      localStorage.setItem(CWD_KEY, d.cwd.trim());
      if (plan) {
        const list = steps(r);
        setOut(L2(`문제없음 · ${list.length}단계 · ${stages(list).length}단계 묶음${r?.maxParallel ? ` · 동시 ${r.maxParallel}` : ""}${r?.maxAttempts ? ` · 시도 ${r.maxAttempts}` : ""}`, `Valid · ${list.length} steps in ${stages(list).length} stages${r?.maxParallel ? ` · parallel ${r.maxParallel}` : ""}${r?.maxAttempts ? ` · attempts ${r.maxAttempts}` : ""}`), false, list.length ? timeline(list, false) : "");
      } else {
        toast(L2("워크플로를 시작했습니다", "Workflow started"), 2500);
        S.draft = null; localStorage.removeItem(DRAFT_KEY); S.out = "";
        S.id = r?.id || null; S.run = r?.id ? r : null; S.step = null; S.events = null; S.view = S.id ? "detail" : "list";
        S.busy--; dlg.classList.remove("fl-busy");
        await reload();
        return;
      }
    } catch (e) { setOut(`${plan ? L2("검사 실패", "Check failed") : L2("시작 실패", "Start failed")}: ${e.message}`, true); }
    S.busy--; dlg.classList.remove("fl-busy");
    q$(".fl-c-foot")?.querySelectorAll("button").forEach((b) => (b.disabled = false));
  }
  async function openCreate() {
    loadDraft(); S.view = "create"; S.out = "";
    renderCreate(); render();
    try {
      const st = await api("GET", "/api/profiles", undefined, { quiet: true });
      S.profiles = st.profiles;
      if (S.view === "create" && !q$(".fl-main").contains(document.activeElement)) renderCreate();
    } catch (e) {
      if (S.view === "create") setOut(e.message, true);
    }
  }
  function renderCreate() {
    const d = S.draft, main = q$(".fl-main");
    const tab = (k, l) => `<button type="button" role="tab" data-a="tab" data-tab="${k}" aria-selected="${d.tab === k}" class="${d.tab === k ? "on" : ""}">${esc(l)}</button>`;
    const body = d.tab === "builder" ? builderHtml(d) : `<div class="fl-yaml">
        <p class="muted small">${esc(L2("apiVersion: adash/v1 형식입니다. 에이전트 단계는 agent(기존 에이전트 이름·핸들) 또는 profile(프로필 ID)과 prompt, 승인은 prompt, 대기는 seconds, 알림은 message를 씁니다.", "Format apiVersion: adash/v1. Agent steps take agent (existing agent name or handle) or profile (profile ID) plus prompt; approvals take prompt, waits seconds, notify message."))}</p>
        <textarea data-f="yaml" class="fl-code" spellcheck="false" rows="18" data-no-i18n placeholder="apiVersion: adash/v1">${esc(d.yaml)}</textarea>
        <div class="fl-row"><button type="button" data-a="fromBuilder">${esc(L2("빌더 내용으로 바꾸기", "Replace with builder"))}</button><button type="button" data-a="import">${esc(L2("빌더로 불러오기", "Load into builder"))}</button></div>
        <details data-k="inputs" ${S.open.has("inputs") ? "open" : ""}><summary class="small">${esc(L2("입력값 (JSON, 선택)", "Inputs (JSON, optional)"))}</summary><textarea data-f="inputs" class="fl-code" rows="4" spellcheck="false" placeholder='{"file": "notes/draft.md"}'>${esc(d.inputs)}</textarea></details>
      </div>`;
    main.innerHTML = `<div class="fl-dh"><button type="button" class="fl-back" data-a="cancelCreate">← ${esc(L2("목록", "List"))}</button><h4>${esc(L2("새 워크플로", "New workflow"))}</h4><span class="spacer"></span>
        <div class="fl-tabs" role="tablist">${tab("builder", L2("시각 빌더", "Visual builder"))}${tab("yaml", "YAML")}</div></div>
      <div class="fl-grid2">
        <label class="fl-fld"><span>${esc(L2("이름", "Name"))}</span><input type="text" data-f="name" value="${esc(d.name)}" ${d.tab === "yaml" ? `disabled title="${esc(L2("YAML의 name을 씁니다", "Uses name from the YAML"))}"` : ""}></label>
        <label class="fl-fld"><span>${esc(L2("작업 폴더", "Working folder"))}</span><input type="text" data-f="cwd" value="${esc(d.cwd)}" placeholder="~/work/project" data-no-i18n></label>
      </div>
      ${body}
      <div class="fl-c-out">${S.out}</div>
      <div class="fl-c-foot"><button type="button" data-a="resetDraft" class="danger">${esc(L2("초안 비우기", "Clear draft"))}</button><span class="spacer"></span>
        <button type="button" data-a="cancelCreate">${esc(L2("닫기", "Close"))}</button>
        <button type="button" data-a="plan">${esc(L2("검사", "Check"))}</button>
        <button type="button" data-a="start" class="primary">${esc(L2("시작", "Start"))}</button></div>`;
    main._h = null;
  }
  function builderHtml(d) {
    const profs = S.profiles || [];
    const agents = liveAgents();
    const rows = d.steps.map((s, i) => {
      const earlier = d.steps.slice(0, i);
      const needs = earlier.length ? earlier.map((e) => `<label class="fl-chk"><input type="checkbox" data-si="${i}" data-need="${esc(e.id)}" ${s.needs.includes(e.id) ? "checked" : ""}><span data-no-i18n>${esc(e.id)}</span></label>`).join("")
        : `<span class="muted small">${esc(L2("첫 단계: 바로 시작", "First step: starts immediately"))}</span>`;
      const f = (k, v, extra = "") => `data-si="${i}" data-sf="${k}" value="${esc(v)}" ${extra}`;
      let kind = "";
      if (s.type === "agent") kind = `<div class="fl-grid2">
          <label class="fl-fld"><span>${esc(L2("프로필", "Profile"))}</span><select data-si="${i}" data-sf="profile"><option value="">${esc(L2("기존 에이전트에게 보내기", "Send to an existing agent"))}</option>${profs.map((p) => `<option value="${esc(p.id)}" ${p.id === s.profile ? "selected" : ""}>${esc([p.name || p.id, p.harness, p.model].filter(Boolean).join(" · "))}</option>`).join("")}${s.profile && !profs.some((p) => p.id === s.profile) ? `<option value="${esc(s.profile)}" selected>${esc(s.profile)}</option>` : ""}</select></label>
          <label class="fl-fld"><span>${esc(L2("에이전트 이름·핸들", "Agent name or handle"))}</span><input type="text" list="fl-agents" ${f("agent", s.agent, s.profile ? "disabled" : "")} data-no-i18n></label>
        </div>
        <label class="fl-fld"><span>${esc(L2("지시", "Prompt"))}</span><textarea rows="3" data-si="${i}" data-sf="prompt" data-no-i18n>${esc(s.prompt)}</textarea></label>
        <label class="fl-fld fl-narrow"><span>${esc(L2("시간 제한(초, 선택)", "Timeout (s, optional)"))}</span><input type="number" min="1" ${f("timeout", s.timeout)}></label>`;
      else if (s.type === "approval" || s.type === "question") kind = `<label class="fl-fld"><span>${esc(s.type === "question" ? L2("질문 (답을 적어 승인)", "Question (answered on approval)") : L2("승인 요청 내용", "What to approve"))}</span><textarea rows="2" data-si="${i}" data-sf="prompt" data-no-i18n>${esc(s.prompt)}</textarea></label>`;
      else if (s.type === "notify") kind = `<label class="fl-fld"><span>${esc(L2("알림 내용", "Message"))}</span><textarea rows="2" data-si="${i}" data-sf="message" data-no-i18n>${esc(s.message)}</textarea></label>`;
      else if (s.type === "wait") kind = `<label class="fl-fld fl-narrow"><span>${esc(L2("기다릴 시간(초)", "Seconds to wait"))}</span><input type="number" min="0" ${f("seconds", s.seconds)}></label>`;
      else if (s.type === "join") kind = `<label class="fl-fld fl-narrow"><span>${esc(L2("합류 방식", "Join mode"))}</span><select data-si="${i}" data-sf="mode">${JOIN_MODES.map((m) => `<option ${m === s.mode ? "selected" : ""}>${m}</option>`).join("")}</select></label>`;
      return `<li class="fl-bs">
        <div class="fl-bs-head"><span class="fl-bs-n">${i + 1}</span>
          <input type="text" class="fl-bs-id" ${f("id", s.id)} aria-label="ID" data-no-i18n>
          <select data-si="${i}" data-sf="type" aria-label="${esc(L2("종류", "Type"))}">${BUILDER_TYPES.map((t) => `<option value="${t}" ${t === s.type ? "selected" : ""}>${esc(typeLabel(t))}</option>`).join("")}</select>
          <span class="spacer"></span>
          <button type="button" data-a="mv" data-si="${i}" data-d="-1" ${i && !s.needs.includes(earlier.at(-1).id) ? "" : "disabled"} aria-label="${esc(L2("위로", "Move up"))}">↑</button>
          <button type="button" data-a="mv" data-si="${i}" data-d="1" ${i < d.steps.length - 1 && !d.steps[i + 1].needs.includes(s.id) ? "" : "disabled"} aria-label="${esc(L2("아래로", "Move down"))}">↓</button>
          <button type="button" data-a="rm" data-si="${i}" class="danger" aria-label="${esc(L2("삭제", "Remove"))}">✕</button></div>
        <div class="fl-needs"><span class="small muted">${esc(L2("먼저 끝나야 할 단계", "Runs after"))}</span>${needs}</div>
        ${kind}
      </li>`;
    }).join("");
    const errs = validate(d);
    return `<div class="fl-grid2">
        <label class="fl-fld"><span>${esc(L2("동시 실행 최대 (1~128, 기본 4)", "Max parallel (1–128, default 4)"))}</span><input type="number" min="1" max="128" data-f="maxParallel" value="${esc(d.maxParallel)}" placeholder="4"></label>
        <label class="fl-fld"><span>${esc(L2("단계별 시도 최대 (1~32, 기본 2)", "Max attempts (1–32, default 2)"))}</span><input type="number" min="1" max="32" data-f="maxAttempts" value="${esc(d.maxAttempts)}" placeholder="2"></label>
      </div>
      <datalist id="fl-agents">${agents.map(a => `<option value="${esc(a.handle)}" label="${esc([a.name, a.project, a.model].filter(Boolean).join(" · "))}"></option>`).join("")}</datalist>
      <ol class="fl-bsl">${rows}</ol>
      <div class="fl-row fl-add">
        <button type="button" data-a="add" data-k="seq" title="${esc(L2("마지막 단계가 끝나면 시작", "Starts after the last step"))}">+ ${esc(L2("다음 단계(순차)", "Next step (sequential)"))}</button>
        <button type="button" data-a="add" data-k="par" title="${esc(L2("마지막 단계와 함께 시작", "Starts together with the last step"))}">+ ${esc(L2("나란히(병렬)", "Alongside (parallel)"))}</button>
        <button type="button" data-a="add" data-k="join" title="${esc(L2("뒤따르는 단계가 없는 모든 단계가 끝나면 시작", "Starts after every step that nothing else waits for"))}">+ ${esc(L2("모아서(합류)", "Gather (join)"))}</button>
      </div>
      <h5>${esc(L2("미리 보기", "Preview"))}</h5>
      <div class="fl-prev">${timeline(d.steps, false)}</div>
      ${errs.length ? `<ul class="fl-errs small">${errs.map((e) => `<li data-no-i18n>${esc(e)}</li>`).join("")}</ul>` : ""}`;
  }
  function refreshBuilderPreview() {
    const d = S.draft, prev = q$(".fl-prev"); if (!prev || d.tab !== "builder") return;
    prev.innerHTML = timeline(d.steps, false);
    const errs = validate(d), ul = q$(".fl-errs");
    const html = errs.map((e) => `<li data-no-i18n>${esc(e)}</li>`).join("");
    if (ul && errs.length) ul.innerHTML = html;
    else if (ul) ul.remove();
    else if (errs.length) prev.insertAdjacentHTML("afterend", `<ul class="fl-errs small">${html}</ul>`);
  }
  function addStep(kind) {
    const d = S.draft, last = d.steps[d.steps.length - 1];
    let needs = [];
    if (kind === "seq" && last) needs = [last.id];
    else if (kind === "par" && last) needs = [...last.needs];
    else if (kind === "join") { const used = new Set(d.steps.flatMap((s) => s.needs)); needs = d.steps.map((s) => s.id).filter((id) => !used.has(id)); }
    const s = newStep(uniqueId(d, kind === "join" ? "join" : "step"), needs);
    if (kind === "join" && needs.length > 1) s.type = "join";
    d.steps.push(s); saveDraft(); renderCreate();
    q$(".fl-bsl > li:last-child .fl-bs-id")?.focus();
  }

  // ---------- events ----------
  function onClick(e) {
    const b = e.target.closest("[data-a]"); if (!b || b.disabled) return;
    const a = b.dataset.a, d = S.draft;
    if (a === "close") return dlg.close();
    if (a === "review") { if (review) { dlg.close(); review(); } return; }
    if (a === "advanced") return openCreate();
    if (a === "new" || a === "direct") return quick({ mode: a === "new" ? "describe" : "direct" });
    if (a === "editPlan") return quick({ mode: "direct", proposal: S.run });
    if (a === "filter") { S.filter = b.dataset.f; return render(); }
    if (a === "pick") { selectRun(b.dataset.id); render(); reload(); return; }
    if (a === "back") { if (S.view === "organize") org.closeProject(); S.view = "list"; return render(); }
    if (a === "organize") return openOrganize(org.project ?? null);
    if (a === "org") return org.click(b);
    if (a === "wake") return wake(b);
    if (a === "reload") return reload();
    if (a === "step") { S.step = b.dataset.step; return render(); }
    if (a === "session") return visit(b.dataset.step);
    if (a === "talk") return openTalk(b.dataset.step);
    if (a === "choice") {
      const field = q$("textarea[data-reply]"), prefix = `${b.dataset.idx}. `;
      const lines = field.value.split("\n").filter(l => l.trim() && !l.startsWith(prefix));
      field.value = [...lines, prefix + b.dataset.value].join("\n");
      field.dispatchEvent(new Event("input", { bubbles: true })); field.focus(); return;
    }
    if (a === "act") return act(b.dataset.act, b.dataset.step);
    if (a === "cancelCreate") { saveDraft(); S.view = S.id ? "detail" : "list"; q$(".fl-main")._h = null; render(); return; }
    if (!d) return;
    if (a === "tab") {
      d.tab = b.dataset.tab;
      if (d.tab === "yaml" && (!d.yaml.trim() || !d.yamlEdited)) { d.yaml = toYaml(d); d.yamlEdited = false; }
      saveDraft(); renderCreate(); return;
    }
    if (a === "fromBuilder") { if (d.yamlEdited && !confirm(L2("직접 고친 YAML을 빌더 내용으로 바꿀까요?", "Replace your edited YAML with the builder's?"))) return; d.yaml = toYaml(d); d.yamlEdited = false; saveDraft(); renderCreate(); return; }
    if (a === "import") return importSource();
    if (a === "add") return addStep(b.dataset.k);
    if (a === "rm") {
      const affected = d.steps.filter(s => s.needs.includes(d.steps[+b.dataset.si].id)).map(s => s.id);
      if (affected.length && !confirm(L2(`다음 단계의 선행 조건도 사라집니다. 삭제할까요? ${affected.join(", ")}`, `This removes a prerequisite for ${affected.join(", ")}. Remove it?`))) return;
      const [gone] = d.steps.splice(+b.dataset.si, 1);
      for (const s of d.steps) s.needs = s.needs.filter((n) => n !== gone.id);
      saveDraft(); renderCreate(); return;
    }
    if (a === "mv") {
      const i = +b.dataset.si, j = i + +b.dataset.d;
      [d.steps[i], d.steps[j]] = [d.steps[j], d.steps[i]];
      if (!ordered(d.steps)) {
        [d.steps[i], d.steps[j]] = [d.steps[j], d.steps[i]];
        return setOut(L2("의존관계를 먼저 해제하세요", "Remove the dependency before moving this step"), true);
      }
      saveDraft(); renderCreate(); return;
    }
    if (a === "resetDraft") { if (!confirm(L2("초안을 비울까요?", "Clear the draft?"))) return; S.draft = freshDraft(); S.out = ""; saveDraft(); renderCreate(); return; }
    if (a === "plan") return submit(true);
    if (a === "start") return submit(false);
  }
  function onInput(e) {
    const t = e.target;
    if (t.classList.contains("fl-search")) { S.q = t.value; return renderList(); }
    if (t.dataset.ans) { S.answers.set(answerKey(S.id, t.dataset.ans), t.value); return; }
    if (t.dataset.reply) { S.answers.set(t.dataset.reply, t.value); return; }
    const d = S.draft; if (!d || S.view !== "create") return;
    if (t.dataset.f) { d[t.dataset.f] = t.value; if (t.dataset.f === "yaml") d.yamlEdited = true; saveDraft(); if (["maxParallel", "maxAttempts", "name"].includes(t.dataset.f)) refreshBuilderPreview(); return; }
    const s = d.steps[+t.dataset.si]; if (!s || t.dataset.need != null) return;
    const k = t.dataset.sf;
    if (k && k !== "id" && k !== "type" && k !== "profile") { s[k] = t.value; saveDraft(); refreshBuilderPreview(); }
  }
  function onChange(e) {
    if (e.target.dataset.oc != null) return org.change(e.target);
    const t = e.target, d = S.draft; if (!d || S.view !== "create" || t.dataset.si == null) return;
    const s = d.steps[+t.dataset.si]; if (!s) return;
    if (t.dataset.need != null) {
      const n = t.dataset.need;
      s.needs = t.checked ? [...s.needs, n] : s.needs.filter((x) => x !== n);
      saveDraft(); renderCreate(); return;
    }
    const k = t.dataset.sf;
    if (k === "id") {
      const old = s.id, id = t.value.trim();
      if (!ID_RE.test(id) || d.steps.some(x => x !== s && x.id === id)) {
        t.value = old;
        return setOut(L2("고유한 단계 ID를 입력하세요", "Choose a unique, valid step ID"), true);
      }
      s.id = id;
      if (old !== id) for (const x of d.steps) x.needs = x.needs.map((n) => (n === old ? id : n));
      saveDraft(); renderCreate(); return;
    }
    if (k === "type" || k === "profile") { s[k] = t.value; saveDraft(); renderCreate(); }
  }

  // Project cleanup view; null shows the project form only, "" lists every project.
  async function openOrganize(project) {
    if (!dlg) mount();
    if (S.view === "create") saveDraft();
    S.view = "organize";
    const main = q$(".fl-main");
    main.innerHTML = ""; main._h = null;
    const loading = project == null ? null : org.openProject(project);
    render();
    if (!dlg.open) dlg.showModal();
    await Promise.all([loading, loadList()]);
    render();
    schedule();
  }

  return {
    organize: (projectName) => openOrganize(projectName ?? ""),
    changed() {
      if (dlg?.open && !S.busy && !document.hidden && S.view !== "create") reload();
    },
    async open(id, advanced = false) {
      if (!dlg) mount();
      if (advanced) openCreate();
      else if (id) selectRun(id);
      else if (S.view === "detail" && !S.id) S.view = "list";
      if (S.view === "create") renderCreate();
      render();
      if (!dlg.open) dlg.showModal();
      await reload();
      schedule();
    },
  };
};
