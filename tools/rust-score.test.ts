import {expect,test} from "bun:test";
import {existsSync} from "node:fs";
import {join} from "node:path";
import {baseline,maps,performanceRows,repeats,required,sameReports,summarize} from "./rust-score.ts";
import {cases,root} from "./rust-score-run.ts";
import {outcomes,paceLine,plan} from "./rust-plan.ts";
import {parseRustLoopArgs} from "./rust-loop.ts";
import {focusArgs} from "./rust-focus.ts";
import type {ParityRecord} from "./parity/ledger.ts";

test("every outcome has a quantitative goal and a real Rust test command",()=>{
  const rows=outcomes();
  expect(rows).toHaveLength(20);
  for (const row of rows) {
    expect(row.goal).toMatch(/\d/);
    const parts=row.command.split("rust-loop ")[1].split(" ");
    const target=parts[0]==="focus"?focusArgs(parts.slice(1)).item.target:parseRustLoopArgs(parts).check.tests[0];
    expect(existsSync(join(root,"games/evolved/ark-server/tests",target+".rs"))).toBe(true);
  }
  const saved=baseline({source:"before",started:"today",finished:"now",errors:[]},"after");
  const text=plan({...saved,dir:"",scope:"Saved Island comparisons",performance:performanceRows([],""),app:null});
  expect(text).toContain("Required checks 0/18 matched | 0 different | 18 unverified");
  expect(text).toContain("Resolve missing, changed or stale receipts before choosing a gameplay change.");
  expect(text).toContain("Match the original ASE server on The Island with default settings and no Workshop mods.");
  expect(text).toContain("Prove player outcomes on stock defaults first. Then exercise menu-set multipliers and the real mod set");
  expect(text).toContain("Full player outcomes unverified by these receipts | goal 20/20");
  expect(text).toContain("loop "+cases.join(" "));
  expect(text).toContain("--maps "+maps.join(","));
  const offline=text.split("E. Later")[0];
  expect(offline).not.toMatch(/parity run|serve --map|play-proof|accept run|land --queue/);
});

test("the denominator stays fixed when checks disappear, repeat, or come from unrelated recordings",()=>{
  expect(required.length).toBe(18);
  expect(new Set(required).size).toBe(18);
  const full=required.map(key=>({key,verdict:"matched" as const}));
  expect(summarize(full).matched).toBe(18);
  const partial=summarize([...full.slice(1),full[1],{key:"other/world",verdict:"matched"}]);
  expect(partial.matched).toBe(16);
  expect(partial.unknown).toBe(2);
  expect(partial.extra).toHaveLength(1);
  expect(partial.restart).toEqual({total:3,preserved:0,different:0});
});

test("a recorded action can differ even when its Rust restart preserves state",()=>{
  const rows=summarize([{key:cases[0]+"/restart-changed",verdict:"different",restart:"preserved"},
    {key:cases[3]+"/projectile",verdict:"matched",restart:"preserved"}]);
  expect(rows.restart.preserved).toBe(1);
  expect(rows.different).toBe(1);
  expect(rows.unknown).toBe(16);
});

test("interrupted and stale runs never fall back to past successes",()=>{
  const run={source:"before",started:"today",errors:[]};
  for (const result of [baseline(run,"before"),baseline({...run,finished:"now"},"after")]) {
    expect(result.code).toBe(2);
    expect(result.unknown).toBe(required.length);
    expect(result.replies).toBeNull();
    expect(result.issues.join(" ")).toContain("Refresh");
  }
});

test("saved checks cannot be replaced with another passing report or omit failures",()=>{
  const before=[{name:"world",code:0,report:"first",reportHash:"a"},{name:"movement",code:2,error:"missing"}];
  expect(sameReports(before,structuredClone(before))).toBe(true);
  expect(sameReports(before,[{...before[0],report:"other",reportHash:"b"},before[1]])).toBe(false);
  expect(sameReports(before,[before[0]])).toBe(false);
});

function record(i:number):ParityRecord {
  return {case:"rust-vs-stock",map:maps[0],at:String(i),pass:true,failed:[],problems:[],
    code_hash:"build",save_sha256:"world",exercised:{ok:true},a:{tick:30},
    b:{engine:"rust",rust_binary_sha256:"binary",tick:30},seconds:{route:240,empty:60},
    resources:{a:{cpu_s_route:100,rss_mb:1000},b:{cpu_s_route:70+i,rss_mb:500}}} as unknown as ParityRecord;
}

test("measure savings only across comparable passing pairs, including the latest attempt",()=>{
  const rows=Array.from({length:repeats},(_,i)=>record(i));
  const result=performanceRows(rows,"build");
  expect(result[0].cpu).toBeCloseTo(29);
  expect(result[0].rss).toBe(50);
  expect(result[0].meetsProposal).toBe(true);
  expect(result[1].cpu).toBeUndefined();
  for (const change of [{pass:false},{code_hash:"stale"},{exercised:null},{save_sha256:"other"},
    {b:{tick:30}},{at:"1"},{seconds:{route:120,empty:60}}]) {
    const last={...record(repeats),...change} as ParityRecord;
    expect(performanceRows([...rows,last],"build")[0].cpu).toBeUndefined();
  }
});

test("plan reports how long movement slices spend being rebased before they land",()=>{
  const at=1_000_000;
  expect(paceLine([])).toBe("Movement slices landed in the last 4 h: none");
  expect(paceLine([{authored:at,committed:at+600,landed:at+1200},{authored:at,committed:at+1800,landed:at+3600},{authored:at,committed:at,landed:at+300}]))
    .toBe("Movement slices landed in the last 4 h: 3 | committed to on main median 20 min (p90 20) | of which rebase/merge median 10 min (p90 10)");
  expect(paceLine([{authored:at,committed:at+600}])).toBe("Movement slices landed in the last 4 h: 1 | committed to on main: no push reflog on this machine | of which rebase/merge median 10 min (p90 10)");
});
