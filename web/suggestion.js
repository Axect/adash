"use strict";
// Automatic workflow suggestion settings (GET/PUT /api/flows/settings, config.toml [workflow.suggestion]).
// Suggestions come only from the AI in the same conversation and always wait for human approval; nothing here
// dispatches work or stores anything in the browser. `window.adashSuggestionSettings(ctx)` → open().
window.adashSuggestionSettings = function adashSuggestionSettings({ api, esc, L2, toast, FIXTURE }) {
  const URL_ = "/api/flows/settings";
  const MODES = ["off", "conservative", "adaptive", "proactive"];
  const STRATEGIES = ["balanced", "speed", "cost", "quality"];
  const MIN_PAR = 1, MAX_PAR = 32;
  const DEFAULTS = Object.freeze({ mode: "adaptive", strategy: "balanced", preferExistingSessions: true, allowNewSessions: true, maxParallel: 4, learnFromHistory: true });
  const KEYS = Object.keys(DEFAULTS);

  const modeText = (m) => ({
    off: [L2("끔", "Off"), L2("자동 제안을 하지 않습니다. 워크플로 직접 계획은 그대로 쓸 수 있습니다.", "No automatic suggestions. Planning workflows by hand still works.")],
    conservative: [L2("보수적", "Conservative"), L2("분명히 도움이 될 때만 짧은 계획을 제안합니다.", "Suggests a short plan only when it clearly helps.")],
    adaptive: [L2("적응형", "Adaptive"), L2("지난 제안에 대한 승인·거절을 참고해 제안 빈도를 맞춥니다.", "Tunes how often it suggests from your past approvals and rejections.")],
    proactive: [L2("적극적", "Proactive"), L2("나눠서 할 수 있는 작업이면 자주 제안합니다.", "Suggests often whenever work can be split up.")],
  }[m] || [m, ""]);
  const strategyText = (s) => ({
    balanced: [L2("균형", "Balanced"), L2("속도·비용·품질을 고르게", "Even trade-off of speed, cost and quality")],
    speed: [L2("속도", "Speed"), L2("병렬을 늘려 빨리 끝내기", "More parallel work, finish sooner")],
    cost: [L2("비용", "Cost"), L2("새 세션을 여는 횟수 줄이기", "Minimize new sessions")],
    quality: [L2("품질", "Quality"), L2("검토 업무에 검토 역할 우선", "Prefer dedicated reviewers for checks")],
  }[s] || [s, ""]);

  const bool = (v, d) => (typeof v === "boolean" ? v : d);
  function norm(s) {
    const n = Number(s?.maxParallel);
    return {
      mode: MODES.includes(s?.mode) ? s.mode : DEFAULTS.mode,
      strategy: STRATEGIES.includes(s?.strategy) ? s.strategy : DEFAULTS.strategy,
      preferExistingSessions: bool(s?.preferExistingSessions, DEFAULTS.preferExistingSessions),
      allowNewSessions: bool(s?.allowNewSessions, DEFAULTS.allowNewSessions),
      maxParallel: Number.isInteger(n) && n >= MIN_PAR && n <= MAX_PAR ? n : DEFAULTS.maxParallel,
      learnFromHistory: bool(s?.learnFromHistory, DEFAULTS.learnFromHistory),
    };
  }
  const same = (a, b) => KEYS.every((k) => a[k] === b[k]);

  // base: last server copy (sent back as `expected`); draft: the form. parRaw keeps what is typed in the number box.
  const S = { dlg: null, body: null, base: null, draft: null, parRaw: "", state: "idle", error: "", conflict: false, seq: 0 };
  const parOk = () => /^\d+$/.test(S.parRaw.trim()) && +S.parRaw >= MIN_PAR && +S.parRaw <= MAX_PAR;
  const dirty = () => !!S.draft && !!S.base && (!same(S.draft, S.base) || String(S.draft.maxParallel) !== S.parRaw.trim());
  const canClose = () => !dirty() || S.conflict || confirm(L2("저장하지 않은 변경이 있습니다. 닫을까요?", "Unsaved changes. Close anyway?"));

  function setup() {
    const d = document.createElement("dialog");
    d.className = "sg-dlg";
    d.setAttribute("aria-labelledby", "sg-title");
    d.setAttribute("aria-describedby", "sg-lede");
    d.innerHTML = `<form class="sg-body" method="dialog" novalidate></form>`;
    document.body.appendChild(d);
    S.dlg = d;
    S.body = d.querySelector(".sg-body");
    d.addEventListener("cancel", (e) => { if (S.state === "saving" || !canClose()) e.preventDefault(); });
    d.addEventListener("close", () => { S.seq++; S.state = "idle"; });
    d.addEventListener("click", (e) => { if (e.target === d && S.state !== "saving" && canClose()) d.close(); });
    S.body.addEventListener("submit", (e) => { e.preventDefault(); save(); });
    S.body.addEventListener("click", onClick);
    S.body.addEventListener("input", onInput);
    S.body.addEventListener("change", onInput);
    S.body.addEventListener("keydown", (e) => {
      if (e.key === "Enter" && (e.ctrlKey || e.metaKey)) { e.preventDefault(); save(); }
    });
  }

  const radio = (name, value, [title, desc], on) => `<label class="sg-opt${on ? " on" : ""}">
      <input type="radio" name="${name}" value="${value}"${on ? " checked" : ""}>
      <span class="sg-opt-t">${esc(title)}</span><span class="sg-opt-d">${esc(desc)}</span></label>`;
  const check = (key, title, desc, extra = "") => `<label class="sg-check">
      <input type="checkbox" name="${key}"${S.draft[key] ? " checked" : ""}${extra}>
      <span><span class="sg-check-t">${esc(title)}</span><span class="sg-check-d">${esc(desc)}</span></span></label>`;

  function render() {
    const d = S.draft, off = d.mode === "off", saving = S.state === "saving";
    const banner = S.conflict
      ? `<div class="sg-alert warn" role="alert"><span>${esc(L2("다른 곳에서 설정이 바뀌었습니다. 덮어쓰지 않았습니다. 최신 설정을 불러온 뒤 다시 바꿔 주세요.", "Settings changed elsewhere and were not overwritten. Reload the latest settings, then make your change again."))}</span>
         <button type="button" data-act="reload" class="primary">${esc(L2("최신 설정 불러오기", "Reload latest"))}</button></div>`
      : S.error ? `<div class="sg-alert err" role="alert">${esc(S.error)}</div>` : "";
    S.body.innerHTML = `
      <header class="sg-head">
        <h3 id="sg-title">${esc(L2("워크플로 자동 제안", "Workflow suggestions"))}</h3>
        <button type="button" class="sg-x" data-act="cancel" aria-label="${esc(L2("닫기", "Close"))}">×</button>
      </header>
      <p id="sg-lede" class="sg-lede">${esc(L2("같은 대화의 AI가 작업을 나눠 할 워크플로를 제안합니다. 제안은 자동으로 실행되지 않고, 언제나 직접 승인해야 시작됩니다.", "The AI in the same conversation can suggest a workflow that splits up the work. Suggestions never run on their own; each one starts only after you approve it."))}</p>
      ${banner}
      <fieldset class="sg-sec" ${saving || S.conflict ? "disabled" : ""}>
        <legend>${esc(L2("제안 빈도", "How often to suggest"))}</legend>
        <div class="sg-opts sg-modes" role="radiogroup" aria-label="${esc(L2("제안 빈도", "How often to suggest"))}">${MODES.map((m) => radio("mode", m, modeText(m), d.mode === m)).join("")}</div>
        <p class="sg-hint" id="sg-off-hint"${off ? "" : " hidden"}>${esc(L2("꺼 두어도 워크플로 메뉴에서 직접 계획하고 실행할 수 있습니다.", "While off, you can still plan and run workflows yourself from the Workflows menu."))}</p>
      </fieldset>
      <fieldset class="sg-sec sg-dep${off ? " sg-dim" : ""}" ${saving || S.conflict ? "disabled" : ""}>
        <legend>${esc(L2("제안할 계획의 기준", "What suggested plans aim for"))}</legend>
        <div class="sg-opts sg-strats" role="radiogroup" aria-label="${esc(L2("우선순위", "Priority"))}">${STRATEGIES.map((s) => radio("strategy", s, strategyText(s), d.strategy === s)).join("")}</div>
        <div class="sg-checks">
          ${check("preferExistingSessions", L2("열려 있는 세션 먼저 쓰기", "Prefer existing sessions"), L2("이미 열린 에이전트에게 맡길 수 있으면 그쪽을 먼저 제안합니다.", "Suggests agents that are already open before new ones."))}
          ${check("allowNewSessions", L2("새 세션 제안 허용", "Allow new sessions"), L2("끄면 열려 있는 세션만 씁니다.", "When off, only open sessions are used."))}
        </div>
        <label class="sg-num" for="sg-par">
          <span><span class="sg-check-t">${esc(L2("동시에 돌릴 최대 에이전트 수", "Maximum parallel agents"))}</span>
          <span class="sg-check-d" id="sg-par-d">${esc(L2(`${MIN_PAR}~${MAX_PAR}. 자동 제안에 적용되며 직접 만든 계획은 제한하지 않습니다.`, `${MIN_PAR} to ${MAX_PAR}. Applies to automatic suggestions, not manual plans.`))}</span></span>
          <input id="sg-par" name="maxParallel" type="number" inputmode="numeric" min="${MIN_PAR}" max="${MAX_PAR}" step="1" value="${esc(S.parRaw)}" aria-describedby="sg-par-d sg-par-e"${parOk() ? "" : ` aria-invalid="true"`}>
        </label>
        <p class="sg-field-err" id="sg-par-e" role="status">${parOk() ? "" : esc(L2(`${MIN_PAR}에서 ${MAX_PAR} 사이의 정수를 넣어 주세요.`, `Enter a whole number from ${MIN_PAR} to ${MAX_PAR}.`))}</p>
      </fieldset>
      <fieldset class="sg-sec${off ? " sg-dim" : ""}" ${saving || S.conflict ? "disabled" : ""}>
        <legend>${esc(L2("기록", "History"))}</legend>
        ${check("learnFromHistory", L2("제안 결과 기억하기", "Learn from past suggestions"), L2("유형별 승인·수정·거절과 실행 결과를 로컬에 기록합니다. 대화와 화면은 이력에 넣지 않습니다. 끄면 새 기록을 남기지 않고 기존 이력도 사용하지 않습니다.", "Records decisions and outcomes locally by task type, without chat or screen content. Turn off to stop recording and ignore past feedback."))}
      </fieldset>
      <footer class="sg-foot">
        <span class="sg-status" role="status" aria-live="polite">${esc(saving ? L2("저장 중…", "Saving…") : dirty() ? L2("저장하지 않은 변경", "Unsaved changes") : "")}</span>
        <button type="button" data-act="defaults" ${saving || S.conflict ? "disabled" : ""}>${esc(L2("기본값", "Defaults"))}</button>
        <button type="button" data-act="cancel" ${saving ? "disabled" : ""}>${esc(L2("취소", "Cancel"))}</button>
        <button type="submit" class="primary" ${saving || S.conflict || !dirty() || !parOk() ? "disabled" : ""}>${esc(L2("저장", "Save"))}</button>
      </footer>`;
  }

  // Updates that must not rebuild the form (typing in the number box keeps focus and caret).
  function refreshChrome() {
    const off = S.draft.mode === "off", ok = parOk();
    S.body.querySelectorAll(".sg-opt").forEach((l) => l.classList.toggle("on", l.querySelector("input").checked));
    S.body.querySelector("#sg-off-hint").hidden = !off;
    S.body.querySelectorAll(".sg-sec:not(:first-of-type)").forEach((f) => f.classList.toggle("sg-dim", off));
    const par = S.body.querySelector("#sg-par");
    if (ok) par.removeAttribute("aria-invalid"); else par.setAttribute("aria-invalid", "true");
    S.body.querySelector("#sg-par-e").textContent = ok ? "" : L2(`${MIN_PAR}에서 ${MAX_PAR} 사이의 정수를 넣어 주세요.`, `Enter a whole number from ${MIN_PAR} to ${MAX_PAR}.`);
    S.body.querySelector("[type=submit]").disabled = S.conflict || !dirty() || !ok;
    S.body.querySelector(".sg-status").textContent = dirty() ? L2("저장하지 않은 변경", "Unsaved changes") : "";
  }

  function onInput(e) {
    const t = e.target;
    if (!t.name || S.state === "saving" || S.conflict) return;
    if (t.type === "radio") S.draft[t.name] = t.value;
    else if (t.type === "checkbox") S.draft[t.name] = t.checked;
    else if (t.name === "maxParallel") { S.parRaw = t.value; if (parOk()) S.draft.maxParallel = +t.value; }
    if (S.error) { S.error = ""; S.body.querySelector(".sg-alert.err")?.remove(); }
    refreshChrome();
  }

  function onClick(e) {
    const b = e.target.closest("[data-act]");
    if (!b) return;
    switch (b.dataset.act) {
      case "cancel": if (canClose()) S.dlg.close(); return;
      case "defaults": S.draft = { ...DEFAULTS }; S.parRaw = String(DEFAULTS.maxParallel); S.error = ""; render(); focusFirst(); return;
      case "reload": load(); return;
    }
  }

  function focusFirst() { (S.body.querySelector("input[name=mode]:checked") || S.body.querySelector("button"))?.focus(); }

  function take(s) {
    S.base = norm(s);
    S.draft = { ...S.base };
    S.parRaw = String(S.base.maxParallel);
    S.conflict = false; S.error = "";
  }

  const errText = (e) => (e?.status === 400 || e?.status === 422
    ? L2(`설정이 올바르지 않습니다: ${e.message}`, `Invalid settings: ${e.message}`)
    : L2(`오류: ${e?.message || "?"}`, `Error: ${e?.message || "?"}`));

  async function load() {
    const seq = ++S.seq;
    S.state = "loading";
    S.body.innerHTML = `<p class="sg-loading" role="status">${esc(L2("불러오는 중…", "Loading…"))}</p>`;
    let s;
    try { s = await api("GET", URL_, undefined, { quiet: true }); }
    catch (e) {
      if (seq !== S.seq) return;
      if (!FIXTURE) {
        S.state = "idle";
        S.body.innerHTML = `<header class="sg-head"><h3 id="sg-title">${esc(L2("워크플로 자동 제안", "Workflow suggestions"))}</h3>
          <button type="button" class="sg-x" data-act="cancel" aria-label="${esc(L2("닫기", "Close"))}">×</button></header>
          <div class="sg-alert err" role="alert">${esc(L2("설정을 불러오지 못했습니다", "Could not load the settings"))}: ${esc(e?.message || "?")}</div>
          <footer class="sg-foot"><span class="sg-status"></span><button type="button" data-act="cancel">${esc(L2("닫기", "Close"))}</button>
          <button type="button" class="primary" data-act="reload">${esc(L2("다시 시도", "Try again"))}</button></footer>`;
        S.base = S.draft = null;
        S.body.querySelector("[data-act=reload]").focus();
        return;
      }
      s = S.base || DEFAULTS; // demo without a fixture route: defaults, kept in memory only
    }
    if (seq !== S.seq) return;
    S.state = "idle";
    take(s);
    render();
    focusFirst();
  }

  async function save() {
    if (S.state !== "idle" || S.conflict || !S.draft || !dirty() || !parOk()) return;
    const expected = { ...S.base }, next = norm({ ...S.draft, maxParallel: +S.parRaw });
    const seq = S.seq;
    S.state = "saving"; S.error = "";
    render();
    try {
      let r;
      try { r = await api("PUT", URL_, { expected, settings: next }, { quiet: true }); }
      catch (e) { if (!FIXTURE || e?.status === 409) throw e; r = next; }
      if (seq !== S.seq) return;
      S.state = "idle";
      take(r || next);
      S.dlg.close();
      toast(L2("자동 제안 설정을 저장했습니다", "Suggestion settings saved"), 3000);
    } catch (e) {
      if (seq !== S.seq) return;
      S.state = "idle";
      if (e?.status === 409) S.conflict = true; else S.error = errText(e);
      render();
      (S.body.querySelector(".sg-alert button") || S.body.querySelector("[type=submit]:not(:disabled)") || S.body.querySelector("[data-act=cancel]"))?.focus();
    }
  }

  return function open() {
    if (!S.dlg) setup();
    if (!S.dlg.open) S.dlg.showModal();
    load();
  };
};
