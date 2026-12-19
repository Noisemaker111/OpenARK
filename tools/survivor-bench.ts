// One join. Each repetition routes the original inputs on the SAME connection.
// Keep the original expected fields entirely outside the server process.
import {writeFileSync} from "node:fs";
import {join} from "node:path";
import {isDeepStrictEqual} from "node:util";
import {runOffline} from "./offline-effects.ts";
import {restoreInputs} from "./offline-inventory.ts";
import {compareRestoredWeapons,weaponSequence} from "./offline-restored-weapons.ts";
import type {decodeRecording} from "./offline-suite.ts";

type Sequence = ReturnType<typeof weaponSequence>;

export function repeatSequence(ref:Sequence, count:number) {
  // The isolated adapter has no world relevancy pass to recycle actor channels.
  if (!Number.isSafeInteger(count) || count<1 || count*ref.steps.length>=10240)
    throw Error("Expected a positive cycle count within the ASE channel space");
  if (!ref.baseline.at(-1)?.weapon || !isDeepStrictEqual(ref.baseline.at(-1),ref.steps.at(-1)?.effects.at(-1))
      || ref.viewing.at(-1)) throw Error("Recording does not return to its original weapon with inventory closed");
  const stride=ref.actions.at(-1)!.ms+1000;
  if (!Number.isSafeInteger(stride*count)) throw Error("Invalid repeated clock");
  const offsets=Array.from({length:count},(_,i)=>i*stride);
  const actions=offsets.flatMap(n=>ref.actions.map(a=>({...a,ms:a.ms+n})));
  const rows=[ref.rows.split("\nweapons\n")[0],"weapons",
    ...actions.map((a,i)=>a.ms+" "+a.command+((i+1)%ref.actions.length===0?"\ncycle":""))].join("\n");
  const steps=offsets.flatMap(n=>ref.steps.map(s=>({...s,input:{...s.input,ms:s.input.ms+n}})));
  const timeline=offsets.flatMap(n=>ref.timeline.map(t=>({...t,ms:t.ms+n})));
  return {...ref,rows,steps,actions,timeline,viewing:offsets.flatMap(()=>ref.viewing)};
}

export function cycleStats(ms:number[]) {
  const sorted=[...ms].sort((a,b)=>a-b);
  const decile=Math.ceil(ms.length/10);
  const sum=(xs:number[])=>xs.reduce((a,b)=>a+b,0);
  return {sum:sum(ms),mean:sum(ms)/ms.length,p50:sorted[Math.ceil(ms.length/2)-1],
    p95:sorted[Math.ceil(ms.length*.95)-1],max:sorted.at(-1),
    firstMean:sum(ms.slice(0,decile))/decile,lastMean:sum(ms.slice(-decile))/decile};
}

export async function bench(id:string, count:number, recording:ReturnType<typeof decodeRecording>,
    options:string[], start:number, verify:()=>void) {
  const {text,fixture}=restoreInputs([recording.file,...options],"inventory");
  const ref=weaponSequence(text);
  const batch=repeatSequence(ref,count);
  const {dir,output,evidence}=await runOffline(text,batch.rows,start,{...fixture,mods:ref.inventory.mods});
  if (recording.capture!==evidence.capture) throw Error("Changed decoded reference");
  const then=performance.now();
  const result=compareRestoredWeapons(batch,output,ref.actions.length);
  const compare=performance.now()-then;
  verify();
  const cycles=cycleStats(result.cyclesMs);
  const total=performance.now()-start;
  const {status,orderMatch,initialMatch,viewingMatch,missing,differences,problems,delivered}=result;
  const index=differences.length ? result.observed.findIndex((effects,i)=>!isDeepStrictEqual(batch.steps[i].effects,effects)) : -1;
  const {extract,build,replay}=evidence.timesMs;
  const timings={prepareAndDecode:extract,adapterBuild:build,replay,compare,total,cycles,
    replayOutsideCycles:replay-cycles.sum,
    warmWithCompare:(cycles.sum+compare)/count,amortized:total/count};
  const path=join(dir,"report.json");
  writeFileSync(path,JSON.stringify({
    scope:"Observed weapon changes, linked items, ammo and viewing order on one restored survivor. One initial inventory. No world ticks or restart.",
    id,count,raw:recording.raw,decoder:recording.decoder,reference:recording.file,...evidence,
    timesMs:timings,status,delivered,actions:batch.actions.length,steps:batch.steps.length,timers:result.timers.length,
    orderMatch,initialMatch,viewingMatch,missing,problems,differences:differences.length,
    firstDifference:index<0?undefined:{cycle:Math.floor(index/ref.steps.length)+1,...differences[0]},
  },null,2)+"\n");
  console.log(id,status,count,"cycles,",batch.steps.length,"weapon requests,",result.timers.length,"timer callbacks",path);
  console.log("Milliseconds",timings);
  return status==="observed-match"?0:status==="different"?1:2;
}
