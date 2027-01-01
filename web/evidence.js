"use strict";
// Present the worker's own conclusions, never infer a verdict from job success.
window.adashEvidence = ({ esc, L2 }) => {
  const fields = [
    ["decision", "판정", "Decision"], ["verdict", "판정", "Verdict"], ["conclusion", "결론", "Conclusion"],
    ["summary", "요약", "Summary"], ["answer", "답변", "Answer"], ["scope", "실행 범위", "Scope"],
    ["limitations", "한계", "Limitations"], ["risks", "위험", "Risks"], ["warnings", "주의 사항", "Warnings"],
    ["recommendation", "담당자 제안", "Recommendation"], ["next", "다음 작업", "Next steps"],
    ["findings", "확인한 사항", "Findings"], ["checks", "검증 결과", "Checks"], ["verification", "검증 결과", "Verification"],
    ["metrics", "측정값", "Metrics"], ["design", "비교 방법", "Design"], ["results", "결과", "Results"],
  ];
  const label = k => k.replaceAll("_", " ").replace(/([a-z])([A-Z])/g, "$1 $2");
  const encode = encodeURIComponent;
  const isObject = x => x && typeof x === "object" && !Array.isArray(x);
  function value(v, depth = 0) {
    if (v == null) return "";
    if (typeof v !== "object") return `<span class="ev-text">${esc(String(v))}</span>`;
    if (depth > 3) return `<details><summary>${esc(L2("세부 값", "Values"))}</summary><pre>${esc(JSON.stringify(v, null, 2))}</pre></details>`;
    if (Array.isArray(v)) {
      if (!v.length) return esc(L2("없음", "None"));
      const rows = v.slice(0, 30);
      if (rows.every(isObject)) {
        const cols = [...new Set(rows.flatMap(r => Object.keys(r)))];
        if (cols.length && cols.length <= 8 && rows.every(r => Object.values(r).every(x => x == null || typeof x !== "object"))) {
          return `<div class="ev-table"><table><thead><tr>${cols.map(k => `<th>${esc(label(k))}</th>`).join("")}</tr></thead><tbody>${rows.map(r => `<tr>${cols.map(k => `<td>${Object.hasOwn(r, k) ? value(r[k]) : ""}</td>`).join("")}</tr>`).join("")}</tbody></table></div>` + overflow(v.length);
        }
      }
      return `<ul>${rows.map(r => `<li>${value(r, depth + 1)}</li>`).join("")}</ul>` + overflow(v.length);
    }
    const pairs = Object.entries(v);
    return `<dl>${pairs.slice(0, 30).map(([k, x]) => `<dt>${esc(label(k))}</dt><dd>${value(x, depth+1)}</dd>`).join("")}</dl>` + overflow(pairs.length);
  }
  const overflow = n => n > 30 ? `<p>${esc(L2(`처음 30개만 표시합니다. 전체 ${n}개는 원본에서 확인하세요.`, `Showing 30 of ${n}. See the original for all entries.`))}</p>` : "";
  const files = ["files", "artifacts", "figure", "pdf", "protocol"];
  function artifacts(run, s, obj) {
    const paths = new Set();
    const collect = v => {
      if (typeof v === "string" && /\.[a-z0-9]{1,10}$/i.test(v) && !/[\n\r]/.test(v)) paths.add(v);
      else if (v && typeof v === "object") Object.values(v).forEach(collect);
    };
    files.forEach(k => collect(obj[k]));
    if (!paths.size) return "";
    const items = [...paths], url = p => `/api/flows/${encode(run.id)}/artifact?step=${encode(s.id)}&path=${encode(p)}`;
    const raster = p => /\.(png|jpe?g|webp|gif)$/i.test(p);
    const link = p => {
      const name = esc(p.split("/").at(-1));
      if (!/\.(png|jpe?g|webp|gif|pdf|txt|md|markdown|json|csv|tsv)$/i.test(p)) return `<code>${esc(p)}</code>`;
      return `<a href="${esc(url(p))}" target="_blank" rel="noopener noreferrer" title="${esc(p)}">${name}</a>`;
    };
    const img = items.find(raster), docs = items.filter(p => /\.pdf$/i.test(p));
    const more = items.filter(p => p !== img && !docs.includes(p));
    return `<div class="ev-files"><b>${esc(L2("결과 자료", "Evidence files"))}</b>${docs.map(link).join("")}${img ? link(img) : ""}</div>
      ${img ? `<a class="ev-figure" href="${esc(url(img))}" target="_blank" rel="noopener noreferrer"><img loading="lazy" src="${esc(url(img))}" alt="${esc(img.split("/").at(-1))}"></a>` : ""}
      ${more.length ? `<details><summary>${esc(L2(`추가 파일 ${more.length}개`, `${more.length} more files`))}</summary><div class="ev-files">${more.map(link).join("")}</div></details>` : ""}`;
  }
  return (run, s) => {
    const data = s.result, obj = isObject(data) ? data : { answer: data };
    const shown = new Set();
    const sections = fields.map(([key, ko, en]) => {
      if (!Object.hasOwn(obj,key) || obj[key] == null || obj[key] === "") return "";
      shown.add(key);
      return `<div class="ev-section ev-${key}"><b>${esc(L2(ko,en))}</b><div>${value(obj[key])}</div></div>`;
    }).join("");
    const attachments = artifacts(run, s, obj);
    const rest = Object.entries(obj).filter(([k,v]) => !shown.has(k) && v != null && !(attachments && files.includes(k) && (typeof v === "string" || ["files","artifacts"].includes(k))));
    const extra = rest.length ? value(Object.fromEntries(rest)) : "";
    return `<article class="fl-evidence" data-no-i18n>
      <header>${esc(s.agentName || s.profile?.name || s.agent || s.id)} · ${esc(L2("제출한 결과", "Reported result"))}</header>
      ${sections}${attachments}
      ${extra && sections ? `<details><summary>${esc(L2("세부 결과와 측정값", "More results and measurements"))}</summary>${extra}</details>` : extra}
      <details class="ev-raw"><summary>${esc(L2("원본 JSON", "Original JSON"))}</summary><pre>${esc(JSON.stringify(data, null, 2))}</pre></details></article>`;
  };
};
