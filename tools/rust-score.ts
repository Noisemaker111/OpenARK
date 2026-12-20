// Regrade actual replies from one complete run. This is a bounded offline
// regression score. Passing it grants no game, release or deployment approval.
import {readFileSync,existsSync} from "node:fs";
import {join} from "node:path";
import {isDeepStrictEqual} from "node:util";
import type {compareMovement} from "./offline-movement.ts";
import {recheckAction,recheckSuite} from "./offline-recheck.ts";
import {base,cases,digest,refresh,root,sourceId,type Run,type Receipt} from "./rust-score-run.ts";
import {findCase,STOCK_TICK} from "./parity/cases.ts";
import {codeHash,readLedger,type ParityRecord} from "./parity/ledger.ts";
import {survivorTests} from "./rust-focus.ts";

export const maps=["TheIsland","Ragnarok","Aberration_P","Extinction","Genesis","Gen2"];
export const proposedSavings=20;
export const repeats=3;

const json=(path:string)=>JSON.parse(readFileSync(path,"utf8"));
const common=["inventory","world","movement"];
const switches=["effects","restoredWeapons","restart-changed","restart-holstered"];
export const required=cases.flatMap((id,i)=>[...common,...(i===0?switches:i===3?["projectile","transfer"]:[])]
  .map(name=>id+"/"+name));
type Verdict="matched"|"different"|"unknown";
type Entry={key:string;verdict:Verdict;detail?:string;restart?:string};
type Movement={id:string;stock:number;rust:number;different:number;inputDifferences:number;fallbackOverrides?:number;
  first:ReturnType<typeof compareMovement>["replyDifferences"][number]|undefined};

export function summarize(entries:Entry[]) {
  const rows=required.map(key=>{
    const found=entries.filter(e=>e.key===key);
    return found.length===1 ? found[0] : {key,verdict:"unknown" as const,detail:found.length?"duplicate":"no evidence"};
  });
  const extra=entries.filter(e=>!required.includes(e.key));
  const matched=rows.filter(r=>r.verdict==="matched").length;
  const different=rows.filter(r=>r.verdict==="different").length;
  const unknown=rows.length-matched-different;
  const saves=rows.filter(r=>r.key.startsWith(cases[0]+"/") && switches.slice(1).includes(r.key.split("/")[1]));
  const restart={preserved:saves.filter(r=>r.restart==="preserved").length,
    different:saves.filter(r=>r.restart==="different").length,total:saves.length};
  return {matched,different,unknown,total:rows.length,rows,extra,restart};
}

function sealed(r:Receipt|undefined) {
  if (!r || digest(r.file)!==r.hash) throw Error("Missing or changed report");
  return json(r.file);
}

// The loop receipt seals the recorded checks. The suite file points at
// the individual reports and must still identify those same checks.
type Observation={name:string;code:number;report?:string;reportHash?:string;error?:string};
export function sameReports(original:Observation[],suite:Observation[]) {
  const identity=({name,code,report,reportHash,error}:Observation)=>({name,code,report,reportHash,error});
  return original.length>0 && isDeepStrictEqual(original.map(identity),suite.map(identity));
}

export function baseline(run:Run,current:string) {
  const entries:Entry[]=[],issues=[...run.errors];
  const movement:Movement[]=[];
  const gaps:string[]=[];
  const adapters=new Set<string>(),decoders=new Set<string>(),raw=new Set<string>();
  let reloadTiming:{stockWire?:number;rustReplay?:number}|undefined;
  const tests=Object.values(survivorTests);
  let passed=0,headless=false,unread=0;
  try {
    if (!run.finished || run.source!==current) throw Error("Interrupted run or changed source. Refresh the baseline.");
    const loop=sealed(run.loop);
    passed=tests.filter(t=>loop.rust?.passed?.includes(t)).length;
    headless=loop.rust?.ok===true && passed===tests.length;
    for (const id of cases) {
      try {
        const rows=loop.cases.filter((r:{id:string})=>r.id===id);
        if (rows.length!==1 || rows[0].error) throw Error(rows[0]?.error??"Missing or repeated case");
        const row=rows[0], pin=json(join(root,"target/survivor-loop/cases",id+".json")), s=json(row.path);
        if (!sameReports(row.observations,s.runs) || !isDeepStrictEqual(pin.hashes,row.hashes) || !s.restarts || !s.adapter || !s.decoder ||
            !s.raw || !s.save || !s.profile || !s.capture || raw.has(s.raw) ||
            ["raw","save","profile","gameIni","actorDefaults"].some(k=>s[k]!==pin.hashes[k]))
          throw Error("Changed, repeated or incomplete recording");
        raw.add(s.raw);
        adapters.add(s.adapter);
        decoders.add(s.decoder);
        const checked=recheckSuite(row.path);
        if (checked.errors.some(e=>!/^\S+ Error: Saved run failed:/.test(e))) throw Error(checked.errors.join(", "));
        gaps.push(...checked.errors.map(e=>id+" "+e));
        unread+=row.plan.unknown;
        for (const c of checked.checks) {
          const key=id+"/"+c.name;
          const verdict=c.code===0?"matched":c.code===1?"different":"unknown";
          if ("originalReplies" in c && c.originalReplies!==undefined) movement.push({id,stock:c.originalReplies,rust:c.rustReplies,
            different:c.replies,inputDifferences:c.inputs,fallbackOverrides:c.motion?.fallback,first:c.first});
          if (id===cases[3] && c.name==="projectile" && "reloadMs" in c) reloadTiming=c.reloadMs;
          const detail="originalReplies" in c?c.replies+" reply differences":
            "stockOnly" in c?c.stockOnly+" stock-only, "+c.rustOnly+" Rust-only, "+c.ambiguous+" ambiguous"+
              (c.openingLevelUpdates===undefined?"":", "+c.openingLevelUpdates+" opening level updates replayed"):
            "common" in c?c.common+" shared items":
            "preserved" in c?[...c.differences,...c.unverified].join(", ")||"shot and reserve":
            "status" in c?c.status:checked.errors.find(e=>e.startsWith(c.name+" "));
          entries.push({key,verdict,detail,restart:"restart" in c?c.restart:undefined});
        }
        if (id===cases[3]) {
          const action=sealed(run.transfer);
          if (!run.transfer?.decoded || !action.plan?.itemID ||
              ["capture","save","profile","adapter","gameIni","actorDefaults"].some(k=>action[k]!==s[k]))
            throw Error("Transfer uses different inputs or build");
          const check=recheckAction(run.transfer.file,run.transfer.decoded);
          entries.push({key:id+"/transfer",verdict:check.code===0?"matched":check.code===1?"different":"unknown"});
        }
      } catch(e) {issues.push(id+" "+String(e));}
    }
    if (adapters.size>1 || decoders.size>1) {
      entries.length=0;
      movement.length=0;
      reloadTiming=undefined;
      issues.push("Mixed builds. Refresh on one revision.");
    }
  } catch(e) {issues.push(String(e));}
  const result=summarize(entries);
  const saveGaps=result.restart.total-result.restart.preserved-result.restart.different;
  const code=issues.length || result.unknown || saveGaps ? 2 :
    !headless || result.different || result.restart.different || result.extra.some(e=>e.verdict==="different")?1:0;
  const replies=movement.length===cases.length?movement.reduce((n,m)=>n+m.different,0):null;
  return {...result,code,issues,gaps,movement,replies,reloadTiming,unread:raw.size===cases.length?unread:null,
    headless:{passed,total:tests.length,ok:headless},finished:run.finished};
}

// A stock-vs-stock or unexercised run cannot qualify a Rust speedup.
export function performanceRows(records:ParityRecord[],hash:string) {
  return maps.map(map=>{
    const latest=records.filter(r=>r.case==="rust-vs-stock" && r.map===map).slice(-repeats);
    const usable=latest.filter(r=>{
      const b=r.b as typeof r.b & {engine?:string;rust_binary_sha256?:string};
      return r.pass && !r.failed.length && !r.problems.length && r.exercised?.ok && r.code_hash===hash &&
        b.engine==="rust" && !!b.rust_binary_sha256 && !!r.save_sha256 &&
        r.a.tick===STOCK_TICK && b.tick===STOCK_TICK && !r.a.freeze_wild && !b.freeze_wild &&
        r.seconds.route>0 && [r.resources.a,r.resources.b].every(s=>[s.cpu_s_route,s.rss_mb].every(n=>n && n>0 && Number.isFinite(n)));
    });
    const same=new Set(usable.map(r=>JSON.stringify([r.save_sha256,r.seconds.route,r.seconds.empty,r.b]))).size===1;
    if (!same || usable.length!==repeats || new Set(usable.map(r=>r.at)).size!==repeats) return {map,usable:usable.length};
    const median=(key:"cpu_s_route"|"rss_mb")=>usable.map(({resources:{a,b}})=>100*(1-b[key]!/a[key]!))
      .sort((x,y)=>x-y)[Math.floor(repeats/2)];
    const cpu=median("cpu_s_route"),rss=median("rss_mb");
    return {map,usable:usable.length,cpu,rss,meetsProposal:cpu>=proposedSavings && rss>=proposedSavings};
  });
}

function acceptance() {
  const tool=Bun.which("accept");
  if (!tool) return;
  const p=Bun.spawnSync([tool,"status","--repo",root,"--json"],{cwd:root,stdout:"pipe",stderr:"pipe"});
  if (p.exitCode!==0) return;
  const statuses:{id:string;state:string}[]=JSON.parse(p.stdout.toString());
  const ids:string[]=json(join(root,"accept.json")).scenarios.map((s:{id:string})=>s.id);
  if (!ids.length || statuses.length!==ids.length || ids.some(id=>statuses.filter(s=>s.id===id).length!==1)) return;
  return {total:ids.length,proven:statuses.filter(s=>s.state==="PROVEN").length,
    open:statuses.filter(s=>s.state!=="PROVEN").map(({id,state})=>({id,state}))};
}

export function readScore(dir?:string) {
  const latest=join(base,"latest");
  dir??=existsSync(latest)?readFileSync(latest,"utf8").trim():"";
  let run:Run;
  try {
    if (!dir) throw Error("No saved score");
    run=json(join(dir,"index.json"));
  } catch(e) {run={source:"",started:"",errors:[String(e)]};}
  const r=baseline(run,sourceId());
  const records=readLedger().records.filter(rec=>rec.case==="rust-vs-stock");
  const perf=performanceRows(records,records.length?codeHash(findCase("rust-vs-stock").covers):"");
  const app=acceptance();
  const scope="Saved Island comparisons only. No whole-session, performance or release approval.";
  return {scope,dir,...r,performance:perf,app:app??null};
}

export type SavedScore=ReturnType<typeof readScore>;

export function scoreSummary(r:SavedScore) {
  const {restart,performance,app}=r;
  const measured=performance.flatMap(({map,cpu,rss})=>cpu===undefined || rss===undefined?[]:
    [`${map} median CPU savings ${cpu.toFixed(1)}% | RSS ${rss.toFixed(1)}%`]);
  const stale=app?.open.filter(s=>s.state==="STALE").length;
  return [
    "Saved Island score | "+(r.finished??"No completed run"),
    `Required checks ${r.matched}/${r.total} matched | ${r.different} different | ${r.unknown} unverified`,
    `Movement timestamps with differing replies ${r.replies??"unverified"} | goal 0`,
    ...(r.reloadTiming ? [`Crossbow reload | stock wire ${r.reloadTiming.stockWire??"unverified"} ms | Rust replay ${r.reloadTiming.rustReplay??"unverified"} ms`] : []),
    `Rust save/reload continuity ${restart.preserved}/${restart.total} preserved | ${restart.different} different | ${restart.total-restart.preserved-restart.different} unverified`,
    `Rust tests ${r.headless.passed}/${r.headless.total} required passed | suite ${r.headless.ok?"passed":"unverified or failed"}`,
    `Additional comparisons outside the baseline ${r.extra.length} | ${r.extra.filter(e=>e.verdict==="unknown").length} unverified | ${r.extra.filter(e=>e.verdict==="different").length} different | undecoded client events ${r.unread??"unverified"}`,
    `Paired performance ${measured.length}/${maps.length} maps measured`,
    ...measured,
    "App acceptance only "+(app?`${app.proven}/${app.total} current | ${stale} stale`:"unavailable"),
    ...r.issues.map(issue=>"Blocked "+issue),
  ];
}

export async function score(args:string[]) {
  if (args.length>1 || args.length && !["--refresh","--json"].includes(args[0])) throw Error("Expected score [--refresh | --json]");
  const r=readScore(args[0]==="--refresh"?await refresh():undefined);
  if (args[0]==="--json") console.log(JSON.stringify(r,null,2));
  else {
    console.log(scoreSummary(r).join("\n"));
    console.log("");
    for (const row of r.rows) {
      const verdict=row.verdict==="unknown"?"unverified":row.verdict;
      console.log(verdict.padEnd(10),row.key,row.detail??"");
    }
    console.log("Work order and finish conditions", "rust-loop plan");
  }
  // Remaining differences are the reading, not a failed command: agents retried or
  // abandoned a finished 130 s refresh because it exited 1. Fail only without a score.
  return r.finished && !r.issues.length ? 0 : 2;
}
