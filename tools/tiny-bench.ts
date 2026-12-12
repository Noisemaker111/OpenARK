// Tiny Install benchmark suite — cold-map models, recorded milestones and one-second traces.
import { readFileSync, writeFileSync, mkdirSync } from "node:fs";
import { resolve } from "node:path";
import { parseArgs } from "node:util";
import sample from "../site/ase-sample.json";
import { ASSUMPTIONS, buildReport, readSteamInventory, type SimulationReport } from "./stream-simulation";
import { renderSimulationHtml } from "./stream-simulation-html";
import { traceReport } from "./tiny-trace";
import { fmtSize } from "./tiny-charts";

// Only carry numeric counters and bounded labels out of private game logs.
export function milestones(text: string) {
  const rows = [];
  let catalog: number | undefined;
  let previousBlocks = 0;
  const optionalCount = (value: unknown) => value === undefined ? null : count(value);
  let last = 0, time = 0, session = 0;
  function count(n: unknown): number {
    if (typeof n !== "number" || !Number.isSafeInteger(n) || n < 0) throw Error("Invalid stream counter");
    return n;
  }
  for (const line of text.split(/\r?\n/)) {
    if (!line.trim()) continue;
    const e = JSON.parse(line);
    if (e.kind === "stream_connected") {
      catalog = count(e.catalog_wire_bytes);
      previousBlocks = 0;
      last = time = 0;
      session++;
    }
    if (e.kind !== "stream_stats") continue;
    if (catalog === undefined) throw Error("Missing stream_connected before stream_stats");
    const total = count(e.wire_fetched_bytes) + catalog;
    const seconds = (count(e.t_ms) - time) / 1000;
    if (seconds < 0 || total < last) throw Error("Stream counters reset without a connection");
    const label = (s: unknown) => typeof s === "string" && /^[\w .-]{1,80}$/.test(s) ? s : "unknown";
    rows.push({ session, map: label(e.map), stage: label(e.milestone), seconds,
      blockDownloadBytes: e.wire_fetched_bytes - previousBlocks, catalogBytes: catalog,
      restoredBlocks: optionalCount(e.l2_restored_blocks), diskHits: optionalCount(e.l2_hits),
      evictions: optionalCount(e.l2_evictions), recoveries: optionalCount(e.l2_corrupt_recoveries),
      downloadBytes: total - last, totalBytes: total, cacheBytes: count(e.l2_fs_bytes),
      meanMBps: seconds ? (total - last) / seconds / 1e6 : null });
    previousBlocks = e.wire_fetched_bytes;
    last = total;
    time = e.t_ms;
  }
  if (!rows.length) throw Error("No stream_stats milestones found");
  return rows;
}

export function milestoneHtml(rows: ReturnType<typeof milestones>) {
  const max = Math.max(1, ...rows.map(r => r.downloadBytes));
  return `<!doctype html><meta charset=utf-8><meta name=viewport content="width=device-width,initial-scale=1">
<style>body{font:16px system-ui;max-width:760px;margin:auto;padding:16px}article{padding:1rem 0;border-top:1px solid #ddd}div{background:#d9480f;height:8px;margin:.6em 0}</style>
<h1>Tiny Install · recorded milestones</h1>
<p>Catalog and compressed blocks only. Each interval starts at the previous milestone or client startup. Rates include idle time. Disk shows the measured cache alone. No per-second samples or starter transfer are inferred.</p>
${rows.map(r => `<article>Run ${r.session} · ${r.map} / ${r.stage} · ${r.seconds.toFixed(2)} s
<div style="width:${100*r.downloadBytes/max}%"></div>
<b>+${fmtSize(r.downloadBytes)}</b> · ${fmtSize(r.totalBytes)} total · ${r.meanMBps == null ? "—" : fmtSize(r.meanMBps * 1e6) + "/s"} · ${fmtSize(r.cacheBytes)} cache
<p>Asset blocks this interval · ${fmtSize(r.blockDownloadBytes)}<br>Catalog per connection · ${fmtSize(r.catalogBytes)}</p>
<small>Session so far · ${r.restoredBlocks ?? "—"} blocks restored · ${r.diskHits ?? "—"} disk hits · ${r.evictions ?? "—"} evictions · ${r.recoveries ?? "—"} index recoveries</small></article>`).join("")}`;
}

// Stable, filterable metric paths for comparing two runs without parsing HTML.
export function metrics(report: SimulationReport) {
  const result: Record<string, number> = {};
  function add(prefix: string, obj: object) {
    for (const [key, value] of Object.entries(obj))
      if (typeof value === "number") result[prefix + "." + key] = value;
  }
  add("tour", report.tiny);
  for (const row of report.replays) add(`replay.${row.map}.${row.through}.${row.cacheMiB}MiB`, row);
  for (const p of report.tiny.phases) add(`tour.${p.step}.${p.map ?? "menu"}.${p.phase}`, p);
  for (const r of report.stages) {
    const name = `cold.${r.map}.${r.stage}`;
    if (r.mbps === 5) add(name, {downloadBytes:r.downloadBytes, totalBytes:r.totalBytes,
      retainedBytes:ASSUMPTIONS.tinyCoreBytes+r.diskBytes, requiredMbps:r.requiredMbps});
    add(name+"."+r.mbps+"Mbps", {transferSeconds:r.seconds, lineRateFloorSeconds:r.downloadBytes*8/(r.mbps*1e6),
      overBudgetSeconds:Math.max(0,r.seconds-r.windowSeconds)});
  }
  return result;
}

if (import.meta.main) {
  const { values: v } = parseArgs({options:{
    sample:{type:"boolean"}, list:{type:"boolean"}, help:{type:"boolean"},
    out:{type:"string"}, trace:{type:"string"}, diag:{type:"string"},
    "steam-root":{type:"string"}, "cache-mb":{type:"string"}, "ram-mb":{type:"string"},
  }});
  if (v.help) {
    console.log("bun run bench [--sample | --steam-root PATH | --trace seconds.jsonl | --diag ark-render-diag.jsonl] [--list] [--out DIR] [--cache-mb N] [--ram-mb N]");
    process.exit(0);
  }
  if ([v.sample,v.trace,v.diag,v["steam-root"]].filter(x=>x!==undefined).length>1) throw Error("Choose one data source");
  const out = resolve(v.out ?? resolve(import.meta.dir,"../target/tiny-bench"));
  function save(name:string, html:string, data:unknown) {
    mkdirSync(out,{recursive:true});
    writeFileSync(resolve(out,name+".json"),JSON.stringify(data,null,2)+"\n");
    writeFileSync(resolve(out,name+".html"),html);
    console.log(resolve(out,name+".html"));
  }
  if (v.trace || v.diag) {
    if (v.list || v["cache-mb"] || v["ram-mb"]) throw Error("Simulation options cannot modify recorded data");
    if (v.trace) {
      const t = traceReport(readFileSync(v.trace,"utf8"));
      save("seconds",t.html,t.rows);
    } else {
      const rows = milestones(readFileSync(v.diag!,"utf8"));
      save("milestones",milestoneHtml(rows),rows);
    }
  } else {
    const cache = Number(v["cache-mb"] ?? ASSUMPTIONS.defaultCacheMiB);
    const ram = Number(v["ram-mb"] ?? ASSUMPTIONS.ramCacheMiB);
    if (![cache,ram].every(n=>Number.isSafeInteger(n)&&n>0)) throw Error("Expected positive integer MiB");
    const report = buildReport(v.sample ? sample : readSteamInventory(v["steam-root"]),cache,ram);
    const values = metrics(report);
    if (v.list) console.log(Object.entries(values).map(([k,n])=>k+"\t"+n).join("\n"));
    else save("simulation",renderSimulationHtml(report).replace("<main>", "<main><small>Inventory · "+
      (v.sample?"bundled example":"local Steam scan")+"</small>"),{...report,inventorySource:v.sample?"sample":"local",metrics:values});
  }
}
