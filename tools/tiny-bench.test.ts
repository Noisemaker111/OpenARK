// Integration checks for Tiny Install inventory reports and client counters.
import { expect, test } from "bun:test";
import sample from "../site/ase-sample.json";
import { buildReport } from "./stream-simulation";
import { renderSimulationHtml } from "./stream-simulation-html";
import { metrics, milestones, milestoneHtml, routeReport } from "./tiny-bench";
import { ASSUMPTIONS } from "./tiny-assumptions";
import { replay } from "./tiny-stages";

test("a new Tiny install grows as needed and preserves the nearby Island trip", () => {
  const r = buildReport(sample, ASSUMPTIONS.defaultCacheMiB);
  const island = r.replays.filter(x=>x.map==="TheIsland" && x.through==="look around");
  const old = island.find(x=>x.cacheMiB===128)!;
  const current = island.find(x=>x.cacheMiB===3072)!;
  expect(old.firstDownloadBytes).toEqual(current.firstDownloadBytes);
  expect(old.minimumDownloadBytes).toBeGreaterThan(1.5e9);
  expect(current.minimumDownloadBytes).toBe(0);
  expect(current.sameOrderDownloadBytes).toBe(0);
  expect(current.diskBytes).toBe(ASSUMPTIONS.tinyCoreBytes + current.firstDownloadBytes);
  expect(replay(3072*1024**2,3072).sameOrderDownloadBytes).toBe(0);
  expect(replay(3072*1024**2+1,3072).minimumDownloadBytes).toBe(1);
  expect(r.replays.filter(x=>x.cacheMiB===3072 && x.through==="look around" && x.minimumDownloadBytes===0)).toHaveLength(11);
  const html = renderSimulationHtml(r);
  expect(html).toContain("2.04 GB on disk");
  expect(html).toContain("3.22 GB · selected");
  expect(html).toContain("8.59 GB");
});

test("all maps start cold, selectors and retained size agree with JSON", () => {
  const r = buildReport(sample, 128);
  expect(r.stages.length).toBe(13 * 9 * 5);
  const m = metrics(r);
  expect(m["cold.TheIsland.cold menu.retainedBytes"]).toBe(458356240);
  expect(m["cold.TheIsland.cold menu.downloadBytes"]).toBe(196608000);
  expect(m["cold.TheIsland.arrival.5Mbps.overBudgetSeconds"]).toBeGreaterThan(0);
  const html = renderSimulationHtml(r);
  expect(html).toContain("458 MB on disk");
  expect(html).toContain("324 MB on disk");
  expect(html).toContain("+1.16 GB");
  expect(html).not.toContain("1158 MB");
  expect(html).toContain("0.53 MB/s");
  expect(html.match(/<section class="tiny-group" /g)?.length).toBe(117);
  expect(html.match(/<script>/g)?.length).toBe(1);
  expect(html).not.toMatch(/NaN|Infinity/);
});

test("catalog counted once, session reset, disk gauge may fall, private fields discarded", () => {
  const connect = {kind:"stream_connected",catalog_wire_bytes:100,msg:"private"};
  const menu = {kind:"stream_stats",milestone:"main_menu",map:"MainMenu",t_ms:1000,wire_fetched_bytes:500,l2_fs_bytes:20};
  const world = {...menu,t_ms:3000,wire_fetched_bytes:800,l2_fs_bytes:10,map:"<script>"};
  const lines = (...rows:object[]) => rows.map(x=>JSON.stringify(x)).join("\n");
  const rows = milestones(lines(connect,menu,world,connect,menu));
  expect(rows.map(x=>x.downloadBytes)).toEqual([600,300,600]);
  expect(rows.map(x=>x.blockDownloadBytes)).toEqual([500,300,500]);
  const warm = milestones(lines(connect,{...menu,wire_fetched_bytes:0,l2_restored_blocks:12,l2_hits:8}));
  expect(warm[0].downloadBytes).toBe(100);
  expect(warm[0].blockDownloadBytes).toBe(0);
  expect(milestoneHtml(warm)).toContain("12 blocks restored · 8 disk hits");
  expect(rows[1].meanMBps).toBe(0.00015);
  expect(rows[1].cacheBytes).toBe(10);
  expect(milestoneHtml(rows)).not.toMatch(/private|<script>/);
  expect(()=>milestones(lines(connect,world,menu))).toThrow();
  expect(()=>milestones(lines(menu))).toThrow();
});

test("return trip separates asset transfers from connection overhead", () => {
  const lines = ["First visit","Reuse at base","Explore","Return after restart"].map((stage,i)=>
    JSON.stringify({stage, bytes_in:i===0 ? 200000 : 0, diskBytes:200000, misses:i===0 ? 4 : 0, catalogBytesPerConnection:110}));
  const report = routeReport(lines.join("\r\n"));
  expect(report.html).toContain("0 MB downloaded");
  expect(report.html).toContain("110 bytes");
  expect(report.rows[3].bytes_in).toBe(0);
  expect(()=>routeReport(lines.slice(0,3).join("\n"))).toThrow();
  expect(()=>routeReport(lines.reverse().join("\n"))).toThrow();
});
