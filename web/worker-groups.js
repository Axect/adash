// Workflow worker groups on the board (desktop timeline + phone projects tab).
// Active runs also list borrowed agents and planned slots. Membership for display
// does not transfer session ownership or change the workflow's dispatch targets.
// Archived runs fold into a per-project drawer; asleep agents that belong to no run fold into a "sleeping sessions"
// drawer. Ownership never changes here: cleanup of old sessions goes through workflows.organize(project).
// Agent names and run names are untrusted and always escaped.
window.adashWorkerGroups = ({ esc, L2, ago, render, openRun, organize }) => {
  const LS = "adash.wgOpen";
  let open;
  try { open = new Set(JSON.parse(localStorage.getItem(LS) || "[]")); } catch { open = new Set(); }
  const save = () => { try { localStorage.setItem(LS, JSON.stringify([...open].slice(-200))); } catch { /* private mode */ } };
  const drawers = new Set(); // "z|project" (sleeping), "x|project" (archived) that are unfolded; folded by default
  const lastStatus = new Map();
  const woken = new Set(); // identities / names the user woke or reopened in this page: never folded away
  const key = (id, project) => `${id}|${project}`;
  const STATUS = {
    running: ["진행 중", "Running"], dispatching: ["보내는 중", "Dispatching"], blocked: ["막힘", "Blocked"], uncertain: ["확인 필요", "Uncertain"],
    succeeded: ["성공", "Succeeded"], failed: ["실패", "Failed"], cancelled: ["취소됨", "Cancelled"], paused: ["일시 정지", "Paused"],
    approval: ["승인 필요", "Needs approval"], rejected: ["거절됨", "Rejected"], changes_requested: ["수정 요청", "Changes requested"], pending: ["대기", "Pending"],
  };
  const TONE = { succeeded: "ok", failed: "bad", rejected: "bad", blocked: "warn", uncertain: "warn", changes_requested: "warn", approval: "ask", running: "run", dispatching: "run", paused: "hold", cancelled: "off" };
  const stLabel = (s) => (STATUS[s] ? L2(...STATUS[s]) : String(s || "?"));
  const tone = (s) => TONE[s] || "idle";

  // Once per model build: a run that just turned successful folds again, even if I had expanded it.
  function sync(groups) {
    let changed = false;
    for (const g of groups) {
      const prev = lastStatus.get(g.id);
      if (prev && prev !== g.status && g.status === "succeeded") for (const k of [...open]) if (k.startsWith(`${g.id}|`)) { open.delete(k); changed = true; }
      lastStatus.set(g.id, g.status);
    }
    if (changed) save();
  }
  const isWoken = (a) => (a.identity && woken.has(a.identity)) || woken.has(a.name);
  const markWoken = (...ids) => { for (const x of ids) if (x) woken.add(x); };

  // ctx = { groups, promoted: Set<identity>, protect(agent) }. Returns split(project, agents) and items(...).
  function plan(ctx) {
    const groups = (ctx.groups || []).filter((g) => g && g.id && (g.members || []).length);
    sync(groups);
    // One interactive row per identity, even with multiple runs sharing a
    // reviewer. Prefer its current job, then the next assignment, then history.
    const rank = (g, m) => !g.active ? 4 : ["running","dispatching","blocked","uncertain"].includes(m.status) ? 0
      : m.status === "ready" ? 1 : m.status === "waiting" ? 2 : 3;
    const owner = new Map(), projects = new Map();
    for (const g of groups) for (const m of g.members) {
      if (!m.project) continue;
      if (!projects.has(m.project)) projects.set(m.project, []);
      projects.get(m.project).push({ g, m });
      if (!m.identity) continue;
      const prev = owner.get(m.identity);
      if (!prev || rank(g,m) < rank(prev.g,prev.m) ||
          (rank(g,m) === rank(prev.g,prev.m) && g.createdAt < prev.g.createdAt)) owner.set(m.identity, {g,m});
    }
    const protect = (a, active = false) => ctx.protect(a, active) || isWoken(a);
    function split(project, agents) {
      const taken = new Set(), byRun = new Map();
      const available = new Map(agents.filter(a => a.identity && !a.remote).map(a => [a.identity,a]));
      for (const {g,m} of projects.get(project) || []) {
        const a = available.get(m.identity);
        if (!a && !(m.reference && ctx.includePlanned)) continue;
        if (!byRun.has(g.id)) byRun.set(g.id, {g, members:[], refs:[]});
        const entry = byRun.get(g.id);
        if (!a) entry.refs.push(m);
        else if (owner.get(m.identity)?.g !== g) entry.refs.push({...m, reference:"shared", name:a.name});
        else { entry.members.push(a); taken.add(a); }
      }
      const flows = [...byRun.values()].map(({ g, members, refs }) => {
        const k = key(g.id, project), isOpen = open.has(k);
        const guard = members.filter(a => protect(a, g.active || owner.get(a.identity).m.retained));
        const unread = members.filter(a => a.unread).length;
        const attention = (!g.archived && !!g.needsAttention) || guard.length > 0;
        const total = members.length + refs.length;
        return { g, key: k, project, members, refs, total, unread, open: isOpen, shown: isOpen ? members : guard, folded: isOpen ? 0 : total - guard.length, attention, archived: !!g.archived && !attention };
      });
      const order = f => f.attention ? 0 : f.g.active ? 1 : f.g.status === "failed" ? 2 : 3;
      flows.sort((p, q) => order(p) - order(q) || (q.g.createdAt || q.g.updatedAt || 0) - (p.g.createdAt || p.g.updatedAt || 0) || String(p.g.id).localeCompare(String(q.g.id)));
      return { taken, flows };
    }
    // Row items for one project, in board order: loose agents, active runs, sleeping drawer, archive drawer.
    function items(project, loose, flows) {
      const out = [];
      const sleeper = (a) => a.kind === "asleep" && !protect(a) && !(a.identity && ctx.promoted.has(a.identity));
      const sleepers = [];
      for (const a of loose) {
        if (sleeper(a)) sleepers.push(a);
        else out.push({ type: "a", a });
      }
      const runRows = (f) => {
        out.push({ type: "w", f });
        for (const a of f.shown) out.push({ type: "a", a, wg: f.key });
        if (f.open) for (const ref of f.refs) out.push({type:"ref", ref, f});
      };
      flows.filter((f) => !f.archived).forEach(runRows);
      if (sleepers.length) {
        const k = `z|${project}`, on = drawers.has(k);
        out.push({ type: "z", key: k, project, n: sleepers.length, open: on });
        if (on) for (const a of sleepers) out.push({ type: "a", a, wg: k });
      }
      const arch = flows.filter((f) => f.archived);
      if (arch.length) {
        const k = `x|${project}`, on = drawers.has(k);
        out.push({ type: "x", key: k, project, n: arch.length, open: on, flows: arch });
        if (on) arch.forEach(runRows);
      }
      return out;
    }
    return { split, items, projects: projects.keys() };
  }

  // ---------- rendering ----------
  const caret = (on) => `<span class="wg-caret" aria-hidden="true">${on ? "▾" : "▸"}</span>`;
  const runName = (g) => String(g.name || g.id);
  const prog = (g) => { const d = +g.done || 0, t = +g.total || 0; return { d, t, pct: t ? Math.round((100 * Math.min(d, t)) / t) : 0 }; };
  const countTxt = (f) => {
    const n = f.total;
    const suffix = f.unread ? L2(`미확인 ${f.unread}`, `${f.unread} unread`) : f.folded ? L2(`${f.folded}개 접힘`, `${f.folded} folded`) : "";
    return L2(`에이전트 ${n}`, `${n} agent${n === 1 ? "" : "s"}`) + (suffix ? ` · ${suffix}` : "");
  };
  const toggleBtn = (f, extra = "") => `<button type="button" class="wg-tg${extra}" data-wg-toggle="${esc(f.key)}" aria-expanded="${f.open}" aria-label="${esc(L2(`${runName(f.g)} 에이전트 ${f.open ? "접기" : "펼치기"}`, `${f.open ? "Collapse" : "Expand"} agents of ${runName(f.g)}`))}">${caret(f.open)}</button>`;
  const runTip = (f) => {
    const g = f.g, p = prog(g);
    return [`${L2("워크플로", "Workflow")} ${runName(g)} · ${stLabel(g.status)}`, p.t ? `${L2("진행", "Progress")} ${p.d}/${p.t}` : "", g.updatedAt ? `${L2("갱신", "Updated")} ${ago(g.updatedAt)}` : "",
      g.recoveryId ? `${L2("복구 실행", "Recovery run")}: ${g.recoveryName || g.recoveryId}${g.recoveryStatus ? ` · ${stLabel(g.recoveryStatus)}` : ""}` : "", g.originalId ? `${L2("원래 실행", "Original run")}: ${g.originalId}` : "",
      [...f.members, ...f.refs].map((a) => `  ${a.name}`).join("\n")].filter(Boolean).join("\n");
  };
  const refLabel = m => ({shared:L2("공유", "Shared"), pinned:L2("고정", "Pinned"), planned:L2("배정 예정", "Planned"), offline:L2("연결 대기", "Offline")})[m.reference];
  function refButton(r) {
    const m = r.ref;
    return `<button type="button" class="wg-ref" data-wg-open="${esc(r.f.g.id)}" title="${esc([m.step,m.name,m.harness,m.model,m.effort].filter(Boolean).join(" · "))}"><span data-no-i18n>${esc(m.name)}</span><small>${esc(refLabel(m))}</small></button>`;
  }
  function labelHtml(r) {
    if (r.type === "ref") return refButton(r);
    if (r.type === "w") {
      const f = r.f, g = f.g;
      return `<div class="wgrow${f.attention ? " wg-attn" : ""}${f.archived ? " wg-arch" : ""}" data-wg="${esc(f.key)}">${toggleBtn(f)}<button type="button" class="wg-name" data-wg-open="${esc(g.id)}" title="${esc(runName(g))}"><span class="wg-nt" data-no-i18n>${esc(runName(g))}</span></button><span class="fl-st fl-${tone(g.status)} wg-st">${esc(stLabel(g.status))}</span>${g.recoveryId ? `<span class="wg-rec" title="${esc(L2("복구 실행 연결됨", "Recovery run linked"))}">↻</span>` : ""}${window.adashArchiveButton(g, esc, L2)}</div>`;
    }
    return `<div class="hrow wg-drawer" data-wg="${esc(r.key)}">${drawerInner(r)}</div>`;
  }
  function drawerInner(r) {
    const on = r.open;
    const label = r.type === "z" ? L2(`잠든 세션 ${r.n}개`, `${r.n} sleeping session${r.n === 1 ? "" : "s"}`) : L2(`보관된 워크플로 ${r.n}개`, `${r.n} archived workflow${r.n === 1 ? "" : "s"}`);
    const org = r.type === "z" ? `<button type="button" class="linkish wg-org" data-wg-organize="${esc(r.project)}" title="${esc(L2("오래된 세션을 워크플로에 묶거나 일반 에이전트로 올리기", "Group old sessions into a workflow or promote them to normal agents"))}">${esc(L2("정리…", "Organize…"))}</button>` : "";
    return `<button type="button" class="wg-dtg" data-wg-drawer="${esc(r.key)}" aria-expanded="${on}">${caret(on)} ${esc(label)}</button>${org}`;
  }
  function infoHtml(r) {
    if (r.type === "ref") return `<div class="wgrow muted"><span data-no-i18n>${esc(r.ref.step)}</span> · ${esc(stLabel(r.ref.status))}</div>`;
    if (r.type !== "w") return `<div class="hrow wg-drawer"></div>`;
    const f = r.f, g = f.g, p = prog(g);
    return `<div class="wgrow" data-wg="${esc(f.key)}" data-tip="${esc(runTip(f))}">${g.needsAttention ? `<span class="wg-need">${esc(L2("확인 필요", "Needs you"))}</span>` : ""}<span class="wg-cnt">${esc(countTxt(f))}</span><span class="spacer"></span>${p.t ? `<span class="wg-bar" role="progressbar" aria-valuemin="0" aria-valuemax="${p.t}" aria-valuenow="${p.d}" aria-label="${esc(L2("진행", "Progress"))}"><i style="width:${p.pct}%"></i></span><span class="wg-prog">${p.d}/${p.t}</span>` : ""}</div>`;
  }
  // Timeline: one thin combined bar of every member's activity on the run's row.
  function svgRow(r, X, from, now) {
    const out = [];
    for (const a of r.f.members) for (const s of a.segs || []) {
      if (s.state === "offline" || s.end <= from) continue;
      const x0 = X(Math.max(s.start, from)), x1 = X(Math.min(s.end, now));
      out.push(`<rect class="wg-seg s-${esc(s.state === "waiting" ? "idle" : s.state)}" x="${x0.toFixed(1)}" y="${r.y + 12}" width="${Math.max(1, x1 - x0).toFixed(1)}" height="4" rx="2"></rect>`);
    }
    return `<g class="wg-line" data-tip="${esc(runTip(r.f))}">${out.join("")}</g>`;
  }
  function mobileHtml(it, from, now) {
    if (it.type === "ref") return refButton(it);
    if (it.type !== "w") return `<div class="mp-row mp-off mp-wgd muted small" data-wg="${esc(it.key)}">${drawerInner(it)}</div>`;
    const f = it.f, g = f.g, p = prog(g), span = now - from || 1;
    const spark = f.members.flatMap((a) => (a.segs || []).filter((s) => s.state !== "offline" && s.end > from).map((s) => `<rect class="s-${esc(s.state === "waiting" ? "idle" : s.state)}" x="${(((Math.max(s.start, from) - from) / span) * 100).toFixed(2)}" y="1" width="${Math.max(0.4, ((Math.min(s.end, now) - Math.max(s.start, from)) / span) * 100).toFixed(2)}" height="4" rx="2"></rect>`)).join("");
    return `<div class="mp-row mp-wg${f.attention ? " wg-attn" : ""}" data-wg="${esc(f.key)}">${toggleBtn(f, " m")}<span class="mp-n"><button type="button" class="wg-name m" data-wg-open="${esc(g.id)}"><span class="mp-nt" data-no-i18n>${esc(runName(g))}</span></button></span>${window.adashArchiveButton(g, esc, L2)}<span class="mp-st muted"><span class="fl-st fl-${tone(g.status)}">${esc(stLabel(g.status))}</span>${p.t ? ` ${p.d}/${p.t}` : ""} · ${esc(countTxt(f))}</span><svg class="spark" viewBox="0 0 100 6" preserveAspectRatio="none">${spark}</svg></div>`;
  }

  // Document click delegation; true when the click was ours.
  function click(e) {
    const t = e.target.closest?.("[data-wg-toggle]");
    if (t) { const k = t.dataset.wgToggle; open.has(k) ? open.delete(k) : open.add(k); save(); render(); refocus(`[data-wg-toggle="${CSS.escape(k)}"]`); return true; }
    const d = e.target.closest?.("[data-wg-drawer]");
    if (d) { const k = d.dataset.wgDrawer; drawers.has(k) ? drawers.delete(k) : drawers.add(k); render(); refocus(`[data-wg-drawer="${CSS.escape(k)}"]`); return true; }
    const o = e.target.closest?.("[data-wg-open]");
    if (o) { openRun(o.dataset.wgOpen); return true; }
    const z = e.target.closest?.("[data-wg-organize]");
    if (z) { organize(z.dataset.wgOrganize); return true; }
    return false;
  }
  // Rendering replaces the row; keep keyboard focus on the same toggle.
  const refocus = (sel) => requestAnimationFrame(() => [...document.querySelectorAll(sel)].find((el) => el.offsetParent)?.focus({ preventScroll: true }));

  return { plan, labelHtml, infoHtml, svgRow, mobileHtml, click, markWoken, isWoken };
};
