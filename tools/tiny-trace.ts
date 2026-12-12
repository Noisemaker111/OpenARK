// tiny-trace.ts — measured per-second trace import + standalone HTML report.
//
// Input is JSONL, one sample per line:
//   {"map": string, "stage": string, "second": int, "downloadBytes": int, "diskBytes": int}
// Samples must be consecutive seconds starting at 0 (second === line index of
// the sample stream). `downloadBytes` is the incremental bytes downloaded
// during that second (>= 0, may be 0 for idle seconds); `diskBytes` is the
// disk-usage snapshot taken that second (>= 0). Blank lines are ignored.
//
// Adjacent samples sharing both map and stage aggregate into one Stage row:
//   downloadBytes  total incremental bytes over the run
//   totalBytes     cumulative downloadBytes through the end of the run
//   diskBytes      peak diskBytes snapshot within the run
//   seconds        samples in the run (1 s each); windowSeconds mirrors it
//   mbps           mean rate: downloadBytes * 8 / seconds / 1e6
//   requiredMbps   peak single-second rate within the run (the rate needed
//                  during the burst second to keep up)
//   source         "measured"
//
// The HTML is self-contained (inline CSS + SVG, no script, no external assets)
// and graphs every sample second — idle seconds included — plus per-stage and
// per-second tables. All map/stage text is HTML-escaped.
import type { Stage } from "./tiny-stages.ts";
type RecordedStage = Stage & { endDiskBytes: number };

export interface TraceSample {
  map: string;
  stage: string;
  second: number;
  downloadBytes: number;
  diskBytes: number;
}

const SAMPLE_KEYS = ["map", "stage", "second", "downloadBytes", "diskBytes"] as const;

function fail(line: number, msg: string): never {
  throw new Error(`tiny-trace: line ${line}: ${msg}`);
}

function nonNegInt(value: unknown, field: string, line: number): number {
  if (typeof value !== "number" || !Number.isSafeInteger(value) || value < 0) {
    fail(line, `${field} must be a non-negative integer`);
  }
  return value as number;
}

function nonEmptyString(value: unknown, field: string, line: number): string {
  if (typeof value !== "string" || value.trim() === "") {
    fail(line, `${field} must be a non-empty string`);
  }
  return value as string;
}

/** Parse + validate JSONL trace text into consecutive per-second samples. */
export function parseTraceSamples(text: string): TraceSample[] {
  if (typeof text !== "string") throw new Error("tiny-trace: input must be a string");
  const samples: TraceSample[] = [];
  const lines = text.split(/\r?\n/);
  for (let i = 0; i < lines.length; i++) {
    const raw = (lines[i] as string).trim();
    if (raw === "") continue;
    const line = i + 1;
    let parsed: unknown;
    try {
      parsed = JSON.parse(raw);
    } catch (e) {
      fail(line, `invalid JSON (${e instanceof Error ? e.message : String(e)})`);
    }
    if (typeof parsed !== "object" || parsed === null || Array.isArray(parsed)) {
      fail(line, "sample must be a JSON object");
    }
    const obj = parsed as Record<string, unknown>;
    for (const key of Object.keys(obj)) {
      if (!(SAMPLE_KEYS as readonly string[]).includes(key)) fail(line, `unknown field "${key}"`);
    }
    const sample: TraceSample = {
      map: nonEmptyString(obj.map, "map", line),
      stage: nonEmptyString(obj.stage, "stage", line),
      second: nonNegInt(obj.second, "second", line),
      downloadBytes: nonNegInt(obj.downloadBytes, "downloadBytes", line),
      diskBytes: nonNegInt(obj.diskBytes, "diskBytes", line),
    };
    const expected = samples.length;
    if (sample.second !== expected) {
      fail(line, `second must be consecutive starting at 0 (expected ${expected}, got ${sample.second})`);
    }
    samples.push(sample);
  }
  if (samples.length === 0) throw new Error("tiny-trace: no samples in input");
  return samples;
}

interface Run {
  map: string;
  stage: string;
  samples: TraceSample[];
}

/** Group consecutive samples with identical map+stage, preserving order. */
function adjacentRuns(samples: TraceSample[]): Run[] {
  const runs: Run[] = [];
  for (const s of samples) {
    const last = runs[runs.length - 1];
    if (last && last.map === s.map && last.stage === s.stage) last.samples.push(s);
    else runs.push({ map: s.map, stage: s.stage, samples: [s] });
  }
  return runs;
}

const mbpsForBytesPerSecond = (bytesPerSecond: number) => (bytesPerSecond * 8) / 1e6;

function buildRows(runs: Run[]): RecordedStage[] {
  const rows: RecordedStage[] = [];
  let cumulative = 0;
  for (const run of runs) {
    let download = 0;
    let peakDisk = 0;
    let peakRate = 0;
    for (const s of run.samples) {
      download += s.downloadBytes;
      peakDisk = Math.max(peakDisk, s.diskBytes);
      peakRate = Math.max(peakRate, mbpsForBytesPerSecond(s.downloadBytes));
    }
    cumulative += download;
    const seconds = run.samples.length;
    rows.push({
      map: run.map,
      stage: run.stage,
      downloadBytes: download,
      totalBytes: cumulative,
      diskBytes: peakDisk,
      endDiskBytes: run.samples[seconds - 1]!.diskBytes,
      seconds,
      mbps: mbpsForBytesPerSecond(download / seconds),
      requiredMbps: peakRate,
      windowSeconds: seconds,
      source: "measured",
    });
  }
  return rows;
}

// ---------- HTML ----------

const esc = (s: string) =>
  s.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;").replace(/"/g, "&quot;").replace(/'/g, "&#39;");

/** Decimal size: MB below 1,000 MB, GB at/above it (1 GB = 1,000 MB). */
const fmtBytes = (b: number): string => {
  const mb = Math.max(0, b) / 1e6;
  const trim = (v: number, d: number) => (Math.round(v * 10 ** d) / 10 ** d).toString();
  if (mb >= 1000) return `${trim(mb / 1000, 2)} GB`;
  if (mb === 0) return "0 MB";
  if (mb >= 100) return `${Math.round(mb)} MB`;
  if (mb >= 10) return `${trim(mb, 1)} MB`;
  if (mb >= 1) return `${trim(mb, 2)} MB`;
  return `${trim(mb, mb >= 0.01 ? 3 : 6)} MB`;
};
/** Decimal bit rate: Mbps below 1,000 Mbps, Gbps at/above it. */
const fmtMbps = (v: number) =>
  v >= 1000 ? `${(v / 1000).toFixed(2)} Gbps` : `${v.toFixed(2)} Mbps`;

function niceTicks(max: number, count = 4): number[] {
  if (!(max > 0)) return [0];
  const raw = max / count;
  const mag = 10 ** Math.floor(Math.log10(raw));
  const step = [1, 2, 2.5, 5, 10].map((m) => m * mag).find((s) => s >= raw) ?? 10 * mag;
  const out: number[] = [];
  for (let v = 0; v <= max * 1.0001; v += step) out.push(v);
  return out;
}

interface Pt { x: number; y: number }
interface Series { pts: Pt[]; color: string; label: string }

function lineChart(opts: {
  title: string;
  series: Series[];
  yMax: number;
  yLabel: (v: number) => string;
  xMax: number;
}): string {
  const W = 920, H = 300, padL = 96, padB = 36, top = 34;
  const iw = W - padL - 16;
  const ih = H - padB - top;
  const xMax = Math.max(1, opts.xMax);
  const yMax = Math.max(1e-9, opts.yMax);
  const X = (v: number) => padL + (v / xMax) * iw;
  const Y = (v: number) => top + ih - (v / yMax) * ih;
  const grid = niceTicks(opts.yMax)
    .map((t) => `<line x1="${padL}" y1="${Y(t).toFixed(1)}" x2="${padL + iw}" y2="${Y(t).toFixed(1)}" stroke="#26314a"/>`
      + `<text x="${padL - 6}" y="${(Y(t) + 4).toFixed(1)}" fill="#8fa3c8" font-size="11" text-anchor="end">${esc(opts.yLabel(t))}</text>`)
    .join("");
  const lines = opts.series.map((s) => {
    const d = s.pts.map((p, i) => `${i === 0 ? "M" : "L"}${X(p.x).toFixed(1)},${Y(p.y).toFixed(1)}`).join(" ");
    const dots = s.pts.map((p) => `<circle cx="${X(p.x).toFixed(1)}" cy="${Y(p.y).toFixed(1)}" r="2.5" fill="${s.color}"><title>${esc(s.label)} @ ${p.x}s: ${esc(opts.yLabel(p.y))}</title></circle>`).join("");
    return `<path d="${d}" fill="none" stroke="${s.color}" stroke-width="2.5"/>${dots}`;
  }).join("");
  const xTicks = [0, Math.floor(opts.xMax / 2), opts.xMax]
    .map((t) => `<text x="${X(t).toFixed(1)}" y="${H - 12}" fill="#8fa3c8" font-size="11" text-anchor="middle">${t}s</text>`)
    .join("");
  return `<svg viewBox="0 0 ${W} ${H}" role="img" aria-label="${esc(opts.title)}" style="width:100%;height:auto;display:block">`
    + `<rect x="0" y="0" width="${W}" height="${H}" fill="#0d1424" rx="10"/>`
    + `<text x="${padL}" y="20" fill="#dbe6fb" font-size="14" font-weight="600">${esc(opts.title)}</text>`
    + `${grid}${lines}`
    + `<line x1="${padL}" y1="${top + ih}" x2="${padL + iw}" y2="${top + ih}" stroke="#45597d" stroke-width="1.5"/>${xTicks}</svg>`;
}

const RUN_COLORS = ["#5fb8d6", "#5fd68a", "#e0a75f", "#c792ea", "#e0655f", "#7ee0d2"];

function renderHtml(samples: TraceSample[], runs: Run[], rows: RecordedStage[]): string {
  const totalDownload = rows[rows.length - 1]?.totalBytes ?? 0;
  const peakDisk = Math.max(...samples.map((s) => s.diskBytes));
  const finalDisk = samples[samples.length - 1]?.diskBytes ?? 0;
  const peakRate = Math.max(...samples.map((s) => mbpsForBytesPerSecond(s.downloadBytes)));
  const meanRate = mbpsForBytesPerSecond(totalDownload / samples.length);
  const lastSecond = samples[samples.length - 1]?.second ?? 0;

  const rateSeries: Series[] = runs.map((run, i) => ({
    pts: run.samples.map((s) => ({ x: s.second, y: mbpsForBytesPerSecond(s.downloadBytes) })),
    color: RUN_COLORS[i % RUN_COLORS.length] as string,
    label: `${run.map} / ${run.stage}`,
  }));
  const rateChart = lineChart({
    title: `Per-second download rate (all ${samples.length} seconds, idle included) — peak ${fmtMbps(peakRate)}`,
    series: rateSeries,
    yMax: peakRate * 1.1,
    yLabel: (v) => fmtMbps(v),
    xMax: lastSecond,
  });
  const diskChart = lineChart({
    title: `Disk snapshot per second (peak ${fmtBytes(peakDisk)})`,
    series: [{ pts: samples.map((s) => ({ x: s.second, y: s.diskBytes })), color: "#5fd68a", label: "disk" }],
    yMax: peakDisk * 1.1,
    yLabel: (v) => fmtBytes(v),
    xMax: lastSecond,
  });

  const stageRows = rows.map((r) => `<tr><td>${esc(r.map)}</td><td>${esc(r.stage)}</td><td>${r.seconds}</td>`
    + `<td>${fmtBytes(r.downloadBytes)}</td>`
    + `<td>${fmtBytes(r.totalBytes)}</td>`
    + `<td>${fmtMbps(r.mbps)}</td><td>${fmtMbps(r.requiredMbps)}</td>`
    + `<td>${fmtBytes(r.diskBytes)}</td><td>${fmtBytes(r.endDiskBytes)}</td></tr>`).join("");

  let cumulative = 0;
  const secondRows = samples.map((s) => {
    cumulative += s.downloadBytes;
    return `<tr><td>${s.second}</td><td>${esc(s.map)}</td><td>${esc(s.stage)}</td>`
      + `<td>${fmtBytes(s.downloadBytes)}</td>`
      + `<td>${fmtBytes(cumulative)}</td><td>${fmtMbps(mbpsForBytesPerSecond(s.downloadBytes))}</td>`
      + `<td>${fmtBytes(s.diskBytes)}</td></tr>`;
  }).join("");

  return `<!doctype html>
<html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">
<title>Measured trace — ASE Tiny Streaming</title>
<style>
 :root{color-scheme:dark} body{margin:0;font-family:system-ui,Segoe UI,Roboto,sans-serif;background:#0a0f1c;color:#dbe6fb}
 main{max-width:980px;margin:0 auto;padding:24px 16px 64px} h1{font-size:26px;margin:8px 0 4px} h2{font-size:19px;margin:34px 0 10px}
 p.sub{color:#8fa3c8;margin:0 0 18px} .cards{display:grid;grid-template-columns:repeat(auto-fit,minmax(210px,1fr));gap:12px;margin:16px 0}
 .card{background:#101a2e;border:1px solid #26314a;border-radius:12px;padding:14px} .card b{display:block;font-size:22px;margin-top:4px}
 .card span{color:#8fa3c8;font-size:13px} .card.good b{color:#5fd68a}
 table{border-collapse:collapse;width:100%;font-size:13.5px;background:#101a2e;border-radius:10px;overflow:hidden}
 th,td{padding:8px 10px;border-bottom:1px solid #1d2942;text-align:left;vertical-align:top} th{color:#8fa3c8;font-weight:600}
 .scroll{overflow-x:auto} small{color:#8fa3c8} svg{margin:10px 0}
 @media (max-width:600px){main{padding:16px 10px 48px}h1{font-size:22px}table{font-size:13px}th,td{padding:7px 8px;overflow-wrap:anywhere}.card b{font-size:20px;overflow-wrap:anywhere}}
</style></head><body><main>
<h1>Measured trace — ASE Tiny Streaming</h1>
<p class="sub">Per-second measured run: ${samples.length} samples, seconds 0–${lastSecond}.
Sizes are decimal: MB below 1,000 MB, then GB (1 GB = 1,000 MB). Rates are decimal Mbps, switching to Gbps at 1,000 Mbps (bytes × 8 / 1e6). Stage “mean” is the stage average rate; “peak (required)” is the
busiest single second in the stage. Stage disk is the peak snapshot within the stage; the per-second
table shows every snapshot, idle seconds (0 MB downloaded) included.</p>
<div class="cards">
 <div class="card good"><span>Total downloaded</span><b>${fmtBytes(totalDownload)}</b><small>over ${samples.length} s</small></div>
 <div class="card"><span>Mean rate</span><b>${fmtMbps(meanRate)}</b><small>across all seconds, idle included</small></div>
 <div class="card"><span>Peak 1-second rate</span><b>${fmtMbps(peakRate)}</b><small>busiest single second</small></div>
 <div class="card"><span>Peak disk</span><b>${fmtBytes(peakDisk)}</b><small>final snapshot ${fmtBytes(finalDisk)}</small></div>
</div>
<h2>Download rate per second</h2>
${rateChart}
<h2>Disk per second</h2>
${diskChart}
<h2>Stages (${rows.length})</h2>
<div class="scroll"><table><thead><tr><th>Map</th><th>Stage</th><th>Seconds</th><th>Downloaded</th><th>Cumulative</th><th>Mean</th><th>Peak (required)</th><th>Peak disk</th><th>Disk at end</th></tr></thead>
<tbody>${stageRows}</tbody></table></div>
<h2>Every second (${samples.length})</h2>
<div class="scroll"><table><thead><tr><th>Second</th><th>Map</th><th>Stage</th><th>Downloaded this second</th><th>Cumulative</th><th>Rate</th><th>Disk snapshot</th></tr></thead>
<tbody>${secondRows}</tbody></table></div>
</main></body></html>`;
}

/**
 * Import a measured JSONL trace and render its report.
 * Returns the self-contained HTML plus one Stage row per adjacent
 * (map, stage) run, in trace order.
 */
export function traceReport(text: string): { html: string; rows: RecordedStage[] } {
  const samples = parseTraceSamples(text);
  const runs = adjacentRuns(samples);
  const rows = buildRows(runs);
  return { html: renderHtml(samples, runs, rows), rows };
}
