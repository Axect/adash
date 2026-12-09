// Resize stress test for the board: 61 window-width changes, then how long until layout settles.
// Reports forced layouts (CDP LayoutCount), script/layout time and the time from the last resize
// until no layout happened for 300 ms.
//
//   npm i --no-save puppeteer-core
//   CHROME=/usr/bin/chromium node scripts/perf_resize.mjs [URL]   # default http://127.0.0.1:7878/
//
// Read-only: it only resizes the viewport of its own browser.
import puppeteer from "puppeteer-core";

export async function measure(page, { steps = 61, height = 900 } = {}) {
  const cdp = await page.target().createCDPSession();
  await cdp.send("Performance.enable");
  const metrics = async () => Object.fromEntries((await cdp.send("Performance.getMetrics")).metrics.map((m) => [m.name, m.value]));
  const widths = Array.from({ length: steps }, (_, i) => 900 + Math.round(600 * Math.abs(Math.sin(i / 4))));
  const before = await metrics();
  const t0 = Date.now();
  for (const w of widths) {
    await page.setViewport({ width: w, height });
    await new Promise((r) => setTimeout(r, 16));
  }
  const tResize = Date.now() - t0;
  // settle: LayoutCount stops changing for 300 ms
  const tLast = Date.now();
  let prev = (await metrics()).LayoutCount, quietSince = Date.now(), settled = 0;
  while (Date.now() - tLast < 5000) {
    await new Promise((r) => setTimeout(r, 25));
    const n = (await metrics()).LayoutCount;
    if (n !== prev) { prev = n; quietSince = Date.now(); }
    else if (Date.now() - quietSince >= 300) { settled = quietSince - tLast; break; }
  }
  const after = await metrics();
  return {
    resizes: steps,
    nodes: await page.evaluate(() => document.getElementsByTagName("*").length),
    resizeLoopMs: tResize,
    layouts: after.LayoutCount - before.LayoutCount,
    layoutMs: Math.round((after.LayoutDuration - before.LayoutDuration) * 1000),
    scriptMs: Math.round((after.ScriptDuration - before.ScriptDuration) * 1000),
    settleMsAfterLastResize: settled,
  };
}

if (import.meta.url === `file://${process.argv[1]}`) {
  const url = process.argv[2] || "http://127.0.0.1:7878/";
  const browser = await puppeteer.launch({ executablePath: process.env.CHROME || "/usr/bin/chromium", headless: true });
  const page = await browser.newPage();
  await page.setViewport({ width: 1400, height: 900 });
  await page.goto(url, { waitUntil: "networkidle2" });
  await new Promise((r) => setTimeout(r, 3000));
  console.log(JSON.stringify(await measure(page), null, 2));
  await browser.close();
}
