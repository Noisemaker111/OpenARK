// tiny-charts.ts — static white/ink/orange chart fragment for Tiny Streaming
import type { Stage } from "./tiny-stages";
import { replay } from "./tiny-stages";
import { ASSUMPTIONS } from "./tiny-assumptions";

const MB = 1e6;
const GB = 1e9;

const esc = (s: string): string =>
  String(s)
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;")
    .replace(/'/g, "&#39;");

const num = (v: number): number => (Number.isFinite(v) ? v : 0);
const pos = (v: number): number => Math.max(0, num(v));

/** Compact number: up to 2 decimals, trailing zeros trimmed. */
const trim = (v: number, digits = 2): string => {
  if (!Number.isFinite(v)) return "—";
  const s = (Math.round(v * 10 ** digits) / 10 ** digits).toString();
  return s;
};

/** Decimal size: MB below 1,000 MB, GB at/above it (1 GB = 1,000 MB). */
export const fmtSize = (bytes: number): string => {
  const mb = pos(bytes) / MB;
  if (mb >= 1000) return `${trim(pos(bytes) / GB, 2)} GB`;
  if (mb === 0) return "0 MB";
  if (mb >= 100) return `${Math.round(mb)} MB`;
  if (mb >= 10) return `${trim(mb, 1)} MB`;
  if (mb >= 1) return `${trim(mb, 2)} MB`;
  return `${trim(mb, mb >= 0.01 ? 3 : 6)} MB`;
};

const fmtSeconds = (s: number): string => {
  if (!Number.isFinite(s)) return "∞";
  if (s < 60) return `${trim(s, 1)} s`;
  if (s < 3600) return `${trim(s / 60, 1)} min`;
  return `${trim(s / 3600, 2)} h`;
};

/** Decimal bit rate: Mbps below 1,000 Mbps, Gbps at/above it. */
const fmtSpeed = (mbps: number): string =>
  !Number.isFinite(mbps) ? "—" : mbps >= 1000 ? `${trim(mbps / 1000, 2)} Gbps` : `${trim(mbps, 2)} Mbps`;

/** Decimal byte rate: MB/s below 1,000 MB/s, GB/s at/above it. */
const fmtByteRate = (mbPerSec: number): string =>
  mbPerSec >= 1000 ? `${trim(mbPerSec / 1000, 2)} GB/s` : `${trim(mbPerSec, 2)} MB/s`;

/** Useful throughput while transferring: stage bytes over its transfer seconds. */
const usefulMBps = (r: Stage): number =>
  Number.isFinite(r.seconds) && r.seconds > 0 && pos(r.downloadBytes) > 0
    ? pos(r.downloadBytes) / r.seconds / MB
    : 0;

const fmtUseful = (r: Stage): string => {
  if (pos(r.downloadBytes) === 0) return "0 MB/s";
  if (!(Number.isFinite(r.seconds) && r.seconds > 0)) return "—";
  return fmtByteRate(usefulMBps(r));
};

const pct = (v: number, max: number): number => {
  if (!(max > 0) || !(v > 0)) return 0;
  return Math.min(100, Math.max(1.5, (v / max) * 100));
};

function metric(label: string, valueText: string, widthPct: number, fillClass: string): string {
  return `<div class="tiny-metric"><span class="tiny-metric-label">${esc(label)}</span>` +
    `<span class="tiny-bar" role="img" aria-label="${esc(`${label}: ${valueText}`)}">` +
    `<span class="tiny-fill ${fillClass}" style="width:${trim(widthPct, 1)}%"></span></span>` +
    `<span class="tiny-metric-value">${esc(valueText)}</span></div>`;
}

function speedMetric(r: Stage, maxSpeed: number): string {
  const req = pos(r.requiredMbps);
  const avail = pos(r.mbps);
  const fits = Number.isFinite(r.requiredMbps) && Number.isFinite(r.mbps) && r.requiredMbps <= r.mbps;
  const verdict = fits ? "within window" : "over window";
  return `<div class="tiny-metric tiny-metric--speed"><span class="tiny-metric-label">Required vs available</span>` +
    `<span class="tiny-speedbars" role="img" aria-label="${esc(`Required ${fmtSpeed(r.requiredMbps)}, available ${fmtSpeed(r.mbps)} — ${verdict}`)}">` +
    `<span class="tiny-bar"><span class="tiny-fill tiny-fill--req" style="width:${trim(pct(req, maxSpeed), 1)}%"></span></span>` +
    `<span class="tiny-bar"><span class="tiny-fill tiny-fill--avail" style="width:${trim(pct(avail, maxSpeed), 1)}%"></span></span></span>` +
    `<span class="tiny-metric-value">required ${esc(fmtSpeed(r.requiredMbps))} · available ${esc(fmtSpeed(r.mbps))} — ${verdict}</span></div>`;
}

function groupSummary(map: string, mbps: number, rows: Stage[]): string {
  const total = rows.reduce((m, r) => Math.max(m, pos(r.totalBytes)), 0);
  const disk = rows.reduce((m, r) => Math.max(m, pos(r.diskBytes)), 0);
  const secs = rows.reduce((a, r) => a + (Number.isFinite(r.seconds) ? Math.max(0, r.seconds) : 0), 0);
  return `${map} at ${fmtSpeed(mbps)}: total ${fmtSize(total)} downloaded · disk ${fmtSize(disk)} · ${fmtSeconds(secs)} transferring (model estimate)`;
}

function returnTrips(rows: Stage[], cacheMiB: number): string {
  const sizes = [...new Set<number>([...ASSUMPTIONS.sensitivityCacheMiB, cacheMiB])].sort((a,b)=>a-b);
  const nearby = rows.find(r => r.stage === "look around");
  if (!nearby) return "";
  return `<h3>Quit after looking around, then return</h3>
    <p class="tiny-note">First trip · ${fmtSize(nearby.totalBytes)}. Bars show how much of that download is still on disk after closing the game.</p>` +
    sizes.map(m => {
      const r = replay(nearby.totalBytes, m);
      return `<div class="tiny-step"><b>${fmtSize(m*1024**2)}${m === cacheMiB ? " · selected" : ""}</b>
        <span>${fmtSize(r.retainedBytes)} kept</span>
        <span class="tiny-bar"><span class="tiny-fill tiny-fill--disk" style="width:${trim(pct(r.retainedBytes,nearby.totalBytes),1)}%"></span></span>
        <span>Repeat download</span><span>${r.minimumDownloadBytes ? fmtSize(r.minimumDownloadBytes)+" – "+fmtSize(r.sameOrderDownloadBytes) : "0 MB"}</span></div>`;
    }).join("") +
    `<p class="tiny-note">Assumes the same files, no updates or other maps between visits, and an intact index. Reading saved blocks first gives the low end. Fetching missing blocks first can overwrite the rest. Catalog and gameplay traffic are extra.</p>`;
}

function groupHtml(map: string, mbps: number, rows: Stage[], isDefault: boolean, core: number, cacheMiB: number): string {
  const maxInc = Math.max(0, ...rows.map((r) => pos(r.downloadBytes)));
  const maxTotal = Math.max(0, ...rows.map((r) => pos(r.totalBytes)));
  const maxDisk = Math.max(0, ...rows.map((r) => pos(r.diskBytes)));
  const maxUseful = Math.max(0, ...rows.map((r) => usefulMBps(r)));
  const maxSecs = Math.max(0, ...rows.map((r) => (Number.isFinite(r.seconds) ? Math.max(0, r.seconds) : 0)));
  const maxSpeed = Math.max(0, ...rows.map((r) => Math.max(pos(r.requiredMbps), pos(r.mbps))));
  const stages = rows
    .map((r) => {
      const windowText = Number.isFinite(r.windowSeconds) ? `${trim(Math.max(0, r.windowSeconds), 1)} s window` : "window —";
      return `<div class="tiny-stage">` +
        `<div class="tiny-stage-head"><span class="tiny-stage-name">${esc(r.stage)}</span>` +
        `<span class="tiny-stage-meta">${esc(windowText)} · ${esc(r.source)}</span></div>` +
        metric("This stage only", fmtSize(r.downloadBytes), pct(pos(r.downloadBytes), maxInc), "tiny-fill--inc") +
        metric("Total so far", fmtSize(r.totalBytes), pct(pos(r.totalBytes), maxTotal), "tiny-fill--total") +
        metric("Disk", fmtSize(r.diskBytes), pct(pos(r.diskBytes), maxDisk), "tiny-fill--disk") +
        metric("Download rate while transferring", fmtUseful(r), pct(usefulMBps(r), maxUseful), "tiny-fill--useful") +
        metric("Transfer time", fmtSeconds(r.seconds), pct(Number.isFinite(r.seconds) ? Math.max(0, r.seconds) : 0, maxSecs), "tiny-fill--secs") +
        speedMetric(r, maxSpeed) +
        `</div>`;
    })
    .join("");
  return `<section class="tiny-group" data-tiny-group data-map="${esc(map)}" data-tiny-map="${esc(map)}" ` +
    `data-mbps="${trim(mbps, 4)}" data-tiny-mbps="${trim(mbps, 4)}" data-summary="${esc(groupSummary(map, mbps, rows))}"${isDefault ? "" : " hidden"}>` +
    `<h3 class="tiny-group-title">${esc(map)} · ${esc(fmtSpeed(mbps))} · ${fmtUseful(rows[0]!)} during transfers</h3>` +
    `<p class="tiny-note">The starter takes ${fmtSize(core)}. The data file grows to ${fmtSize(maxDisk-core)} in this run. New blocks overwrite old ones when it fills. A return trip can download them again.</p>
    <div class="tiny-step"><b>Installed · before launch</b><span>${fmtSize(core)} on disk</span>
    <span class="tiny-bar"><span class="tiny-fill tiny-fill--disk" style="width:${trim(pct(core,maxDisk),1)}%"></span></span></div>
    <p class="tiny-key">Orange · new download &nbsp; / &nbsp; Black · disk after each stage<br>Separate scales up to ${fmtSize(maxInc)} and ${fmtSize(maxDisk)}</p>` +
    rows.map(r => `<div class="tiny-step"><b>${esc(r.stage)}</b><strong>+${fmtSize(r.downloadBytes)}</strong>
      <span class="tiny-bar"><span class="tiny-fill tiny-fill--inc" style="width:${trim(pct(r.downloadBytes,maxInc),1)}%"></span></span>
      <span class="tiny-bar"><span class="tiny-fill tiny-fill--disk" style="width:${trim(pct(r.diskBytes,maxDisk),1)}%"></span></span>
      <span>${fmtSize(r.totalBytes)} so far · ${fmtSize(r.diskBytes)} on disk</span><span>${fmtSeconds(r.seconds)}</span></div>`).join("") +
    `<details><summary>Stage charts and slow connection budgets</summary>${stages}</details>` +
    returnTrips(rows, cacheMiB) + "</section>";
}

function compareHtml(maps: string[], byMap: Map<string, Map<string, Stage[]>>, defaultSpeed: number | null): string {
  const perMap = maps.map((map) => {
    const bySpeed = byMap.get(map) as Map<string, Stage[]>;
    const speedKey =
      defaultSpeed !== null && bySpeed.has(String(defaultSpeed))
        ? String(defaultSpeed)
        : ([...bySpeed.keys()][0] ?? "");
    const rows = bySpeed.get(speedKey) ?? [];
    return {
      map,
      total: rows.reduce((m, r) => Math.max(m, pos(r.totalBytes)), 0),
      disk: rows.reduce((m, r) => Math.max(m, pos(r.diskBytes)), 0),
      incremental: rows[1]?.totalBytes ?? 0,
      source: rows.length ? (rows[rows.length - 1] as Stage).source : "",
    };
  });
  const maxTotal = Math.max(0, ...perMap.map((p) => p.total));
  const maxDisk = Math.max(0, ...perMap.map((p) => p.disk));
  const rows = perMap
    .map(
      (p) =>
        `<div class="tiny-compare-row" data-tiny-compare-row data-map="${esc(p.map)}" data-tiny-map="${esc(p.map)}">` +
        `<span class="tiny-compare-name">${esc(p.map)}</span>` +
        `<span class="tiny-compare-bars">` +
        `<span class="tiny-bar" role="img" aria-label="${esc(`Total ${fmtSize(p.total)}`)}"><span class="tiny-fill tiny-fill--total" style="width:${trim(pct(p.total, maxTotal), 1)}%"></span></span>` +
        `<span class="tiny-bar" role="img" aria-label="${esc(`Disk ${fmtSize(p.disk)}`)}"><span class="tiny-fill tiny-fill--disk" style="width:${trim(pct(p.disk, maxDisk), 1)}%"></span></span></span>` +
        `<span class="tiny-compare-meta">total ${esc(fmtSize(p.total))} · disk ${esc(fmtSize(p.disk))} · arrival ${esc(fmtSize(p.incremental))} · ${esc(p.source)}</span></div>`,
    )
    .join("");
  return `<section class="tiny-compare"><h3>All-map comparison</h3>` +
    `<p class="tiny-note">Each map starts cold. Bars show total downloads and retained disk on separate scales. Arrival includes the menu.</p>${rows}</section>`;
}

const ASSUMPTIONS_HTML =
  `<section class="tiny-assumptions"><h3>Assumptions</h3><ul>` +
  `<li>Stage windows: menu 60 s, arrival 120 s, look 60 s, flight 600 s and remaining 1800 s. Required speed is the nominal speed at 85% efficiency needed to move a stage's bytes inside its window; available speed is the selected connection.</li>` +
  `<li>Sizes are decimal: MB below 1,000 MB, then GB (1 GB = 1,000 MB). Menu working set is 503 MB, then 16% of the unique map footprint arrives on arrival, 21% cumulative while looking around, 60% cumulative in flight and 100% cumulative for the remainder.</li>` +
  `<li>Download rate while transferring is a stage's downloaded bytes divided by its transfer seconds — not the nominal connection speed. Rates switch to GB/s at 1,000 MB/s (connection speeds to Gbps at 1,000 Mbps).</li>` +
  `<li>No core download is known, so none is added beyond the stage figures shown.</li>` +
  `<li>There is no actual gameplay behind these figures: this is a modelled estimate, and completing a stage within its window does not guarantee that stage is playable.</li>` +
  `</ul></section>`;

export function tinyCharts(rows: Stage[], coreBytes: number, cacheMiB: number): string {
  const safe: Stage[] = (Array.isArray(rows) ? rows : []).filter(
    (r): r is Stage => !!r && typeof r === "object",
  ).map(r => ({ ...r, diskBytes: coreBytes + r.diskBytes, source: r.stage === "cold menu" ? "startup assumption" : "map size · " + r.source }));

  // Distinct maps in first-appearance order; speeds ascending.
  const maps: string[] = [];
  const speedSet = new Set<number>();
  const byMap = new Map<string, Map<string, Stage[]>>();
  for (const r of safe) {
    const map = String(r.map ?? "");
    if (!byMap.has(map)) {
      byMap.set(map, new Map());
      maps.push(map);
    }
    const bySpeed = byMap.get(map) as Map<string, Stage[]>;
    if (Number.isFinite(r.mbps)) speedSet.add(r.mbps);
    const key = trim(num(r.mbps), 4);
    const list = bySpeed.get(key) ?? [];
    list.push(r); // stage order preserved as given
    bySpeed.set(key, list);
  }
  const speeds = [...speedSet].sort((a, b) => a - b);
  const defaultMap = maps.includes("TheIsland") ? "TheIsland" : (maps[0] ?? "");
  const mapSpeeds = defaultMap ? [...(byMap.get(defaultMap)?.keys() ?? [])].map(Number).sort((a, b) => a - b) : [];
  const defaultSpeed: number | null = mapSpeeds.includes(5) ? 5 : (mapSpeeds[0] ?? speeds[0] ?? null);

  const mapOptions = maps
    .map((m) => `<option value="${esc(m)}"${m === defaultMap ? " selected" : ""}>${esc(m)}</option>`)
    .join("");
  const speedOptions = speeds
    .map((s) => `<option value="${trim(s, 4)}"${s === defaultSpeed ? " selected" : ""}>${esc(fmtSpeed(s))}</option>`)
    .join("");

  const defaultRows =
    defaultMap && defaultSpeed !== null
      ? (byMap.get(defaultMap)?.get(trim(defaultSpeed, 4)) ?? byMap.get(defaultMap)?.get([...(byMap.get(defaultMap)?.keys() ?? [])][0] ?? "") ?? [])
      : [];
  const summary = defaultRows.length ? groupSummary(defaultMap, defaultSpeed ?? num(defaultRows[0]?.mbps), defaultRows) : "No stage data.";

  const groups = maps
    .flatMap((map) => {
      const bySpeed = byMap.get(map) as Map<string, Stage[]>;
      return [...bySpeed.entries()]
        .sort((a, b) => Number(a[0]) - Number(b[0]))
        .map(([key, list], i) => {
          const mbps = Number(key);
          const isDefault =
            map === defaultMap && (defaultSpeed !== null ? mbps === defaultSpeed : i === 0);
          return groupHtml(map, mbps, list, isDefault, coreBytes, cacheMiB);
        });
    })
    .join("");

  const legend =
    `<div class="tiny-legend" aria-label="Chart legend">` +
    `<span><span class="tiny-chip tiny-chip--inc"></span>This stage only (MB, then GB)</span>` +
    `<span><span class="tiny-chip tiny-chip--total"></span>Total so far (MB, then GB)</span>` +
    `<span><span class="tiny-chip tiny-chip--disk"></span>Disk (MB, then GB)</span>` +
    `<span><span class="tiny-chip tiny-chip--useful"></span>Download rate while transferring (MB/s, then GB/s)</span>` +
    `<span><span class="tiny-chip tiny-chip--secs"></span>Seconds</span>` +
    `<span><span class="tiny-chip tiny-chip--req"></span>Required speed</span>` +
    `<span><span class="tiny-chip tiny-chip--avail"></span>Available speed</span></div>`;

  return `<div class="tiny-charts">` +
    `<p class="tiny-note">Estimates from an empty cache. Downloads exclude the unknown starter transfer. Disk includes the starter and cache only. Shared assets, repeat downloads, saves, logs and mods can add more. Flight and full coverage are scenarios, not recorded play.</p>` +
    `<div class="tiny-controls">` +
    `<label class="tiny-control">Map <select class="tiny-map-select" data-tiny-map-select aria-label="Map"${maps.length ? "" : " disabled"}>${mapOptions}</select></label>` +
    `<label class="tiny-control">Connection <select class="tiny-speed-select" data-tiny-speed-select aria-label="Connection speed"${speeds.length ? "" : " disabled"}>${speedOptions}</select></label>` +
    `<p class="tiny-summary" data-tiny-summary>${esc(summary)}</p></div>` +
    legend +
    (groups || `<p class="tiny-note">No stage data.</p>`) +
    (maps.length ? compareHtml(maps, byMap, defaultSpeed) : "") +
    ASSUMPTIONS_HTML +
    `</div>`;
}

export const tinyCss = `
.tiny-charts{--tiny-orange:#e85d04;--tiny-orange-dark:#9a3412;--tiny-orange-pale:#fdba74;--tiny-ink:#1c1917;--tiny-ink-soft:#57534e;--tiny-line:#e7e5e4;background:#fff;color:#1c1917;font-family:system-ui,-apple-system,"Segoe UI",Roboto,sans-serif;line-height:1.45;padding:16px;max-width:980px;margin:0 auto}
.tiny-charts *{box-sizing:border-box}
.tiny-charts h3{margin:20px 0 8px;font-size:1.05rem;color:#1c1917}
.tiny-charts .tiny-controls{display:flex;flex-wrap:wrap;gap:10px 18px;align-items:center;border:1px solid #e7e5e4;border-top:4px solid #e85d04;border-radius:10px;padding:12px 14px;background:#fff}
.tiny-charts .tiny-control{font-weight:650;color:#1c1917;display:flex;gap:8px;align-items:center}
.tiny-charts select{font:inherit;color:#1c1917;background:#fff;border:1px solid #a8a29e;border-radius:8px;padding:7px 10px;max-width:100%}
.tiny-charts select:focus-visible{outline:3px solid #fdba74;outline-offset:1px}
.tiny-charts .tiny-summary{margin:0;flex:1 1 100%;color:#9a3412;font-weight:600}
.tiny-charts .tiny-legend{display:flex;flex-wrap:wrap;gap:6px 16px;margin:12px 2px;color:#57534e;font-size:.86rem}
.tiny-charts .tiny-chip{display:inline-block;width:14px;height:14px;border-radius:4px;margin-right:6px;vertical-align:-2px;background:#d6d3d1}
.tiny-charts .tiny-chip--inc{background:#e85d04}
.tiny-charts .tiny-chip--total{background:#fdba74}
.tiny-charts .tiny-chip--disk{background:#1c1917}
.tiny-charts .tiny-chip--useful{background:#9a3412}
.tiny-charts .tiny-chip--secs{background:#78716c}
.tiny-charts .tiny-chip--req{background:#fff;border:2px solid #e85d04}
.tiny-charts .tiny-chip--avail{background:#fff;border:2px solid #1c1917}
.tiny-charts .tiny-group{margin:18px 0}
.tiny-charts .tiny-step{display:grid;grid-template-columns:1fr auto;gap:5px;font-size:.88rem;margin:16px 0;font-variant-numeric:tabular-nums}
.tiny-charts .tiny-step b{text-transform:capitalize}
.tiny-charts .tiny-key{font-size:.84rem;color:#57534e}
.tiny-charts .tiny-step strong,.tiny-charts summary{color:#a33709}
.tiny-charts .tiny-step .tiny-bar{grid-column:1/-1;height:9px}
.tiny-charts .tiny-step span:last-child{text-align:right}
.tiny-charts .tiny-group-title{border-bottom:2px solid #e85d04;padding-bottom:6px}
.tiny-charts .tiny-stage{border:1px solid #e7e5e4;border-radius:10px;padding:10px 12px;margin:10px 0;background:#fff}
.tiny-charts .tiny-stage-head{display:flex;flex-wrap:wrap;gap:4px 12px;align-items:baseline;margin-bottom:8px}
.tiny-charts .tiny-stage-name{font-weight:700;font-size:1rem}
.tiny-charts .tiny-stage-meta{color:#57534e;font-size:.85rem}
.tiny-charts .tiny-metric{display:grid;grid-template-columns:12rem minmax(7rem,1fr) 13rem;gap:6px 12px;align-items:center;margin:5px 0}
.tiny-charts .tiny-metric-label{font-size:.86rem;color:#57534e}
.tiny-charts .tiny-metric-value{font-size:.9rem;font-variant-numeric:tabular-nums;color:#1c1917}
.tiny-charts .tiny-bar{display:block;height:.8rem;background:#f5f5f4;border:1px solid #e7e5e4;border-radius:999px;overflow:hidden;min-width:0}
.tiny-charts .tiny-fill{display:block;height:100%;min-width:0}
.tiny-charts .tiny-fill--inc{background:#e85d04}
.tiny-charts .tiny-fill--total{background:#fdba74}
.tiny-charts .tiny-fill--disk{background:#1c1917}
.tiny-charts .tiny-fill--useful{background:#9a3412}
.tiny-charts .tiny-fill--secs{background:#78716c}
.tiny-charts .tiny-fill--req{background:#fff;border-right:2px solid #e85d04}
.tiny-charts .tiny-fill--avail{background:#1c1917}
.tiny-charts .tiny-speedbars{display:grid;gap:3px;min-width:0}
.tiny-charts .tiny-note{color:#57534e;font-size:.9rem;margin:6px 0 12px}
.tiny-charts .tiny-compare-row{display:grid;grid-template-columns:9rem minmax(7rem,1fr) 19rem;gap:6px 12px;align-items:center;padding:7px 10px;border:1px solid #e7e5e4;border-radius:8px;margin:6px 0}
.tiny-charts .tiny-compare-row.is-selected{border-color:#e85d04;background:#fff7ed}
.tiny-charts .tiny-compare-name{font-weight:700;overflow-wrap:anywhere}
.tiny-charts .tiny-compare-bars{display:grid;gap:3px;min-width:0}
.tiny-charts .tiny-compare-meta{font-size:.88rem;color:#57534e;font-variant-numeric:tabular-nums}
.tiny-charts .tiny-assumptions{border-top:2px solid #1c1917;margin-top:22px;padding-top:4px}
.tiny-charts .tiny-assumptions ul{margin:6px 0;padding-left:20px;color:#292524}
.tiny-charts .tiny-assumptions li{margin:6px 0}
@media (max-width:720px){
.tiny-charts .tiny-metric--speed .tiny-metric-value{max-width:11rem}
.tiny-charts{padding:12px;min-width:0}
.tiny-charts .tiny-controls{flex-direction:column;align-items:stretch}
.tiny-charts .tiny-control{justify-content:space-between}
.tiny-charts .tiny-control select{flex:1 1 auto;min-width:0}
.tiny-charts .tiny-metric{grid-template-columns:minmax(0,1fr) auto;row-gap:3px}
.tiny-charts .tiny-metric-label{grid-column:1/-1;font-weight:650;color:#1c1917}
.tiny-charts .tiny-metric-value{text-align:right;overflow-wrap:anywhere}
.tiny-charts .tiny-step{grid-template-columns:minmax(0,1fr) auto}
.tiny-charts .tiny-step span,.tiny-charts .tiny-stage-meta,.tiny-charts .tiny-summary,.tiny-charts .tiny-compare-meta{overflow-wrap:anywhere}
.tiny-charts .tiny-legend{gap:8px 12px;font-size:.9rem}
.tiny-charts .tiny-stage{padding:10px}
.tiny-charts .tiny-compare-row{grid-template-columns:minmax(0,1fr) auto}
.tiny-charts .tiny-compare-bars{grid-column:1/-1;order:3}
.tiny-charts .tiny-compare-meta{grid-column:1/-1;order:4}
}
@media (max-width:400px){
.tiny-charts .tiny-metric{grid-template-columns:minmax(0,1fr) auto}
.tiny-charts .tiny-metric .tiny-bar{min-height:1rem}
.tiny-charts .tiny-metric-value{font-size:.92rem}
}
`;

export const tinyJs = `
(function () {
  function init(root) {
    var mapSel = root.querySelector('[data-tiny-map-select]');
    var speedSel = root.querySelector('[data-tiny-speed-select]');
    if (!mapSel || !speedSel) return;
    function apply() {
      var wantMap = mapSel.value;
      var wantSpeed = speedSel.value;
      var all = Array.prototype.slice.call(root.querySelectorAll('[data-tiny-group]'));
      var chosen = null;
      all.forEach(function (g) {
        if (g.getAttribute('data-tiny-map') === wantMap && g.getAttribute('data-tiny-mbps') === wantSpeed) chosen = g;
      });
      if (!chosen) {
        var same = all.filter(function (g) { return g.getAttribute('data-tiny-map') === wantMap; });
        same.sort(function (a, b) {
          var av = parseFloat(a.getAttribute('data-tiny-mbps'));
          var bv = parseFloat(b.getAttribute('data-tiny-mbps'));
          var target = parseFloat(wantSpeed);
          var as = av === 5 ? 0 : Math.abs(av - target);
          var bs = bv === 5 ? 0 : Math.abs(bv - target);
          return as - bs;
        });
        chosen = same[0] || null;
        if (chosen) speedSel.value = chosen.getAttribute('data-tiny-mbps');
      }
      all.forEach(function (g) { g.hidden = g !== chosen; });
      var sum = root.querySelector('[data-tiny-summary]');
      if (sum && chosen) sum.textContent = chosen.getAttribute('data-summary') || '';
      root.querySelectorAll('[data-tiny-compare-row]').forEach(function (r) {
        r.classList.toggle('is-selected', r.getAttribute('data-tiny-map') === mapSel.value);
      });
    }
    mapSel.addEventListener('change', apply);
    speedSel.addEventListener('change', apply);
    apply();
  }
  function start() {
    document.querySelectorAll('.tiny-charts').forEach(init);
  }
  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', start);
  } else {
    start();
  }
})();
`;
