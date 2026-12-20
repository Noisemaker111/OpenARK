// Local replay library. Pinning protects repeatability, not the original
// capture's provenance. Never equate a Rust test or an input with a stock match.
import {mkdirSync, mkdtempSync, readFileSync, readdirSync, statSync, writeFileSync} from "node:fs";
import {dirname, join, resolve} from "node:path";
import {isDeepStrictEqual} from "node:util";
import {checkRecordingFixture, decodeRecording, offlineSuite, recordedPackets} from "./offline-suite.ts";
import {bench} from "./survivor-bench.ts";
import {offlineWorld} from "./offline-world.ts";
import {worldWork, workLines} from "./world-work.ts";
import {checklist,lastRun} from "./survivor-checklist.ts";
import {recheckSuite} from "./offline-recheck.ts";
import {rustChecks} from "./rust-focus.ts";
export {rustChecks} from "./rust-focus.ts";
import {detectContentDir} from "./rust-loop.ts";
import {recordingEvidence} from "./recording-evidence.ts";
import {offlineProjectile} from "./offline-projectile.ts";
import {offlineTransfer} from "./offline-transfer.ts";

const root = resolve(import.meta.dir,"..");
const base = join(root,"target","survivor-loop");
export const survivorUsage = "openark stock-compare pin <name> <raw.jsonl> --save <world.ark> --physics <physnav.bin> [--profile <file>] [--content <dir>] [--supplement <dir>] [--game-ini <Game.ini>] [--actor-defaults <actor-defaults.tsv>]\nopenark stock-compare snapshot <name>\nopenark stock-compare loop [name ...]\nopenark stock-compare bench <name> [cycles=1000]\nopenark stock-compare projectile|transfer <name>\nopenark stock-compare recheck <suite-report.json>\nopenark stock-compare recheck <action-report.json> <stock.decoded.jsonl>\nopenark stock-compare checklist <name>";

function caseName(id:string) {
  if (!/^[a-z0-9][a-z0-9_-]{0,63}$/.test(id)) throw Error(survivorUsage);
  return id+".json";
}
const sha = (path:string)=>new Bun.CryptoHasher("sha256").update(readFileSync(path)).digest("hex");
type Paths = {raw:string; save:string; profile:string; physics:string; content:string; supplement?:string; gameIni?:string; actorDefaults?:string};

export function fingerprints(p:Paths) {
  if (!statSync(p.content).isDirectory()) throw Error("Missing local Content");
  const supplements = p.supplement ? readdirSync(p.supplement,{recursive:true,encoding:"utf8"})
    .sort().flatMap(name=>{
      const path = join(p.supplement!,name);
      return statSync(path).isFile() ? [[name,sha(path)]] : [];
    }) : [];
  return {raw:sha(p.raw),save:sha(p.save),profile:sha(p.profile),physics:sha(p.physics),...(p.gameIni?{gameIni:sha(p.gameIni)}:{}),
    ...(p.actorDefaults?{actorDefaults:sha(p.actorDefaults)}:{}),supplements};
}

function pin(dir:string, id:string, raw:string, ...args:string[]) {
  const dest = join(dir,caseName(id));
  if (!raw) throw Error(survivorUsage);
  const flags = new Map<string,string>();
  for (let i=0;i<args.length;i+=2) {
    const k=args[i], v=args[i+1];
    if (!["--save","--profile","--physics","--content","--supplement","--game-ini","--actor-defaults"].includes(k) || flags.has(k) || !v)
      throw Error(survivorUsage);
    flags.set(k,resolve(root,v));
  }
  const save=flags.get("--save"), physics=flags.get("--physics"), content=flags.get("--content") ?? detectContentDir();
  if (!save || !physics || !content) throw Error(survivorUsage);
  let profile=flags.get("--profile");
  if (!profile) {
    const files=readdirSync(dirname(save)).filter(name=>/\.arkprofile$/i.test(name));
    if (files.length!==1) throw Error("Specify one survivor with --profile");
    profile=join(dirname(save),files[0]);
  }
  const paths:Paths = {raw:resolve(root,raw),save,profile,physics,content,supplement:flags.get("--supplement"),gameIni:flags.get("--game-ini"),actorDefaults:flags.get("--actor-defaults")};
  const hashes=fingerprints(paths);
  const packets=recordedPackets(readFileSync(paths.raw,"utf8"),line=>checkRecordingFixture(line,hashes)).length;
  writeFileSync(dest,JSON.stringify({paths,hashes},null,2)+"\n",{flag:"wx"});
  console.log("Pinned",id,packets,"packets. Run openark stock-compare loop",id);
  return 0;
}

function headless(dir:string) {
  const start=performance.now();
  const run=Bun.spawnSync([process.platform==="win32"?"cargo.exe":"cargo","test","--offline","--profile","fast",
    "--manifest-path","games/evolved/ark-server/Cargo.toml","--target-dir","target",
    "--test","survival_loop_craft_build_e2e","--test","save_roundtrip_e2e","--test","full_parity_20_clients",
    "--","--skip","real_theisland_save_lossless_round_trip","--format","pretty"],
    {cwd:root,timeout:600000,stdout:"pipe",stderr:"pipe"});
  const output=run.stdout.toString(), log=output+"\n"+run.stderr.toString();
  writeFileSync(join(dir,"rust.log"),log);
  const result=rustChecks(output,run.exitCode ?? 1);
  console.log("Rust headless",result.ok?"pass":"fail",result.passed.length,"tests",result.missing);
  if (!result.ok) console.error(log.slice(-1700));
  return {...result,ms:performance.now()-start};
}

// Keep missing inputs separate from what the server actually answered.
export function capturePlan(text:string, travel?:{distinctReportedLocations:number;acceleratedSamples:number}) {
  const {requests,unknown,evidence}=recordingEvidence(text);
  const hints = {
    travel:travel ? travel.distinctReportedLocations>1 && travel.acceleratedSamples>0 : evidence.travel.input,
    craft:!!requests.ServerCraftItem,
    build:!!requests.ServerRequestPlaceStructure,
    deposit:!!requests.ServerTransferToRemoteInventory,
    withdraw:!!requests.ServerTransferFromRemoteInventory,
    fire:!!(requests.ServerStartFire || requests.ServerFireProjectile || requests.ServerFireProjectileEx),
    reload:!!(requests.ServerStartReload || requests.ServerReloadWeapon),
    dismount:!!requests.ServerClearRider,
  };
  return {requests,unknown,travel,evidence,missing:Object.entries(hints).filter(([,found])=>!found).map(([name])=>name),
    unverified:["continuous world clock","AI and taming","mounted travel","second player","original server restart"]};
}

export function pinned(id:string, dir=join(base,"cases")) {
  const {paths:p,hashes}=JSON.parse(readFileSync(join(dir,caseName(id)),"utf8")) as {paths:Paths;hashes:ReturnType<typeof fingerprints>};
  const verify=()=>{if (!isDeepStrictEqual(hashes,fingerprints(p))) throw Error("Pinned input changed for "+id);};
  verify();
  const options=["--save",p.save,"--profile",p.profile,"--content",p.content,
    ...(p.actorDefaults?["--actor-defaults",p.actorDefaults]:[]),...(p.gameIni?["--game-ini",p.gameIni]:[]),...(p.supplement?["--supplement",p.supplement]:[])];
  return {p,hashes,verify,options};
}

async function replay(id:string, dir:string) {
  const {p,hashes,verify,options}=pinned(id,dir);
  let path="";
  const code=await offlineSuite([p.raw,"--physics",p.physics,...options],file=>path=file);
  verify();
  const suite=JSON.parse(readFileSync(path,"utf8"));
  if (suite.raw!==hashes.raw || suite.gameIni!==hashes.gameIni || suite.actorDefaults!==hashes.actorDefaults || (suite.save && suite.save!==hashes.save) || (suite.profile && suite.profile!==hashes.profile))
    throw Error("Mismatched suite inputs");
  const decoded=join(dirname(path),"stock.decoded.jsonl");
  if (sha(decoded)!==suite.capture) throw Error("Changed decoded recording");
  let travel;
  const observations=suite.runs.map((run:{name:string;report?:string;code:number;error?:string})=>{
    if (run.error || !run.report) return run;
    const r=JSON.parse(readFileSync(run.report,"utf8"));
    if (run.name==="movement") travel=r.coverage;
    return {...run,recorded:r.status,fields:r.byField,rawFields:r.rawByField,firstDifference:r.changes?.[0] ?? r.replyDifferences?.[0] ?? r.differences?.[0],
      continuity:r.continuity && {status:r.continuity.status,weapon:r.continuity.actual,inventory:r.continuity.inventory.delivered}};
  });
  const plan=capturePlan(readFileSync(decoded,"utf8"),travel);
  console.log(id,"missing original inputs",plan.missing.join(", "),"undecoded client events",plan.unknown);
  const recheck=recheckSuite(path);
  console.log("Frozen response recheck",recheck.ms,"ms",recheck.errors);
  return {id,code:recheck.errors.length?2:code,path,hashes,observations,plan,recheck};
}

export async function survivorLoop(args:string[], published?:(file:string,decoded?:string)=>void) {
  const dir=join(base,"cases");
  mkdirSync(dir,{recursive:true});
  if (args[0]==="pin") return pin(dir,args[1],args[2],...args.slice(3));
  if (args[0]==="projectile" || args[0]==="transfer") {
    if (args.length!==2) throw Error("Usage: openark stock-compare projectile|transfer <pinned-case>");
    const {p,hashes,verify,options}=pinned(args[1],dir);
    const recording=decodeRecording(p.raw,p.content,p.supplement);
    if (recording.raw!==hashes.raw) throw Error("Mismatched raw recording");
    if (recording.frames) checkRecordingFixture(recording.frames,hashes);
    let report="";
    const publish=(file:string)=>{
      report=file;
      console.log('Recheck offline with openark stock-compare recheck "'+file+'" "'+recording.file+'"');
    };
    const code=args[0]==="transfer" ? await offlineTransfer([recording.file,...options],publish)
      : await offlineProjectile([recording.file,...options],publish);
    verify();
    if (report) published?.(report,recording.file);
    return code;
  }
  if (args[0]==="snapshot") {
    const start=performance.now();
    if (args.length!==2) throw Error(survivorUsage);
    const {p,hashes,verify,options}=pinned(args[1],dir);
    // Rebuild the decoder as well as the adapter. Keep this isolated from
    // lastRun so it can never replace evidence from a complete survivor loop.
    const {file,capture,raw}=decodeRecording(p.raw,p.content,p.supplement);
    let path="";
    const code=await offlineWorld([file,...options],report=>path=report);
    verify();
    const world=JSON.parse(readFileSync(path,"utf8"));
    if (raw!==hashes.raw || sha(file)!==capture || world.capture!==capture ||
        world.save!==hashes.save || world.profile!==hashes.profile ||
        world.gameIni!==hashes.gameIni || world.actorDefaults!==hashes.actorDefaults)
      throw Error("Mismatched snapshot inputs");
    console.log(workLines(worldWork(world.pairs)).join("\n"));
    console.log("World opening only",Math.round(performance.now()-start),"ms",path);
    return code;
  }
  if (args[0]==="checklist") {
    const id=args[1];
    if (!id || args.length!==2) throw Error(survivorUsage);
    const {p,hashes}=pinned(id,dir);
    const run=lastRun(base,id,hashes);
    const suite=JSON.parse(readFileSync(run.path,"utf8"));
    if (!suite.restarts || suite.raw!==hashes.raw || suite.gameIni!==hashes.gameIni || suite.actorDefaults!==hashes.actorDefaults || suite.save!==hashes.save || suite.profile!==hashes.profile)
      throw Error("Expected a survivor loop on the pinned inputs");
    const checked=recheckSuite(run.path,true);
    const decoded=join(dirname(run.path),"stock.decoded.jsonl");
    const text=readFileSync(decoded,"utf8");
    if (new Bun.CryptoHasher("sha256").update(text).digest("hex")!==suite.capture)
      throw Error("Changed decoded recording");
    const move=checked.checks.find(c=>c.name==="movement");
    const plan=capturePlan(text,move && "coverage" in move ? move.coverage : undefined);
    return checklist(base,id,p.save,run,checked,plan);
  }
  if (args[0]==="bench") {
    const start=performance.now();
    const [,id,n="1000"]=args;
    if (!id || args.length>3 || !/^[1-9]\d*$/.test(n)) throw Error(survivorUsage);
    const {p,hashes,verify,options}=pinned(id,dir);
    const recording=decodeRecording(p.raw,p.content,p.supplement);
    if (recording.raw!==hashes.raw) throw Error("Mismatched raw recording");
    return bench(id,Number(n),recording,options,start,verify);
  }
  const ids=args.length>1 ? [...new Set(args.slice(1))] :
    readdirSync(dir).filter(n=>n.endsWith(".json")).sort().map(n=>n.slice(0,-5));
  const run=mkdtempSync(join(base,"run-"));
  const start=performance.now();
  const rust=headless(run);
  const cases=[];
  for (const id of ids) {
    try {cases.push(await replay(id,dir));}
    catch (e) {console.error(id,String(e));cases.push({id,code:2,error:String(e)});}
  }
  if (!ids.length) console.error("No pinned recordings.",survivorUsage);
  const code=!rust.ok ? 1 : !ids.length || cases.some(c=>c.code===2) ? 2 : cases.some(c=>c.code===1) ? 1 : 0;
  const path=join(run,"report.json");
  writeFileSync(path,JSON.stringify({scope:"Separate Rust tests, Rust restart checks and recorded slices. No full session claim.",
    code,rust,cases,ms:performance.now()-start},null,2)+"\n");
  console.log("Survivor loop",["observed match","different or failed","incomplete"][code],path);
  published?.(path);
  return code;
}
