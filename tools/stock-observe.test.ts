import {expect, test} from "bun:test";
import {analyze} from "./stock-observations.ts";
import {evidenceFiles, request, type Observation} from "./stock-observe.ts";

const run="obs-0123456789ab";
const plan:Observation={saveHash:"a".repeat(64),mods:["123"],viewers:[[400,100,300]],
  sites:[[1,2,3],[6,7,8]],dinos:[[42,43]],links:[[0,0,1]]};
const encode=(rows:unknown[])=>rows.map(r=>JSON.stringify(r)).join("\n");
const route=encode([{kind:"start",run,mask:"0",tick_stasis_ok:true},
  {kind:"player",ok:true,freeze_wild:false},{kind:"end",run,reason:"done"}]);
function sample() {
  const ref={id:100,key:"11",class:"Floor",pos:plan.sites[1]};
  const source={key:"10",class:"Wall",pos:plan.sites[0],id:99,refs:[null,ref],links:[100]};
  const target={...ref,refs:[],links:[]};
  const dino={key:"12",class:"Dino",dino:[42,43],pos:[10,20,30]};
  const head={kind:"actors",run,viewer:"connectionless",actors:[source,target,dino]};
  const frame=(n:number)=>({frame:n,world:100+n,route_s:n===1?null:n*10-1,viewer:n===1?null:plan.viewers[0],scale:1,
    actors:[{}, {}, {stasis:n===1,controller:n!==1,flight:false,mode:1,pos:dino.pos}]});
  return {source,target,ref,head,frames:[frame(1),frame(2),frame(3)]};
}

test("the class dump is tied to the observation even though the pawn route is identical",()=>{
  const withDefaults={...plan,defaults:true};
  expect(request(run,withDefaults)).toBe(request(run,plan));
  expect(()=>request(run,{...plan,defaults:1 as unknown as boolean})).toThrow();
  const files={"parity.jsonl":"a","parity-actors.jsonl":"b"};
  const full={...files,"actor-defaults.tsv":"c"};
  expect(evidenceFiles(plan,files)).toEqual(Object.keys(files));
  expect(evidenceFiles(withDefaults,full)).toEqual(Object.keys(full));
  expect(()=>evidenceFiles(withDefaults,files)).toThrow();
  expect(()=>evidenceFiles(plan,full)).toThrow();
});

test("observation requests preserve the pawn location and reject invalid clone inputs",()=>{
  expect(request(run,plan)).toContain("waypoint 0 100 0");
  expect(()=>request("TheIsland",plan)).toThrow();
  expect(()=>request(run,{...plan,mods:["1 2"]})).toThrow();
  expect(()=>request(run,{...plan,sites:[[0,0,NaN]]})).toThrow();
  expect(()=>request(run,{...plan,links:[[0,0,4]]})).toThrow();
  expect(()=>request(run,{...plan,dinos:[[0,0]]})).toThrow();
  expect(request(run,{...plan,viewerTeam:70000})).toContain("watch_team 70000");
  for(const viewerTeam of [1,50001,50001.1,2147483648])
    expect(()=>request(run,{...plan,viewerTeam})).toThrow();
});

test("team clocks exclude switch frames and distinguish world time from an arbitrary update",()=>{
  const {head,frames}=sample();
  const rows=[null,1,4,5,6,29].map((route_s,i)=>({
    ...frames[i===0?0:1],frame:i+1,world:100+i,route_s,viewer_team:i===0?null:i<3?50001:70000,
    actors:frames[i===0?0:1].actors.map((a,j)=>({...a,team:70000,damageable:true,
      pos:[23400,23100,300],ally:i<3?40:i===3?103:j===1?84:100+i})),
  }));
  const check=()=>analyze(run,{...plan,viewerTeam:70000},route,encode([head,...rows]));
  expect(check().issues).toEqual([]);
  expect(check().clocks![0].windows[0]).toMatchObject({control:1,controlWrites:0,writes:2,worldMatches:2,outsideSphere:2,centerDisagreements:0});
  expect(check().clocks![1].windows[0]).toMatchObject({writes:1,worldMatches:0,centerDisagreements:1});
  rows[2].viewer_team=70000;
  expect(check().issues).toContain("Incomplete team control");
  rows[4].actors[1].ally=NaN;
  expect(check().issues).toContain("Incomplete clock observations 11");
});

test("native graph checks compact null slots and compare by same-run weak object identity",()=>{
  const {head,frames,ref,source}=sample();
  const check=()=>analyze(run,plan,route,encode([head,...frames]));
  expect(check().issues).toEqual([]);
  expect(check().edges[0]).toMatchObject({raw:1,slot:0,target:1});
  expect(check().checks).toContain("wake 42 43 400 100 300 true");
  expect(check().checks).toContain("link Wall 1 2 3 0 Floor 6 7 8");
  ref.key="999"; // a different actor even with identical id, class and position
  expect(check().expected[0].verified).toBe(false);
  ref.key="11";
  source.links=[123];
  expect(check().issues.join(" ")).toContain("Link ID mismatch");
});

test("partial routes, duplicate keys, missing states and substituted runs cannot pass",()=>{
  const {head,frames,target}=sample();
  const check=()=>analyze(run,plan,route,encode([head,...frames]));
  expect(()=>analyze(run,plan,route.replace('"0"','"1"'),encode([head,...frames]))).toThrow();
  head.run="other";
  expect(check).toThrow();
  head.run=run;
  target.key="10";
  expect(check).toThrow();
  target.key="11";
  frames.pop();
  frames[1].actors[2]={};
  expect(check().issues.join(" ")).toContain("Incomplete states");
  expect(check().issues.join(" ")).toContain("Incomplete viewer");
});

test("flight replay excludes stale temporaries, unexecuted nodes and airborne samples",()=>{
  const {head,frames}=sample();
  const node={key:"300",node:"DinoShouldFly_SRV_C",tree:"DinoFlyerSeek_BT",draw:0.1,
    passed:true,pawn:true,owner:true};
  const ai={key:"200",chance:0.3,nodes:[node]};
  const check=()=>analyze(run,plan,route,encode([head,...frames]));
  for (const f of frames.slice(1)) Object.assign(f.actors[2],{ai});
  expect(check().flightDraws).toEqual(["0.3 0.1 true"]);
  node.owner=false;
  expect(check().flightDraws).toEqual([]);
  node.owner=true;
  Object.assign(frames[1].actors[2],{flight:true});
  expect(check().flightDraws).toEqual([]);
  Object.assign(frames[2].actors[2],{ai:{...ai,key:"201"}});
  expect(check().flightDraws).toEqual(["0.3 0.1 true"]);
});

test("fresh takeoff needs an uninterrupted owner and a newly bound task on the same pawn",()=>{
  const {head,frames}=sample();
  const node={key:"300",node:"BeginFly_TK_C",tree:"DinoFlyerSeek_BT",pawn:false,owner:false};
  const execute={...node,pawn:true,owner:true};
  const ai={key:"200",nodes:[execute]};
  Object.assign(frames[1].actors[2],{ai:{key:"200",nodes:[node]}});
  Object.assign(frames[2].actors[2],{ai,flight:true,mode:4});
  const check=()=>analyze(run,plan,route,encode([head,...frames])).takeoffs;
  expect(check()).toEqual([{id:[42,43],frame:3,world:103,controller:"200",task:"300"}]);
  node.pawn=node.owner=true;
  expect(check()).toEqual([]);
  node.pawn=node.owner=false;
  ai.key="201";
  expect(check()).toEqual([]);
  ai.key="200";
  frames[2].frame++;
  expect(check()).toEqual([]);
});
