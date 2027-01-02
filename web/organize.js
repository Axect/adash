"use strict";
// Workflow organization (used by flows.js): which sessions belong to a run's board group, archiving finished runs,
// the failed-original ↔ recovery link, and the opt-in cleanup of older runs in one project.
// Nothing is chosen for the user: every candidate starts unchecked and only exact identities the server lists are sent.
// Grouping only changes how the board shows sessions; it never wakes, closes or shortens the sleep of a session.
// Board rows and dialog entries use the same action and the revision the user saw.
window.adashFinishedRuns = new Set(["succeeded", "completed", "failed", "cancelled", "rejected", "changes_requested"]);
window.adashArchiveButton = (run, esc, L2) => {
  if (!window.adashFinishedRuns.has(run.status)) return "";
  const d = run.organization || run;
  const label = d.archived ? L2("보관 해제", "Restore") : L2("보관", "Archive");
  const hint = d.archived ? L2("워크플로를 다시 표시합니다", "Show this workflow again")
    : L2("워크플로만 숨깁니다. 세션과 결과는 유지됩니다", "Hide this workflow without closing sessions or deleting results");
  return `<button type="button" class="fl-archive" data-run="${esc(run.id)}" data-op="${d.archived ? "restore" : "archive"}"
    data-revision="${esc(run.revision)}" data-layout="${esc(d.layoutRevision ?? 0)}" title="${esc(hint)}"
    aria-label="${esc(`${label} · ${run.name || run.id}`)}">${esc(label)}</button>`;
};

window.adashOrganize = ({ api, esc, L2, toast, FIXTURE, badge, stLabel, tone, runs, isOpen, repaint, onRun, asleep }) => {
  const enc = encodeURIComponent;
  const byRun = new Map();            // run id → { data, err }
  const sel = new Map();              // run id → Set(identity) the user ticked
  const P = { name: null, list: null, err: "", loading: false, shown: false };
  let busy = 0;

  const picked = id => sel.get(id) || new Set();
  const canGroup = c => c.available && !c.pinned && !c.otherRun && !c.grouped;
  const selectable = c => canGroup(c) || !!c.grouped;
  const runOf = id => runs().find(r => r.id === id);
  const short = s => { s = String(s || ""); return s.length > 14 ? `…${s.slice(-12)}` : s; };
  const btn = (op, label, attrs = "", cls = "") => `<button type="button" class="${cls}" data-a="org" data-op="${op}" ${attrs} ${busy ? "disabled" : ""}>${esc(label)}</button>`;
  // An identity is ticked for at most one run, so a cleanup can never put one session into two groups.
  function takenElsewhere(id, identity) {
    for (const [run, set] of sel) if (run !== id && set.has(identity)) return run;
    return null;
  }
  // Drop ticks the latest data no longer allows (grouped elsewhere, pinned, closed).
  function prune(id, candidates) {
    const set = sel.get(id); if (!set) return;
    const ok = new Map(candidates.map(c => [c.identity, c]));
    for (const i of set) if (!ok.has(i) || !selectable(ok.get(i))) set.delete(i);
    if (!set.size) sel.delete(id);
  }

  // ---------- loading ----------
  async function loadRun(id) {
    try {
      const data = await api("GET", `/api/flows/${enc(id)}/organization`, undefined, { quiet: true });
      byRun.set(id, { data, err: "" });
      prune(id, data.candidates || []);
    } catch (e) {
      const old = byRun.get(id);
      byRun.set(id, { data: old?.data || null, err: e.message });
    }
  }
  async function loadProject() {
    if (P.name == null) return;
    P.loading = true;
    const name = P.name;
    try {
      const q = name ? `?project=${enc(name)}` : "";
      const list = await api("GET", `/api/flows/organization${q}`, undefined, { quiet: true });
      if (P.name !== name) return;
      P.list = Array.isArray(list) ? list : []; P.err = "";
      for (const r of P.list) prune(r.id, r.candidates || []);
    } catch (e) { if (P.name === name) P.err = e.message; }
    finally { if (P.name === name) P.loading = false; }
  }

  // ---------- pieces ----------
  const tag = (cls, text, tip = "") => `<span class="fl-st fl-${cls} org-tag"${tip ? ` title="${esc(tip)}"` : ""}>${esc(text)}</span>`;
  function candRow(id, c) {
    const other = takenElsewhere(id, c.identity);
    const sleeping = asleep(c.identity);
    const on = picked(id).has(c.identity);
    const off = busy || !selectable(c) || (!!other && !on);
    const why = c.pinned ? L2("고정된 세션은 보호되어 묶지 않습니다", "Pinned sessions are protected and never grouped")
      : c.otherRun ? L2("다른 실행의 그룹에 있습니다", "Already in another run's group")
      : !c.available && !c.grouped ? L2("세션이 닫혔거나 같은 세션인지 확인할 수 없습니다", "Closed, or not verified as the same session")
      : other ? L2("다른 실행에 묶도록 이미 골랐습니다", "Already ticked for another run") : "";
    const tags = [
      c.owned ? tag("run", L2("전용", "Dedicated"), L2("이 워크플로가 띄운 작업자", "A worker this workflow launched")) : "",
      c.grouped ? tag("ok", L2("이 그룹", "In group")) : "",
      c.promoted ? tag("off", L2("그룹에서 뺌", "Promoted out"), L2("다시 묶으면 되돌릴 수 있습니다", "Grouping it again undoes this")) : "",
      c.pinned ? tag("hold", L2("고정 · 보호", "Pinned · protected")) : "",
      sleeping ? tag("off", L2("잠듦", "Asleep")) : !c.available ? tag("off", L2("닫힘", "Closed")) : "",
    ].join("");
    return `<li class="org-c${off ? " off" : ""}">
      <label class="fl-chk" title="${esc(why)}"><input type="checkbox" data-oc="${esc(id)}" data-identity="${esc(c.identity)}" data-fk="oc:${esc(id)}:${esc(c.identity)}" ${on ? "checked" : ""} ${off ? "disabled" : ""}>
        <b data-no-i18n>${esc(c.name || "?")}</b></label>
      <span class="small muted" data-no-i18n>${esc([c.project, c.harness, c.model].filter(Boolean).join(" · "))}</span>
      ${c.step ? `<code class="small" data-no-i18n>${esc(c.step)}</code>` : ""}
      <code class="small muted org-id" title="${esc(c.identity)}" data-no-i18n>${esc(short(c.identity))}</code>
      ${tags}
      ${c.otherRun ? `<button type="button" class="linkish small" data-a="pick" data-id="${esc(c.otherRun)}">${esc(L2("그 실행 보기", "Open that run"))}</button>` : ""}
      ${sleeping && !FIXTURE ? `<button type="button" class="small" data-a="wake" data-identity="${esc(c.identity)}" title="${esc(L2("누를 때만 다시 엽니다", "Reopens only when pressed"))}">${esc(L2("세션 다시 열기", "Reopen session"))}</button>` : ""}
      ${why && !c.pinned ? `<span class="small muted">${esc(why)}</span>` : ""}
    </li>`;
  }
  function counts(cands) {
    const g = cands.filter(c => c.grouped);
    return { grouped: g.length, owned: g.filter(c => c.owned).length, borrowed: g.filter(c => !c.owned).length, pinned: cands.filter(c => c.pinned).length, eligible: cands.filter(canGroup).length };
  }
  function recovery(run, d) {
    const out = [];
    const rid = d?.recoveryId ?? run.organization?.recoveryId;
    const oid = d?.originalId ?? run.organization?.originalId;
    if (rid) {
      const rec = runOf(rid);
      const st = d?.recoveryStatus ?? run.organization?.recoveryStatus ?? rec?.status;
      const name = d?.recoveryName ?? run.organization?.recoveryName ?? rec?.name ?? rid;
      const ok = st === "succeeded";
      out.push(`<div class="org-link ${ok ? "ok" : ""}"><span>${esc(run.status === "failed" ? L2("이 실행은 실패했습니다.", "This run failed.") : L2("원래 실행", "Original run"))}</span>
        <span>${esc(ok ? L2("복구 실행이 성공했습니다", "Its recovery succeeded") : L2("복구 실행", "Recovery run"))}</span>
        <button type="button" class="linkish" data-a="pick" data-id="${esc(rid)}" data-no-i18n>${esc(name)}</button>${st ? badge(st) : ""}
        ${d && !FIXTURE ? btn("unlink", L2("연결 해제", "Unlink"), `data-run="${esc(run.id)}"`) : ""}</div>`);
    }
    if (oid) {
      const orig = runOf(oid);
      out.push(`<div class="org-link"><span>${esc(L2("실패한 실행의 복구", "Recovery of the failed run"))}</span>
        <button type="button" class="linkish" data-a="pick" data-id="${esc(oid)}" data-no-i18n>${esc(orig?.name || oid)}</button>${badge(orig?.status || "failed")}
        <span class="small muted">${esc(L2("원래 실행의 실패 기록은 그대로 남습니다", "The original failure stays on record"))}</span></div>`);
    }
    return out.join("");
  }
  // Newer runs in exactly the same folder that are not already someone's recovery.
  function choices(run) {
    const t = Date.parse(run.createdAt) || +run.createdAt || 0;
    return runs().filter(r => r.id !== run.id && r.cwd && r.cwd === run.cwd && !r.organization?.originalId && !r.organization?.recoveryId
      && (!t || !r.createdAt || (Date.parse(r.createdAt) || +r.createdAt) > t));
  }

  // ---------- one run ----------
  function banner(run) { return `<div class="org-banner">${recovery(run, byRun.get(run.id)?.data)}</div>`; }
  function summary(run, d) {
    const all = Array.isArray(run.steps) ? run.steps : [];
    const fin = all.filter(s => s.status === "succeeded").length;
    const res = all.filter(s => s.type === "agent" && s.status === "succeeded" && s.result != null).length;
    const c = counts(d?.candidates || []);
    const parts = [
      L2(`${fin}/${all.length} 단계 완료`, `${fin}/${all.length} steps done`),
      L2(`결과 ${res}`, `${res} results`),
      L2(`그룹 ${c.grouped} (전용 ${c.owned} · 기존 ${c.borrowed})`, `group ${c.grouped} (dedicated ${c.owned} · existing ${c.borrowed})`),
    ];
    if (c.pinned) parts.push(L2(`고정 보호 ${c.pinned}`, `${c.pinned} pinned, protected`));
    if (d?.archived) parts.push(d.manualArchive == null ? L2("보관됨(자동)", "archived (automatic)") : L2("보관됨", "archived"));
    return `<p class="org-sum small">${parts.map(p => `<span>${esc(p)}</span>`).join("")}</p>`;
  }
  function detail(run) {
    const o = byRun.get(run.id);
    const head = `<h5>${esc(L2("정리", "Organization"))}</h5>`;
    if (!o?.data) return `<section class="fl-org">${head}${o?.err ? `<p class="fl-err small">${esc(L2("불러오기 실패", "Load failed"))}: ${esc(o.err)}</p>${btn("reloadRun", L2("다시 불러오기", "Reload"), `data-run="${esc(run.id)}"`)}` : `<p class="muted small">${esc(L2("불러오는 중…", "Loading…"))}</p>`}</section>`;
    const d = o.data, cands = d.candidates || [], mine = picked(run.id);
    const ticked = cands.filter(c => mine.has(c.identity));
    const nGroup = ticked.filter(canGroup).length, nPromote = ticked.filter(c => c.grouped).length;
    const rows = cands.map(c => candRow(run.id, c)).join("");
    const ch = run.status === "failed" && !d.recoveryId && !FIXTURE ? choices(run) : [];
    const link = run.status === "failed" && !d.recoveryId && !FIXTURE ? `<div class="fl-row org-linkform">
        <span class="small">${esc(L2("복구 실행 연결", "Link a recovery run"))}</span>
        ${ch.length ? `<select data-olink="${esc(run.id)}" aria-label="${esc(L2("복구 실행", "Recovery run"))}"><option value="">${esc(L2("고르세요", "Choose"))}</option>${ch.map(r => `<option value="${esc(r.id)}">${esc(`${r.name || r.id} · ${stLabel(r.status)}`)}</option>`).join("")}</select>
          ${btn("link", L2("연결", "Link"), `data-run="${esc(run.id)}"`)}`
        : `<span class="small muted">${esc(L2("같은 폴더에서 나중에 시작한 실행이 없습니다", "No newer run in the same folder"))}</span>`}</div>` : "";
    return `<section class="fl-org">${head}${summary(run, d)}
      ${link}
      <details data-k="org-c" ${isOpen("org-c") ? "open" : ""}><summary>${esc(L2(`세션 ${cands.length}`, `Sessions ${cands.length}`))}</summary>
        ${rows ? `<ul class="org-cl">${rows}</ul>` : `<p class="muted small">${esc(L2("이 실행과 연결된 세션이 없습니다", "No sessions relate to this run"))}</p>`}
        ${FIXTURE || !rows ? "" : `<div class="fl-row">${btn("group", L2(`고른 ${nGroup}개 묶기`, `Group ${nGroup} selected`), `data-run="${esc(run.id)}" ${nGroup ? "" : "disabled"}`)}
          ${btn("promote", L2(`고른 ${nPromote}개 일반 에이전트로 승격`, `Promote ${nPromote} to regular agents`), `data-run="${esc(run.id)}" ${nPromote ? "" : "disabled"}`)}
          <span class="small muted">${esc(L2("보드 표시만 바뀝니다. 세션을 깨우거나 닫지 않습니다", "Only the board grouping changes; no session is woken or closed"))}</span></div>`}
      </details>
      ${o.err ? `<p class="fl-err small">${esc(L2("새로 고침 실패", "Refresh failed"))}: ${esc(o.err)}</p>` : ""}</section>`;
  }

  // ---------- project cleanup ----------
  function projectForm(projects) {
    return `<div class="fl-dh"><button type="button" class="fl-back" data-a="back">← ${esc(L2("목록", "List"))}</button>
        <h4>${esc(L2("이전 실행 정리", "Clean up earlier runs"))}</h4></div>
      <p class="fl-hint small">${esc(L2("이전 실행과 정확히 같은 세션만 후보로 보입니다. 기본값은 아무것도 고르지 않음이며, 실행마다 따로 적용합니다. 묶기는 보드 표시만 바꿉니다.", "Only sessions that are exactly the ones an earlier run used are listed. Nothing is ticked by default and each run is applied on its own. Grouping changes only the board display."))}</p>
      <form class="fl-row org-pf" data-oform>
        <label class="fl-fld"><span>${esc(L2("프로젝트 (비우면 전체)", "Project (empty for all)"))}</span>
          <input type="text" data-oproject list="org-projects" value="${esc(P.name || "")}" data-no-i18n></label>
        <datalist id="org-projects">${projects.map(p => `<option value="${esc(p)}"></option>`).join("")}</datalist>
        <button type="submit" class="primary">${esc(L2("찾기", "Find"))}</button>
      </form>`;
  }
  const sleepingChoices = r => r.candidates.filter(c => canGroup(c) && asleep(c.identity) && !takenElsewhere(r.id, c.identity));
  function projectBody() {
    if (P.name == null) return `<p class="muted small">${esc(L2("프로젝트를 고르고 찾기를 누르세요.", "Choose a project and press Find."))}</p>`;
    if (!P.list) return P.err ? `<p class="fl-err small">${esc(L2("불러오기 실패", "Load failed"))}: ${esc(P.err)}</p>${btn("reloadProject", L2("다시 불러오기", "Reload"))}` : `<p class="muted small">${esc(L2("불러오는 중…", "Loading…"))}</p>`;
    const withCands = P.list.filter(r => (r.candidates || []).some(canGroup));
    const quiet = P.list.length - withCands.length;
    const blocks = withCands.map(r => {
      const cands = r.candidates || [], mine = picked(r.id), c = counts(cands);
      const n = cands.filter(x => mine.has(x.identity) && canGroup(x)).length;
      const sleeping = sleepingChoices(r);
      const allSleeping = sleeping.every(x => mine.has(x.identity));
      return `<section class="org-run">
        <div class="fl-dh"><button type="button" class="linkish" data-a="pick" data-id="${esc(r.id)}"><b data-no-i18n>${esc(r.name || r.id)}</b></button>${badge(r.status)}
          ${r.archived ? tag("off", L2("보관됨", "Archived")) : ""}${r.recoveryId ? tag(r.recoveryStatus === "succeeded" ? "ok" : tone(r.recoveryStatus), L2("복구 연결됨", "Recovery linked")) : ""}</div>
        <p class="org-sum small"><span>${esc(L2(`후보 ${c.eligible}`, `${c.eligible} candidates`))}</span><span>${esc(L2(`그룹 ${c.grouped}`, `group ${c.grouped}`))}</span>${c.pinned ? `<span>${esc(L2(`고정 보호 ${c.pinned}`, `${c.pinned} pinned, protected`))}</span>` : ""}</p>
        <ul class="org-cl">${cands.map(x => candRow(r.id, x)).join("")}</ul>
        ${FIXTURE ? "" : `<div class="fl-row">
          ${sleeping.length ? btn("sleepers", allSleeping ? L2("잠든 세션 선택 해제", "Deselect sleepers") : L2(`잠든 세션 ${sleeping.length}개 선택`, `Select sleeping sessions (${sleeping.length})`), `data-run="${esc(r.id)}" data-scope="project"`) : ""}
          ${btn("group", L2(`고른 ${n}개를 이 실행에 묶기`, `Group ${n} selected into this run`), `data-run="${esc(r.id)}" data-scope="project" ${n ? "" : "disabled"}`)}</div>`}
      </section>`;
    }).join("");
    return `${P.err ? `<p class="fl-err small">${esc(L2("새로 고침 실패", "Refresh failed"))}: ${esc(P.err)}</p>` : ""}
      ${blocks || `<p class="muted small">${esc(L2("정리할 후보가 없습니다", "Nothing to organize"))}</p>`}
      ${quiet ? `<p class="muted small">${esc(L2(`후보가 없는 실행 ${quiet}개는 숨겼습니다`, `${quiet} runs without candidates hidden`))}</p>` : ""}`;
  }

  // ---------- actions ----------
  const LABEL = { group: () => L2("묶기", "Group"), promote: () => L2("그룹에서 빼기", "Promote"), archive: () => L2("보관", "Archive"), restore: () => L2("보관 해제", "Restore"), link: () => L2("연결", "Link"), unlink: () => L2("연결 해제", "Unlink") };
  function source(id, scope) {
    return scope === "project" ? P.list?.find(r => r.id === id) : byRun.get(id)?.data;
  }
  async function post(id, action, scope, extra = {}, d = source(id, scope)) {
    if (!d || busy) return;
    busy++; repaint();
    try {
      const res = await api("POST", `/api/flows/${enc(id)}/organize`, { revision: d.revision, layoutRevision: d.layoutRevision, action, ...extra }, { quiet: true });
      if (extra.identities) { const s = sel.get(id); extra.identities.forEach(i => s?.delete(i)); if (s && !s.size) sel.delete(id); }
      toast(L2(`${LABEL[action]()} 완료`, `${LABEL[action]()}: done`), 2500);
      onRun(res);
    } catch (e) {
      const stale = e.status === 409;
      toast(stale ? L2("다른 곳에서 먼저 바뀌었습니다. 새 상태를 불러왔으니 다시 확인하세요", "Changed elsewhere first. Reloaded; check again") : `${LABEL[action]()} ${L2("실패", "failed")}: ${e.message}`, 6000);
    } finally {
      busy--;
      await Promise.all([byRun.has(id) ? loadRun(id) : null, P.shown ? loadProject() : null]);
      repaint();
    }
  }
  function click(b) {
    const op = b.dataset.op, id = b.dataset.run, scope = b.dataset.scope;
    if (op === "reloadRun") return loadRun(id).then(repaint);
    if (op === "reloadProject") return loadProject().then(repaint);
    const d = source(id, scope); if (!d) return;
    const cands = d.candidates || [], mine = picked(id);
    if (op === "sleepers") {
      const sleeping = sleepingChoices(d);
      const clear = sleeping.every(c => mine.has(c.identity));
      for (const c of sleeping) clear ? mine.delete(c.identity) : mine.add(c.identity);
      if (mine.size) sel.set(id, mine); else sel.delete(id);
      return repaint();
    }
    if (op === "group" || op === "promote") {
      const list = cands.filter(c => mine.has(c.identity) && (op === "group" ? canGroup(c) : c.grouped));
      if (!list.length) return;
      const names = list.map(c => c.name || short(c.identity)).join(", ");
      const run = scope === "project" ? d.name || id : runOf(id)?.name || id;
      if (!confirm(op === "group"
        ? L2(`${list.length}개 세션을 '${run}' 그룹에 묶을까요?\n${names}\n보드 표시만 바뀌고 세션은 그대로입니다.`, `Group ${list.length} sessions into '${run}'?\n${names}\nOnly the board display changes; the sessions are untouched.`)
        : L2(`${list.length}개 세션을 '${run}' 그룹에서 뺄까요?\n${names}\n다시 묶으면 되돌릴 수 있습니다.`, `Promote ${list.length} sessions out of '${run}'?\n${names}\nGrouping them again undoes this.`))) return;
      return post(id, op, scope, { identities: list.map(c => c.identity) });
    }
    if (op === "unlink") {
      if (!confirm(L2("복구 연결을 해제할까요? 두 실행의 결과는 바뀌지 않습니다.", "Unlink the recovery? Neither run's results change."))) return;
      return post(id, op, scope);
    }
    if (op === "link") {
      const v = b.closest(".org-linkform")?.querySelector("select[data-olink]")?.value;
      if (!v) return toast(L2("복구 실행을 고르세요", "Choose the recovery run"));
      return post(id, op, scope, { recoveryId: v });
    }
  }
  // The board lives outside the dialog. Do not mount/reload a closed dialog just
  // to archive a row: the workflow version event refreshes every open board.
  if (!FIXTURE) document.addEventListener("click", async e => {
    const b = e.target.closest?.(":is(#lane-labels .wgrow, #mobile .mp-wg, #flows-dlg .fl-entry, #flows-dlg .fl-acts) button.fl-archive");
    if (!b || b.disabled || busy) return;
    const { run, op, revision, layout } = b.dataset;
    b.disabled = true;
    try {
      await post(run, op, "archive", {}, { revision: Number(revision), layoutRevision: Number(layout) });
    } finally {
      b.disabled = false;
    }
  });

  // Ticks change only this module's selection; buttons and the other runs' boxes follow on the next repaint.
  function change(t) {
    const id = t.dataset.oc, identity = t.dataset.identity;
    let s = sel.get(id);
    if (t.checked) { if (takenElsewhere(id, identity)) { t.checked = false; return; } if (!s) sel.set(id, s = new Set()); s.add(identity); }
    else if (s) { s.delete(identity); if (!s.size) sel.delete(id); }
    repaint();
  }
  function listTags(r) {
    const o = r.organization || {};
    const out = [];
    if (o.archived) out.push(tag("off", L2("보관됨", "Archived")));
    if (o.recoveryId) {
      const st = o.recoveryStatus ?? runOf(o.recoveryId)?.status;
      out.push(tag(st === "succeeded" ? "ok" : tone(st), st === "succeeded" ? L2("복구 성공", "Recovered") : L2("복구 연결", "Recovery linked")));
    }
    if (o.originalId) out.push(tag("idle", L2("복구 실행", "Recovery run")));
    return out.join("");
  }
  return {
    loadRun, detail, banner, listTags, click, change,
    projectForm, projectBody,
    get project() { return P.name; },
    openProject(name) { P.shown = true; if (name !== P.name) { P.name = name; P.list = null; P.err = ""; } return loadProject(); },
    closeProject() { P.shown = false; },
    reloadProject: () => (P.shown ? loadProject() : null),
  };
};
