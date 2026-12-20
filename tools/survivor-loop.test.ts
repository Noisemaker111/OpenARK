import {expect, test} from "bun:test";
import {existsSync, mkdtempSync, mkdirSync, readFileSync, rmSync, utimesSync, writeFileSync} from "node:fs";
import {join} from "node:path";
import {tmpdir} from "node:os";
import {capturePlan, fingerprints, rustChecks} from "./survivor-loop.ts";
import {checklist, experiments, groupFields, lastRun, offlineSteps} from "./survivor-checklist.ts";
import {worldWork,workLines} from "./world-work.ts";

test("world plan preserves omissions, changed values and unknown fields without double counting",()=>{
  const pairs=[{key:"structure:door",changes:[
    {field:"Role",kind:"rustOnly",rust:1},
    {field:"RemoteRole",kind:"changed",stock:0,rust:3},
    {field:"bIsLocked",kind:"stockOnly",stock:false},
    {field:"LinkedStructuresID[3]",kind:"changed",stock:78,rust:1},
    {field:"LinkedStructuresID[0]",kind:"changed",stock:33,rust:2},
    {field:"NewComponent.Owner",kind:"unresolved",stock:"guid:2",rust:"guid:2"},
    {field:"DoorOpenState",kind:"stockOnly",stock:0},
    {field:"BedName",kind:"stockOnly",stock:""},
  ]},{key:"dino:1",changes:[{field:"Role",kind:"rustOnly",rust:1}]},{key:"dino:2",changes:[]}];
  const plan=worldWork(pairs);
  expect(plan.total).toBe(9);
  expect(plan.paired).toBe(3);
  expect(plan.batches.map(b=>[b.id,b.actors,b.total])).toEqual([
    ["baseline",2,3],["structures",1,3],["links",1,2],["other",1,1],
  ]);
  expect(plan.batches[0]).toMatchObject({rustOnly:2,changed:1,firstChange:"structure:door / RemoteRole"});
  expect(plan.batches.at(-1)?.unresolved).toBe(1);
  expect(plan.stockZeros).toEqual([["BedName",1],["bIsLocked",1],["DoorOpenState",1]]);
  expect(workLines(plan).join("\n")).toContain("9 raw field differences");
  expect(worldWork([]).batches).toEqual([]);
  expect(()=>worldWork([{key:"x",changes:[{field:"Role",kind:"new-verdict"}]}])).toThrow("Unhandled");
});

test("the generated parity workflow starts with the offline lint and never schedules a client or host",()=>{
  const plan=offlineSteps("island","backup.ark","report.json").join("\n");
  const first=plan.indexOf("rust-loop quick\n");
  expect(first).toBeGreaterThanOrEqual(0);
  expect(plan.indexOf("port-factory/translate.ts\n")).toBeGreaterThan(first);
  expect(plan.indexOf("rust-loop focus")).toBeGreaterThan(plan.indexOf("port-factory/translate.ts --recheck"));
  expect(plan).toContain("blockers.json");
  expect(plan.indexOf("rust-loop quick --api")).toBeGreaterThan(first);
  expect(plan.indexOf('stock-compare recheck "report.json"')).toBeGreaterThan(first);
  expect(plan).toContain("accept gate --repo .");
  expect(plan).not.toMatch(/net record|play-proof|accept run|stock-observe|rust-loop serve|parity run|--replay|--clone|openark\.ts (land|ready|vps|game)|record a joined player/i);
});

test("incomplete responses replace the stale checklist with offline diagnostics and remain blocked",()=>{
  const dir=mkdtempSync(join(tmpdir(),"blocked-checklist-"));
  try {
    const file=join(dir,"checklist-island.txt");
    writeFileSync(file,"old verdict");
    const code=checklist(dir,"island","copy.ark",{file:"loop.json",path:"report.json",headless:false,ms:1},
      {errors:["Unresolved weapon"],checks:[],code:2,scope:"saved",ms:1},capturePlan(""));
    expect(code).toBe(2);
    const output=readFileSync(file,"utf8");
    expect(output).toContain("UNVERIFIED");
    expect(output).toContain("Unresolved weapon");
    expect(output).toContain("rust-loop quick");
    expect(output).not.toContain("old verdict");
  } finally {rmSync(dir,{recursive:true,force:true});}
});

test("the checklist keeps every class binding and identifies real test targets",()=>{
  const groups=groupFields([
    {owner:"movement",cls:"A",field:"Mode"},{owner:"movement",cls:"B",field:"Mode"},
    {owner:"doors",cls:"C",field:"Mode"},
  ]);
  expect(groups[0]).toEqual({owner:"movement",bindings:2,fields:[["Mode",["A","B"]]]});
  expect(groups[1].bindings).toBe(1);
  for (const [name] of experiments)
    expect(existsSync(join(import.meta.dir,"../games/evolved/ark-server/tests",name+".rs"))).toBe(true);
});

test("a failed or mismatched recent case cannot be hidden by an older passing loop",()=>{
  const dir=mkdtempSync(join(tmpdir(),"last-loop-"));
  const report=(n:number,row:object)=>{
    const path=join(dir,"run-"+n);
    mkdirSync(path);
    const file=join(path,"report.json");
    writeFileSync(file,JSON.stringify({cases:[row],rust:{ok:true},ms:300}));
    utimesSync(file,100+n,100+n);
  };
  try {
    const hashes={raw:"a"};
    expect(()=>lastRun(dir,"island",hashes)).toThrow("No loop");
    report(1,{id:"island",hashes,path:"old"});
    report(2,{id:"other",hashes,path:"other"});
    expect(lastRun(dir,"island",hashes).path).toBe("old");
    report(3,{id:"island",hashes:{raw:"b"},path:"different"});
    expect(()=>lastRun(dir,"island",hashes)).toThrow("Latest run");
    report(4,{id:"island",error:"missing adapter"});
    expect(()=>lastRun(dir,"island",hashes)).toThrow("Latest run");
  } finally {rmSync(dir,{recursive:true,force:true});}
});

test("a release, stationary moves, and replies are not evidence of a shot or travel",()=>{
  const row = (name:string,more={})=>JSON.stringify({name,dir:"C2S",kind:"rpc",...more});
  const text = [row("ServerStopFire"),row("ServerStartFire",{dir:"S2C"}),row("ServerMoveDual"),
    row("ServerStartReload",{error:"unreadable"}),row("ServerTransferToRemoteInventory")].join("\n");
  const plan = capturePlan(text,{distinctReportedLocations:1,acceleratedSamples:0});
  expect(plan.unknown).toBe(1);
  for (const gap of ["fire","reload","travel","withdraw"]) expect(plan.missing).toContain(gap);
  expect(plan.missing).not.toContain("deposit");
  const action = capturePlan(row("ServerFireProjectile"),{distinctReportedLocations:2,acceleratedSamples:2});
  expect(action.missing).not.toContain("fire");
  expect(action.missing).not.toContain("travel");
  expect(action.unverified).toContain("original server restart");
});

test("empty test selections and ignored continuity checks cannot turn a loop green",()=>{
  expect(rustChecks("test result: ok. 0 passed",0).ok).toBe(false);
  expect(rustChecks("test continuity::cold_rejoin ... ignored",0).missing).toContain("restart");
  expect(rustChecks("test continuity::cold_rejoin ... ok\r\n",1).missing).not.toContain("restart");
  expect(rustChecks("test continuity::cold_rejoin ... ok\r\n",1).ok).toBe(false);
});

test("same-size edits to a pinned recording, save, profile, collision data or supplement are visible",()=>{
  const dir=mkdtempSync(join(tmpdir(),"survivor-loop-"));
  try {
    const p={raw:join(dir,"raw"),save:join(dir,"save"),profile:join(dir,"profile"),
      physics:join(dir,"physics"),gameIni:join(dir,"Game.ini"),actorDefaults:join(dir,"actor-defaults.tsv"),content:dir,supplement:join(dir,"extra")};
    mkdirSync(join(p.supplement,"Dinos"),{recursive:true});
    const files=[p.raw,p.save,p.profile,p.physics,p.gameIni,p.actorDefaults,join(p.supplement,"Dinos","test.uasset")];
    for (const f of files) writeFileSync(f,"1");
    const before=fingerprints(p);
    for (const f of files) {
      writeFileSync(f,"2");
      expect(fingerprints(p)).not.toEqual(before);
      writeFileSync(f,"1");
    }
    expect(fingerprints(p)).toEqual(before);
  } finally {rmSync(dir,{recursive:true,force:true});}
});
