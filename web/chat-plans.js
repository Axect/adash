"use strict";
// The transcript is presentation only. Only a server-issued, identity-checked
// pending proposal can supply an action, recipient or executable plan.
window.adashChatPlans = ({ api, esc, L2, toast, current, repaint, edit, view, draft, refresh }) => {
  const card = window.adashPlanCard({ esc, L2 });
  const enc = encodeURIComponent;
  let slot = null;
  const sameTurn = (s, a) => a && a.handle === s.handle && a.identity === s.identity && a.lastHumanAt === s.turnAt;
  const active = s => slot === s && sameTurn(s, current());
  const pending = r => r.status === "approval" && r.proposal?.approved !== true && r.steps?.some(t => t.id === "confirm_plan" && t.status === "approval");
  const body = r => ({ cwd:r.cwd, plan:r.proposal.plan, proposalId:r.id, revision:r.revision });
  const quiet = {quiet:true};

  async function load(s) {
    const seq = ++s.seq;
    s.busy = true; s.preview = null; s.error = ""; s.directAllowed = false;
    repaint();
    try {
      const info = await api("GET", `/api/flows/${enc(s.id)}/chat`, undefined, quiet);
      if (!active(s) || seq !== s.seq) return;
      if (info.identity !== s.identity || info.run.automatic.originTurnAt !== s.turnAt || info.run.automatic.originHandle !== s.handle)
        throw new Error(L2("원래 세션이 바뀌었습니다.", "The original session changed."));
      s.run = info.run;
      if (!pending(s.run)) return;
      s.directAllowed = info.directAllowed;
      const preview = await api("POST", "/api/flows/preview", body(s.run), quiet);
      if (active(s) && seq === s.seq) s.preview = preview;
    } catch (e) {
      if (seq === s.seq) s.error = e.message;
    } finally {
      if (active(s) && seq === s.seq) { s.busy = false; repaint(); }
    }
  }
  function sync(hints) {
    const a = current();
    const hint = a && hints?.find(h => h.handle === a.handle && h.turnAt === a.lastHumanAt);
    if (slot && !sameTurn(slot,a)) { slot = null; repaint(); }
    if (hint && (!slot || hint.id !== slot.id || hint.revision !== slot.revision)) {
      slot = { ...hint, identity:a.identity, seq:0 };
      load(slot);
    } else if (slot && !hint && !slot.closed) {
      // A different tab made a decision. Drop all actionable controls before fetching status.
      const old = slot;
      old.closed = true; old.preview = null; old.directAllowed = false; old.seq++;
      old.busy = true; repaint();
      api("GET", `/api/flows/${enc(old.id)}`, undefined, quiet).then(r => {
        if (active(old)) old.run = r;
      }).catch(e => { old.error = e.message; }).finally(() => {
        if (active(old)) { old.busy = false; repaint(); }
      });
    }
  }
  function block() {
    const s = slot;
    if (!s || !active(s)) return null;
    const fallback = s.error ? `<p role="alert">${esc(s.error)}</p><button data-plan-act="refresh">${esc(L2("다시 확인", "Refresh"))}</button>
      <button data-plan-act="view">${esc(L2("워크플로 열기", "Open workflow"))}</button>` : esc(L2("제안 확인 중…", "Checking proposal…"));
    const html = s.run && !(s.closed && pending(s.run)) ? card(s) : `<div class="m system">${fallback}</div>`;
    return [`plan:${s.id}`,`<div class="chat-plan" data-plan-id="${esc(s.id)}" data-no-i18n>${html}</div>`];
  }
  function raw(m) {
    if (m.role !== "assistant" || m.status === "streaming" || !m.text?.trimStart().startsWith("{") || !m.text.includes('"adashProposal"')) return null;
    let v;
    try { v = JSON.parse(m.text); } catch { return null; }
    if (!/^t_[a-f0-9]{8}t_[a-f0-9]{8}$/.test(v?.adashProposal) || !Array.isArray(v.plan?.stages)) return null;
    return [m.id, `<details class="m system plan-source"><summary>${esc(L2("에이전트가 제안한 계획 원본", "Original plan from the agent"))} · ${esc(v.plan.name)}</summary><pre data-no-i18n>${esc(JSON.stringify(v,null,2))}</pre></details>`];
  }
  async function act(button) {
    const s = slot, action = button.dataset.planAct;
    if (!s || !active(s) || s.busy || button.disabled || button.closest("[data-plan-id]")?.dataset.planId !== s.id) return;
    if (action === "view") return view(s.id);
    if (action === "refresh") return load(s);
    const r = s.run;
    if (s.closed || !r || !pending(r)) return;
    if (action === "edit") return edit(r);
    if (action === "alternative") {
      const choice = r.proposal.alternatives?.[Number(button.dataset.index)];
      if (choice?.eligible && choice.plan) edit(r,choice.plan);
      return;
    }
    if (action !== "direct" && action !== "approve") return;
    if (action === "approve" && !s.preview?.digest) return;
    if (action === "direct" && (!s.directAllowed || draft())) return toast(L2("작성 중인 입력이나 첨부를 먼저 처리하세요.", "Finish any unsent text or attachments first."));
    const direct = action === "direct";
    const payload = direct ? {revision:r.revision,handle:s.handle,identity:s.identity,lang:window.ADASH_LANG} : {...body(r), digest:s.preview.digest};
    s.busy = true; s.error = ""; repaint();
    try {
      const result = await api("POST", direct ? `/api/flows/${enc(s.id)}/direct` : "/api/flows/start", payload, quiet);
      if (!active(s)) return;
      s.run = result; s.closed = true; s.preview = null; s.directAllowed = false;
      if (direct) {
        toast(result.automatic?.directStatus === "sent" ? L2("원래 대화에서 이어갑니다.", "Continuing in this chat.") : L2("전달 상태를 확인하세요. 자동 재전송하지 않습니다.", "Check delivery. No automatic resend."), 4500);
      } else toast(L2("승인한 계획을 시작했습니다.", "The approved workflow started."));
    } catch (e) {
      // A lost response is not evidence that the operation failed. Never replay a POST.
      s.preview = null; s.directAllowed = false;
      s.error = `${L2("실행 상태를 다시 확인하세요. 자동 재전송하지 않습니다.", "Refresh the status. Nothing will be resent automatically.")} ${e.message}`;
    } finally {
      s.busy = false;
      if (active(s)) repaint();
      refresh();
    }
  }
  return {sync,block,raw,act,clear:()=>{slot=null;}};
};
