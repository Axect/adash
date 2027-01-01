"use strict";
// In-chat card for an automatic workflow proposal (src/workflow/automatic.rs). Pure renderer: it returns
// one HTML string and never fetches, stores or dispatches anything. Actions are data-plan-act buttons
// (approve, edit, direct, refresh, view, alternative + data-index) that the caller wires up.
// `window.adashPlanCard({ esc, L2 })` → render({ run, preview, busy, error, directAllowed }).
window.adashPlanCard = function adashPlanCard({ esc, L2 }) {
  const arr = (v) => (Array.isArray(v) ? v : []);
  const num = (v) => (Number.isFinite(+v) ? +v : 0);
  const same = (a, b) => JSON.stringify(a) === JSON.stringify(b);
  const attr = (v) => esc(String(v ?? ""));
  // Label tables are rebuilt on each render so a language switch takes effect.
  let REASONS, STATUS, DIRECT, METRICS, KIND;

  // Reasons from optimize::arrange/compare. `con` marks a cost or a forced split, not a benefit.
  const REASONS_ = () => ({
    independent_parallel_work: [L2("서로 기다릴 필요 없는 작업을 동시에 진행합니다", "Independent tasks run at the same time"), false],
    worker_handoff: [L2("단계 사이에 다른 세션으로 결과를 넘깁니다", "Results are handed to a different session between stages"), false],
    human_checkpoint: [L2("중간에 사람이 확인하는 단계가 있습니다", "A person checks the work midway"), false],
    independent_review: [L2("결과를 따로 검토하는 단계가 있습니다", "A separate step checks the results"), false],
    repeat_review: [L2("검토가 여러 단계에 걸쳐 있습니다", "Review happens in more than one stage"), false],
    new_session_overhead: [L2("새 세션을 열어야 합니다", "New sessions have to be opened"), true],
    session_serialized: [L2("같은 세션에 맡긴 작업은 순서대로 나눴습니다", "Tasks for the same session were put in order"), true],
    parallel_limit: [L2("동시 실행 한도 때문에 단계를 나눴습니다", "Split into more stages to stay within the parallel limit"), true],
    review_group_limit: [L2("검토 그룹의 동시 검토 한도 때문에 단계를 나눴습니다", "Split to respect the review group's parallel limit"), true],
    file_conflict_or_unknown_writes: [L2("같은 파일을 쓰거나 쓰는 파일을 모르는 작업은 나눴습니다", "Tasks that write the same or unknown files were separated"), true],
    avoid_coordination_overhead: [L2("나눌 만한 작업이 없어 조율 비용만 늘어납니다", "Nothing worth splitting; coordination would only add overhead"), false],
    explicit_recipient_review_or_gate: [L2("요청에 특정 수신자·검토·승인 단계가 있어 직접 진행으로는 맞출 수 없습니다", "The request names recipients, a review or a gate that direct work cannot satisfy"), true],
    active_resource_conflict: [L2("실행 중인 워크플로와 파일이 겹칩니다", "Files overlap with a running workflow"), true],
  });
  const reasonText = (r) => REASONS[r]?.[0] || String(r);

  const STATUS_ = () => ({
    approval: L2("승인 대기", "Awaiting approval"),
    running: L2("실행 중", "Running"),
    succeeded: L2("완료", "Done"),
    failed: L2("실패", "Failed"),
    cancelled: L2("취소됨", "Cancelled"),
    paused: L2("일시 중지", "Paused"),
  });
  const DIRECT_ = () => ({
    sent: [L2("원래 세션에 한 번 진행 요청을 보냈습니다. 계획은 실행하지 않았습니다.", "Asked the original session once to continue. The plan was not run."), "ok"],
    uncertain: [L2("진행 요청이 전달됐는지 확인하지 못했습니다. 다시 보내기 전에 원래 세션을 확인하세요.", "Could not confirm the follow-up arrived. Check the original session before sending again."), "warn"],
    held: [L2("원래 세션에 전달하지 못했습니다. 계획을 닫았으며 자동 재전송하지 않습니다.", "The follow-up was not sent. The plan is closed and will not be retried."), "warn"],
    failed: [L2("원래 세션에 진행 요청을 보내지 못했습니다. 아무것도 시작되지 않았습니다.", "Could not send the follow-up to the original session. Nothing started."), "err"],
  });

  // Counts from optimize::Metrics. Only real counts, never time or cost estimates.
  const METRICS_ = () => [
    ["stages", L2("단계", "stages")],
    ["tasks", L2("작업", "tasks")],
    ["newSessions", L2("새 세션", "new sessions")],
    ["handoffs", L2("인계", "handoffs")],
    ["reviews", L2("검토", "reviews")],
    ["humanGates", L2("사람 확인", "human checks")],
  ];
  const metricsOf = (plan) => {
    const st = arr(plan?.stages);
    const rows = st.flat();
    return {
      stages: st.length,
      tasks: rows.length,
      parallelTasks: st.reduce((n, s) => n + Math.max(0, arr(s).filter((t) => t?.type === "agent").length - 1), 0),
      newSessions: rows.filter((t) => t?.type === "agent" && (t.profile || t.launch)).length,
      reviews: rows.filter((t) => t?.verify).length,
      humanGates: rows.filter((t) => t?.type === "approval" || t?.type === "question").length,
    };
  };
  const chips = (m) => METRICS.filter(([k]) => num(m?.[k]) > 0).map(([k, l]) => `<span class="pc-chip">${esc(l)} <b>${num(m[k])}</b></span>`).join("");

  // Recipient of one task: preview step (actual bound session/profile) first, then the plan row.
  function who(row, step) {
    if (row?.type === "approval" || row?.type === "question") return { kind: "human", label: L2("사용자", "You"), model: "" };
    const p = step?.profile && typeof step.profile === "object" ? step.profile : null;
    if (p) {
      const fresh = /^fresh-/.test(p.id || "");
      return {
        kind: "new",
        label: fresh ? L2("새 세션", "New session") : p.name || p.id,
        sub: fresh ? p.harness || "" : L2("저장된 프로필로 새 세션", "New session from a saved profile"),
        model: [p.model || L2("기본 모델", "default model"), p.effort].filter(Boolean).join(" · "),
        role: p.role || "",
        instructions: p.instructions || "",
      };
    }
    if (step?.handle || step?.agentName) return { kind: "live", label: step.agentName || step.handle, model: step.model || L2("모델 미확인", "model not reported") };
    if (row?.launch) return { kind: "new", label: L2("새 세션", "New session"), sub: row.launch.harness || "", model: [row.launch.model, row.launch.effort].filter(Boolean).join(" · ") };
    if (row?.profile) return { kind: "new", label: row.profile, sub: L2("저장된 프로필로 새 세션", "New session from a saved profile"), model: "" };
    return { kind: "live", label: row?.agent || "?", sub: "", model: "" };
  }
  const KIND_ = () => ({ live: L2("열린 세션", "open session"), new: L2("새로 열기", "opens new"), human: L2("사람", "human") });

  function task(row, step, si, ti) {
    const w = who(row, step);
    const human = w.kind === "human";
    const type = row?.verify ? L2("검토", "Check") : row?.type === "question" ? L2("질문", "Question") : row?.type === "approval" ? L2("승인", "Approval") : L2("작업", "Task");
    const prompt = String(step?.prompt ?? row?.prompt ?? "");
    const firstLine = prompt.replace(/^Verify the preceding results independently\. Do not edit files\. Report findings with supporting evidence\. /, "").split("\n")[0];
    const profile = w.role || w.instructions
      ? `<details class="pc-more"><summary>${esc(L2("프로필 역할·지침", "Profile role and instructions"))}</summary>${w.role ? `<div class="pc-kv"><span>${esc(L2("역할", "Role"))}</span><b data-no-i18n>${esc(w.role)}</b></div>` : ""}${w.instructions ? `<pre class="pc-pre" data-no-i18n>${esc(w.instructions)}</pre>` : `<p class="pc-dim">${esc(L2("추가 지침 없음", "No extra instructions"))}</p>`}</details>`
      : "";
    return `<li class="pc-task ${human ? "human" : row?.verify ? "check" : ""}">
  <div class="pc-task-h"><span class="pc-badge ${w.kind}">${esc(type)}</span><b class="pc-who" data-no-i18n title="${attr(step?.handle)}">${esc(w.label)}</b>${human ? "" : `<span class="pc-kind">${esc(KIND[w.kind])}</span>`}${w.model ? `<code class="pc-model" data-no-i18n>${esc(w.model)}</code>` : ""}${w.sub ? `<span class="pc-dim" data-no-i18n>${esc(w.sub)}</span>` : ""}</div>
  <p class="pc-line" data-no-i18n>${esc(firstLine)}</p>
  <details class="pc-more"><summary>${esc(human ? L2("확인 내용 전체", "Full question") : L2("보낼 지시 전체", "Full instructions sent"))} <span class="pc-dim">${esc(`#${si + 1}.${ti + 1}`)}</span></summary><pre class="pc-pre" data-no-i18n>${esc(prompt)}</pre></details>
  ${profile}
</li>`;
  }

  function stages(plan, preview) {
    const bySteps = new Map(arr(preview?.steps).map((s) => [s?.id, s]));
    const st = arr(plan?.stages);
    return `<ol class="pc-stages">${st.map((stage, si) => {
      const rows = arr(stage);
      const par = rows.length > 1;
      const head = si === 0 ? L2("바로 시작", "Starts first") : L2(`${si}단계가 모두 끝나면`, `After stage ${si} finishes`);
      return `<li class="pc-stage"><div class="pc-stage-h"><span class="pc-n">${si + 1}</span><span>${esc(head)}</span>${par ? `<span class="pc-par">${esc(L2(`${rows.length}개 동시`, `${rows.length} in parallel`))}</span>` : ""}</div>
<ul class="pc-tasks ${par ? "par" : ""}">${rows.map((row, ti) => task(row, bySteps.get(`q${si + 1}_${ti + 1}`), si, ti)).join("")}</ul></li>`;
    }).join("")}</ol>`;
  }

  // Concrete differences against the proposed plan, from the counts only.
  function tradeoff(m, base) {
    const out = [];
    for (const [k, l] of METRICS) {
      if (m?.[k] == null || base?.[k] == null) continue;
      const d = num(m[k]) - num(base[k]);
      if (d) out.push(`${l} ${d > 0 ? "+" : "−"}${Math.abs(d)}`);
    }
    return out.length ? out.join(", ") : L2("개수는 같고 배정만 다릅니다", "Same counts, different assignments");
  }

  function alternatives(run, current, base, canAct, busy) {
    const alts = arr(run?.proposal?.alternatives);
    const items = alts.map((a, i) => {
      if (a?.kind === "direct") {
        const why = arr(a.reasons).map(reasonText).join(" · ");
        return `<li class="pc-alt"><div class="pc-alt-h"><b>${esc(L2("직접 진행", "Work directly"))}</b><span class="pc-dim">${esc(a.eligible ? L2("원래 세션이 혼자 계속", "The original session continues alone") : L2("이 요청에는 맞지 않음", "Does not fit this request"))}</span></div>${why ? `<p class="pc-dim">${esc(why)}</p>` : ""}</li>`;
      }
      if (a?.kind !== "workflow" || !a.plan) return "";
      const isCur = same(a.plan, current);
      const m = a.metrics || metricsOf(a.plan);
      const why = arr(a.reasons).map(reasonText).join(" · ");
      return `<li class="pc-alt ${isCur ? "cur" : ""}"><div class="pc-alt-h"><b>${esc(isCur ? L2("제안된 계획", "Proposed plan") : L2(`대안 ${i}`, `Alternative ${i}`))}</b>${isCur ? "" : `<span class="pc-delta">${esc(tradeoff(m, base))}</span>`}</div>
<div class="pc-chips">${chips(m)}</div>${why ? `<p class="pc-dim">${esc(why)}</p>` : ""}${!isCur && canAct ? `<button type="button" data-plan-act="alternative" data-index="${i}"${busy ? " disabled" : ""}>${esc(L2("이 대안으로 편집", "Edit this alternative"))}</button>` : ""}</li>`;
    }).filter(Boolean);
    if (items.length < 2) return "";
    return `<details class="pc-sec pc-alts"><summary>${esc(L2(`다른 방법 ${items.length - 1}개 비교`, items.length === 2 ? "Compare the alternative" : `Compare ${items.length - 1} alternatives`))}</summary><ul>${items.join("")}</ul></details>`;
  }

  return function render({ run, preview, busy, error, directAllowed } = {}) {
    [REASONS, STATUS, DIRECT, METRICS, KIND] = [REASONS_(), STATUS_(), DIRECT_(), METRICS_(), KIND_()];
    const r = run || {};
    const auto = r.automatic || {};
    const prop = r.proposal || {};
    const plan = prop.plan || {};
    const pending = r.status === "approval" && !prop.approved;
    const direct = DIRECT[auto.directStatus];
    const canAct = pending && !auto.directStatus;
    const base = auto.metrics || metricsOf(plan);
    const origin = auto.originName || auto.originHandle || L2("이 세션", "this session");
    const par = num(preview?.maxParallel);
    const reasons = arr(auto.reasons);
    const pros = reasons.filter((x) => !REASONS[x]?.[1]);
    const cons = reasons.filter((x) => REASONS[x]?.[1]);
    const dis = busy ? " disabled" : "";
    const status = direct ? L2("직접 진행", "Direct") : STATUS[r.status] || r.status || "";

    const compare = `<div class="pc-vs">
  <div><span class="pc-lbl">${esc(L2("그냥 진행하면", "Without a workflow"))}</span><p>${esc(L2(`${origin} 세션에서 혼자 진행합니다.`, `${origin} handles the request alone.`))}</p></div>
  <div><span class="pc-lbl">${esc(L2("제안", "Proposed"))}</span><p>${esc(L2(`${num(base.stages)}단계 · 작업 ${num(base.tasks)}개로 나눠 진행합니다.`, `Split into ${num(base.stages)} stages and ${num(base.tasks)} tasks.`))}${par > 1 ? ` ${esc(L2(`동시에 최대 ${par}개.`, `Up to ${par} at once.`))}` : ""}</p></div>
</div>`;

    const why = reasons.length
      ? `<div class="pc-sec"><h4>${esc(L2("제안 이유", "Why this plan"))}</h4><ul class="pc-why">${pros.map((x) => `<li>${esc(reasonText(x))}</li>`).join("")}${cons.map((x) => `<li class="con">${esc(reasonText(x))}</li>`).join("")}</ul></div>`
      : "";

    const notes = [];
    if (error && pending) notes.push(`<div class="pc-alert err" role="alert" data-no-i18n>${esc(error)}</div>`);
    if (direct) notes.push(`<div class="pc-alert ${direct[1]}" role="status">${esc(direct[0])}</div>`);
    if (pending && !preview && !busy && !error) notes.push(`<div class="pc-alert warn" role="status">${esc(L2("담당자를 확인할 수 없습니다. 배정을 다시 확인하세요.", "Could not confirm recipients. Review assignments again."))}</div>`);
    if (auto.edited) notes.push(`<div class="pc-alert info">${esc(L2("처음 제안에서 편집된 계획입니다.", "This plan was edited from the original proposal."))}</div>`);

    let actions = "";
    if (canAct) {
      const approve = preview?.digest
        ? `<button type="button" class="primary" data-plan-act="approve"${dis} title="${attr(L2("위 배정과 지시 그대로 워크플로를 시작합니다", "Start the workflow with exactly these assignments and instructions"))}">${esc(L2("승인 후 실행", "Approve and run"))}</button>`
        : "";
      const directBtn = directAllowed
        ? `<button type="button" data-plan-act="direct"${dis} title="${attr(L2("계획 없이 원래 세션에 한 번만 계속하라고 알립니다. 안전성 검토나 계획 승인이 아닙니다", "Tell the original session once to continue on its own. This is not a safety review or plan approval"))}">${esc(L2("그냥 진행", "Just proceed"))}</button>`
        : "";
      actions = `<div class="pc-acts">${approve}<button type="button" data-plan-act="edit"${dis}>${esc(L2("계획 수정", "Edit plan"))}</button>${directBtn}<button type="button" data-plan-act="refresh"${dis}>${esc(L2("다시 확인", "Refresh"))}</button><span class="pc-sp"></span><button type="button" class="pc-link" data-plan-act="view">${esc(L2("워크플로 열기", "Open workflow"))}</button></div>
<p class="pc-foot">${esc(directAllowed
        ? L2(`승인 전에는 아무것도 시작되지 않습니다. '그냥 진행'은 계획을 버리고 ${origin}에게 한 번만 계속하라고 알립니다.`, `Nothing starts before approval. "Just proceed" drops the plan and tells ${origin} once to continue.`)
        : L2("승인 전에는 아무것도 시작되지 않습니다. '그냥 진행'은 원래 세션의 대화에서만 쓸 수 있습니다.", "Nothing starts before approval. \"Just proceed\" is only available in the original session's chat."))}</p>`;
    } else if (r.id) {
      actions = `<div class="pc-acts"><button type="button" class="pc-link" data-plan-act="view">${esc(L2("워크플로 열기", "Open workflow"))}</button></div>`;
    }

    return `<section class="pc${pending ? "" : " done"}" data-plan-card data-run="${attr(r.id)}" aria-busy="${busy ? "true" : "false"}">
<header class="pc-head"><span class="pc-tag">${esc(L2("AI 작업 계획 제안", "AI plan suggestion"))}</span>${status ? `<span class="pc-status ${attr(r.status)}">${esc(status)}</span>` : ""}</header>
<h3 class="pc-title" data-no-i18n>${esc(plan.name || r.name || "")}</h3>
${notes.join("")}
${pending ? `${compare}
<div class="pc-chips">${chips(base)}</div>
${why}
<div class="pc-sec"><h4>${esc(L2("진행 순서", "Order of work"))}</h4>${stages(plan, preview)}</div>
${alternatives(r, plan, base, canAct, busy)}` : ""}
${actions}
</section>`;
  };
};
