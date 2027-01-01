"use strict";
// Quick workflows: ask one existing agent to write a plan (it only plans, nothing runs), or assign the steps directly.
// Both end in the same editable plan and a server preview listing every recipient, profile instruction and full prompt;
// nothing starts until the user accepts that preview. Mounted by app.js; every request goes through `api` (the fixture
// demo answers it), and the unfinished draft is kept in localStorage.
window.adashQuickFlow = ({ api, esc, L2, toast, FIXTURE, agents: liveAgents, openRun, advanced }) => {
  const enc = encodeURIComponent;
  const KEY = FIXTURE ? "adash.quickflow.draft.fixture" : "adash.quickflow.draft";
  const MAX_STAGES = 16, MAX_STEPS = 32;
  const KINDS = ["agent", "question", "approval"];
  const STATE = { working: ["작업 중", "working"], waiting: ["입력 대기", "waiting"], asking: ["질문 중", "asking"], done: ["끝남", "finished"], idle: ["쉬는 중", "idle"], error: ["오류", "error"] };
  const S = {
    dlg: null, view: "home", shown: "", cwd: "", name: "", stages: [], ask: { agent: "", request: "" }, proposal: null, pending: null, notes: [],
    profiles: null, profErr: "", profLoading: false, preview: null, previewPlan: "", accepted: false, busy: "", err: "", stale: false, tried: false, focus: "", saveT: 0, quiet: false,
    catalog: null, deny: [], catalogLoading: false,
  };

  const step = (kind, prompt = "") => ({ kind, to: "", prompt });
  const agents = () => (liveAgents() || []).filter((a) => a?.handle);
  const base = (p) => String(p || "").replace(/\/+$/, "").split("/").pop();
  const stateLabel = (s) => (STATE[s] ? L2(...STATE[s]) : String(s || ""));
  const agentLabel = (a, where) => [a.name || a.handle, where && (a.project || base(a.worktreePath)), window.adashWorker({status:"waiting"}, a, L2).summary, stateLabel(a.state)].filter(Boolean).join(" · ");
  const profLabel = (p) => [p.name || p.id, window.adashWorker({profile:p}, null, L2).summary].join(" · ");
  const opt = (v, label, cur) => `<option value="${esc(v)}"${v === cur ? " selected" : ""}>${esc(label)}</option>`;
  const runSteps = (r) => (Array.isArray(r?.steps) ? r.steps : []);
  const total = () => S.stages.reduce((n, st) => n + st.steps.length, 0);
  const at = (si, ti) => `data-si="${si}" data-ti="${ti}"`;
  const num = (si, ti, multi) => (multi ? `${si + 1}-${ti + 1}` : `${si + 1}`);

  // ---------- folders ----------
  const trim = (p) => String(p || "").trim().replace(/(.)\/+$/, "$1");
  // "~/x" and "/home/me/x" name the same folder; the server revalidates, this only narrows the list.
  function samePath(a, b) {
    a = trim(a); b = trim(b);
    if (!a || !b) return false;
    if (a === b) return true;
    const [t, abs] = a.startsWith("~/") ? [a, b] : b.startsWith("~/") ? [b, a] : [];
    return !!t && abs.startsWith("/") && abs.endsWith(t.slice(1));
  }
  const cwdOk = (p) => /^(\/|~\/)/.test(String(p).trim());
  const folderAgents = () => (S.cwd.trim() ? agents().filter((a) => samePath(a.worktreePath, S.cwd)) : agents());

  // ---------- draft ----------
  function saveDraft() {
    clearTimeout(S.saveT); S.saveT = 0;
    const view = S.view === "preview" ? "direct" : S.view;
    try { localStorage.setItem(KEY, JSON.stringify({ v: 1, view, cwd: S.cwd, name: S.name, stages: S.stages, ask: S.ask, proposal: S.proposal })); }
    catch { /* storage full or disabled: the dialog keeps working without a saved draft */ }
  }
  const saveSoon = () => { clearTimeout(S.saveT); S.saveT = setTimeout(saveDraft, 300); };
  const cleanStages = (list) => (Array.isArray(list) ? list : [])
    .map((x) => ({ steps: (Array.isArray(x?.steps) ? x.steps : []).filter((s) => KINDS.includes(s?.kind)).map((s) => ({
      kind: s.kind, to: s.kind === "agent" ? String(s.to || "") : "", prompt: String(s.prompt || ""), verify: s.verify === true, launch: s.launch,
    })) }))
    .filter((x) => x.steps.length);
  function loadDraft() {
    let d = null;
    try { d = JSON.parse(localStorage.getItem(KEY) || "null"); } catch { /* unreadable draft: start fresh */ }
    if (d?.v !== 1) return;
    S.cwd = String(d.cwd || ""); S.name = String(d.name || ""); S.stages = cleanStages(d.stages);
    S.ask = { agent: String(d.ask?.agent || ""), request: String(d.ask?.request || ""), source: d.ask?.source };
    S.proposal = d.proposal?.id ? { id: String(d.proposal.id), revision: d.proposal.revision, request: String(d.proposal.request || ""), planner: String(d.proposal.planner || ""), source: d.proposal.source, automatic: !!d.proposal.automatic } : null;
    if (["describe", "direct"].includes(d.view)) S.view = d.view;
  }
  const editorUsed = () => !!S.name.trim() || S.stages.some((st) => st.steps.some((s) => s.prompt.trim() || s.to));
  function clearEditor() {
    S.name = ""; S.stages = []; S.proposal = null; S.pending = null; S.notes = []; S.preview = null; S.accepted = false; S.stale = false; S.tried = false; S.err = "";
  }

  // ---------- plan ----------
  function autoName() {
    for (const st of S.stages) for (const s of st.steps) {
      const line = s.prompt.split("\n").map((x) => x.trim().replace(/\s*[:：]$/, "")).find(Boolean);
      if (line) return line.length > 60 ? `${line.slice(0, 59).trimEnd()}…` : line;
    }
    return "";
  }
  function toPlan() {
    return {
      name: S.name.trim() || autoName() || L2("빠른 워크플로", "Quick workflow"),
      stages: S.stages.map((st) => st.steps.map((s) => {
        const prompt = s.prompt.trim();
        if (s.kind !== "agent") return { type: s.kind, prompt };
        const target = s.to === "new" ? { launch: s.launch } : s.to.startsWith("p:") ? { profile: s.to.slice(2) } : { agent: s.to.slice(2) };
        return { type: "agent", ...target, prompt, ...(s.verify ? { verify: true } : {}) };
      })),
    };
  }
  function fromPlan(plan) {
    const notes = [];
    const stages = (Array.isArray(plan?.stages) ? plan.stages : []).map((st) => ({
      steps: (Array.isArray(st) ? st : []).flatMap((r) => {
        if (r?.type === "approval" || r?.type === "question") return [{ kind: r.type, to: "", prompt: String(r.prompt ?? "") }];
        if (r?.type === "agent") return [{ kind: "agent", to: r.launch ? "new" : r.profile ? `p:${r.profile}` : r.agent ? `a:${r.agent}` : "", launch: r.launch && { ...r.launch }, verify: !!r.verify, prompt: String(r.prompt ?? "") }];
        notes.push(L2(`알 수 없는 종류의 할 일(${r?.type ?? "?"})은 뺐습니다.`, `Left out a task of unknown kind (${r?.type ?? "?"}).`));
        return [];
      }),
    })).filter((x) => x.steps.length);
    return { name: typeof plan?.name === "string" ? plan.name : "", stages, notes };
  }
  const planOf = run => run.proposal?.plan || runSteps(run).find(s => s.id === "planner")?.result;
  function problems() {
    const out = [], cwd = S.cwd.trim(), n = total();
    if (!cwd) out.push(L2("작업 폴더를 정하세요. /로 시작하는 절대 경로나 ~/로 시작하는 경로를 쓰거나, 받는 사람으로 에이전트를 고르면 그 에이전트의 폴더로 채워집니다.", "Choose the working folder: an absolute path starting with / or a path starting with ~/. Picking an agent as a recipient fills in its folder."));
    else if (!cwdOk(cwd)) out.push(L2("작업 폴더는 / 또는 ~/로 시작해야 합니다.", "The working folder must start with / or ~/."));
    if (!n) out.push(L2("할 일을 하나 이상 추가하세요.", "Add at least one task."));
    if (S.stages.length > MAX_STAGES) out.push(L2(`단계는 ${MAX_STAGES}개까지입니다.`, `At most ${MAX_STAGES} stages.`));
    if (n > MAX_STEPS) out.push(L2(`할 일은 모두 ${MAX_STEPS}개까지입니다.`, `At most ${MAX_STEPS} tasks in total.`));
    const here = new Set(folderAgents().map((a) => a.handle));
    S.stages.forEach((st, si) => {
      const seen = new Set(), multi = st.steps.length > 1;
      st.steps.forEach((s, ti) => {
        const where = L2(`${num(si, ti, multi)}번 할 일`, `Task ${num(si, ti, multi)}`);
        if (s.kind === "agent") {
          const id = s.to.slice(2);
          if (!s.to) out.push(`${where}: ${L2("누구에게 맡길지 고르세요.", "choose who does it.")}`);
          else if (s.to === "new") {
            if (!s.launch?.harness || !s.launch.model) out.push(`${where}: ${L2("새 에이전트의 모델을 고르세요.", "Choose a model for the new session.")}`);
          } else if (s.to.startsWith("a:")) {
            if (cwd && !here.has(id)) out.push(`${where}: ${L2("이 폴더에서 실행 중인 에이전트가 아닙니다. 다른 받는 사람을 고르세요.", "that agent is not running in this folder. Choose another recipient.")}`);
            if (seen.has(id)) out.push(`${where}: ${L2("같은 에이전트에게 동시에 두 가지를 맡길 수 없습니다. 다음 단계로 옮기거나 다른 받는 사람을 고르세요.", "one agent cannot take two tasks at once. Move one to a later stage or choose someone else.")}`);
            seen.add(id);
          } else if (S.profiles && !S.profiles.some((p) => p.id === id)) out.push(`${where}: ${L2("없는 프로필입니다. 다른 받는 사람을 고르세요.", "that profile no longer exists. Choose another recipient.")}`);
          const worker = s.to === "new" ? s.launch : s.to.startsWith("a:") ? agents().find(a => a.handle === id) : S.profiles?.find(p => p.id === id);
          if (s.verify && worker && S.deny.some(d => d.trim() && [worker.name, worker.id, worker.model].some(v => v?.toLowerCase().includes(d.trim().toLowerCase()))))
            out.push(`${where}: ${L2("검토 제외 정책에 해당합니다. 다른 검증자를 고르세요.", "Excluded by review policy. Choose another verifier.")}`);
        }
        if (!s.prompt.trim()) out.push(`${where}: ${s.kind === "agent" ? L2("무엇을 할지 쓰세요.", "write what to do.") : L2("나에게 보여 줄 내용을 쓰세요.", "write what you will be shown.")}`);
      });
    });
    return out;
  }

  // ---------- examples (recipients stay empty: the user picks them) ----------
  const EXAMPLES = [
    { t: ["둘이 나눠 하고 합치기", "Two in parallel, then combine"], stages: () => [
      [step("agent", L2("앞부분을 맡아 주세요: ", "Take the first part: ")), step("agent", L2("뒷부분을 맡아 주세요: ", "Take the second part: "))],
      [step("agent", L2("앞 단계의 두 결과를 읽고 하나로 합쳐 정리해 주세요.", "Read both results from the previous stage and combine them into one."))]] },
    { t: ["쓰고 검토하기", "Write, then check"], stages: () => [
      [step("agent", L2("다음을 작성해 주세요: ", "Write the following: "))],
      [step("agent", L2("앞 단계에서 작성한 결과를 검토하고, 틀린 곳과 고칠 점을 목록으로 적어 주세요.", "Check what the previous stage wrote and list every error and fix."))]] },
    { t: ["쓰고, 내가 승인하면 마무리", "Write, I approve, then finish"], stages: () => [
      [step("agent", L2("초안을 작성해 주세요: ", "Draft the following: "))],
      [step("approval", L2("초안을 읽고 계속 진행할지 정해 주세요.", "Read the draft and decide whether to continue."))],
      [step("agent", L2("승인된 초안을 다듬어 마무리해 주세요.", "Polish and finish the approved draft."))]] },
    { t: ["먼저 나에게 묻고 시작", "Ask me first, then work"], stages: () => [
      [step("question", L2("이번 작업에서 가장 중요하게 볼 점을 알려 주세요.", "Tell me what matters most in this task."))],
      [step("agent", L2("앞에서 받은 답을 기준으로 작업해 주세요: ", "Work from the answer given in the previous stage: "))]] },
  ];
  const kindShort = (k) => (k === "agent" ? L2("에이전트", "agent") : k === "question" ? L2("나에게 질문", "ask me") : L2("내 승인", "my approval"));
  const shape = (stages) => stages.map((st) => (st.length > 1 ? L2(`${kindShort(st[0].kind)} ${st.length}명 동시`, `${st.length} ${kindShort(st[0].kind)}s at once`) : kindShort(st[0].kind))).join(" → ");

  // ---------- html ----------
  function headHtml() {
    const tab = (v, l) => `<button type="button" role="tab" data-a="go" data-view="${v}" aria-selected="${S.shown === v}" class="${S.shown === v ? "on" : ""}">${esc(l)}</button>`;
    if (S.view === "home") return `<h3 id="qf-title">${esc(L2("작업 연결", "Plan tasks"))}</h3><span class="spacer"></span>
      <button type="button" class="qf-link" data-a="advanced">${esc(L2("고급 편집기", "Advanced editor"))}</button>
      <button type="button" class="qf-icon" data-a="close" aria-label="${esc(L2("닫기", "Close"))}">✕</button>`;
    return `<h3 id="qf-title">${esc(L2("작업 연결", "Plan tasks"))}</h3>
      <div class="qf-tabs" role="tablist" aria-label="${esc(L2("만드는 방법", "How to make it"))}">${tab("describe", L2("말로 설명", "Describe it"))}${tab("direct", L2("직접 지정", "Assign directly"))}</div>
      <span class="spacer"></span>
      ${advanced ? `<button type="button" class="qf-link" data-a="advanced" ${S.busy ? "disabled" : ""}>${esc(L2("고급 편집기", "Advanced editor"))}</button>` : ""}
      <button type="button" class="qf-icon" data-a="close" aria-label="${esc(L2("닫기", "Close"))}" title="${esc(L2("닫기", "Close"))}" ${S.busy ? "disabled" : ""}>✕</button>`;
  }
  const errHtml = () => (S.err ? `<p class="qf-err" role="alert" data-no-i18n>${esc(S.err)}</p>` : "");
  const fixtureNote = (what) => (FIXTURE ? `<p class="qf-note">${esc(what)}</p>` : "");
  const examplesHtml = () => `<div class="qf-examples">${EXAMPLES.map((x, i) => `<button type="button" class="qf-ex" data-a="example" data-i="${i}"><b>${esc(L2(...x.t))}</b><span>${esc(shape(x.stages()))}</span></button>`).join("")}</div>`;

  function homeHtml() {
    const card = (v, t, d) => `<button type="button" class="qf-choice" data-a="go" data-view="${v}"><span class="qf-choice-t">${esc(t)}</span><span class="qf-choice-d">${esc(d)}</span></button>`;
    const resume = editorUsed() ? `<p class="qf-note">${esc(L2("직접 지정하던 초안이 저장되어 있습니다.", "You have a saved draft."))} <button type="button" class="qf-link" data-a="go" data-view="direct">${esc(L2("이어서 쓰기", "Continue it"))}</button></p>` : "";
    return [`<div class="qf-choices">
        ${card("describe", L2("말로 설명", "Describe it"), L2("하고 싶은 일을 적으면, 고른 에이전트가 누가 무엇을 할지 나눈 계획을 씁니다. 실행은 하지 않습니다.", "Write what you want done. The agent you pick writes a plan of who does what. Nothing runs."))}
        ${card("direct", L2("직접 지정", "Assign directly"), L2("누가 무엇을 할지 한 줄씩 정합니다. 동시에 할 일과 내가 확인할 단계도 넣을 수 있습니다.", "Say who does what, one task at a time, with parallel tasks and check-ins with you."))}
      </div>${resume}
      <h4 class="qf-h">${esc(L2("바로 고쳐 쓰는 예시", "Ready-to-edit examples"))}</h4>${examplesHtml()}
      <p class="qf-note">${esc(L2("어느 쪽이든 시작 전에 받는 사람과 지시 전체를 보여 주고, 확인해야만 시작합니다.", "Either way, every recipient and full instruction is shown before anything starts, and it starts only after you confirm."))}</p>`, ""];
  }

  function sourceNote(source) {
    if (!source) return "";
    const caption = source.mode === "revise" ? L2("남은 단계 수정 · 승인하면 일시 정지된 원본 대신 새 계획을 실행합니다.", "Revise remaining tasks. Approval replaces the paused run's remaining work.")
      : L2("새 분기 · 원본은 그대로 두고 선택한 결과에서 시작합니다.", "New branch. Continue from this result without changing the original.");
    return `<p class="qf-safe">${esc(caption)} <code>${esc(source.run)} · ${esc(source.step)}</code></p>`;
  }
  function describeHtml() {
    const list = agents(), a = list.find((x) => x.handle === S.ask.agent), req = S.ask.request.trim();
    if (!list.length) return [`<div class="qf-empty"><p>${esc(L2("이 기기에서 실행 중인 에이전트가 없습니다. 먼저 에이전트를 시작하거나, 직접 지정으로 새 세션을 맡기세요.", "No agent is running on this machine. Start one first, or use Assign directly to hand tasks to new sessions."))}</p>
      <button type="button" data-a="go" data-view="direct">${esc(L2("직접 지정으로", "Assign directly"))}</button></div>`, closeFoot()];
    const byProject = new Map();
    for (const x of list) { const k = x.project || base(x.worktreePath) || "?"; if (!byProject.has(k)) byProject.set(k, []); byProject.get(k).push(x); }
    const opts = [...byProject].map(([p, xs]) => `<optgroup label="${esc(p)}">${xs.map((x) => opt(x.handle, agentLabel(x, false), S.ask.agent)).join("")}</optgroup>`).join("");
    const gone = S.ask.agent && !a ? `<option value="${esc(S.ask.agent)}" selected>${esc(`${S.ask.agent} (${L2("지금 없음", "not running")})`)}</option>` : "";
    const info = a ? `<p class="qf-hint" data-no-i18n>${esc(L2("폴더", "Folder"))} <code>${esc(a.worktreePath || "?")}</code>${["working", "asking"].includes(a.state) ? ` · ${esc(L2("지금 다른 일을 하는 중이라 계획이 늦을 수 있습니다.", "It is busy, so the plan may take a while."))}` : ""}</p>`
      : gone ? `<p class="qf-err">${esc(L2("고른 에이전트가 더 이상 실행 중이 아닙니다. 다른 에이전트를 고르세요.", "The chosen agent is no longer running. Choose another."))}</p>` : "";
    const ok = a && req && !FIXTURE && !S.busy;
    return [`<div class="qf-sec">
        <p class="qf-lead">${esc(L2("하고 싶은 일을 평소 말로 적으세요. 고른 에이전트가 단계와 받는 사람을 나눈 계획을 써서 돌려줍니다.", "Describe what you want in plain words. The agent you pick sends back a plan split into stages and recipients."))}</p>
        <label class="qf-fld"><span>${esc(L2("계획을 쓸 에이전트", "Agent that writes the plan"))}</span>
          <select data-k="askAgent" ${S.ask.source ? "disabled" : ""}><option value="">${esc(L2("에이전트를 고르세요", "Choose an agent"))}</option>${gone}${opts}</select></label>
        ${sourceNote(S.ask.source)}
        ${info}
        <label class="qf-fld"><span>${esc(L2("하고 싶은 일", "What you want done"))}</span>
          <textarea data-k="askRequest" rows="4" data-no-i18n placeholder="${esc(L2("예: 3장 초안을 둘이 나눠 검토하고, 의견을 하나로 합친 뒤 내가 승인하면 반영해 줘", "e.g. Have two agents review chapter 3, merge their notes, and apply them once I approve"))}">${esc(S.ask.request)}</textarea></label>
        <p class="qf-safe">${esc(L2("이 에이전트는 계획만 씁니다. 아무 일도 실행하지 않고, 계획이 오면 고치고 확인한 뒤에만 시작됩니다.", "This agent only writes a plan. Nothing runs; you can edit the plan and it starts only after you confirm it."))}</p>
        ${fixtureNote(L2("데모 화면에서는 실제 에이전트에게 보내지 않습니다.", "The demo does not send anything to real agents."))}
        ${errHtml()}
      </div>`,
      `<span class="spacer"></span><button type="button" data-a="close" ${S.busy ? "disabled" : ""}>${esc(L2("닫기", "Close"))}</button>
       <button type="button" class="primary" data-a="suggest" ${ok ? "" : "disabled"}>${esc(S.busy === "suggest" ? L2("보내는 중…", "Sending…") : L2("계획만 요청", "Request a plan only"))}</button>`];
  }

  function recipientOptions(to) {
    const anyFolder = !S.cwd.trim();
    const live = folderAgents().map((a) => opt(`a:${a.handle}`, agentLabel(a, anyFolder), to)).join("")
      || `<option disabled>${esc(L2("이 폴더에서 실행 중인 에이전트가 없습니다", "No agent running in this folder"))}</option>`;
    const profs = S.profiles ? S.profiles.map((p) => opt(`p:${p.id}`, profLabel(p), to)).join("") || `<option disabled>${esc(L2("프로필이 없습니다", "No profiles"))}</option>`
      : `<option disabled>${esc(S.profErr ? L2("프로필을 불러오지 못했습니다", "Could not load profiles") : L2("불러오는 중…", "Loading…"))}</option>`;
    let o = `<option value="">${esc(L2("누구에게 맡길까요?", "Who does this?"))}</option>`
      + opt("new", L2("＋ 새 에이전트 · 모델 직접 선택", "+ New agent · choose model"), to)
      + `<optgroup label="${esc(anyFolder ? L2("실행 중인 에이전트 (고르면 그 폴더로 정해짐)", "Running agents (sets the folder)") : L2("이 폴더의 에이전트", "Agents in this folder"))}">${live}</optgroup>`
      + `<optgroup label="${esc(L2("새 세션 시작 (프로필)", "Start a new session (profile)"))}">${profs}</optgroup>`;
    if (to && !o.includes(`value="${esc(to)}"`)) {
      const miss = to.startsWith("a:") ? L2(`${to.slice(2)} (이 폴더에서 찾을 수 없음)`, `${to.slice(2)} (not found in this folder)`) : L2(`${to.slice(2)} (프로필)`, `${to.slice(2)} (profile)`);
      o = `<option value="${esc(to)}" selected>${esc(miss)}</option>${o}`;
    }
    return o;
  }
  function profileNote(s) {
    if (!s.to.startsWith("p:")) return "";
    const p = S.profiles?.find((x) => x.id === s.to.slice(2));
    if (!p) return "";
    return `<details class="qf-prof"><summary>${esc(L2("이 폴더에서 새 세션을 시작합니다", "Starts a new session in this folder"))} · ${esc([p.harness, p.model, p.effort, p.role].filter(Boolean).join(" · "))}</summary>
      <pre data-no-i18n>${esc(p.instructions || L2("(프로필 지침 없음)", "(no profile instructions)"))}</pre></details>`;
  }
  const harness = id => S.catalog?.find(h => h.id === id);
  const levels = (h, model) => h?.effortsByModel?.[model] || [];
  function newWorker(a) {
    if (!S.catalog?.length) return { harness: "", model: "", ...(a ? { copy: a.handle } : {}) };
    const h = a ? harness(a.agentType) : S.catalog[0];
    const raw = a ? a.model || "" : h?.defaultModel || "";
    const model = h?.models?.find(m => raw === m || levels(h, m).some(e => `${m}${h.id === "antigravity" ? "-" : ":"}${e}` === raw));
    const effort = model && raw !== model ? raw.slice(model.length + 1) : !a && model && levels(h, model).includes(h.defaultEffort) ? h.defaultEffort : "";
    return { harness: h?.id || "", model: model || "", ...(effort ? { effort } : {}) };
  }
  function launchHtml(s, si, ti) {
    const choice = s.launch || {}, h = harness(choice.harness);
    if (!S.catalog?.length) return `<p class="qf-hint">${esc(S.catalogLoading ? L2("모델 불러오는 중…", "Loading models…") : L2("사용 가능한 하네스가 없습니다.", "No available harness."))} <button type="button" class="qf-link" data-a="catalog">${esc(L2("다시 조회", "Refresh"))}</button></p>`;
    const field = (k, label, list, selected, empty) => `<label class="qf-fld"><span>${esc(label)}</span><select data-k="${k}" ${at(si, ti)}>
      ${opt("", empty, selected)}${selected && !list.includes(selected) ? opt(selected, `${selected} (?)`, selected) : ""}${list.map(x => opt(x, x, selected)).join("")}</select></label>`;
    return `<div class="qf-launch">
      ${field("harness", L2("하네스", "Harness"), S.catalog.map(x => x.id), choice.harness, L2("선택", "Select"))}
      ${field("model", L2("모델", "Model"), h?.models || [], choice.model, L2("모델 선택", "Choose model"))}
      ${field("effort", "Effort", levels(h, choice.model), choice.effort, L2("기본", "Default"))}
    </div><span class="qf-hint">${esc(L2("실행할 때 독립 세션을 엽니다. 기존 대화는 복사하지 않습니다.", "Starts a separate session at execution. Chat history is not copied."))}</span>`;
  }
  function duplicates(st) {
    const seen = new Set();
    return st.steps.filter(s => {
      if (!s.to.startsWith("a:")) return false;
      if (seen.has(s.to)) return true;
      seen.add(s.to);
      return false;
    });
  }
  function stepHtml(s, si, ti, multi) {
    const kind = s.verify ? L2("AI 검증", "Verify") : s.kind === "agent" ? L2("맡길 일", "Task") : L2("나에게", "For me");
    const pick = s.kind === "agent"
      ? `<select ${at(si, ti)} data-k="to" aria-label="${esc(L2("받는 사람", "Recipient"))}">${recipientOptions(s.to)}</select>`
      : `<select ${at(si, ti)} data-k="kind" aria-label="${esc(L2("종류", "Kind"))}">${opt("question", L2("질문: 내 답을 받고 계속", "Question: continue with my answer"), s.kind)}${opt("approval", L2("승인: 내가 계속할지 정함", "Approval: I decide whether to go on"), s.kind)}</select>`;
    const ph = s.kind === "agent" ? L2("무엇을 할지 적으세요", "What should be done?") : s.kind === "question" ? L2("나에게 물을 내용", "What to ask me") : L2("승인하기 전에 볼 내용", "What I check before approving");
    return `<li class="qf-step qf-${s.kind}">
      <div class="qf-step-h"><span class="qf-num">${esc(num(si, ti, multi))}</span><span class="qf-kind">${esc(kind)}</span>${pick}
        ${s.kind === "agent" && s.to !== "new" ? `<button type="button" class="qf-fresh" data-a="fresh" ${at(si, ti)}>${esc(L2("+ 새 에이전트", "+ New agent"))}</button>` : ""}
        <button type="button" class="qf-icon" data-a="rmStep" ${at(si, ti)} aria-label="${esc(L2("이 할 일 빼기", "Remove this task"))}" title="${esc(L2("빼기", "Remove"))}">✕</button></div>
      ${s.to === "new" ? launchHtml(s, si, ti) : ""}
      <textarea ${at(si, ti)} data-k="prompt" rows="2" data-no-i18n aria-label="${esc(ph)}" placeholder="${esc(ph)}">${esc(s.prompt)}</textarea>${profileNote(s)}</li>`;
  }
  function insertBar(si) {
    const add = (kind, label) => `<button type="button" data-a="insert" data-kind="${kind}" data-si="${si}" ${S.stages.length + (kind === "verify" ? 2 : 1) > MAX_STAGES || total() + (kind === "verify" ? 2 : 1) > MAX_STEPS ? "disabled" : ""}>${esc(label)}</button>`;
    return `<div class="qf-insert"><span>${esc(L2("여기에 추가", "Insert here"))}</span>
      ${add("agent", L2("작업", "Task"))}${add("approval", L2("내 확인", "My approval"))}${add("question", L2("질문", "Question"))}${add("verify", L2("AI 검증 + 내 확인", "Verify + approve"))}</div>`;
  }
  function stageHtml(st, si) {
    const multi = st.steps.length > 1, last = si === S.stages.length - 1, full = total() >= MAX_STEPS;
    const when = si ? L2(`${si}단계가 모두 끝난 뒤`, `after stage ${si} is done`) : L2("먼저 시작", "starts first");
    return `<li class="qf-stage">
      <div class="qf-stage-h"><b>${esc(L2(`${si + 1}단계`, `Stage ${si + 1}`))}</b><span class="muted small">${esc(when)}${multi ? ` · ${esc(L2(`${st.steps.length}개 동시에`, `${st.steps.length} at once`))}` : ""}</span><span class="spacer"></span>
        <button type="button" class="qf-icon" data-a="mvStage" data-si="${si}" data-d="-1" ${si ? "" : "disabled"} aria-label="${esc(L2("단계를 앞으로", "Move stage earlier"))}" title="${esc(L2("앞으로", "Earlier"))}">↑</button>
        <button type="button" class="qf-icon" data-a="mvStage" data-si="${si}" data-d="1" ${last ? "disabled" : ""} aria-label="${esc(L2("단계를 뒤로", "Move stage later"))}" title="${esc(L2("뒤로", "Later"))}">↓</button>
        ${multi ? `<button type="button" class="qf-link" data-a="rmStage" data-si="${si}">${esc(L2("단계 삭제", "Remove stage"))}</button>` : ""}</div>
      ${duplicates(st).length ? `<div class="qf-banner qf-warn"><span>${esc(L2("한 세션에 동시 작업이 겹칩니다.", "Concurrent tasks share a session."))}</span><button type="button" data-a="split" data-si="${si}">${esc(L2("중복을 새 세션으로 분리", "Split duplicates into fresh sessions"))}</button></div>` : ""}
      <ul class="qf-steps">${st.steps.map((s, ti) => stepHtml(s, si, ti, multi)).join("")}</ul>
      <button type="button" class="qf-add" data-a="addPar" data-si="${si}" ${full ? "disabled" : ""}>+ ${esc(L2("동시에 할 일", "In parallel"))}</button>
      ${insertBar(si+1)}</li>`;
  }
  const cwdHint = () => (!S.cwd.trim() ? L2("비어 있으면 받는 사람으로 고른 에이전트의 폴더로 채웁니다. 새 세션은 이 폴더에서 시작합니다.", "Left empty, it takes the folder of the first agent you pick. New sessions start in this folder.")
    : !cwdOk(S.cwd) ? L2("/로 시작하는 절대 경로나 ~/로 시작하는 경로를 쓰세요.", "Use an absolute path starting with / or a path starting with ~/.")
      : L2("이 폴더의 에이전트만 받는 사람으로 고를 수 있고, 새 세션도 여기서 시작합니다.", "Only agents in this folder can be picked; new sessions start here too."));
  function editorHtml() {
    const p = S.proposal, probs = S.tried ? problems() : [];
    const dirs = [...new Set(agents().map((a) => a.worktreePath).filter(Boolean))];
    const banner = p ? `<div class="qf-banner"><span>${esc(p.planner ? L2(`${p.planner}이(가) 제안한 계획을 고치는 중입니다.`, `Editing the plan proposed by ${p.planner}.`) : L2("제안된 계획을 고치는 중입니다.", "Editing a proposed plan."))}${p.request ? ` <span class="muted" data-no-i18n>“${esc(p.request)}”</span>` : ""}</span>
        ${p.automatic ? "" : `<button type="button" class="qf-link" data-a="detach">${esc(L2("제안과 연결 끊고 새 워크플로로", "Unlink and make a new workflow"))}</button>`}</div>` : "";
    const stale = S.stale ? `<div class="qf-banner qf-warn" role="alert"><span>${esc(L2("이 계획은 그 사이 다른 곳에서 바뀌었습니다. 최신 계획을 불러오거나, 연결을 끊고 새 워크플로로 만드세요.", "This plan changed elsewhere in the meantime. Load the latest plan, or unlink it and make a new workflow."))}</span>
        <button type="button" data-a="reload" ${S.busy ? "disabled" : ""}>${esc(L2("최신 계획 불러오기", "Load the latest plan"))}</button></div>` : "";
    const notes = S.notes.length ? `<ul class="qf-notes">${S.notes.map((n) => `<li>${esc(n)}</li>`).join("")}</ul>` : "";
    return [`<div class="qf-sec">${sourceNote(p?.source)}${banner}${stale}${notes}
        <ol class="qf-stages">${S.stages.map(stageHtml).join("")}</ol>
        <div class="qf-addrow">
          <details class="qf-more"><summary>${esc(L2("예시로 바꾸기", "Replace with an example"))}</summary>${examplesHtml()}</details>
        </div>
        <div class="qf-grid">
          <label class="qf-fld"><span>${esc(L2("작업 폴더", "Working folder"))}</span><input type="text" data-k="cwd" list="qf-dirs" value="${esc(S.cwd)}" placeholder="~/work/project" autocomplete="off" spellcheck="false" data-no-i18n></label>
          <label class="qf-fld"><span>${esc(L2("이름 (선택)", "Name (optional)"))}</span><input type="text" data-k="name" value="${esc(S.name)}" placeholder="${esc(autoName() || L2("비우면 첫 지시의 첫 줄", "Empty: first line of the first task"))}" data-no-i18n></label>
        </div>
        <datalist id="qf-dirs">${dirs.map((d) => `<option value="${esc(d)}"></option>`).join("")}</datalist>
        <p class="qf-hint" data-hint="cwd">${esc(cwdHint())}</p>
        <ul class="qf-problems" role="alert" tabindex="-1" ${probs.length ? "" : "hidden"}>${probs.map((x) => `<li>${esc(x)}</li>`).join("")}</ul>
        ${errHtml()}
      </div>`,
      `<button type="button" class="danger" data-a="clear" ${S.busy || !editorUsed() ? "disabled" : ""}>${esc(L2("초안 비우기", "Clear draft"))}</button><span class="spacer"></span>
       <button type="button" data-a="close" ${S.busy ? "disabled" : ""}>${esc(L2("닫기", "Close"))}</button>
       <button type="button" class="primary" data-a="preview" ${S.busy ? "disabled" : ""}>${esc(S.busy === "preview" ? L2("확인하는 중…", "Checking…") : L2("시작 전 확인", "Review before start"))}</button>`];
  }

  // Steps of one stage share the same needs (every later stage depends on all earlier steps), in original order.
  function groups(list) {
    const out = [];
    let key = null;
    for (const s of list) { const k = (s.needs || []).slice().sort().join("\n"); if (k !== key) { out.push([]); key = k; } out.at(-1).push(s); }
    return out;
  }
  function pvStep(s, label, si, ti) {
    let who = "", extra = "";
    if (s.type === "question") who = `<b>${esc(L2("나에게 질문", "Question for me"))}</b><span class="muted small">${esc(L2("내가 답해야 다음 단계로 넘어갑니다", "The next stage waits for my answer"))}</span>`;
    else if (s.type === "approval") who = `<b>${esc(L2("내 승인", "My approval"))}</b><span class="muted small">${esc(L2("내가 승인해야 다음 단계로 넘어갑니다", "The next stage waits for my approval"))}</span>`;
    else if (s.profile) {
      const p = typeof s.profile === "object" ? s.profile : { id: s.profile };
      who = `<b>${esc(L2("새 세션", "New session"))}</b><span data-no-i18n>${esc(p.name || p.id)}</span><span class="muted small" data-no-i18n>${esc([p.harness, p.model, p.effort, p.role].filter(Boolean).join(" · "))}</span>`;
      extra = `<div class="qf-pv-lbl">${esc(L2("프로필 지침 (함께 전달됨)", "Profile instructions (sent along)"))}</div>${p.instructions ? `<pre data-no-i18n>${esc(p.instructions)}</pre>` : `<p class="muted small">${esc(L2("지침 없음", "No instructions"))}</p>`}`;
    } else who = `<b>${esc(L2("기존 에이전트", "Existing agent"))}</b><span data-no-i18n>${esc(s.agentName || s.agent || "?")}</span><span class="muted small" data-no-i18n>${esc(window.adashWorker(s, null, L2).summary)}</span>`;
    const what = s.type === "agent" ? L2("보낼 지시 전체", "Full instruction sent") : L2("나에게 보여 줄 내용", "What I will be shown");
    return `<li class="qf-pv-step"><div class="qf-pv-who"><span class="qf-num">${esc(label)}</span>${who}<span class="spacer"></span><button type="button" class="qf-link" data-a="editAt" ${at(si, ti)}>${esc(L2("고치기", "Edit"))}</button></div>
      ${extra}<div class="qf-pv-lbl">${esc(what)}</div><pre data-no-i18n>${esc(s.prompt || "")}</pre></li>`;
  }
  function previewHtml() {
    const p = S.preview, list = Array.isArray(p.steps) ? p.steps : [], g = groups(list);
    const sessions = new Set(list.filter(s => s.type === "agent" && !s.profile).map(s => s.agent)).size;
    const launches = list.filter(s => s.profile).length, gates = list.filter(s => s.type !== "agent").length;
    const sum = [
      L2(`${g.length}단계`, `Stages: ${g.length}`),
      sessions && L2(`기존 에이전트 ${sessions}`, `Existing agents: ${sessions}`),
      launches && L2(`새 세션 ${launches}`, `New sessions: ${launches}`),
      gates && L2(`내 확인 ${gates}`, `Check-ins: ${gates}`),
    ].filter(Boolean).join(" · ");
    const stages = g.map((st, si) => `<li class="qf-stage"><div class="qf-stage-h"><b>${esc(L2(`${si + 1}단계`, `Stage ${si + 1}`))}</b><span class="muted small">${esc(si ? L2(`${si}단계가 모두 끝난 뒤`, `after stage ${si} is done`) : L2("먼저 시작", "starts first"))}${st.length > 1 ? ` · ${esc(L2(`${st.length}개 동시에`, `${st.length} at once`))}` : ""}</span></div>
      <ul class="qf-steps">${st.map((s, ti) => pvStep(s, num(si, ti, st.length > 1), si, ti)).join("")}</ul></li>`).join("");
    const ok = S.accepted && p.digest && !FIXTURE && !S.busy;
    return [`<div class="qf-sec">
        <div class="qf-pv-head" tabindex="-1"><h4 data-no-i18n>${esc(p.name || "")}</h4><p class="muted small"><span data-no-i18n>${esc(p.cwd || S.cwd)}</span> · ${esc(sum)}</p></div>
        ${p.local ? `<p class="qf-note">${esc(L2("데모 미리보기입니다. 서버 검사 없이 만들었고, 시작할 수 없습니다.", "Demo preview built without a server check; it cannot start."))}</p>` : ""}
        ${S.proposal ? `<p class="qf-note">${esc(S.proposal.planner ? L2(`${S.proposal.planner}이(가) 제안한 계획입니다. 시작하면 이 제안을 승인한 것으로 기록됩니다.`, `Proposed by ${S.proposal.planner}. Starting records this proposal as approved.`) : L2("제안된 계획입니다. 시작하면 승인한 것으로 기록됩니다.", "A proposed plan. Starting records it as approved."))}</p>` : ""}
        ${sourceNote(S.proposal?.source)}
        <ol class="qf-stages qf-pv">${stages}</ol>
        <label class="qf-accept"><input type="checkbox" data-k="accept" ${S.accepted ? "checked" : ""} ${p.local ? "disabled" : ""}><span>${esc(L2("받는 사람과 지시 내용을 모두 확인했습니다. 이대로 시작합니다.", "I checked every recipient and instruction. Start exactly this."))}</span></label>
        ${errHtml()}
      </div>`,
      `<button type="button" data-a="back" ${S.busy ? "disabled" : ""}>← ${esc(L2("계획 고치기", "Edit the plan"))}</button><span class="spacer"></span>
       <button type="button" class="primary" data-a="start" ${ok ? "" : "disabled"}>${esc(S.busy === "start" ? L2("시작하는 중…", "Starting…") : L2("확인한 대로 시작", "Start as reviewed"))}</button>`];
  }
  function waitHtml() {
    const { run, why } = S.pending, who = runSteps(run).find((s) => s.id === "planner");
    const name = who?.agentName || who?.agent || "";
    const msg = why === "approved" ? L2("이 계획은 이미 승인되어 실행 중이거나 끝났습니다.", "This plan was already approved; it is running or done.")
      : name ? L2(`${name}이(가) 아직 계획을 쓰는 중입니다. 계획이 오면 여기서 고치고 확인할 수 있습니다.`, `${name} is still writing the plan. Once it arrives you can edit and confirm it here.`)
        : L2("에이전트가 아직 계획을 쓰는 중입니다. 계획이 오면 여기서 고치고 확인할 수 있습니다.", "The agent is still writing the plan. Once it arrives you can edit and confirm it here.");
    return [`<div class="qf-empty"><p>${esc(msg)}</p>${run?.proposal?.request ? `<p class="muted" data-no-i18n>“${esc(run.proposal.request)}”</p>` : ""}${errHtml()}</div>`,
      `<button type="button" data-a="openPending">${esc(L2("진행 상황 보기", "View progress"))}</button><span class="spacer"></span>
       <button type="button" data-a="close">${esc(L2("닫기", "Close"))}</button>
       ${why === "approved" ? "" : `<button type="button" class="primary" data-a="reload" ${S.busy ? "disabled" : ""}>${esc(S.busy === "reload" ? L2("확인하는 중…", "Checking…") : L2("다시 확인", "Check again"))}</button>`}`];
  }
  const closeFoot = () => `<span class="spacer"></span><button type="button" data-a="close">${esc(L2("닫기", "Close"))}</button>`;

  // ---------- render ----------
  const grow = (t) => { t.style.height = "auto"; t.style.height = `${Math.min(t.scrollHeight + 2, 360)}px`; };
  function render() {
    const d = S.dlg, main = d.querySelector(".qf-main"), foot = d.querySelector(".qf-foot");
    const top = S.view === S.lastView ? main.scrollTop : 0;
    S.lastView = S.view;
    if (S.view === "direct" && !S.stages.length) S.stages.push({ steps: [step("agent")] });
    S.shown = S.view === "preview" || S.view === "wait" ? "direct" : S.view;
    d.querySelector(".qf-head").innerHTML = headHtml();
    const [m, f] = { describe: describeHtml, direct: editorHtml, preview: previewHtml, wait: waitHtml }[S.view]?.() || homeHtml();
    main.innerHTML = m; foot.innerHTML = f; foot.hidden = !f;
    for (const part of d.children) part.inert = !!S.busy;
    main.querySelectorAll("textarea").forEach(grow);
    main.scrollTop = top;
    const el = S.focus && d.querySelector(S.focus);
    S.focus = "";
    if (el) {
      el.focus();
      if (el.tagName === "TEXTAREA") el.setSelectionRange(el.value.length, el.value.length);
      el.scrollIntoView({ block: "nearest" });
    }
  }
  function refreshLive() {
    const name = S.dlg.querySelector('[data-k="name"]');
    if (name) name.placeholder = autoName() || L2("비우면 첫 지시의 첫 줄", "Empty: first line of the first task");
    const ul = S.dlg.querySelector(".qf-problems");
    if (ul && S.tried) { const p = problems(); ul.innerHTML = p.map((x) => `<li>${esc(x)}</li>`).join(""); ul.hidden = !p.length; }
  }
  function changed(focus) {
    S.preview = null; S.accepted = false; S.err = "";
    if (focus) S.focus = focus;
    saveSoon(); render();
  }
  const promptSel = (si, ti) => `textarea[data-si="${si}"][data-ti="${ti}"]`;
  function closeQuiet() { S.quiet = true; S.dlg.close(); }

  // ---------- server ----------
  async function loadProfiles() {
    if (S.profiles || S.profLoading) return;
    S.profLoading = true;
    try { const r = await api("GET", "/api/profiles", undefined, { quiet: true }); S.profiles = Array.isArray(r?.profiles) ? r.profiles : []; S.deny = r.reviewDeny || []; S.profErr = ""; }
    catch (e) { S.profErr = e.message || "error"; }
    S.profLoading = false;
    if (!S.dlg.open || S.view !== "direct" || S.busy) return;
    if (S.dlg.contains(document.activeElement) && document.activeElement.matches("input, textarea")) S.dlg.querySelectorAll('select[data-k="to"]').forEach((s) => (s.innerHTML = recipientOptions(s.value)));
    else render();
  }
  async function loadCatalog() {
    if (S.catalogLoading) return;
    S.catalogLoading = true;
    try {
      const r = await api("GET", FIXTURE ? "/api/launch/catalog" : "/api/launch/catalog?fresh=1", undefined, { quiet: true });
      S.catalog = r.agents.filter(h => h.installed !== false);
      if (S.catalog.length) for (const stage of S.stages) for (const row of stage.steps) {
        if (row.to !== "new" || row.launch?.harness) continue;
        const template = row.launch?.copy && agents().find(a => a.handle === row.launch.copy);
        if (!row.launch?.copy || template) row.launch = newWorker(template);
      }
    } catch (e) { S.err = e.message; }
    S.catalogLoading = false;
    if (S.dlg.open && S.view === "direct" && !S.busy && S.stages.some(st => st.steps.some(s => s.to === "new"))) {
      const current = document.activeElement;
      if (current?.dataset.k === "prompt") S.focus = promptSel(current.dataset.si, current.dataset.ti);
      render();
    }
  }
  const reqBody = (plan, extra) => ({ cwd: S.cwd.trim(), plan, ...(S.proposal ? { proposalId: S.proposal.id, revision: S.proposal.revision, source: S.proposal.source } : {}), ...extra });
  const staleErr = e => e.status === 409 && S.proposal && /stale workflow proposal/i.test(e.message || "");
  function localPreview(plan) {
    const ag = new Map(agents().map((a) => [a.handle, a])), pf = new Map((S.profiles || []).map((p) => [p.id, p])), steps = [];
    let prev = [], n = 0;
    for (const st of plan.stages) {
      const ids = st.map(() => `step${++n}`);
      st.forEach((r, i) => {
        const a = r.agent && ag.get(r.agent);
        steps.push({ id: ids[i], type: r.type, needs: prev, prompt: r.prompt, ...(r.agent ? { agent: r.agent, identity: a?.identity, agentName: a?.name, harness: a?.agentType, model: a?.model, effort: a?.usage?.thinking } : {}), ...(r.launch ? { profile: r.launch } : r.profile ? { profile: pf.get(r.profile) || { id: r.profile } } : {}) });
      });
      prev = ids;
    }
    return { name: plan.name, cwd: S.cwd.trim(), steps, digest: "", local: true };
  }
  async function doPreview() {
    S.tried = true;
    if (problems().length) { S.err = ""; S.focus = ".qf-problems"; render(); return; }
    const plan = toPlan();
    S.busy = "preview"; S.err = ""; render();
    try {
      const p = FIXTURE ? localPreview(plan) : await api("POST", "/api/flows/preview", reqBody(plan), { quiet: true });
      if (!Array.isArray(p?.steps) || !p.steps.length) throw new Error(L2("서버가 빈 미리보기를 돌려주었습니다", "The server returned an empty preview"));
      S.preview = p; S.previewPlan = JSON.stringify(reqBody(plan)); S.accepted = false; S.view = "preview"; S.focus = ".qf-pv-head";
    } catch (e) {
      if (staleErr(e)) S.stale = true; else S.err = `${L2("확인하지 못했습니다", "Could not check")}: ${e.message || e}`;
    }
    S.busy = ""; render();
  }
  async function doStart() {
    if (FIXTURE || S.busy || !S.accepted || !S.preview?.digest) return;
    const plan = toPlan();
    if (JSON.stringify(reqBody(plan)) !== S.previewPlan) { S.preview = null; S.view = "direct"; render(); return; }
    S.busy = "start"; S.err = ""; render();
    try {
      const r = await api("POST", "/api/flows/start", reqBody(plan, { digest: S.preview.digest }), { quiet: true });
      S.busy = ""; clearEditor(); S.cwd = ""; S.view = "home"; saveDraft(); closeQuiet();
      toast(L2("워크플로를 시작했습니다", "Workflow started"));
      if (r?.id) openRun(r.id);
      return;
    } catch (e) {
      S.preview = null; S.accepted = false; S.view = "direct";
      if (staleErr(e)) S.stale = true;
      else S.err = e.status === 409 ? `${L2("확인한 뒤 받는 사람이나 계획이 바뀌었습니다. 다시 확인해 주세요", "Recipients or the plan changed after the check. Review it again")}: ${e.message}`
        : `${L2("시작하지 못했습니다", "Could not start")}: ${e.message || e}`;
    }
    S.busy = ""; render();
  }
  async function doSuggest() {
    const a = agents().find((x) => x.handle === S.ask.agent), request = S.ask.request.trim();
    if (FIXTURE || S.busy || !a || !request) return;
    S.busy = "suggest"; S.err = ""; render();
    try {
      const run = await api("POST", "/api/flows/suggest", { agent: a.handle, identity: String(a.identity ?? ""), request, source: S.ask.source }, { quiet: true });
      delete S.ask.source;
      S.busy = ""; S.ask.request = ""; S.err = ""; S.view = "home"; saveDraft(); closeQuiet();
      toast(L2(`${a.name || a.handle}에게 계획을 요청했습니다. 실행은 하지 않습니다.`, `Asked ${a.name || a.handle} for a plan. Nothing runs.`));
      if (run?.id) openRun(run.id, request);
      return;
    } catch (e) { S.err = `${L2("요청하지 못했습니다", "Could not send the request")}: ${e.message || e}`; }
    S.busy = ""; render();
  }
  // Load a proposal run into the editor; keeps the user's edits of the same revision, asks before replacing others.
  function takeProposal(run, alternative) {
    S.err = ""; S.preview = null; S.accepted = false;
    if (run?.proposal?.approved) { S.pending = { run, why: "approved" }; S.view = "wait"; return; }
    const plan = alternative || planOf(run);
    if (!plan) { S.pending = { run, why: "waiting" }; S.view = "wait"; return; }
    const planner = runSteps(run).find((s) => s.id === "planner");
    const meta = { id: String(run.id), revision: run.revision, request: String(run.proposal?.request || ""), planner: String(planner?.agentName || planner?.agent || run.automatic?.originName || ""), source: run.source, automatic: !!run.automatic };
    S.pending = null; S.view = "direct";
    if (!alternative && S.proposal?.id === meta.id && S.proposal.revision === meta.revision && editorUsed()) { S.stale = false; return; }
    const replacing = S.proposal?.id === meta.id
      ? L2("최신 계획으로 바꾸면 여기서 고친 내용은 사라집니다. 바꿀까요?", "Loading the latest plan discards your edits here. Continue?")
      : L2("작성 중인 초안을 이 제안된 계획으로 바꿀까요? 지금 초안은 사라집니다.", "Replace your current draft with this proposed plan? The draft will be lost.");
    if (editorUsed() && !confirm(replacing)) return false;
    const f = fromPlan(plan);
    S.proposal = meta; S.name = f.name; S.stages = f.stages; S.notes = f.notes; S.stale = false; S.tried = false;
    if (run.cwd) S.cwd = String(run.cwd);
    saveDraft();
  }
  async function reloadProposal() {
    const id = S.view === "wait" ? S.pending?.run?.id : S.proposal?.id;
    if (!id || S.busy) return;
    S.busy = "reload"; S.err = ""; render();
    try { const run = await api("GET", `/api/flows/${enc(id)}`, undefined, { quiet: true }); S.busy = ""; takeProposal(run); }
    catch (e) { S.err = `${L2("불러오지 못했습니다", "Could not load it")}: ${e.message || e}`; }
    S.busy = ""; render();
  }

  // ---------- events ----------
  function onClick(e) {
    const b = e.target.closest("[data-a]");
    if (!b || b.disabled || S.busy || !S.dlg.contains(b)) return;
    const si = +b.dataset.si, ti = +b.dataset.ti;
    switch (b.dataset.a) {
      case "close": S.dlg.close(); return;
      case "advanced": S.dlg.close(); advanced(); return;
      case "go":
        S.view = b.dataset.view; S.err = "";
        S.focus = S.view === "describe" ? (S.ask.agent ? '[data-k="askRequest"]' : '[data-k="askAgent"]') : S.view === "direct" && S.stages.length ? promptSel(0, 0) : "";
        if (S.view === "direct") loadCatalog();
        saveSoon(); render(); loadProfiles(); return;
      case "example": {
        if (editorUsed() && !confirm(L2("지금 초안을 이 예시로 바꿀까요?", "Replace the current draft with this example?"))) return;
        const keep = S.cwd;
        clearEditor(); S.cwd = keep;
        S.stages = EXAMPLES[+b.dataset.i].stages().map((steps) => ({ steps }));
        S.view = "direct"; loadProfiles(); loadCatalog(); changed(promptSel(0, 0)); return;
      }
      case "insert": {
        const k = b.dataset.kind, verify = k === "verify";
        const check = () => ({ steps: [step("approval", L2("앞 단계 결과를 확인했습니다. 계속 진행할까요?", "Continue after reviewing the preceding results?"))] });
        const added = verify ? [{ steps: [{ ...step("agent", L2("앞 단계의 근거와 결론을 검증하고, 문제점과 수정할 부분을 정리해 주세요.", "Check the evidence and conclusions from the previous stage. Report issues and corrections.")), verify: true }] }, check()]
          : [k === "approval" ? check() : { steps: [step(k)] }];
        S.stages.splice(si, 0, ...added);
        changed(promptSel(si, 0)); return;
      }
      case "catalog": loadCatalog(); return;
      case "fresh": case "split": {
        const rows = b.dataset.a === "split" ? duplicates(S.stages[si]) : [S.stages[si].steps[ti]];
        for (const row of rows) {
          const a = agents().find(x => row.to === `a:${x.handle}`);
          row.launch = newWorker(a);
          row.to = "new";
        }
        changed(`[data-k="harness"][data-si="${si}"]`); return;
      }
      case "addPar": S.stages[si].steps.push(step("agent")); changed(promptSel(si, S.stages[si].steps.length - 1)); return;
      case "rmStep": {
        const s = S.stages[si].steps[ti];
        if (s.prompt.trim() && !confirm(L2("이 할 일을 뺄까요?", "Remove this task?"))) return;
        S.stages[si].steps.splice(ti, 1);
        if (!S.stages[si].steps.length) S.stages.splice(si, 1);
        changed(); return;
      }
      case "rmStage":
        if (S.stages[si].steps.some((s) => s.prompt.trim()) && !confirm(L2(`${si + 1}단계 전체를 뺄까요?`, `Remove all of stage ${si + 1}?`))) return;
        S.stages.splice(si, 1); changed(); return;
      case "mvStage": {
        const j = si + +b.dataset.d;
        [S.stages[si], S.stages[j]] = [S.stages[j], S.stages[si]];
        changed(`[data-a="mvStage"][data-si="${j}"][data-d="${b.dataset.d}"]`); return;
      }
      case "detach": S.proposal = null; S.stale = false; changed(); return;
      case "reload": reloadProposal(); return;
      case "clear":
        if (!confirm(L2("초안을 모두 비울까요?", "Clear the whole draft?"))) return;
        clearEditor(); changed(); return;
      case "preview": doPreview(); return;
      case "back": S.view = "direct"; S.preview = null; S.accepted = false; S.err = ""; render(); return;
      case "editAt": S.view = "direct"; S.preview = null; S.accepted = false; S.focus = promptSel(si, ti); render(); return;
      case "start": doStart(); return;
      case "suggest": doSuggest(); return;
      case "openPending": { const id = S.pending?.run?.id; S.dlg.close(); if (id) openRun(id); return; }
    }
  }
  function onInput(e) {
    const t = e.target, k = t.dataset?.k;
    if (!k) return;
    if (t.tagName === "TEXTAREA") grow(t);
    if (k === "prompt") { S.stages[+t.dataset.si].steps[+t.dataset.ti].prompt = t.value; S.preview = null; saveSoon(); refreshLive(); }
    else if (k === "name") { S.name = t.value; saveSoon(); }
    else if (k === "cwd") { S.cwd = t.value; saveSoon(); }
    else if (k === "askRequest") {
      S.ask.request = t.value; saveSoon();
      const btn = S.dlg.querySelector('[data-a="suggest"]');
      if (btn) btn.disabled = FIXTURE || !!S.busy || !t.value.trim() || !agents().some((a) => a.handle === S.ask.agent);
    }
  }
  function onChange(e) {
    const t = e.target, k = t.dataset?.k;
    if (!k) return;
    const si = +t.dataset.si, ti = +t.dataset.ti;
    if (k === "to") {
      const row = S.stages[si].steps[ti];
      if (t.value === "new") row.launch = newWorker(agents().find(a => row.to === `a:${a.handle}`));
      row.to = t.value;
      const a = t.value.startsWith("a:") && agents().find((x) => x.handle === t.value.slice(2));
      if (a && !S.cwd.trim() && a.worktreePath) S.cwd = a.worktreePath;
      changed(promptSel(si, ti));
    } else if (["harness","model","effort"].includes(k)) {
      const launch = S.stages[si].steps[ti].launch;
      launch[k] = t.value;
      if (k === "harness") launch.model = harness(t.value)?.defaultModel || "";
      if (k !== "effort" || !t.value) delete launch.effort;
      changed(`[data-k="${k === "harness" ? "model" : k}"][data-si="${si}"][data-ti="${ti}"]`);
    } else if (k === "kind") { S.stages[si].steps[ti].kind = t.value; changed(promptSel(si, ti)); }
    else if (k === "cwd") {
      // Update in place: a full render here would drop the focus the user is moving to the next field.
      S.cwd = t.value.trim(); S.preview = null; S.accepted = false; saveSoon();
      S.dlg.querySelectorAll('select[data-k="to"]').forEach((s) => (s.innerHTML = recipientOptions(s.value)));
      const hint = S.dlg.querySelector('[data-hint="cwd"]');
      if (hint) hint.textContent = cwdHint();
      refreshLive();
    }
    else if (k === "askAgent") { S.ask.agent = t.value; S.err = ""; S.focus = '[data-k="askRequest"]'; saveSoon(); render(); }
    else if (k === "accept") {
      S.accepted = t.checked;
      const btn = S.dlg.querySelector('[data-a="start"]');
      if (btn) btn.disabled = !(S.accepted && S.preview?.digest && !FIXTURE && !S.busy);
    }
  }
  function mount() {
    const d = document.createElement("dialog");
    d.className = "qf-dlg"; d.id = "quickflow-dlg";
    d.setAttribute("aria-labelledby", "qf-title");
    d.innerHTML = `<div class="qf-head"></div><div class="qf-main" aria-live="polite"></div><div class="qf-foot"></div>`;
    document.body.append(d);
    d.addEventListener("click", onClick);
    d.addEventListener("input", onInput);
    d.addEventListener("change", onChange);
    // Escape leaves the preview for the editor; while a request is in flight it does nothing. The draft is always kept.
    d.addEventListener("cancel", (e) => {
      if (S.busy) { e.preventDefault(); return; }
      if (S.view === "preview") { e.preventDefault(); S.view = "direct"; S.preview = null; S.accepted = false; render(); }
    });
    d.addEventListener("close", () => {
      saveDraft();
      if (!S.quiet && (editorUsed() || S.ask.request.trim())) toast(L2("초안은 저장되어 있습니다", "Your draft is saved"), 2500);
      S.quiet = false;
    });
    S.dlg = d;
    loadDraft();
  }

  return {
    open({ mode, agent, request, proposal, source, alternative } = {}) {
      if (!S.dlg) mount();
      if (S.dlg.open && S.busy) return;
      S.profiles = null;
      S.err = ""; S.preview = null; S.accepted = false;
      if (proposal) { if (takeProposal(proposal, alternative) === false) return; }
      else if (mode === "describe") {
        S.view = "describe";
        if (agent?.handle) S.ask.agent = agent.handle;
        if (typeof request === "string" && S.ask.request.trim() && request !== S.ask.request &&
            !confirm(L2("저장된 계획 요청을 대화 입력창 내용으로 바꿀까요?", "Replace the saved request with this chat draft?"))) return;
        if (typeof request === "string") { S.ask.request = request; S.ask.source = source; }
        S.focus = S.ask.agent ? '[data-k="askRequest"]' : '[data-k="askAgent"]';
      } else if (mode === "direct") {
        S.view = "direct";
        const seed = !!agent || typeof request === "string";
        if (seed && (!editorUsed() || confirm(L2("작성 중인 초안을 새 할 일로 바꿀까요?", "Replace your current draft with a new task?")))) {
          clearEditor();
          if (agent?.worktreePath) S.cwd = agent.worktreePath;
          S.stages = [{ steps: [{ kind: "agent", to: agent?.handle ? `a:${agent.handle}` : "", prompt: typeof request === "string" ? request : "" }] }];
        }
        S.focus = S.stages.length ? promptSel(0, 0) : "";
      } else S.view = "home";
      saveDraft();
      if (!S.dlg.open) S.dlg.showModal();
      if (S.view === "direct") loadCatalog();
      render();
      loadProfiles();
    },
  };
};
