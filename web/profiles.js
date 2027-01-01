"use strict";
// Reviewer profiles, reviewer groups and per-project defaults (GET/PUT /api/profiles), plus the native review
// request (POST /api/flows/review). Models and efforts come from the launch catalog (GET /api/launch/catalog);
// nothing here names a model. `window.adashProfiles(ctx)` → {settings(), review(opts?)}.
window.adashProfiles = function adashProfiles({ api, esc, L2, toast, FIXTURE, openRun, project }) {
  const ID_RE = /^[a-z0-9][a-z0-9_-]{0,63}$/;
  const POLICIES = ["unanimous", "majority", "quorum", "collect", "human"];
  const MODES = ["accept", "discuss", "free", "propose"];
  // guards against a mistyped reviewer count launching a swarm
  const MAX_REVIEWERS = 512;
  const policyLabel = (p) => ({
    unanimous: L2("만장일치 · 모두 수락해야 통과", "Unanimous · everyone must accept"),
    majority: L2("과반 · 절반 넘게 수락하면 통과", "Majority · more than half accept"),
    quorum: L2("정족수 · 정한 수만큼 수락하면 통과", "Quorum · a set number accept"),
    collect: L2("수집만 · 판정 없이 의견 모으기", "Collect · gather opinions, no verdict"),
    human: L2("사람이 결정 · 의견을 모아 내가 판정", "Human · I decide from the opinions"),
  }[p] || p);
  const modeLabel = (m) => ({
    accept: L2("수락 검토 · 수락/수정 필요 판정", "Accept review · accept or needs changes"),
    discuss: L2("토론 · 판단과 반론, 판정 없음", "Discussion · judgments and counterpoints, no verdict"),
    free: L2("자유 의견", "Free-form feedback"),
    propose: L2("제안 · 대안과 설계 제시", "Proposals · alternatives and designs"),
  }[m] || m);
  const ROLE_HINTS = ["reviewer", "critic", "proposer", "fact-checker", "editor"];
  const clone = (x) => (x == null ? x : JSON.parse(JSON.stringify(x)));
  const num = (v) => (String(v).trim() === "" ? NaN : Number(v));
  const isInt = (v, min, max = Infinity) => Number.isInteger(v) && v >= min && v <= max;
  const uniq = (base, taken) => { let id = base, i = 1; while (taken.has(id)) id = `${base}-${++i}`; return id; };
  const slug = (s) => String(s || "").toLowerCase().replace(/[^a-z0-9_-]+/g, "-").replace(/^[-_]+|-+$/g, "").slice(0, 56) || "item";
  let dlSeq = 0;

  // ---------- data shapes ----------
  const normProfile = (p) => ({ ...p, id: String(p?.id || ""), name: String(p?.name || ""), harness: String(p?.harness || ""), model: String(p?.model || ""), effort: p?.effort || null, role: String(p?.role || ""), instructions: String(p?.instructions || ""), timeoutSecs: Number.isFinite(Number(p?.timeoutSecs)) ? Number(p.timeoutSecs) : 0 });
  const normGroup = (g) => ({ ...g, id: String(g?.id || ""), name: String(g?.name || ""), members: Array.isArray(g?.members) ? g.members.map(String) : [], policy: POLICIES.includes(g?.policy) ? g.policy : "unanimous", quorum: Number(g?.quorum) || 0, maxParallel: Number(g?.maxParallel) || 0, maxRounds: Number(g?.maxRounds) || 1, reuse: !!g?.reuse });
  const normSettings = (s) => ({ ...s, profiles: (s?.profiles || []).map(normProfile), groups: (s?.groups || []).map(normGroup), defaultGroup: String(s?.defaultGroup || ""), projects: { ...(s?.projects || {}) }, revision: Number(s?.revision) || 0 });
  const pName = (p) => p?.name?.trim() || p?.id || "?";
  const pSummary = (p) => [p.harness || "?", p.model || L2("하네스 기본 모델", "harness default model"), p.effort].filter(Boolean).join(" · ");
  const sameProfile = (a, b) => JSON.stringify(normProfile(a)) === JSON.stringify(normProfile(b));

  // ---------- launch catalog (harness → models → efforts) ----------
  let cat = null;
  const catAgents = () => cat?.agents || [];
  const catAgent = (h) => catAgents().find((a) => a.id === h) || null;
  const firstHarness = () => (catAgents().find((a) => a.installed) || catAgents()[0])?.id || "";
  async function loadCatalog(onFresh) {
    if (!cat) cat = await api("GET", "/api/launch/catalog", undefined, { quiet: true }).catch(() => null);
    // the harnesses are asked again meanwhile (a provider just signed in would be missing otherwise)
    if (!FIXTURE) api("GET", "/api/launch/catalog?fresh=1", undefined, { quiet: true }).then((c) => { if (c?.agents) { cat = c; onFresh?.(); } }).catch(() => {});
    return cat;
  }
  const baseModel = (m) => String(m || "").trim().split(":")[0];
  function effortList(a, model) {
    if (!a || a.effortMode === "none") return [];
    const m = baseModel(model);
    return (a.effortsByModel && a.effortsByModel[m]) || (m ? [] : a.efforts) || [];
  }
  // Problems of one profile against the catalog; warnings only (the catalog can lag behind the harness).
  function catalogNotes(p) {
    if (!cat || !p.harness) return [];
    const a = catAgent(p.harness), out = [];
    if (!a) { out.push(L2(`하네스 '${p.harness}'가 목록에 없습니다`, `harness '${p.harness}' is not in the catalog`)); return out; }
    if (!a.installed) out.push(L2(`${a.label || a.id}가 설치돼 있지 않습니다`, `${a.label || a.id} is not installed`));
    if (p.model && (a.models || []).length && !a.models.includes(p.model) && !a.models.includes(baseModel(p.model))) out.push(L2(`모델 '${p.model}'이 ${a.label || a.id} 목록에 없어 실행할 수 없습니다`, `model '${p.model}' is unavailable in the ${a.label || a.id} catalog`));
    if (p.effort) {
      const l = effortList(a, p.model);
      if (a.effortMode === "none") out.push(L2(`${a.label || a.id}는 effort를 받지 않습니다`, `${a.label || a.id} takes no effort`));
      else if (l.length && !l.includes(p.effort)) out.push(L2(`effort '${p.effort}'가 이 모델 목록에 없습니다`, `effort '${p.effort}' is not listed for this model`));
    }
    return out;
  }
  const harnessOpts = (cur) => {
    const list = catAgents().map((a) => `<option value="${esc(a.id)}"${a.id === cur ? " selected" : ""}>${esc(a.label || a.id)}${a.installed ? "" : ` (${esc(L2("설치 안 됨", "not installed"))})`}</option>`);
    if (cur && !catAgent(cur)) list.unshift(`<option value="${esc(cur)}" selected>${esc(cur)} (${esc(L2("목록에 없음", "not in catalog"))})</option>`);
    if (!cur) list.unshift(`<option value="" selected>${esc(L2("(하네스 선택)", "(choose a harness)"))}</option>`);
    return list.join("");
  };
  const modelOpts = (a) => (a?.models || []).map((m) => `<option value="${esc(m)}"${a.labels?.[m] && a.labels[m] !== m ? ` label="${esc(a.labels[m])}"` : ""}></option>`).join("");
  function effortOpts(a, p) {
    const l = effortList(a, p.model), cur = p.effort || "";
    const def = a?.defaultEffort && baseModel(p.model || a.defaultModel) === baseModel(a.defaultModel) ? ` · ${a.defaultEffort}` : "";
    return `<option value="">${esc(L2("(기본)", "(default)"))}${esc(def)}</option>` + l.map((e) => `<option${e === cur ? " selected" : ""}>${esc(e)}</option>`).join("") + (cur && !l.includes(cur) ? `<option selected value="${esc(cur)}">${esc(cur)} ?</option>` : "");
  }
  const modelPlaceholder = (a) => (a?.defaultModel ? `${L2("하네스 기본", "harness default")}: ${a.defaultModel}` : L2("비우면 하네스 기본 모델", "empty = harness default model"));
  // The same harness / model / effort / role / instructions / timeout controls in settings and in a review override.
  function catFields(p, { withName = false, withId = false } = {}) {
    const a = catAgent(p.harness), dl = `pf-models-${++dlSeq}`, rl = `pf-roles-${dlSeq}`;
    const roles = [...new Set([...ROLE_HINTS, ...(S.draft?.profiles || R.s?.profiles || []).map((x) => x.role).filter(Boolean)])];
    const harness = catAgents().length
      ? `<select data-f="harness">${harnessOpts(p.harness)}</select>`
      : `<input type="text" data-f="harness" value="${esc(p.harness)}" placeholder="${esc(L2("하네스 id", "harness id"))}" autocomplete="off">`;
    return `${withName ? `<label class="pf-f"><span>${esc(L2("이름", "Name"))}</span><input type="text" data-f="name" value="${esc(p.name)}" placeholder="${esc(p.id)}" autocomplete="off"></label>` : ""}
      ${withId ? `<label class="pf-f"><span>ID</span><input type="text" data-f="id" value="${esc(p.id)}" autocomplete="off" spellcheck="false" inputmode="latin"></label>` : ""}
      <div class="pf-cat">
        <label class="pf-f"><span>${esc(L2("하네스", "Harness"))}</span>${harness}</label>
        <label class="pf-f"><span>${esc(L2("모델", "Model"))}</span><input type="text" data-f="model" list="${dl}" value="${esc(p.model)}" placeholder="${esc(modelPlaceholder(a))}" autocomplete="off" spellcheck="false"><datalist id="${dl}" data-models>${modelOpts(a)}</datalist></label>
        <label class="pf-f" data-effort-row${a?.effortMode === "none" ? " hidden" : ""}><span>Effort</span><select data-f="effort">${effortOpts(a, p)}</select></label>
      </div>
      <div class="pf-cathint small" data-cathint>${catalogNotes(p).map((n) => `<div>⚠ ${esc(n)}</div>`).join("")}</div>
      <label class="pf-f"><span>${esc(L2("역할", "Role"))}</span><input type="text" data-f="role" list="${rl}" value="${esc(p.role)}" autocomplete="off"><datalist id="${rl}">${roles.map((r) => `<option value="${esc(r)}"></option>`).join("")}</datalist></label>
      <label class="pf-f pf-top"><span>${esc(L2("지시문", "Instructions"))}</span><textarea data-f="instructions" rows="4" placeholder="${esc(L2("이 검토자에게 늘 주는 지시 (선택)", "Standing instructions for this reviewer (optional)"))}">${esc(p.instructions)}</textarea></label>
      <label class="pf-f"><span>${esc(L2("시간 제한", "Timeout"))}</span><span class="pf-unit"><input type="number" data-f="timeoutSecs" min="0" step="60" value="${esc(Number.isFinite(p.timeoutSecs) ? p.timeoutSecs : "")}"><span class="muted small">${esc(L2("초 · 0 = 제한 없음", "s · 0 = none"))}</span></span></label>`;
  }
  // Re-fill the model list and effort choices of one editor after its harness/model changed or the catalog came back.
  function syncCat(ed, p) {
    if (!ed) return;
    const a = catAgent(p.harness);
    const dl = ed.querySelector("datalist[data-models]"); if (dl) dl.innerHTML = modelOpts(a);
    const mi = ed.querySelector('[data-f="model"]'); if (mi) { mi.placeholder = modelPlaceholder(a); if (mi.value !== p.model) mi.value = p.model; }
    const hs = ed.querySelector('select[data-f="harness"]'); if (hs && cat) hs.innerHTML = harnessOpts(p.harness);
    const er = ed.querySelector("[data-effort-row]"), es = ed.querySelector('[data-f="effort"]');
    if (er) er.hidden = a?.effortMode === "none";
    if (es) es.innerHTML = effortOpts(a, p);
    const h = ed.querySelector("[data-cathint]"); if (h) h.innerHTML = catalogNotes(p).map((n) => `<div>⚠ ${esc(n)}</div>`).join("");
  }
  // Apply one catalog-control field to `p`; true when the catalog controls need a refresh.
  function applyField(p, f, el, ed) {
    const v = el.value;
    if (f === "timeoutSecs") { p.timeoutSecs = num(v); return false; }
    if (f === "effort") { p.effort = v || null; syncCat(ed, p); return false; }
    if (f === "harness") {
      p.harness = v.trim();
      const a = catAgent(p.harness);
      if (a && p.model && (a.models || []).length && !a.models.includes(p.model) && !a.models.includes(baseModel(p.model))) p.model = "";
      if (p.effort && !effortList(a, p.model).includes(p.effort)) p.effort = null;
      syncCat(ed, p); return true;
    }
    if (f === "model") { p.model = v.trim(); if (!p.model) p.effort = null; syncCat(ed, p); return true; }
    if (f === "id") { p.id = v.trim(); return false; }
    p[f] = v;
    return false;
  }
  // Errors that block saving / sending one profile (ids are checked by the caller).
  function profileErrors(p) {
    const e = [];
    if (!p.harness) e.push(["harness", L2("하네스를 고르세요", "choose a harness")]);
    if (p.effort && !p.model) e.push(["effort", L2("effort는 모델을 정했을 때만 쓸 수 있습니다", "effort needs a model")]);
    if (!isInt(p.timeoutSecs, 0)) e.push(["timeoutSecs", L2("시간 제한은 0 이상의 정수(초)", "timeout must be a whole number of seconds ≥ 0")]);
    return e;
  }

  // ---------- dialogs ----------
  function makeDialog(cls) {
    const d = document.createElement("dialog");
    d.className = `pf-dlg ${cls}`;
    d.innerHTML = `<div class="pf-body"></div>`;
    document.body.appendChild(d);
    return d;
  }
  const canClose = (dirty) => !dirty || confirm(L2("저장하지 않은 변경이 있습니다. 닫을까요?", "Unsaved changes. Close anyway?"));

  // ================= settings =================
  const S = { dlg: null, body: null, base: null, draft: null, tab: "profiles", sel: { profiles: 0, groups: 0 }, projRows: [], conflict: null, error: "", saving: false, refs: null, onSaved: [] };
  const projObj = () => Object.fromEntries(S.projRows.filter(([n]) => n.trim()).map(([n, g]) => [n.trim(), g]));
  function reviewPolicy(settings) {
    const deny = (settings.reviewDeny || []).map(s => s.trim()).filter(Boolean);
    const group = settings.groups.find(g => g.id === settings.defaultGroup);
    return `<div class="pf-policy small">
      <span>${esc(L2("기본 그룹", "Default group"))}: <b data-no-i18n>${esc(group?.name || group?.id || L2("없음", "None"))}</b></span>
      <span>${esc(L2("검토 차단", "Review exclusions"))}: <b data-no-i18n>${esc(deny.join(", ") || L2("없음", "None"))}</b></span>
      <span class="muted">${esc(deny.length
        ? L2("기본 그룹과 별개로 config.toml의 review.deny를 적용합니다. 프로필 ID, 이름, 모델명에 해당 문자열이 포함되면 검토에서 제외합니다.", "Independent of the default group. config.toml review.deny matches substrings in profile IDs, names and models.")
        : L2("기본 그룹에 없는 검토자도 선택할 수 있습니다.", "You can also select reviewers outside the default group."))}</span></div>`;
  }
  const comparable = (d) => JSON.stringify({ p: d.profiles, g: d.groups, dg: d.defaultGroup, pj: d.projects });
  const sDirty = () => !!S.draft && comparable({ ...S.draft, projects: projObj() }) !== comparable(S.base);

  function setupSettingsDialog() {
    S.dlg = makeDialog("pf-settings");
    S.body = S.dlg.querySelector(".pf-body");
    S.dlg.addEventListener("cancel", (e) => { if (!canClose(sDirty())) e.preventDefault(); });
    S.body.addEventListener("click", onSClick);
    S.body.addEventListener("input", onSInput);
    S.body.addEventListener("change", onSInput);
    S.body.addEventListener("focusin", onSFocus);
  }
  function takeSettings(s) {
    S.base = normSettings(s);
    S.draft = clone(S.base);
    S.projRows = Object.entries(S.draft.projects);
    S.sel.profiles = Math.min(S.sel.profiles, Math.max(0, S.draft.profiles.length - 1));
    S.sel.groups = Math.min(S.sel.groups, Math.max(0, S.draft.groups.length - 1));
    S.conflict = null; S.error = "";
  }
  async function settings(opts = {}) {
    if (!S.dlg) setupSettingsDialog();
    if (opts.tab) S.tab = opts.tab;
    S.body.innerHTML = `<p class="muted">${esc(L2("불러오는 중…", "Loading…"))}</p>`;
    if (!S.dlg.open) S.dlg.showModal();
    let s;
    try { [s] = await Promise.all([api("GET", "/api/profiles", undefined, { quiet: true }), loadCatalog(() => { if (S.dlg.open) S.body.querySelectorAll("[data-kind=profile]").forEach((ed) => syncCat(ed, S.draft.profiles[+ed.dataset.idx])); })]); }
    catch (e) {
      S.body.innerHTML = `<div class="pf-head"><h3>${esc(L2("검토자 프로필", "Reviewer profiles"))}</h3><span class="spacer"></span>${closeBtn()}</div>
        <p class="pf-err">${esc(L2("설정을 불러오지 못했습니다", "Could not load the settings"))}: ${esc(e.message)}</p><div class="pf-foot"><span class="spacer"></span><button type="button" data-act="retry">${esc(L2("다시 시도", "Retry"))}</button></div>`;
      return;
    }
    takeSettings(s);
    renderS();
  }
  const closeBtn = () => `<button type="button" class="pf-x" data-act="close" aria-label="${esc(L2("닫기", "Close"))}" title="${esc(L2("닫기", "Close"))}">✕</button>`;

  function renderS() {
    const d = S.draft;
    const tabs = [["profiles", L2("프로필", "Profiles"), d.profiles.length], ["groups", L2("그룹", "Groups"), d.groups.length], ["projects", L2("프로젝트 기본값", "Project defaults"), S.projRows.length]];
    S.body.innerHTML = `<div class="pf-head"><h3>${esc(L2("검토자 프로필 · 그룹", "Reviewer profiles · groups"))}</h3>${FIXTURE ? `<span class="pf-badge">${esc(L2("데모", "demo"))}</span>` : ""}<span class="spacer"></span>${closeBtn()}</div>
      ${S.conflict ? `<div class="pf-banner" role="alert"><b>${esc(L2("다른 곳에서 설정이 바뀌었습니다", "The settings changed elsewhere"))}</b> <span class="small">(${esc(L2("리비전", "revision"))} ${esc(S.draft.revision)} → ${esc(S.conflict.revision)})</span>
        <div class="row"><button type="button" data-act="reload-latest">${esc(L2("최신 설정 불러오기 (내 변경 버림)", "Load latest (drop my changes)"))}</button><button type="button" class="danger" data-act="overwrite">${esc(L2("내 변경으로 덮어쓰기", "Overwrite with mine"))}</button></div></div>` : ""}
      ${S.error ? `<div class="pf-err" role="alert">${esc(S.error)}</div>` : ""}
      <div class="pf-tabs" role="tablist">${tabs.map(([k, t, n]) => `<button type="button" role="tab" aria-selected="${S.tab === k}" class="${S.tab === k ? "on" : ""}" data-tab="${k}">${esc(t)} <span class="muted">${n}</span></button>`).join("")}</div>
      ${reviewPolicy(d)}
      <div class="pf-main">${S.tab === "profiles" ? profilesTab() : S.tab === "groups" ? groupsTab() : projectsTab()}</div>
      <div class="pf-issues" data-issues></div>
      <div class="pf-foot"><span class="muted small" data-dirty></span><span class="spacer"></span><button type="button" data-act="revert">${esc(L2("되돌리기", "Revert"))}</button><button type="button" class="primary" data-act="save">${esc(S.saving ? L2("저장 중…", "Saving…") : L2("저장", "Save"))}</button></div>`;
    validateS();
  }
  function listPane(items, sel, addAct, addLabel) {
    return `<div class="pf-list" role="listbox">${items.map((it, i) => `<button type="button" role="option" aria-selected="${i === sel}" class="pf-li${i === sel ? " on" : ""}" data-pick="${i}"><span class="pf-li-t" data-li-title>${esc(it.title)}</span><span class="pf-li-s muted small" data-li-sub>${esc(it.sub)}</span></button>`).join("")}<button type="button" class="pf-add" data-act="${addAct}">+ ${esc(addLabel)}</button></div>`;
  }
  const usedBy = (pid) => S.draft.groups.filter((g) => g.members.includes(pid));
  function profilesTab() {
    const ps = S.draft.profiles;
    if (!ps.length) return `<div class="pf-empty"><p>${esc(L2("아직 검토자 프로필이 없습니다. 프로필은 하네스·모델·effort·역할·지시문을 묶어 검토자 한 명을 정의합니다.", "No reviewer profiles yet. A profile defines one reviewer: harness, model, effort, role and instructions."))}</p>
      ${catAgents().some((a) => a.installed) ? "" : `<p class="muted small">${esc(L2("설치된 하네스를 찾지 못했습니다. 하네스 id를 직접 적을 수 있습니다.", "No installed harness found; you can type a harness id."))}</p>`}
      <button type="button" class="primary" data-act="p-new">+ ${esc(L2("새 프로필", "New profile"))}</button></div>`;
    const i = S.sel.profiles, p = ps[i], used = usedBy(p.id);
    return `<div class="pf-split">${listPane(ps.map((x) => ({ title: pName(x), sub: pSummary(x) })), i, "p-new", L2("새 프로필", "New profile"))}
      <div class="pf-ed" data-kind="profile" data-idx="${i}">
        <div class="pf-edhead"><b data-ed-title>${esc(pName(p))}</b><span class="spacer"></span><button type="button" data-act="p-clone">${esc(L2("복제", "Clone"))}</button><button type="button" class="danger" data-act="p-del">${esc(L2("삭제", "Delete"))}</button></div>
        ${catFields(p, { withName: true, withId: true })}
        <p class="muted small">${used.length ? esc(L2(`쓰는 그룹: ${used.map((g) => g.name || g.id).join(", ")}`, `Used by: ${used.map((g) => g.name || g.id).join(", ")}`)) : esc(L2("아직 어느 그룹에도 없습니다", "Not in any group yet"))}</p>
      </div></div>`;
  }
  const gSummary = (g) => `${L2(`검토자 ${g.members.length}명`, `${g.members.length} reviewers`)} · ${g.policy}${S.draft.defaultGroup === g.id ? ` · ${L2("기본", "default")}` : ""}`;
  function memberRows(members, profiles, prefix) {
    const opts = (cur) => (profiles.some((p) => p.id === cur) ? "" : `<option value="${esc(cur)}" selected>${esc(cur)} (${esc(L2("없는 프로필", "missing profile"))})</option>`) + profiles.map((p) => `<option value="${esc(p.id)}"${p.id === cur ? " selected" : ""}>${esc(pName(p))} · ${esc(pSummary(p))}</option>`).join("");
    return members.map((m, k) => `<div class="pf-mrow" data-m="${k}"><span class="pf-num">${k + 1}</span><select data-${prefix}="${k}">${opts(m)}</select><span class="pf-mbtn"><button type="button" data-act="${prefix}-up" data-k="${k}" ${k ? "" : "disabled"} aria-label="${esc(L2("위로", "Move up"))}">↑</button><button type="button" data-act="${prefix}-rm" data-k="${k}" aria-label="${esc(L2("빼기", "Remove"))}">✕</button></span></div>`).join("");
  }
  function groupsTab() {
    const gs = S.draft.groups, ps = S.draft.profiles;
    if (!gs.length) return `<div class="pf-empty"><p>${esc(L2("아직 검토 그룹이 없습니다. 그룹은 검토자 목록과 판정 규칙, 병렬 수, 라운드 수, 세션 정책을 정합니다.", "No review groups yet. A group sets its reviewers, verdict rule, parallelism, rounds and session policy."))}</p>
      ${ps.length ? "" : `<p class="muted small">${esc(L2("먼저 프로필을 하나 이상 만드세요.", "Create at least one profile first."))}</p>`}
      <button type="button" class="primary" data-act="g-new">+ ${esc(L2("새 그룹", "New group"))}</button></div>`;
    const i = S.sel.groups, g = gs[i];
    const projs = Object.entries(projObj()).filter(([, gid]) => gid === g.id).map(([n]) => n);
    return `<div class="pf-split">${listPane(gs.map((x) => ({ title: x.name || x.id, sub: gSummary(x) })), i, "g-new", L2("새 그룹", "New group"))}
      <div class="pf-ed" data-kind="group" data-idx="${i}">
        <div class="pf-edhead"><b data-ed-title>${esc(g.name || g.id)}</b><span class="spacer"></span><button type="button" data-act="g-clone">${esc(L2("복제", "Clone"))}</button><button type="button" class="danger" data-act="g-del">${esc(L2("삭제", "Delete"))}</button></div>
        <label class="pf-f"><span>${esc(L2("이름", "Name"))}</span><input type="text" data-g="name" value="${esc(g.name)}" placeholder="${esc(g.id)}" autocomplete="off"></label>
        <label class="pf-f"><span>ID</span><input type="text" data-g="id" value="${esc(g.id)}" autocomplete="off" spellcheck="false"></label>
        <div class="pf-sec"><div class="pf-sechead"><b>${esc(L2("검토자", "Reviewers"))}</b><label class="pf-count">${esc(L2("인원", "Count"))} <input type="number" min="1" max="${Math.min(MAX_REVIEWERS, Math.max(1, ps.length))}" data-g="count" value="${g.members.length}"></label></div>
          ${g.members.length ? memberRows(g.members, ps, "gm") : `<p class="muted small">${esc(L2("검토자가 없습니다", "No reviewers"))}</p>`}
          ${!ps.length ? `<p class="muted small">${esc(L2("프로필 탭에서 프로필을 먼저 만드세요", "Create a profile in the Profiles tab first"))}</p>` : ps.some((p) => !g.members.includes(p.id)) ? `<button type="button" class="pf-add" data-act="gm-add">+ ${esc(L2("검토자 추가", "Add reviewer"))}</button>` : `<p class="muted small">${esc(L2("모든 프로필이 들어 있습니다. 더 늘리려면 프로필을 복제하세요.", "Every profile is in. Clone a profile to add more."))}</p>`}</div>
        <label class="pf-f"><span>${esc(L2("판정", "Verdict"))}</span><select data-g="policy">${POLICIES.map((p) => `<option value="${p}"${p === g.policy ? " selected" : ""}>${esc(policyLabel(p))}</option>`).join("")}</select></label>
        <label class="pf-f" data-quorum-row${g.policy === "quorum" ? "" : " hidden"}><span>${esc(L2("정족수", "Quorum"))}</span><input type="number" min="1" max="${Math.max(1, g.members.length)}" data-g="quorum" value="${esc(g.quorum || "")}"></label>
        <div class="pf-two">
          <label class="pf-f"><span>${esc(L2("최대 병렬", "Max parallel"))}</span><span class="pf-unit"><input type="number" min="0" data-g="maxParallel" value="${esc(g.maxParallel)}"><span class="muted small">${esc(L2("0 = 자동", "0 = auto"))}</span></span></label>
          <label class="pf-f"><span>${esc(L2("최대 라운드", "Max rounds"))}</span><input type="number" min="1" data-g="maxRounds" value="${esc(g.maxRounds)}"></label>
        </div>
        <label class="pf-f"><span>${esc(L2("세션 정책", "Sessions"))}</span><select data-g="reuse"><option value="0"${g.reuse ? "" : " selected"}>${esc(L2("매번 새 검토 세션", "Fresh reviewer sessions each run"))}</option><option value="1"${g.reuse ? " selected" : ""}>${esc(L2("이전 검토 세션 재사용 (라운드 사이 맥락 유지)", "Reuse earlier reviewer sessions (keeps context)"))}</option></select></label>
        <label class="pf-check"><input type="checkbox" data-g="default"${S.draft.defaultGroup === g.id ? " checked" : ""}> ${esc(L2("기본 그룹 (프로젝트 기본값이 없을 때)", "Default group (when a project has none)"))}</label>
        ${projs.length ? `<p class="muted small">${esc(L2(`기본값으로 쓰는 프로젝트: ${projs.join(", ")}`, `Default for projects: ${projs.join(", ")}`))}</p>` : ""}
      </div></div>`;
  }
  function projectsTab() {
    const gs = S.draft.groups, cur = project?.() || "";
    const gopts = (sel, none) => `${none ? `<option value=""${sel ? "" : " selected"}>${esc(none)}</option>` : ""}` + gs.map((g) => `<option value="${esc(g.id)}"${g.id === sel ? " selected" : ""}>${esc(g.name || g.id)}</option>`).join("") + (sel && !gs.some((g) => g.id === sel) ? `<option value="${esc(sel)}" selected>${esc(sel)} (${esc(L2("없는 그룹", "missing group"))})</option>` : "");
    if (!gs.length) return `<div class="pf-empty"><p>${esc(L2("그룹이 없어 프로젝트 기본값을 정할 수 없습니다. 그룹 탭에서 먼저 만드세요.", "No groups yet, so there is nothing to assign. Create one in the Groups tab."))}</p><button type="button" data-tab="groups">${esc(L2("그룹 탭으로", "Go to Groups"))}</button></div>`;
    return `<label class="pf-f"><span>${esc(L2("기본 그룹", "Default group"))}</span><select data-pj="default">${gopts(S.draft.defaultGroup, L2("(없음)", "(none)"))}</select></label>
      <p class="muted small">${esc(L2("검토 요청 때 프로젝트에 맞는 그룹이 먼저 골라집니다. 정하지 않은 프로젝트는 기본 그룹을 씁니다.", "A review request starts with the project's group; projects not listed use the default group."))}</p>
      <div class="pf-sec">${S.projRows.length ? S.projRows.map(([n, g], k) => `<div class="pf-prow"><input type="text" data-pj="name" data-k="${k}" value="${esc(n)}" placeholder="${esc(L2("프로젝트 이름", "Project name"))}" autocomplete="off"><select data-pj="group" data-k="${k}">${gopts(g)}</select><button type="button" data-act="pj-rm" data-k="${k}" aria-label="${esc(L2("빼기", "Remove"))}">✕</button></div>`).join("") : `<p class="muted small">${esc(L2("프로젝트별 기본값이 없습니다.", "No per-project defaults."))}</p>`}
        <div class="row"><button type="button" class="pf-add" data-act="pj-add">+ ${esc(L2("프로젝트 추가", "Add project"))}</button>${cur && !S.projRows.some(([n]) => n.trim() === cur) ? `<button type="button" class="pf-add" data-act="pj-cur">+ ${esc(L2(`현재 프로젝트 (${cur})`, `Current project (${cur})`))}</button>` : ""}</div></div>`;
  }

  // ---------- settings validation ----------
  function validateSettings() {
    const d = S.draft, out = [];
    const err = (tab, idx, field, msg, sev = "error") => out.push({ tab, idx, field, msg, sev });
    const pids = new Map();
    d.profiles.forEach((p, i) => {
      const who = pName(p);
      if (!ID_RE.test(p.id)) err("profiles", i, "id", L2(`${who}: ID는 소문자·숫자·-·_ (64자까지, 소문자나 숫자로 시작)`, `${who}: ID must be lowercase letters, digits, - or _ (≤64, starting with a letter or digit)`));
      else if (pids.has(p.id)) err("profiles", i, "id", L2(`ID '${p.id}'가 겹칩니다`, `duplicate ID '${p.id}'`));
      pids.set(p.id, i);
      for (const [f, m] of profileErrors(p)) err("profiles", i, f, `${who}: ${m}`);
      for (const m of catalogNotes(p)) err("profiles", i, "model", `${who}: ${m}`, "warn");
    });
    const gids = new Set();
    d.groups.forEach((g, i) => {
      const who = g.name || g.id || "?";
      if (!ID_RE.test(g.id)) err("groups", i, "id", L2(`${who}: 그룹 ID는 소문자·숫자·-·_ (64자까지)`, `${who}: group ID must be lowercase letters, digits, - or _ (≤64)`));
      else if (gids.has(g.id)) err("groups", i, "id", L2(`그룹 ID '${g.id}'가 겹칩니다`, `duplicate group ID '${g.id}'`));
      gids.add(g.id);
      if (!g.members.length) err("groups", i, "count", L2(`${who}: 검토자가 한 명 이상 필요합니다`, `${who}: needs at least one reviewer`));
      if (g.members.length > MAX_REVIEWERS) err("groups", i, "count", L2(`${who}: 검토자는 ${MAX_REVIEWERS}명까지`, `${who}: at most ${MAX_REVIEWERS} reviewers`));
      const seen = new Set();
      for (const m of g.members) {
        if (!pids.has(m)) err("groups", i, "members", L2(`${who}: 없는 프로필 '${m}'`, `${who}: unknown profile '${m}'`));
        if (seen.has(m)) err("groups", i, "members", L2(`${who}: '${m}'가 두 번 들어 있습니다`, `${who}: '${m}' is listed twice`));
        seen.add(m);
      }
      if (g.policy === "quorum" && !isInt(g.quorum, 1, Math.max(1, g.members.length))) err("groups", i, "quorum", L2(`${who}: 정족수는 1~${g.members.length}`, `${who}: quorum must be 1 to ${g.members.length}`));
      if (!isInt(g.maxParallel, 0, 128)) err("groups", i, "maxParallel", L2(`${who}: 최대 병렬은 0~128 사이의 정수`, `${who}: max parallel must be between 0 and 128`));
      else if (g.maxParallel > g.members.length && g.members.length) err("groups", i, "maxParallel", L2(`${who}: 최대 병렬(${g.maxParallel})이 검토자 수보다 큽니다`, `${who}: max parallel (${g.maxParallel}) exceeds the reviewer count`), "warn");
      if (!isInt(g.maxRounds, 1)) err("groups", i, "maxRounds", L2(`${who}: 최대 라운드는 1 이상의 정수`, `${who}: max rounds must be a whole number ≥ 1`));
    });
    if (d.defaultGroup && !gids.has(d.defaultGroup)) err("projects", -1, "default", L2(`기본 그룹 '${d.defaultGroup}'이 없습니다`, `default group '${d.defaultGroup}' does not exist`));
    if (!d.defaultGroup && d.groups.length) err("projects", -1, "default", L2("기본 그룹이 없어 프로젝트 기본값이 없는 검토는 검토자를 직접 골라야 합니다", "No default group: reviews for unlisted projects need reviewers picked by hand"), "warn");
    const names = new Set();
    S.projRows.forEach(([n, g], k) => {
      const nm = n.trim();
      if (!nm) err("projects", k, "name", L2("프로젝트 이름이 비어 있습니다", "empty project name"));
      else if (names.has(nm)) err("projects", k, "name", L2(`프로젝트 '${nm}'가 두 번 있습니다`, `project '${nm}' is listed twice`));
      names.add(nm);
      if (!gids.has(g)) err("projects", k, "group", L2(`${nm || "?"}: 없는 그룹 '${g}'`, `${nm || "?"}: unknown group '${g}'`));
    });
    return out;
  }
  function validateS() {
    if (!S.draft || !S.body.querySelector("[data-issues]")) return [];
    S.draft.projects = projObj();
    const issues = validateSettings(), errors = issues.filter((x) => x.sev === "error");
    const box = S.body.querySelector("[data-issues]");
    const shown = issues.slice(0, 6);
    box.innerHTML = shown.map((x) => `<button type="button" class="pf-issue ${x.sev}" data-go="${x.tab}:${x.idx}">${x.sev === "error" ? "✕" : "⚠"} ${esc(x.msg)}</button>`).join("") + (issues.length > shown.length ? `<span class="muted small">${esc(L2(`외 ${issues.length - shown.length}개`, `+${issues.length - shown.length} more`))}</span>` : "");
    S.body.querySelectorAll("[aria-invalid]").forEach((el) => el.removeAttribute("aria-invalid"));
    const ed = S.body.querySelector(".pf-ed");
    const kind = S.tab === "profiles" ? "profiles" : S.tab === "groups" ? "groups" : null;
    for (const x of errors) {
      if (x.tab === "projects" && S.tab === "projects") S.body.querySelector(x.idx < 0 ? '[data-pj="default"]' : `[data-pj="${x.field}"][data-k="${x.idx}"]`)?.setAttribute("aria-invalid", "true");
      if (ed && x.tab === kind && x.idx === +ed.dataset.idx) ed.querySelector(`[data-f="${x.field}"],[data-g="${x.field}"]`)?.setAttribute("aria-invalid", "true");
    }
    S.body.querySelectorAll(".pf-li").forEach((b) => b.classList.toggle("bad", errors.some((x) => x.tab === kind && x.idx === +b.dataset.pick)));
    const save = S.body.querySelector('[data-act="save"]');
    const dirty = sDirty();
    if (save) save.disabled = S.saving || !!errors.length || !dirty || !!S.conflict;
    const dl = S.body.querySelector("[data-dirty]");
    if (dl) dl.textContent = errors.length ? L2(`고칠 것 ${errors.length}개`, `${errors.length} to fix`) : dirty ? L2("저장하지 않은 변경", "Unsaved changes") : L2("저장됨", "Saved");
    return errors;
  }

  // ---------- settings events ----------
  const curP = () => S.draft.profiles[S.sel.profiles];
  const curG = () => S.draft.groups[S.sel.groups];
  function onSFocus(e) {
    // renaming an ID carries the references that pointed at it when editing began
    const el = e.target;
    if (el.matches('[data-kind=profile] [data-f="id"]')) {
      const id = curP().id;
      S.refs = { kind: "p", at: S.draft.groups.flatMap((g, gi) => g.members.map((m, mi) => (m === id ? [gi, mi] : null)).filter(Boolean)) };
    } else if (el.matches('[data-g="id"]')) {
      const id = curG().id;
      S.refs = { kind: "g", rows: S.projRows.map(([, g], k) => (g === id ? k : -1)).filter((k) => k >= 0), def: S.draft.defaultGroup === id };
    }
  }
  function onSInput(e) {
    const el = e.target;
    if (el.dataset.f) {
      const ed = el.closest("[data-kind=profile]"); if (!ed) return;
      const p = S.draft.profiles[+ed.dataset.idx];
      if (el.dataset.f === "harness" && e.type === "input" && el.tagName === "SELECT") return;
      applyField(p, el.dataset.f, el, ed);
      if (el.dataset.f === "id" && S.refs?.kind === "p") for (const [gi, mi] of S.refs.at) S.draft.groups[gi].members[mi] = p.id;
      const li = S.body.querySelector(`.pf-li[data-pick="${ed.dataset.idx}"]`);
      if (li) { li.querySelector("[data-li-title]").textContent = pName(p); li.querySelector("[data-li-sub]").textContent = pSummary(p); }
      const t = ed.querySelector("[data-ed-title]"); if (t) t.textContent = pName(p);
    } else if (el.dataset.g) {
      const g = curG(), f = el.dataset.g;
      if (e.type === "input" && el.tagName === "SELECT") return;
      if (f === "name") g.name = el.value;
      else if (f === "id") {
        g.id = el.value.trim();
        if (S.refs?.kind === "g") { for (const k of S.refs.rows) S.projRows[k][1] = g.id; if (S.refs.def) S.draft.defaultGroup = g.id; }
      } else if (f === "policy") { g.policy = el.value; const q = S.body.querySelector("[data-quorum-row]"); if (q) q.hidden = g.policy !== "quorum"; if (g.policy === "quorum" && !g.quorum) { g.quorum = Math.max(1, Math.ceil(g.members.length / 2)); S.body.querySelector('[data-g="quorum"]').value = g.quorum; } }
      else if (f === "quorum" || f === "maxParallel" || f === "maxRounds") g[f] = num(el.value);
      else if (f === "reuse") g.reuse = el.value === "1";
      else if (f === "default") S.draft.defaultGroup = el.checked ? g.id : S.draft.defaultGroup === g.id ? "" : S.draft.defaultGroup;
      else if (f === "count") { if (e.type !== "change") return; setCount(g.members, num(el.value), S.draft.profiles); renderS(); return; }
      const li = S.body.querySelector(`.pf-li[data-pick="${S.sel.groups}"]`);
      if (li) { li.querySelector("[data-li-title]").textContent = g.name || g.id; li.querySelector("[data-li-sub]").textContent = gSummary(g); }
    } else if (el.dataset.gm != null) {
      if (e.type !== "change") return;
      curG().members[+el.dataset.gm] = el.value;
    } else if (el.dataset.pj) {
      if (e.type === "input" && el.tagName === "SELECT") return;
      if (el.dataset.pj === "default") S.draft.defaultGroup = el.value;
      else if (el.dataset.pj === "name") S.projRows[+el.dataset.k][0] = el.value;
      else if (el.dataset.pj === "group") S.projRows[+el.dataset.k][1] = el.value;
    } else return;
    validateS();
  }
  // Grow (next profiles not yet in the list) or shrink a member list to `n`.
  function setCount(members, n, profiles) {
    if (!isInt(n, 1, MAX_REVIEWERS)) return;
    while (members.length > n) members.pop();
    for (const p of profiles) { if (members.length >= n) break; if (!members.includes(p.id)) members.push(p.id); }
  }
  async function saveS(force) {
    const errors = validateS();
    if (errors.length || S.saving) return;
    S.saving = true; S.error = ""; renderS();
    const body = { ...S.draft, projects: projObj(), revision: force ? S.conflict.revision : S.draft.revision };
    try {
      const r = await api("PUT", "/api/profiles", body, { quiet: true });
      S.saving = false;
      takeSettings(r);
      renderS();
      toast(L2("검토자 설정을 저장했습니다", "Reviewer settings saved"), 2500);
      for (const f of S.onSaved) f(S.base);
    } catch (e) {
      S.saving = false;
      if (e.status === 409 || /^revision conflict/i.test(e.message)) {
        try { S.conflict = normSettings(await api("GET", "/api/profiles", undefined, { quiet: true })); } catch (e2) { S.error = e2.message; }
      } else S.error = L2(`저장하지 못했습니다: ${e.message}`, `Could not save: ${e.message}`);
      renderS();
    }
  }
  function onSClick(e) {
    const t = e.target.closest("[data-tab],[data-pick],[data-act],[data-go]");
    if (!t) return;
    const d = S.draft;
    if (t.dataset.tab) { S.tab = t.dataset.tab; renderS(); return; }
    if (t.dataset.pick != null) { S.sel[S.tab] = +t.dataset.pick; renderS(); S.body.querySelector(".pf-ed")?.scrollIntoView({ block: "nearest" }); return; }
    if (t.dataset.go) { const [tab, idx] = t.dataset.go.split(":"); S.tab = tab; if (+idx >= 0 && tab !== "projects") S.sel[tab] = +idx; renderS(); return; }
    const k = +t.dataset.k;
    switch (t.dataset.act) {
      case "close": if (canClose(sDirty())) S.dlg.close(); return;
      case "retry": settings(); return;
      case "save": saveS(false); return;
      case "overwrite": saveS(true); return;
      case "reload-latest": takeSettings(S.conflict); renderS(); return;
      case "revert": if (!sDirty() || confirm(L2("저장하지 않은 변경을 버릴까요?", "Drop the unsaved changes?"))) { takeSettings(S.base); renderS(); } return;
      case "p-new": {
        const id = uniq("reviewer", new Set(d.profiles.map((p) => p.id)));
        d.profiles.push(normProfile({ id, name: "", harness: firstHarness(), model: "", effort: null, role: "reviewer", instructions: "", timeoutSecs: 0 }));
        S.sel.profiles = d.profiles.length - 1; break;
      }
      case "p-clone": {
        const p = curP(), id = uniq(slug(`${p.id}-copy`), new Set(d.profiles.map((x) => x.id)));
        d.profiles.splice(S.sel.profiles + 1, 0, { ...clone(p), id, name: p.name ? `${p.name} ${L2("(사본)", "(copy)")}` : "" });
        S.sel.profiles += 1; break;
      }
      case "p-del": {
        const p = curP(), used = usedBy(p.id);
        if (!confirm(used.length ? L2(`'${pName(p)}'를 지우고 그룹 ${used.map((g) => g.name || g.id).join(", ")}에서도 뺄까요?`, `Delete '${pName(p)}' and remove it from ${used.map((g) => g.name || g.id).join(", ")}?`) : L2(`'${pName(p)}'를 지울까요?`, `Delete '${pName(p)}'?`))) return;
        for (const g of used) g.members = g.members.filter((m) => m !== p.id);
        d.profiles.splice(S.sel.profiles, 1); S.sel.profiles = Math.max(0, S.sel.profiles - 1); break;
      }
      case "g-new": {
        const id = uniq("review", new Set(d.groups.map((g) => g.id)));
        d.groups.push(normGroup({ id, name: "", members: d.profiles.slice(0, 2).map((p) => p.id), policy: "unanimous", quorum: 0, maxParallel: 0, maxRounds: 3, reuse: false }));
        if (!d.defaultGroup) d.defaultGroup = id;
        S.sel.groups = d.groups.length - 1; break;
      }
      case "g-clone": {
        const g = curG(), id = uniq(slug(`${g.id}-copy`), new Set(d.groups.map((x) => x.id)));
        d.groups.splice(S.sel.groups + 1, 0, { ...clone(g), id, name: g.name ? `${g.name} ${L2("(사본)", "(copy)")}` : "" });
        S.sel.groups += 1; break;
      }
      case "g-del": {
        const g = curG(), projs = S.projRows.filter(([, x]) => x === g.id).map(([n]) => n);
        const extra = [projs.length ? L2(`프로젝트 기본값 ${projs.join(", ")}도 지웁니다.`, `Its project defaults (${projs.join(", ")}) go too.`) : "", d.defaultGroup === g.id ? L2("기본 그룹 지정도 풀립니다.", "It stops being the default group.") : ""].filter(Boolean).join(" ");
        if (!confirm(`${L2(`그룹 '${g.name || g.id}'를 지울까요?`, `Delete group '${g.name || g.id}'?`)}${extra ? `\n${extra}` : ""}`)) return;
        S.projRows = S.projRows.filter(([, x]) => x !== g.id);
        d.groups.splice(S.sel.groups, 1);
        if (d.defaultGroup === g.id) d.defaultGroup = d.groups[0]?.id || "";
        S.sel.groups = Math.max(0, S.sel.groups - 1); break;
      }
      case "gm-add": setCount(curG().members, curG().members.length + 1, d.profiles); break;
      case "gm-up": { const m = curG().members; [m[k - 1], m[k]] = [m[k], m[k - 1]]; break; }
      case "gm-rm": curG().members.splice(k, 1); break;
      case "pj-add": S.projRows.push(["", d.defaultGroup || d.groups[0]?.id || ""]); break;
      case "pj-cur": S.projRows.push([project(), d.defaultGroup || d.groups[0]?.id || ""]); break;
      case "pj-rm": S.projRows.splice(k, 1); break;
      default: return;
    }
    renderS();
    if (t.dataset.act === "pj-add") S.body.querySelector(`[data-pj="name"][data-k="${S.projRows.length - 1}"]`)?.focus();
  }

  // ================= native review request =================
  const R = { dlg: null, body: null, s: null, rows: [], project: "", group: "", groupTouched: false, policy: "", quorum: NaN, seq: 0, timer: null, sending: false, error: "", form: { file: "", cwd: "", note: "", mode: "" } };
  function setupReviewDialog() {
    R.dlg = makeDialog("pf-review");
    R.body = R.dlg.querySelector(".pf-body");
    R.body.addEventListener("click", onRClick);
    R.body.addEventListener("input", onRInput);
    R.body.addEventListener("change", onRInput);
    R.dlg.addEventListener("close", () => clearTimeout(R.timer));
    S.onSaved.push((s) => {
      if (!R.dlg?.open) return;
      R.s = normSettings(s);
      const ids = new Set(R.s.profiles.map((p) => p.id));
      R.rows = R.rows.filter((r) => r.oneoff || ids.has(r.pid));
      if (R.group && !R.s.groups.some((g) => g.id === R.group)) { R.group = ""; }
      renderR();
    });
  }
  const savedP = (id) => R.s?.profiles.find((p) => p.id === id) || null;
  const grp = (id) => R.s?.groups.find((g) => g.id === id) || null;
  const groupFor = (proj) => (R.s.projects[proj] && grp(R.s.projects[proj]) ? R.s.projects[proj] : grp(R.s.defaultGroup) ? R.s.defaultGroup : "");
  const rowsFor = (gid) => (grp(gid)?.members || []).filter((m) => savedP(m)).map((m) => ({ pid: m, custom: null, oneoff: false }));
  async function review(opts = {}) {
    if (!R.dlg) setupReviewDialog();
    R.body.innerHTML = `<p class="muted">${esc(L2("불러오는 중…", "Loading…"))}</p>`;
    if (!R.dlg.open) R.dlg.showModal();
    try { const [s] = await Promise.all([api("GET", "/api/profiles", undefined, { quiet: true }), loadCatalog(() => { if (R.dlg.open) R.body.querySelectorAll("[data-kind=override]").forEach((ed) => syncCat(ed, R.rows[+ed.dataset.idx].custom)); })]); R.s = normSettings(s); }
    catch (e) {
      R.body.innerHTML = `<div class="pf-head"><h3>${esc(L2("검토 요청", "Request review"))}</h3><span class="spacer"></span>${closeBtn()}</div><p class="pf-err">${esc(L2("검토자 설정을 불러오지 못했습니다", "Could not load the reviewer settings"))}: ${esc(e.message)}</p><div class="pf-foot"><span class="spacer"></span><button type="button" data-act="retry">${esc(L2("다시 시도", "Retry"))}</button></div>`;
      R.retry = opts; return;
    }
    R.form = { file: opts.file || "", cwd: opts.cwd || "", note: opts.note || "", mode: MODES.includes(opts.mode) ? opts.mode : localStorage.getItem("adash.review.mode") || "accept" };
    R.project = opts.project ?? (project?.() || "");
    R.group = opts.group && grp(opts.group) ? opts.group : groupFor(R.project);
    R.groupTouched = !!opts.group;
    R.rows = rowsFor(R.group);
    R.policy = ""; R.quorum = NaN; R.error = ""; R.sending = false;
    renderR();
    R.body.querySelector('[data-rf="file"]')?.focus();
  }
  const effPolicy = () => R.policy || grp(R.group)?.policy || "unanimous";
  function rowProfile(r) { return r.custom || savedP(r.pid); }
  function reviewerRow(r, k) {
    const p = rowProfile(r), ps = R.s.profiles;
    const sel = r.oneoff
      ? `<span class="pf-oneoff">${esc(L2("일회용", "one-off"))}</span><input type="text" data-ro="name" data-k="${k}" value="${esc(r.custom.name)}" placeholder="${esc(L2("이름", "Name"))}" autocomplete="off">`
      : `<select data-r="${k}">${ps.map((x) => `<option value="${esc(x.id)}"${x.id === r.pid ? " selected" : ""}>${esc(pName(x))}</option>`).join("")}</select>`;
    const changed = r.custom && !r.oneoff && !sameProfile(r.custom, savedP(r.pid));
    return `<div class="pf-rrow${changed ? " changed" : ""}" data-m="${k}"><div class="pf-mrow"><span class="pf-num">${k + 1}</span>${sel}<span class="pf-mbtn">${r.oneoff ? "" : `<button type="button" data-act="r-custom" data-k="${k}" aria-expanded="${!!r.custom}">${esc(r.custom ? L2("조정 닫기", "Close tweak") : L2("이번만 조정", "Tweak"))}</button>`}<button type="button" data-act="r-up" data-k="${k}" ${k ? "" : "disabled"} aria-label="${esc(L2("위로", "Move up"))}">↑</button><button type="button" data-act="r-rm" data-k="${k}" aria-label="${esc(L2("빼기", "Remove"))}">✕</button></span></div>
      <div class="pf-rsum muted small">${esc(pSummary(p))}${p.role ? ` · ${esc(p.role)}` : ""}${changed ? ` · <b>${esc(L2("이번만 바꿈", "changed for this run"))}</b>` : ""}</div>
      ${r.custom ? `<div class="pf-ov" data-kind="override" data-idx="${k}">${catFields(r.custom)}${changed ? `<button type="button" class="linkish" data-act="r-reset" data-k="${k}">${esc(L2("저장된 프로필로 되돌리기", "Back to the saved profile"))}</button>` : ""}</div>` : ""}</div>`;
  }
  function renderR() {
    const s = R.s, g = grp(R.group), projs = Object.keys(s.projects);
    const unusedSaved = s.profiles.filter((p) => !R.rows.some((r) => r.pid === p.id));
    R.body.innerHTML = `<div class="pf-head"><h3>${esc(L2("네이티브 검토 요청", "Request a native review"))}</h3>${FIXTURE ? `<span class="pf-badge">${esc(L2("데모", "demo"))}</span>` : ""}<span class="spacer"></span><button type="button" data-act="edit-profiles">${esc(L2("프로필 편집", "Edit profiles"))}</button>${closeBtn()}</div>
      <div class="pf-sec">
        ${reviewPolicy(s)}
        <label class="pf-f"><span>${esc(L2("검토할 파일", "File"))}</span><input type="text" data-rf="file" value="${esc(R.form.file)}" placeholder="${esc(L2("예: docs/draft.md", "e.g. docs/draft.md"))}" autocomplete="off" spellcheck="false" required></label>
        <label class="pf-f"><span>${esc(L2("작업 폴더", "Folder"))}</span><input type="text" data-rf="cwd" value="${esc(R.form.cwd)}" placeholder="${esc(L2("상대 경로라면 필수 (예: ~/work)", "Required for relative paths (e.g. ~/work)"))}" autocomplete="off" spellcheck="false"></label>
        <label class="pf-f"><span>${esc(L2("방식", "Mode"))}</span><select data-rf="mode">${MODES.map((m) => `<option value="${m}"${m === R.form.mode ? " selected" : ""}>${esc(modeLabel(m))}</option>`).join("")}</select></label>
        <label class="pf-f pf-top"><span>${esc(L2("메모", "Note"))}</span><textarea data-rf="note" rows="3" placeholder="${esc(L2("검토자에게 전할 말 (선택)", "What the reviewers should focus on (optional)"))}">${esc(R.form.note)}</textarea></label>
      </div>
      <div class="pf-sec">
        <div class="pf-two">
          <label class="pf-f"><span>${esc(L2("프로젝트", "Project"))}</span><input type="text" data-rf="project" list="pf-projs" value="${esc(R.project)}" autocomplete="off"><datalist id="pf-projs">${projs.map((p) => `<option value="${esc(p)}"></option>`).join("")}</datalist></label>
          <label class="pf-f"><span>${esc(L2("그룹", "Group"))}</span><select data-rf="group"><option value=""${R.group ? "" : " selected"}>${esc(L2("(그룹 없이 직접 고르기)", "(no group · pick reviewers)"))}</option>${s.groups.map((x) => `<option value="${esc(x.id)}"${x.id === R.group ? " selected" : ""}>${esc(x.name || x.id)}${s.projects[R.project] === x.id ? ` · ${esc(L2("프로젝트 기본", "project default"))}` : s.defaultGroup === x.id ? ` · ${esc(L2("기본", "default"))}` : ""}</option>`).join("")}</select></label>
        </div>
        ${g ? `<p class="muted small">${esc(`${policyLabel(g.policy)} · ${L2("최대 병렬", "max parallel")} ${g.maxParallel || L2("자동", "auto")} · ${L2("라운드", "rounds")} ${g.maxRounds} · ${g.reuse ? L2("세션 재사용", "reuse sessions") : L2("새 세션", "fresh sessions")}`)}</p>` : ""}
        <div class="pf-sechead"><b>${esc(L2("검토자", "Reviewers"))}</b><label class="pf-count">${esc(L2("인원", "Count"))} <input type="number" min="1" max="${MAX_REVIEWERS}" data-rf="count" value="${R.rows.length || ""}"></label></div>
        ${!s.profiles.length ? `<div class="pf-empty small"><p>${esc(L2("저장된 프로필이 없습니다. 일회용 검토자를 더하거나 프로필을 만드세요.", "No saved profiles. Add a one-off reviewer or create profiles."))}</p></div>` : ""}
        ${R.rows.length ? R.rows.map(reviewerRow).join("") : `<p class="muted small">${esc(L2("검토자가 없습니다", "No reviewers yet"))}</p>`}
        <div class="row"${R.rows.length >= MAX_REVIEWERS ? " hidden" : ""}>${unusedSaved.length ? `<select data-rf="addpick" aria-label="${esc(L2("추가할 프로필", "Profile to add"))}">${unusedSaved.map((p) => `<option value="${esc(p.id)}">${esc(pName(p))}</option>`).join("")}</select><button type="button" class="pf-add" data-act="r-add">+ ${esc(L2("추가", "Add"))}</button>` : ""}<button type="button" class="pf-add" data-act="r-oneoff">+ ${esc(L2("일회용 검토자", "One-off reviewer"))}</button></div>
        <div class="pf-two">
          <label class="pf-f"><span>${esc(L2("판정", "Verdict"))}</span><select data-rf="policy"><option value="">${esc(g ? L2(`그룹 설정 (${g.policy})`, `group setting (${g.policy})`) : L2("(기본)", "(default)"))}</option>${POLICIES.map((p) => `<option value="${p}"${p === R.policy ? " selected" : ""}>${esc(policyLabel(p))}</option>`).join("")}</select></label>
          <label class="pf-f" data-rquorum${effPolicy() === "quorum" ? "" : " hidden"}><span>${esc(L2("정족수", "Quorum"))}</span><input type="number" min="1" max="${Math.max(1, R.rows.length)}" data-rf="quorum" value="${Number.isFinite(R.quorum) ? R.quorum : ""}" placeholder="${esc(String(g?.quorum || ""))}"></label>
        </div>
      </div>
      <div class="pf-preview" data-preview aria-live="polite"></div>
      ${R.error ? `<div class="pf-err" role="alert">${esc(R.error)}</div>` : ""}
      <div class="pf-issues" data-issues></div>
      <div class="pf-foot"><span class="spacer"></span><button type="button" data-act="close">${esc(L2("취소", "Cancel"))}</button><button type="button" class="primary" data-act="send">${esc(R.sending ? L2("보내는 중…", "Sending…") : L2("검토 시작", "Start review"))}</button></div>`;
    validateR();
    schedulePreview();
  }
  // {project?, group?, members?, overrides?, policy?, quorum?} as POST /api/profiles/resolve and /api/flows/review read it.
  function buildReq() {
    const req = { profilesRevision: R.s.revision }, g = grp(R.group);
    if (R.project.trim()) req.project = R.project.trim();
    if (R.group) req.group = R.group;
    else req.adhoc = true;
    const ids = R.rows.map((r) => r.pid);
    if (!g || ids.join("\n") !== g.members.join("\n")) req.members = ids;
    const ov = R.rows.filter((r) => r.custom && (r.oneoff || !sameProfile(r.custom, savedP(r.pid)))).map((r) => {
      const { id: _drop, ...rest } = normProfile(r.custom);
      return { ...rest, id: r.pid, name: rest.name.trim() || r.pid };
    });
    if (ov.length) req.overrides = ov;
    if (R.policy) req.policy = R.policy;
    if (effPolicy() === "quorum" && Number.isFinite(R.quorum)) req.quorum = R.quorum;
    return req;
  }
  function validateR() {
    const out = [], seen = new Set();
    if (!R.form.file.trim()) out.push({ field: "file", msg: L2("검토할 파일을 적으세요", "Enter the file to review") });
    else if (!R.form.cwd.trim() && !/^(?:~?\/)/.test(R.form.file.trim())) out.push({ field: "cwd", msg: L2("상대 경로를 기준으로 할 작업 폴더를 적으세요", "Enter the working directory for this relative path") });
    if (!R.rows.length) out.push({ field: "count", msg: L2("검토자가 한 명 이상 필요합니다", "At least one reviewer is needed") });
    if (R.rows.length > MAX_REVIEWERS) out.push({ field: "count", msg: L2(`검토자는 ${MAX_REVIEWERS}명까지`, `At most ${MAX_REVIEWERS} reviewers`) });
    R.rows.forEach((r, k) => {
      const p = rowProfile(r), who = `${k + 1}. ${pName(p)}`;
      const denied = R.s.reviewDeny?.find(key => key.trim() && [p.id, p.name, p.model].some(v => v?.toLowerCase().includes(key.trim().toLowerCase())));
      if (denied) out.push({ k, msg: L2(`${who}: review.deny에서 차단한 문자열 '${denied}'과 일치합니다`, `${who}: matches review.deny entry '${denied}'`) });
      if (seen.has(r.pid)) out.push({ k, msg: L2(`${who}: 같은 프로필이 두 번 있습니다`, `${who}: the same profile is listed twice`) });
      seen.add(r.pid);
      if (r.custom) for (const [f, m] of profileErrors(r.custom)) out.push({ k, f, msg: `${who}: ${m}` });
      for (const m of catalogNotes(p)) out.push({ k, msg: `${who}: ${m}`, warn: true });
    });
    if (effPolicy() === "quorum" && Number.isFinite(R.quorum) && !isInt(R.quorum, 1, R.rows.length)) out.push({ field: "quorum", msg: L2(`정족수는 1~${R.rows.length}`, `Quorum must be 1 to ${R.rows.length}`) });
    if (effPolicy() === "quorum" && !Number.isFinite(R.quorum)) {
      const q = grp(R.group)?.quorum || 0;
      if (!isInt(q, 1, R.rows.length)) out.push({ field: "quorum", msg: L2(`정족수를 정하세요 (1~${R.rows.length})`, `Set a quorum (1 to ${R.rows.length})`) });
    }
    const box = R.body.querySelector("[data-issues]");
    if (box) box.innerHTML = out.map((x) => `<div class="pf-issue ${x.warn ? "warn" : "error"}">${x.warn ? "⚠" : "✕"} ${esc(x.msg)}</div>`).join("");
    R.body.querySelectorAll("[aria-invalid]").forEach((el) => el.removeAttribute("aria-invalid"));
    for (const x of out.filter((y) => !y.warn)) {
      if (x.field) R.body.querySelector(`[data-rf="${x.field}"]`)?.setAttribute("aria-invalid", "true");
      if (x.f) R.body.querySelector(`[data-kind=override][data-idx="${x.k}"] [data-f="${x.f}"]`)?.setAttribute("aria-invalid", "true");
    }
    const errs = out.filter((x) => !x.warn);
    const send = R.body.querySelector('[data-act="send"]'); if (send) send.disabled = R.sending || !!errs.length;
    return errs;
  }
  // What the server will actually run (group + profiles after overrides); stale answers are dropped.
  function schedulePreview() {
    clearTimeout(R.timer);
    R.timer = setTimeout(async () => {
      const box = R.body.querySelector("[data-preview]"); if (!box) return;
      if (!R.rows.length) { box.innerHTML = ""; return; }
      const seq = ++R.seq;
      try {
        const r = await api("POST", "/api/profiles/resolve", buildReq(), { quiet: true });
        if (seq !== R.seq || !box.isConnected) return;
        const g = r?.group || {}, ps = r?.profiles || [];
        box.className = "pf-preview";
        box.innerHTML = `<b>${esc(L2("실제로 돌릴 구성", "What will run"))}</b> <span class="muted small">${esc(`${g.name || g.id || ""} · ${g.policy || ""}${g.policy === "quorum" ? ` ${g.quorum}` : ""} · ${L2("최대 병렬", "max parallel")} ${g.maxParallel || L2("자동", "auto")} · ${L2("라운드", "rounds")} ${g.maxRounds ?? "?"}`)}</span>
          <ol>${ps.map((p) => `<li><b>${esc(pName(p))}</b> <span class="muted">${esc(pSummary(normProfile(p)))}${p.role ? ` · ${esc(p.role)}` : ""}</span></li>`).join("")}</ol>`;
      } catch (e) {
        if (seq !== R.seq || !box.isConnected) return;
        box.className = "pf-preview bad";
        box.innerHTML = `${esc(L2("구성을 확인할 수 없습니다", "The server rejects this setup"))}: ${esc(e.message)}`;
      }
    }, 300);
  }
  function changedR(rerender) { if (rerender) renderR(); else { validateR(); schedulePreview(); } }
  function onRInput(e) {
    const el = e.target, sel = el.tagName === "SELECT";
    if (e.type === "input" && sel) return;
    if (el.dataset.f) {
      const ed = el.closest("[data-kind=override]"); if (!ed) return;
      const k = +ed.dataset.idx, r = R.rows[k];
      applyField(r.custom, el.dataset.f, el, ed);
      const sum = ed.closest(".pf-rrow")?.querySelector(".pf-rsum");
      if (sum) sum.textContent = `${pSummary(r.custom)}${r.custom.role ? ` · ${r.custom.role}` : ""}`;
      if (e.type === "change" && !r.oneoff) { const changed = !sameProfile(r.custom, savedP(r.pid)); if (changed !== ed.closest(".pf-rrow").classList.contains("changed")) { renderR(); return; } }
      changedR(false); return;
    }
    if (el.dataset.r != null) { if (e.type !== "change") return; const r = R.rows[+el.dataset.r]; r.pid = el.value; if (r.custom) r.custom = clone(savedP(r.pid)); changedR(true); return; }
    if (el.dataset.ro === "name") { R.rows[+el.dataset.k].custom.name = el.value; changedR(false); return; }
    const f = el.dataset.rf; if (!f) return;
    if (f === "file" || f === "cwd" || f === "note") { R.form[f] = el.value; if (f === "file") validateR(); return; }
    if (f === "mode") { R.form.mode = el.value; localStorage.setItem("adash.review.mode", el.value); return; }
    if (f === "project") {
      R.project = el.value;
      if (e.type !== "change" || R.groupTouched) { changedR(false); return; }
      const ng = groupFor(R.project.trim());
      if (ng !== R.group) { R.group = ng; R.rows = rowsFor(ng); R.policy = ""; }
      changedR(true); return;
    }
    if (f === "group") { R.group = el.value; R.groupTouched = true; R.rows = rowsFor(R.group); R.policy = ""; R.quorum = NaN; changedR(true); return; }
    if (f === "policy") { R.policy = el.value; const q = R.body.querySelector("[data-rquorum]"); if (q) q.hidden = effPolicy() !== "quorum"; changedR(false); return; }
    if (f === "quorum") { R.quorum = num(el.value); changedR(false); return; }
    if (f === "count") {
      if (e.type !== "change") return;
      const n = num(el.value); if (!isInt(n, 1, MAX_REVIEWERS)) { el.value = R.rows.length || ""; toast(L2(`검토자는 1~${MAX_REVIEWERS}명`, `Reviewers: 1 to ${MAX_REVIEWERS}`), 3000); return; }
      while (R.rows.length > n) R.rows.pop();
      while (R.rows.length < n) { if (!addSaved()) addOneoff(); }
      changedR(true);
    }
  }
  function addSaved(id) {
    const p = id ? savedP(id) : R.s.profiles.find((x) => !R.rows.some((r) => r.pid === x.id));
    if (!p || R.rows.some((r) => r.pid === p.id)) return false;
    R.rows.push({ pid: p.id, custom: null, oneoff: false }); return true;
  }
  function addOneoff() {
    const taken = new Set([...R.s.profiles.map((p) => p.id), ...R.rows.map((r) => r.pid)]);
    const id = uniq("oneoff", taken);
    // start from the last reviewer's setup so a second opinion on another model is one change away
    const base = rowProfile(R.rows[R.rows.length - 1] || {}) || {};
    R.rows.push({ pid: id, oneoff: true, custom: normProfile({ ...clone(base), id, name: L2(`일회용 ${R.rows.filter((r) => r.oneoff).length + 1}`, `One-off ${R.rows.filter((r) => r.oneoff).length + 1}`), harness: base.harness || firstHarness(), role: base.role || "reviewer" }) });
  }
  async function send() {
    if (validateR().length || R.sending) return;
    R.sending = true; R.error = "";
    const b = R.body.querySelector('[data-act="send"]'); if (b) { b.disabled = true; b.textContent = L2("보내는 중…", "Sending…"); }
    const body = { file: R.form.file.trim(), mode: R.form.mode, ...buildReq() };
    if (R.form.cwd.trim()) body.cwd = R.form.cwd.trim();
    if (R.form.note.trim()) body.note = R.form.note.trim();
    try {
      const run = await api("POST", "/api/flows/review", body, { quiet: true });
      R.sending = false;
      R.dlg.close();
      toast(L2(`검토를 시작했습니다 · 검토자 ${R.rows.length}명`, `Review started · ${R.rows.length} reviewers`), 3000);
      if (run?.id) openRun?.(run.id);
    } catch (e) {
      R.sending = false;
      R.error = L2(`검토를 시작하지 못했습니다: ${e.message}`, `Could not start the review: ${e.message}`);
      renderR();
    }
  }
  function onRClick(e) {
    const t = e.target.closest("[data-act]"); if (!t) return;
    const k = +t.dataset.k;
    switch (t.dataset.act) {
      case "close": R.dlg.close(); return;
      case "retry": review(R.retry || {}); return;
      case "send": send(); return;
      case "edit-profiles": settings(); return;
      case "r-add": addSaved(R.body.querySelector('[data-rf="addpick"]')?.value); break;
      case "r-oneoff": addOneoff(); break;
      case "r-rm": R.rows.splice(k, 1); break;
      case "r-up": [R.rows[k - 1], R.rows[k]] = [R.rows[k], R.rows[k - 1]]; break;
      case "r-custom": {
        const r = R.rows[k];
        if (!r.custom) r.custom = clone(savedP(r.pid));
        else if (sameProfile(r.custom, savedP(r.pid)) || confirm(L2("이번 조정을 버릴까요?", "Drop this tweak?"))) r.custom = null;
        else return;
        break;
      }
      case "r-reset": R.rows[k].custom = clone(savedP(R.rows[k].pid)); break;
      default: return;
    }
    changedR(true);
  }

  return { settings, review };
};
