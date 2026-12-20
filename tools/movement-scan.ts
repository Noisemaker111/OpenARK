// Edit feedback for movement parity: replay only movement, for every scored
// capture at once, and group the differing replies so one cause reads as one
// row. The full score (rust-loop score --refresh) stays the acceptance gate.
import {existsSync,mkdirSync,mkdtempSync,readFileSync,writeFileSync} from "node:fs";
import {availableParallelism,freemem} from "node:os";
import {dirname,join,resolve} from "node:path";
import {checkRecordingFixture,decodeRecording} from "./offline-suite.ts";
import {buildOffline,fingerprintAdapter} from "./offline-effects.ts";
import {offlineMovement} from "./offline-movement.ts";
import {pinned} from "./survivor-loop.ts";

const root=resolve(import.meta.dir,"..");
const base=join(root,"target","survivor-loop");
const latest=join(base,"moves-latest");
// Keep in step with tools/rust-score-run.ts. Importing it would pull the score ledger into every scan.
export const scored=["island-clock","island-walk-volumes","island-config-volumes","island-crossbow-layout"];
export const movesUsage=[
  "openark stock-compare moves [capture ...]   replay movement only for the 4 scored captures (or the named ones) in parallel,",
  "                                            print differing replies per capture, the change since the saved score and last scan, and grouped differences",
  "openark stock-compare moves --at <client timestamp> [capture] [--window <seconds>]",
  "                                            stock vs Rust side by side around one moment, read from the last scan (no replay)",
].join("\n");

type Diff={timestamp:number;line?:number;mode?:number;expected:string[];actual:string[]};
type PendingReply={name:string;timestamp:number};
type Pass={location?:number[];velocity?:number[];mode?:number;penetrating?:boolean;events?:string[];water?:{surface:number;depth:number}|null;
  structureContacts?:string[];positionCheck?:{timestamp:number;errorSquared:number}|null;
  pending?:PendingReply|null;remaining?:PendingReply|null;replicate?:boolean;ready?:boolean;queuedBits?:number;enqueued?:number};
type Request={line:number;ms:number;name:string;samples:(number|number[]|null)[][];rotation?:number[]};
type Movement={replyDifferences:Diff[];inputDifferences:unknown[];expectedReplies:unknown[];requests:Request[];
  rust:{replies:unknown[];passes:Pass[]};status:string;adapter?:string};
export type Episode={from:number;to:number;count:number;kinds:Record<string,number>;modes:Record<string,number>};
type CaseScan={id:string;report?:string;decoded?:string;different?:number;inputDifferences?:number;
  stock?:number;rust?:number;episodes?:Episode[];error?:string;ms?:number};

const modeNames=["none","walk","fall","swim","fly","custom","navwalk"];
export const modeName=(m:number|undefined)=>m===undefined?"?":m===-1?"rotation":modeNames[m]??"mode "+m;
export const short=(name:string)=>name.replace(/^Client/,"").replace("AckGoodMove","Ack").replace(/Position$/,"");
export const kind=(d:Diff)=>(d.expected.map(short).join("+")||"none")+" -> "+(d.actual.map(short).join("+")||"none");

// Differences closer than `gap` seconds of client time belong to one episode.
export function episodes(diffs:Diff[], gap=0.5):Episode[] {
  const sorted=[...diffs].sort((a,b)=>a.timestamp-b.timestamp);
  const out:Episode[]=[];
  for (const d of sorted) {
    let e=out.at(-1);
    if (!e || d.timestamp-e.to>gap) out.push(e={from:d.timestamp,to:d.timestamp,count:0,kinds:{},modes:{}});
    e.to=d.timestamp;
    e.count++;
    e.kinds[kind(d)]=(e.kinds[kind(d)]??0)+1;
    e.modes[modeName(d.mode)]=(e.modes[modeName(d.mode)]??0)+1;
  }
  return out;
}

// The Rust pass that checked each client timestamp.
export function passByStamp(m:Pick<Movement,"requests"|"rust">) {
  const map=new Map<number,Pass>();
  for (const [i,r] of m.requests.entries()) {
    const pass=m.rust.passes[i];
    if (!pass) continue;
    if (r.rotation) map.set(r.rotation[0] as number,pass);
    for (const s of r.samples) if (s[9]) map.set(s[0] as number,pass);
  }
  return map;
}

/** Per-capture differing reply counts from the saved `rust-loop score` run, older build included. */
export function savedScore():Map<string,number> {
  const counts=new Map<string,number>();
  try {
    const dir=readFileSync(join(root,"target","rust-score","latest"),"utf8").trim();
    const run=JSON.parse(readFileSync(join(dir,"index.json"),"utf8"));
    const loop=JSON.parse(readFileSync(run.loop.file,"utf8"));
    for (const c of loop.cases) {
      const obs=c.observations?.find((o:{name:string})=>o.name==="movement");
      if (!obs?.report) continue;
      counts.set(c.id,JSON.parse(readFileSync(obs.report,"utf8")).replyDifferences.length);
    }
  } catch {}
  return counts;
}

function lastScan():{dir:string;cases:CaseScan[]}|undefined {
  try {
    const dir=readFileSync(latest,"utf8").trim();
    return {dir,...JSON.parse(readFileSync(join(dir,"summary.json"),"utf8"))};
  } catch {}
}

const fmt=(n:number)=>n.toFixed(2);
const change=(now:number,before:number|undefined)=>before===undefined?"":now===before?" (=)":` (${now>before?"+":""}${now-before})`;

async function scan(ids:string[]) {
  const start=performance.now();
  const previous=lastScan(), score=savedScore();
  mkdirSync(base,{recursive:true});
  const dir=mkdtempSync(join(base,"moves-"));
  // Decode each capture with the current decoder; pinned hashes guard the inputs.
  const prepared=ids.map(id=>{
    try {
      const {p,hashes,verify,options}=pinned(id);
      const recording=decodeRecording(p.raw,p.content,p.supplement);
      if (recording.raw!==hashes.raw) throw Error("Mismatched raw recording");
      if (recording.frames) checkRecordingFixture(recording.frames,hashes);
      return {id,p,verify,options,recording};
    } catch(e) {return {id,error:String(e)};}
  });
  const decodeMs=performance.now()-start;
  const binary=buildOffline(dir);
  const adapter=fingerprintAdapter(binary);
  const buildMs=performance.now()-start-decodeMs;
  // offlineMovement narrates every replay. Keep that in the log so parallel runs stay readable.
  const log:string[]=[];
  const print=console.log;
  console.log=(...a:unknown[])=>{log.push(a.map(x=>typeof x==="string"?x:Bun.inspect(x)).join(" "));};
  const slots=Math.max(1,Math.min(4,Math.floor(availableParallelism()/4),Math.floor((freemem()/2**30-8)/2)));
  const queue=[...prepared];
  const results=new Map<string,CaseScan>();
  try {
    await Promise.all(Array.from({length:Math.min(slots,queue.length)},async()=>{
      for (let job=queue.shift(); job; job=queue.shift()) {
        const t=performance.now();
        if ("error" in job) {results.set(job.id,{id:job.id,error:job.error});continue;}
        let report="";
        try {
          await offlineMovement(job.recording.file,job.p.physics,f=>report=f,binary,[job.recording.file,...job.options]);
          job.verify();
          const m:Movement=JSON.parse(readFileSync(report,"utf8"));
          if (m.adapter && m.adapter!==adapter) throw Error("Replay used a different build");
          results.set(job.id,{id:job.id,report,decoded:job.recording.file,different:m.replyDifferences.length,
            inputDifferences:m.inputDifferences.length,stock:m.expectedReplies.length,rust:m.rust.replies.length,
            episodes:episodes(m.replyDifferences),ms:performance.now()-t});
        } catch(e) {results.set(job.id,{id:job.id,report,error:String(e)});}
      }
    }));
  } finally {console.log=print;}
  writeFileSync(join(dir,"replay.log"),log.join("\n")+"\n");
  if (fingerprintAdapter(binary)!==adapter) throw Error("Rust replay binary changed during the scan. Run it again.");
  const cases=ids.map(id=>results.get(id)!);
  writeFileSync(join(dir,"summary.json"),JSON.stringify({at:new Date().toISOString(),adapter,cases},null,2)+"\n");
  writeFileSync(latest,dir);

  const ms=(n:number)=>(n/1000).toFixed(1)+" s";
  console.log(`Movement scan ${ms(performance.now()-start)} | decode ${ms(decodeMs)} | build ${ms(buildMs)} | ${ids.length} captures, ${slots} at a time`);
  const width=Math.max(...ids.map(id=>id.length));
  let total=0, complete=true;
  for (const c of cases) {
    if (c.error) {complete=false;console.log(c.id.padEnd(width),"FAILED",c.error.slice(0,300));continue;}
    total+=c.different!;
    const before=previous?.cases.find(x=>x.id===c.id)?.different;
    console.log(c.id.padEnd(width),String(c.different).padStart(4),"differ",
      `| saved score ${score.get(c.id)??"none"}${change(c.different!,score.get(c.id))}`,
      `| last scan ${before??"none"}${change(c.different!,before)}`,
      c.inputDifferences?`| ${c.inputDifferences} INPUTS DIFFER`:"");
  }
  const scoreTotal=ids.every(id=>score.has(id))?ids.reduce((n,id)=>n+score.get(id)!,0):undefined;
  console.log(`Total ${complete?total:"incomplete"} differing reply timestamps | saved score ${scoreTotal??"n/a"} | goal 0`);
  const groups=cases.flatMap(c=>(c.episodes??[]).map(e=>({id:c.id,...e}))).sort((a,b)=>b.count-a.count);
  if (groups.length) console.log("Largest groups (client seconds, count, stock -> Rust replies, recorded mode):");
  for (const g of groups.slice(0,8)) {
    const kinds=Object.entries(g.kinds).sort((a,b)=>b[1]-a[1]).map(([k,n])=>k+" x"+n).join(", ");
    const modes=Object.entries(g.modes).map(([k,n])=>k+(Object.keys(g.modes).length>1?" x"+n:"")).join("/");
    console.log(" ",g.id.padEnd(width),`${fmt(g.from)}-${fmt(g.to)}`.padEnd(13),String(g.count).padStart(4)," ",kinds,"|",modes);
  }
  if (groups.length>8) console.log(`  ... ${groups.length-8} smaller groups in ${join(dir,"summary.json")}`);
  if (groups.length) console.log(`Inspect one: openark stock-compare moves --at ${fmt(groups[0].from)} ${groups[0].id}`);
  console.log("Edit feedback only. Acceptance stays rust-loop score --refresh. Log",join(dir,"replay.log"));
  return complete?0:2;
}

type Row={dir?:string;kind?:string;name?:string;args?:Record<string,unknown>};
const v3=(v:unknown)=>Array.isArray(v)?"["+v.map(x=>Number(x).toFixed(1)).join(",")+"]":"-";
function payload(a:Record<string,unknown>|undefined) {
  if (!a) return "";
  const parts=[a.NewLoc?"loc "+v3(a.NewLoc):"",a.NewVel?"vel "+v3(a.NewVel):"",
    a.ServerMovementMode!==undefined?"mode "+modeName(a.ServerMovementMode as number):"",
    a.NewBase && a.NewBase!=="guid:0"?"base "+a.NewBase:"",
    a.NewBaseBoneName && a.NewBaseBoneName!=="None"?"bone "+a.NewBaseBoneName:"",
    a.bHasBase!==undefined?"hasBase "+a.bHasBase:"",
    a.bBaseRelativePosition!==undefined?"relative "+a.bBaseRelativePosition:""];
  return parts.filter(Boolean).join(" ");
}
// Movement replies keyed by client timestamp, payload included.
export function replyRows(lines:string[], prefix=""):Map<number,{name:string;text:string}[]> {
  const map=new Map<number,{name:string;text:string}[]>();
  for (const raw of lines) {
    if (prefix && !raw.startsWith(prefix)) continue;
    const line=raw.slice(prefix.length);
    if (!line.includes("\"S2C\"") || !/"name":"Client(AckGoodMove|\w*Adjust\w*Position)"/.test(line)) continue;
    const e:Row=JSON.parse(line);
    const t=Math.fround(Number(e.args?.TimeStamp));
    const list=map.get(t)??[];
    list.push({name:short(e.name!),text:payload(e.args)});
    map.set(t,list);
  }
  return map;
}

function at(args:string[]) {
  const i=args.indexOf("--at"), w=args.indexOf("--window");
  const stamp=Number(args[i+1]), window=w>=0?Number(args[w+1]):0.15;
  const rest=args.filter((_,k)=>![i,i+1,...(w>=0?[w,w+1]:[])].includes(k));
  if (!Number.isFinite(stamp) || !Number.isFinite(window) || window<=0 || rest.length>1) throw Error(movesUsage);
  const scanned=lastScan();
  if (!scanned) throw Error("No movement scan yet. Run openark stock-compare moves");
  const pick=rest[0] ?? scanned.cases.filter(c=>c.episodes?.some(e=>stamp>=e.from-window && stamp<=e.to+window))[0]?.id;
  const c=scanned.cases.find(x=>x.id===pick);
  if (!c?.report || !c.decoded) throw Error("Name a scanned capture: "+scanned.cases.map(x=>x.id).join(", "));
  if (!existsSync(c.report) || !existsSync(c.decoded)) throw Error("Scan files were removed. Run openark stock-compare moves");
  const m:Movement=JSON.parse(readFileSync(c.report,"utf8"));
  const passes=passByStamp(m);
  const diffs=new Map(m.replyDifferences.map(d=>[d.timestamp,d]));
  const stock=replyRows(readFileSync(c.decoded,"utf8").split("\n"));
  const rust=replyRows(readFileSync(join(dirname(c.report),"rust.txt"),"utf8").split("\n"),"event ");
  console.log(`${c.id} around ${stamp} s (+/-${window}) from scan ${scanned.dir}`);
  console.log("ts        client sample                        | stock reply                     | Rust reply                      | Rust pass");
  let shown=0;
  const show=(t:number,sample:string,loc:number[]|null,ms:number)=>{
    if (Math.abs(t-stamp)>window) return;
    shown++;
    const p=passes.get(t);
    const fromClient=p?.location && loc ? Math.hypot(p.location[0]-loc[0],p.location[1]-loc[1]).toFixed(1)+"xy "+(p.location[2]-loc[2]).toFixed(1)+"z":"-";
    const fmtReply=(x?:{name:string;text:string}[])=>(x?.map(y=>y.name+(y.text?" "+y.text:"")).join("; ")||"none");
    console.log((diffs.has(t)?"* ":"  ")+t.toFixed(4).padEnd(8),
      sample.padEnd(36),"|",
      fmtReply(stock.get(t)).padEnd(31),"|",fmtReply(rust.get(t)).padEnd(31),"|",
      p?`${modeName(p.mode)} ${v3(p.location)} vel ${v3(p.velocity)} off ${fromClient} err2 ${p.positionCheck?.errorSquared?.toFixed(1)??"-"}${p.penetrating?" penetrating":""}${p.water===undefined?"":p.water?` water ${p.water.depth.toFixed(3)}`:" dry"}${p.events?.length?" | "+p.events.join(", "):""}${p.structureContacts?.length?" | structures "+p.structureContacts.join(", "):""}`:"-");
    if (diffs.has(t) && p?.enqueued !== undefined) {
      const reply=(value?:PendingReply|null)=>value?`${short(value.name)} @ ${value.timestamp.toFixed(4)}`:"none";
      console.log(`            Rust request ${ms} ms | pending ${reply(p.pending)} | replicate ${p.replicate} | ready ${p.ready} | queued bits ${p.queuedBits} | enqueued ${p.enqueued} | remaining ${reply(p.remaining)}`);
    }
  };
  for (const r of m.requests) {
    if (r.rotation) {
      const [t,roll,view]=r.rotation;
      show(t,`rotation view ${view} roll ${roll}`,null,r.ms);
    }
    for (const s of r.samples) {
      const loc=s[9] as number[]|null;
      if (loc) show(s[0] as number,`${modeName(s[8] as number).padEnd(5)} ${v3(loc)} base ${s[7]}`,loc,r.ms);
    }
  }
  if (!shown) console.log("No client samples in that window.");
  console.log("* = differing reply. off = Rust position minus client position. Stock replies carry the stock server's position.");
  console.log(`Full Rust pass JSON (location, velocity, mode, position check) per tick (events = landed/water/ledge transitions of the last move): ${join(dirname(c.report),"rust.txt")} lines starting "pass ".`);
  return 0;
}

export async function moves(args:string[]) {
  if (args.includes("--help")) {console.log(movesUsage);return 0;}
  if (args.includes("--at")) return at(args);
  if (args.some(a=>a.startsWith("--"))) throw Error(movesUsage);
  return scan(args.length?[...new Set(args)]:scored);
}
