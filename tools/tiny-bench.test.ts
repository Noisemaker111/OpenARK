// Integration checks for Tiny Install inventory reports and client counters.
import { expect, test } from "bun:test";
import sample from "../site/ase-sample.json";
import { buildReport } from "./stream-simulation";
import { renderSimulationHtml } from "./stream-simulation-html";
import { metrics, milestones, milestoneHtml } from "./tiny-bench";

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
  expect(rows[1].meanMBps).toBe(0.00015);
  expect(rows[1].cacheBytes).toBe(10);
  expect(milestoneHtml(rows)).not.toMatch(/private|<script>/);
  expect(()=>milestones(lines(connect,world,menu))).toThrow();
  expect(()=>milestones(lines(menu))).toThrow();
});
