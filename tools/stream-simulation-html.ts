// stream-simulation-html.ts — standalone HTML/SVG report for stream-simulation.ts.
// All selectors work offline with embedded data.
import { tinyCharts, tinyCss, tinyJs } from "./tiny-charts";
import type { SimulationReport } from "./stream-simulation.ts";

const GIB = 1024 * 1024 * 1024;
const gib = (b: number) => b / GIB;
const f2 = (b: number) => `${gib(b).toFixed(2)} GiB`;
const esc = (s: string) => s.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;");
const fmtSec = (s: number) => (!Number.isFinite(s) ? "∞" : s < 60 ? `${s.toFixed(1)} s` : s < 3600 ? `${(s / 60).toFixed(1)} min` : `${(s / 3600).toFixed(2)} h`);

interface Pt { x: number; y: number }

function lineChart(opts: {
  width: number; height: number; padL: number; padB: number;
  xMax: number; yMax: number; yTicks: number[];
  series: Array<{ pts: Pt[]; color: string; width?: number; dash?: boolean }>;
  yLabel: (v: number) => string;
  title: string;
}): string {
  const { width: W, height: H, padL, padB } = opts;
  const iw = W - padL - 16;
  const ih = H - padB - 34;
  const X = (v: number) => padL + (v / Math.max(1, opts.xMax)) * iw;
  const Y = (v: number) => 26 + ih - (v / Math.max(1e-9, opts.yMax)) * ih;
  const grid = opts.yTicks.map((t) => `
    <line x1="${padL}" y1="${Y(t)}" x2="${padL + iw}" y2="${Y(t)}" stroke="#26314a" stroke-width="1"/>
    <text x="${padL - 6}" y="${Y(t) + 4}" fill="#8fa3c8" font-size="11" text-anchor="end">${esc(opts.yLabel(t))}</text>`).join("");
  const lines = opts.series.map((s) => {
    const d = s.pts.map((p, i) => `${i === 0 ? "M" : "L"}${X(p.x).toFixed(1)},${Y(p.y).toFixed(1)}`).join(" ");
    const dots = s.pts.map((p) => `<circle cx="${X(p.x).toFixed(1)}" cy="${Y(p.y).toFixed(1)}" r="3" fill="${s.color}"><title>${esc(opts.title)}: ${esc(opts.yLabel(p.y))}</title></circle>`).join("");
    return `<path d="${d}" fill="none" stroke="${s.color}" stroke-width="${s.width ?? 2.5}" ${s.dash ? 'stroke-dasharray="7 5"' : ""}/>${dots}`;
  }).join("");
  return `<svg viewBox="0 0 ${W} ${H}" role="img" aria-label="${esc(opts.title)}" style="width:100%;height:auto;display:block">
    <rect x="0" y="0" width="${W}" height="${H}" fill="#0d1424" rx="10"/>
    <text x="${padL}" y="18" fill="#dbe6fb" font-size="14" font-weight="600">${esc(opts.title)}</text>
    ${grid}${lines}
    <line x1="${padL}" y1="${26 + ih}" x2="${padL + iw}" y2="${26 + ih}" stroke="#45597d" stroke-width="1.5"/>
  </svg>`;
}

/** Compact before (red) vs after (green) paired bars for MEASURED benchmarks.
 *  Rows with lo/hi draw a range bar; rows with value draw a fixed bar. */
function pairBars(title: string, rows: Array<{ label: string; before: number; after: number; beforeHi?: number; afterHi?: number; fmt: (v: number) => string }>): string {
  const W = 920, rowH = 44, H = 52 + rows.length * rowH;
  const max = Math.max(1e-9, ...rows.flatMap((r) => [r.before, r.beforeHi ?? r.before, r.after, r.afterHi ?? r.after]));
  const x0 = 210, x1 = W - 180;
  const X = (v: number) => x0 + (v / max) * (x1 - x0);
  const body = rows.map((r, i) => {
    const y = 44 + i * rowH;
    const bHi = r.beforeHi ?? r.before, aHi = r.afterHi ?? r.after;
    const isRangeB = r.beforeHi !== undefined && r.beforeHi !== r.before;
    const isRangeA = r.afterHi !== undefined && r.afterHi !== r.after;
    const bw0 = isRangeB ? X(r.before) : x0, bW = Math.max(2, X(bHi) - bw0);
    const aw0 = isRangeA ? X(r.after) : x0, aW = Math.max(2, X(aHi) - aw0);
    const bTxt = r.beforeHi && r.beforeHi !== r.before ? `${r.fmt(r.before)}–${r.fmt(bHi)}` : r.fmt(r.before);
    const aTxt = r.afterHi && r.afterHi !== r.after ? `${r.fmt(r.after)}–${r.fmt(aHi)}` : r.fmt(r.after);
    return `<text x="202" y="${y + 13}" fill="#dbe6fb" font-size="12" text-anchor="end">${esc(r.label)}</text>
      <rect x="${bw0.toFixed(1)}" y="${y}" width="${bW.toFixed(1)}" height="11" rx="3" fill="#e0655f"><title>Before: ${esc(bTxt)}</title></rect>
      <text x="${(bw0 + bW + 6).toFixed(1)}" y="${y + 10}" fill="#f0a49e" font-size="11">${esc(bTxt)}</text>
      <rect x="${aw0.toFixed(1)}" y="${y + 15}" width="${aW.toFixed(1)}" height="11" rx="3" fill="#5fd68a"><title>After: ${esc(aTxt)}</title></rect>
      <text x="${(aw0 + aW + 6).toFixed(1)}" y="${y + 25}" fill="#9fe8bb" font-size="11">${esc(aTxt)}</text>`;
  }).join("");
  return `<svg viewBox="0 0 ${W} ${H}" role="img" aria-label="${esc(title)}" style="width:100%;height:auto;display:block;margin:10px 0">
    <rect x="0" y="0" width="${W}" height="${H}" fill="#0d1424" rx="10"/>
    <text x="16" y="22" fill="#dbe6fb" font-size="14" font-weight="600">${esc(title)}</text>
    <text x="16" y="38" fill="#f0a49e" font-size="11">■ before</text><text x="92" y="38" fill="#9fe8bb" font-size="11">■ after</text>
    ${body}</svg>`;
}

function niceTicks(max: number, count = 4): number[] {
  if (!(max > 0)) return [0];
  const raw = max / count;
  const mag = 10 ** Math.floor(Math.log10(raw));
  const step = [1, 2, 2.5, 5, 10].map((m) => m * mag).find((s) => s >= raw) ?? 10 * mag;
  const out: number[] = [];
  for (let v = 0; v <= max * 1.0001; v += step) out.push(v);
  return out;
}

export function renderSimulationHtml(r: SimulationReport): string {
  const inv = r.inventory;
  const phases = r.tiny.phases;
  const stockGiB = gib(r.stock.installBytes);
  const tinyPeakGiB = gib(r.tiny.peakDiskBytes);

  // --- disk timeline chart (full scale + tiny zoom) ---
  const diskPts: Pt[] = phases.map((p) => ({ x: p.step, y: gib(p.diskOccupancyBytes) }));
  const stockPts: Pt[] = [{ x: 0, y: stockGiB }, { x: phases.length + 1, y: stockGiB }];
  const diskFull = lineChart({
    width: 920, height: 300, padL: 92, padB: 34, xMax: phases.length + 1,
    yMax: stockGiB * 1.08, yTicks: niceTicks(stockGiB * 1.08).map((v) => Math.round(v)),
    series: [
      { pts: stockPts, color: "#e0655f", dash: true, width: 2 },
      { pts: diskPts, color: "#5fd68a" },
    ],
    yLabel: (v) => `${Math.round(v)} GiB`,
    title: `Disk occupied — stock (${f2(r.stock.installBytes)}) vs Tiny (peak ${f2(r.tiny.peakDiskBytes)})`,
  });
  const zoomMax = Math.max(tinyPeakGiB * 1.25, 1);
  const diskZoom = lineChart({
    width: 920, height: 250, padL: 92, padB: 34, xMax: phases.length + 1,
    yMax: zoomMax, yTicks: niceTicks(zoomMax),
    series: [{ pts: diskPts, color: "#5fd68a" }],
    yLabel: (v) => `${v.toFixed(1)}`,
    title: `Tiny disk timeline, zoomed (GiB on disk; core ${f2(r.tiny.coreInstallBytes)} + L2 ring file ≤ ${r.tiny.cacheMiB} MiB wire)`,
  });

  // --- cumulative download chart ---
  const cumPts: Pt[] = [{ x: 0, y: 0 }, ...phases.map((p) => ({ x: p.step, y: gib(p.cumulativeDownloadBytes) }))];
  const cumMax = Math.max(stockGiB, gib(r.tiny.totalDownloadBytes)) * 1.05;
  const cumChart = lineChart({
    width: 920, height: 300, padL: 92, padB: 34, xMax: phases.length + 1,
    yMax: cumMax, yTicks: niceTicks(cumMax).map((v) => Math.round(v)),
    series: [
      { pts: [{ x: 0, y: stockGiB }, { x: phases.length + 1, y: stockGiB }], color: "#e0655f", dash: true, width: 2 },
      { pts: cumPts, color: "#5fb8d6" },
    ],
    yLabel: (v) => `${Math.round(v)} GiB`,
    title: `Cumulative wire download — stock install (dashed, before any session) vs Tiny sessions (${f2(r.tiny.totalDownloadBytes)} wire across both sessions)`,
  });

  // --- per-map bars ---
  const firstVisit = new Map<string, number>();
  for (const p of phases) {
    if (p.map && (p.phase === "travel" || p.phase === "base")) firstVisit.set(p.map, (firstVisit.get(p.map) ?? 0) + p.downloadBytes);
  }
  const bw = 920;
  const rowH = 26;
  const bh = rowH * inv.maps.length + 48;
  const maxFoot = Math.max(1, ...inv.maps.map((m) => gib(m.footprintBytes)));
  const bx = (v: number) => 150 + (v / maxFoot) * (bw - 330);
  const bars = inv.maps.map((m, i) => {
    const y = 36 + i * rowH;
    const fw = Math.max(1.5, bx(gib(m.footprintBytes)) - 150);
    const dw = Math.max(1.5, bx(gib(firstVisit.get(m.map) ?? 0)) - 150);
    return `<text x="142" y="${y + 15}" fill="#dbe6fb" font-size="12" text-anchor="end">${esc(m.map)}</text>
      <rect x="150" y="${y + 2}" width="${fw}" height="9" rx="3" fill="#e0655f"><title>${esc(m.map)} stock footprint on disk (raw) ${f2(m.footprintBytes)} (${esc(m.source)})</title></rect>
      <rect x="150" y="${y + 13}" width="${dw}" height="9" rx="3" fill="#5fd68a"><title>${esc(m.map)} first-visit Tiny wire download ${f2(firstVisit.get(m.map) ?? 0)}</title></rect>
      <text x="${152 + fw}" y="${y + 10}" fill="#f0a49e" font-size="10.5">${gib(m.footprintBytes).toFixed(1)} GiB</text>
      <text x="${152 + dw}" y="${y + 21}" fill="#9fe8bb" font-size="10.5">${gib(firstVisit.get(m.map) ?? 0).toFixed(2)} GiB</text>`;
  }).join("");
  const mapChart = `<svg viewBox="0 0 ${bw} ${bh}" role="img" aria-label="Per-map stock footprint vs first-visit download" style="width:100%;height:auto;display:block">
    <rect x="0" y="0" width="${bw}" height="${bh}" fill="#0d1424" rx="10"/>
    <text x="16" y="20" fill="#dbe6fb" font-size="14" font-weight="600">Per-map footprint on disk (stock raw, red) vs first-visit wire download (Tiny, green)</text>
    ${bars}</svg>`;

  // --- tables ---
  const presetRows = r.presets.map((p) => `<tr>
    <td>${p.mbps}</td><td>${fmtSec(p.stockInstallSeconds)}</td><td>${fmtSec(p.tinyCoreInstallSeconds)}</td>
    <td>${fmtSec(p.tinyToFirstMapSeconds)}</td><td>${fmtSec(p.tinyFullTourSeconds)}</td><td>${fmtSec(p.tinyTwoSessionsSeconds)}</td></tr>`).join("");
  const phaseRows = phases.map((p) => `<tr>
    <td>${p.step}</td><td>${esc(p.phase)}</td><td>${esc(p.map ?? "—")}</td>
    <td>${f2(p.downloadBytes)}</td><td data-bytes="${p.downloadBytes}"></td><td data-bytes="${p.cumulativeDownloadBytes + r.tiny.coreInstallBytes}"></td><td>${f2(p.ramHitBytes)}</td><td>${f2(p.l2HitBytes)}</td><td>${p.l2Evictions}</td>
    <td>${f2(p.cumulativeDownloadBytes)}</td><td>${f2(p.diskOccupancyBytes)}</td><td>${f2(p.ramOccupancyBytes)}</td></tr>`).join("");
  const mapRows = inv.maps.map((m) => `<tr><td>${esc(m.map)}</td><td>${f2(m.measuredBytes)}</td><td>${f2(m.footprintBytes)}</td>
    <td>${esc(m.source)}</td><td>${f2(firstVisit.get(m.map) ?? 0)}</td></tr>`).join("");
  const depotRows = inv.depots.map((d) => `<tr><td>${esc(d.depotId)}</td><td>${esc(d.dlcAppId ?? "—")}</td><td>${f2(d.sizeBytes)}</td></tr>`).join("");
  const sensRows = r.sensitivity.map((s) => `<tr><td>${s.cacheMiB}</td><td>${f2(s.firstSessionDownloadBytes)}</td>
    <td>${f2(s.totalDownloadBytes)}</td><td>${s.evictions}</td><td>${f2(s.peakDiskBytes)}</td></tr>`).join("");
  const a = r.assumptions;
  const assumptionRows = [
    ["Wire ratio (Zstd wire bytes ÷ raw footprint bytes; measured ASE 2.56x)", `${a.wireRatio.toFixed(3)}`],
    ["Travel working set (share of map footprint fetched on arrival)", `${a.travelFraction * 100}%`],
    ["Base-area additional share (disjoint blocks)", `${a.baseFraction * 100}%`],
    ["Startup shared working set (raw)", `${a.startupWorkingSetMiB} MiB`],
    ["Origin block size (ark-stream ORIGIN_BLOCK_SIZE, raw)", `${a.originBlockKiB} KiB`],
    ["Simulation accounting block (raw; 16 origin blocks, bounds memory)", `${a.accountingBlockMiB} MiB`],
    ["Useful throughput factor on nominal bandwidth", `${a.efficiency * 100}%`],
    ["Tiny starter footprint — MEASURED installed bytes on disk (not a measurement of actual Steam/origin wire-transfer bytes; old 0.54 GiB estimate replaced)", `${a.tinyCoreBytes.toLocaleString("en-US")} bytes (${f2(a.tinyCoreBytes)})`],
    ["L1 RAM cache (this run; raw decompressed, cleared each session, not disk)", `${r.tiny.ramCacheMiB} MiB`],
    ["L2 disk ring cache (this run; wire bytes in ark-stream-l2.bin)", `${r.tiny.cacheMiB} MiB`],
    ["L2 optional larger disks (new launcher)", `${a.optionalCacheMiB.join(" / ")} MiB`],
    ["Eviction: L1 true LRU; L2 FIFO ring (hits do not refresh ring order)", "per ark-stream BlockLruCache"],
    ["Shared-pool threshold (measured < this × median ⇒ median estimate)", `${a.sharedPoolThresholdShare * 100}%`],
    ["Deterministic seed", String(a.seed)],
  ].map(([k, v]) => `<tr><td>${esc(k)}</td><td>${esc(v)}</td></tr>`).join("");

  const mb = r.measuredBenchmarks;
  const sec1 = (v: number) => `${v.toFixed(2)}s`;
  const vpsChart = pairBars(`Measured VPS bench-http loopback — ${mb.vpsBenchHttpLoopback.label} (${mb.vpsBenchHttpLoopback.corpusMiB} MiB corpus, same ${mb.vpsBenchHttpLoopback.files} files, parity ${mb.vpsBenchHttpLoopback.parity}; prepacked pack ${mb.vpsBenchHttpLoopback.prepacked.packMs} ms one-time)`, [
    { label: "Throughput (req/s, higher=better)", before: mb.vpsBenchHttpLoopback.dynamic.reqPerSec, after: mb.vpsBenchHttpLoopback.prepacked.reqPerSec, fmt: (v) => `${v.toLocaleString("en-US")}` },
    { label: "p95 latency (ms, lower=better)", before: mb.vpsBenchHttpLoopback.dynamic.p95Ms, after: mb.vpsBenchHttpLoopback.prepacked.p95Ms, fmt: (v) => `${v.toFixed(2)} ms` },
    { label: "RSS (MiB, lower=better)", before: mb.vpsBenchHttpLoopback.dynamic.rssMiB, after: mb.vpsBenchHttpLoopback.prepacked.rssMiB, fmt: (v) => `${v.toFixed(1)} MiB` },
  ]);
  const hyd = mb.localSteamHydration;
  const hydChart = pairBars(`Measured local Steam hydration — ${hyd.label} (same ${hyd.files.toLocaleString("en-US")} files, ${hyd.bytes.toLocaleString("en-US")} bytes, local disk)`, [
    { label: "Plan (s, lower=better)", before: hyd.planSeconds.before[0] as number, beforeHi: hyd.planSeconds.before[1] as number, after: hyd.planSeconds.after[0] as number, afterHi: hyd.planSeconds.after[1] as number, fmt: sec1 },
    { label: "Fresh copy (s, lower=better)", before: hyd.freshCopySeconds.before[0] as number, beforeHi: hyd.freshCopySeconds.before[1] as number, after: hyd.freshCopySeconds.after[0] as number, afterHi: hyd.freshCopySeconds.after[1] as number, fmt: sec1 },
    { label: "Repeat copy (s, lower=better)", before: hyd.repeatSeconds.before[0] as number, beforeHi: hyd.repeatSeconds.before[1] as number, after: hyd.repeatSeconds.after[0] as number, afterHi: hyd.repeatSeconds.after[1] as number, fmt: sec1 },
  ]);

  const presetJson = JSON.stringify(r.presets);
  return `<!doctype html>
<html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">
<title>ASE download &amp; disk simulator —${esc(r.title)}</title>
<style>
 :root{color-scheme:dark} body{margin:0;font-family:system-ui,Segoe UI,Roboto,sans-serif;background:#0a0f1c;color:#dbe6fb}
 main{max-width:980px;margin:0 auto;padding:24px 16px 64px} h1{font-size:26px;margin:8px 0 4px} h2{font-size:19px;margin:34px 0 10px}
 p.sub{color:#8fa3c8;margin:0 0 18px} .cards{display:grid;grid-template-columns:repeat(auto-fit,minmax(210px,1fr));gap:12px;margin:16px 0}
 .card{background:#101a2e;border:1px solid #26314a;border-radius:12px;padding:14px} .card b{display:block;font-size:22px;margin-top:4px}
 .card span{color:#8fa3c8;font-size:13px} .card.good b{color:#5fd68a} .card.bad b{color:#f0a49e}
 table{border-collapse:collapse;width:100%;font-size:13.5px;background:#101a2e;border-radius:10px;overflow:hidden}
 th,td{padding:8px 10px;border-bottom:1px solid #1d2942;text-align:left} th{color:#8fa3c8;font-weight:600}
 .scroll{overflow-x:auto} select{background:#101a2e;color:#dbe6fb;border:1px solid #45597d;border-radius:8px;padding:8px 10px;font-size:15px}
 .pick{font-size:17px;background:#101a2e;border:1px solid #26314a;border-radius:12px;padding:14px 16px;margin:12px 0}
 .pick b{color:#5fd68a} small{color:#8fa3c8} details{margin-top:8px} summary{cursor:pointer;color:#8fa3c8}
${tinyCss}
</style></head><body><main>
<h1>Tiny Install · download and disk estimates</h1>
${tinyCharts(r.stages, r.tiny.coreInstallBytes)}
<h2>Separate scenario · multi-map tour</h2>
<p class="sub">Stock Steam install (“before”) vs ASE Tiny Streaming (“after”), all ${inv.maps.length} maps, one scripted
tour: startup → travel → base → every map → return to the first three → a second session. Steam build ${esc(inv.buildId)}. Bandwidth times below are <b>model estimates</b> (simulator),
not measurements and not a guarantee that anything is playable at that time. The “Measured before/after” section is separate and uses real benchmark numbers. Times assume ${a.efficiency * 100}% useful throughput.</p>
<div class="cards">
 <div class="card bad"><span>Stock install on disk (before)</span><b>${f2(r.stock.installBytes)}</b><small>Steam SizeOnDisk, app ${inv.steamAppId}</small></div>
 <div class="card good"><span>Tiny peak disk (after)</span><b>${f2(r.tiny.peakDiskBytes)}</b><small>measured starter ${f2(r.tiny.coreInstallBytes)} installed bytes (not measured wire transfer) + L2 ring file ≤ ${r.tiny.cacheMiB} MiB wire; L1 RAM ${r.tiny.ramCacheMiB} MiB not on disk</small></div>
 <div class="card good"><span>Tiny first-session wire download</span><b>${f2(r.tiny.firstSessionDownloadBytes)}</b><small>full ${inv.maps.length}-map tour, Zstd wire bytes</small></div>
 <div class="card"><span>L2 ring evictions (tour + returns)</span><b>${r.tiny.evictions}</b><small>${f2(r.tiny.evictedBytes)} wire churn; L1 evictions ${r.tiny.l1Evictions}</small></div>
</div>

<h2>Measured before/after (real benchmarks — not simulator estimates)</h2>
 <p><small>These numbers were measured on real runs (see labels); everything after this section labelled “simulator/model” is an estimate. VPS chart: synthetic bench-http over <b>loopback</b> on a ${mb.vpsBenchHttpLoopback.corpusMiB} MiB corpus — not WAN/internet speed and not gameplay. Hydration chart: real Steam file hydration on a local Windows PC — <b>local disk</b> copy/plan time, not network download.</small></p>
 ${vpsChart}${hydChart}
 <div class="scroll"><table><thead><tr><th>What you do</th><th>Before (stock path)</th><th>After (Tiny path)</th></tr></thead><tbody>
 <tr><td>Install</td><td>Install the full Steam ASE install (${f2(r.stock.installBytes)} installed on disk); wait the transfer estimate below; keep that space available while installed.</td><td>Install the measured starter (${f2(r.tiny.coreInstallBytes)} installed bytes — not measured wire-transfer bytes); keep core + L2 ring (≤ ${r.tiny.cacheMiB} MiB wire) free.</td></tr>
 <tr><td>First launch / travel</td><td>Load any installed map locally — everything is already on disk; no session downloads.</td><td>Launch, then the working set for the map you actually visit streams in (model estimate below; arrival of a working set is <b>not</b> a guarantee the game is playable). Travelling to more maps fetches more.</td></tr>
 <tr><td>Disk over time</td><td>Fixed at the full install size.</td><td>Bounded by starter + L2 ring file; ring evictions mean an old map may need re-download on revisit.</td></tr>
 </tbody></table></div>

 <h2>Bandwidth presets (model estimates — installed/disk bytes at a nominal rate)</h2>
 <p><small>“Stock install” and “Tiny core install” times are arithmetic estimates obtained by sending <b>installed/disk bytes</b> at the chosen nominal rate — they are <b>not</b> measurements of actual Steam or origin wire-transfer bytes (Steam compression/dedup and Tiny’s Zstd wire ratio mean real transferred bytes differ). Tiny session times use modelled Zstd wire bytes. None of these times claims the game is playable when they elapse.</small></p>
<div class="pick"><label for="bw">Connection: </label>
<select id="bw">${r.presets.map((p) => `<option value="${p.mbps}"${p.mbps === 100 ? " selected" : ""}>${p.mbps} Mbps</option>`).join("")}</select>
<div id="bwout" style="margin-top:10px"></div></div>
<div class="scroll"><table><thead><tr><th>Mbps</th><th>Stock install bytes (est.)</th><th>Tiny starter bytes (est.)</th><th>Tiny → first-map working set (est.)</th><th>Tiny full tour (est.)</th><th>Tiny both sessions (est.)</th></tr></thead>
<tbody>${presetRows}</tbody></table></div>

<h2>Disk timeline</h2>
${diskFull}${diskZoom}
<h2>Cumulative download</h2>
${cumChart}
<h2>Per-map footprint vs first-visit wire download</h2>
${mapChart}
<div class="scroll"><table><thead><tr><th>Map</th><th>Measured on disk (raw)</th><th>Footprint used (raw)</th><th>Source</th><th>First-visit wire download (Tiny)</th></tr></thead>
<tbody>${mapRows}</tbody></table></div>

<h2>Session phases (${phases.length})</h2>
<p><small>Units: Downloaded / Cumulative = wire (Zstd) bytes over the network. L1/L2 hits and RAM after = raw bytes served/held in RAM. Disk after = core + L2 ring file (wire) bytes on disk.</small></p>
<details open><summary>Every startup / travel / base / return step · transfer times use the selected speed</summary>
<div class="scroll"><table><thead><tr><th>#</th><th>Phase</th><th>Map</th><th>Downloaded (wire)</th><th>Transfer time</th><th>Time incl. starter</th><th>L1 hits (raw)</th><th>L2 hits (raw)</th><th>L2 evictions</th><th>Cumulative (wire)</th><th>Disk after</th><th>RAM after</th></tr></thead>
<tbody>${phaseRows}</tbody></table></div></details>

<h2>Cache-size sensitivity (L1 RAM fixed at ${r.tiny.ramCacheMiB} MiB)</h2>
<p><small>On this scripted 13-map tour the segments are read-once and revisits happen after the whole tour, so every cap thrashes and wire download barely moves with L2 size; the visible effect is peak disk and eviction count. Single-map sessions with immediate revisits hit L1/L2 far more (see phase table).</small></p>
<div class="scroll"><table><thead><tr><th>L2 disk ring (MiB wire)</th><th>First session (wire)</th><th>Both sessions (wire)</th><th>L2 evictions</th><th>Peak disk</th></tr></thead>
<tbody>${sensRows}</tbody></table></div>

<h2>Real local inventory (read-only)</h2>
<p><small>Steam app ${inv.steamAppId}, build ${esc(inv.buildId)}, ${inv.libraryCount} librar${inv.libraryCount === 1 ? "y" : "ies"} scanned.
Shared folders ${f2(inv.sharedBytes)}; numeric Workshop mods ${f2(inv.workshopModsBytes ?? 0)} and residual (saves/unlisted) ${f2(inv.residualBytes)} excluded from per-map attribution; free DLC maps under Content/Mods are attributed to their maps.
Paths are intentionally not shown.</small></p>
<div class="scroll"><table><thead><tr><th>Depot</th><th>DLC app</th><th>Size</th></tr></thead><tbody>${depotRows}</tbody></table></div>

<h2>Explicit assumptions</h2>
<div class="scroll"><table><tbody>${assumptionRows}</tbody></table></div>
<p><small>Reproduce: <code>bun tools/stream-simulation.ts</code> (defaults: ${a.defaultCacheMiB} MiB L2 disk, ${a.ramCacheMiB} MiB L1 RAM) — deterministic for a given inventory
(seed ${a.seed}). Stock sessions download 0 after install because every map already occupies disk; Tiny fetches
only the working set in play (wire bytes), bounds disk with the L2 FIFO ring, and clears L1 RAM between sessions while the L2 ring persists, so revisits after ring eviction re-download.</small></p>
<script>
const presets=${presetJson};
const fmt=s=>s<60?s.toFixed(1)+" s":s<3600?(s/60).toFixed(1)+" min":(s/3600).toFixed(2)+" h";
function show(){const p=presets.find(x=>x.mbps==document.getElementById("bw").value)||presets[0];
 document.querySelectorAll("[data-bytes]").forEach(cell=>cell.textContent=fmt(Number(cell.dataset.bytes)*8/(p.mbps*1e6*${a.efficiency})));
 document.getElementById("bwout").innerHTML="At <b>"+p.mbps+" Mbps</b> (model estimate): stock install bytes "+fmt(p.stockInstallSeconds)+
 "; Tiny starter bytes "+fmt(p.tinyCoreInstallSeconds)+", then the first map adds ~"+fmt(p.tinyToFirstMapSeconds)+
 " (estimate only — not a playable-game guarantee), full tour "+fmt(p.tinyFullTourSeconds)+", both sessions "+fmt(p.tinyTwoSessionsSeconds)+".";}
document.getElementById("bw").addEventListener("change",show);show();
${tinyJs}
</script>
</main></body></html>`;
}
