import {expect, test} from "bun:test";
import {compareMovement, movementEvidence, movementInputs, movementOutput} from "./offline-movement.ts";

const spawn = {dir:"S2C", kind:"spawn", guid:8, class:"PlayerPawnTest_C", detail:"loc=[1,2,-10] vel=[0,0,0]"};
const possess = {dir:"C2S", kind:"rpc", name:"ServerAcknowledgePossession", args:{P:"guid:8"}};
const request = {dir:"C2S", kind:"rpc", class:"CharacterMovementComponent", actor_guid:8, t_ms:100,
  name:"ServerMoveDual", args:{TimeStamp0:0.125, InAccel0:[10,0,-2], PendingFlags:1, View0:44,
    TimeStamp:0.25, InAccel:[0,12,0], ClientLoc:[15,20,-10], NewFlags:0, View:45,
    ClientRoll:4, ClientMovementBase:"guid:300", ClientBaseBoneName:"#0", ClientMovementMode:1}};
const old = {...request, name:"ServerMoveOld", args:{OldTimeStamp:0.125, OldAccel:[10,0,-2], OldMoveFlags:1}};
const run = {...request, name:"ServerSetRunning", args:{bNewRunning:true}};
const ack = {dir:"S2C", kind:"rpc", name:"ClientAckGoodMove", actor_guid:8, args:{TimeStamp:0.25}};
function capture(...rows: object[]) {
  return movementInputs([spawn, possess, ...rows].map(row=>JSON.stringify(row)).join("\n"));
}
const first = "sample [0.125,10,0,-2,1,44,4,300,1,null]";
const last = "sample [0.25,0,12,0,0,45,4,300,1,[15,20,-10]]";
const event = (name:string) => "event "+JSON.stringify({...ack, actor_guid:42, name});
const header = ["pawn 42","end 0"];
const result = [...header, first, last, "processed 2", event(ack.name), "end 1"];

test("paired inputs retain distinct fields and share base and roll, with a delayed reply", () => {
  const ref = capture(request, old, run, ack);
  expect(ref.coverage).toEqual({distinctReportedLocations:1,acceleratedSamples:3,sprintCommands:1});
  const output = [...header, "geometry 45", first, last, "processed 2","end 1",
    "sample [0.125,10,0,-2,1,null,0,0,0,null]", "processed 1", "end 1",
    "running true", "processed 0", event(ack.name), "end 1"].join("\n");
  const rust = movementOutput(output,ref.requests);
  expect(rust.bodies).toBe(45);
  const diff = compareMovement(ref,rust);
  expect(diff.inputDifferences).toEqual([]);
  expect(diff.repliesMatch).toBe(true);
  expect(ref.rows).not.toContain(ack.name);
  expect(ref.rows).toContain("1 ServerMoveDual 0.125 10 0 -2 1 44 0.25 0 12 0 15 20 -10 0 4 45 300 1");
  rust.receipts[2].running = false;
  expect(compareMovement(ref,rust).inputDifferences).toHaveLength(1);
});

test("missing, reordered or unprocessed samples fail even with the right acknowledgement", () => {
  const ref = capture(request,ack);
  for (const lines of [result.filter(x=>x!==first), [...header,last,first,...result.slice(4)],
      result.map(x=>x==="processed 2"?"processed 1":x)]) {
    const d = compareMovement(ref,movementOutput(lines.join("\n"),ref.requests));
    expect(d.inputDifferences).toHaveLength(1);
    expect(d.repliesMatch).toBe(true);
  }
});

test("distinguishes dropped, duplicate and changed replies from routing loss", () => {
  const ref = capture(request,ack);
  for (const replacement of ["",event("ClientAdjustPosition"),[event(ack.name),event(ack.name)].join("\n")]) {
    const lines = result.map(x=>x===event(ack.name)?replacement:x).filter(Boolean);
    const d = compareMovement(ref,movementOutput(lines.join("\n"),ref.requests));
    expect(d.inputDifferences).toEqual([]);
    expect(d.repliesMatch).toBe(false);
    expect(d.replyDifferences[0].line).toBe(3);
  }
});

test("refuses unbound, ambiguous or incomplete movement evidence", () => {
  for (const rows of [[ack],[request],[request,request,ack],[{...request,actor_guid:90},ack],
      [{...request,name:"ServerMoveOnlyRotation"},ack], [{...request,args:{...request.args,View0:-1}},ack],
      [request,{kind:"raw_undecoded",actor_guid:8},ack]]) {
    expect(()=>capture(...rows)).toThrow();
  }
  const ref = capture(request,ack);
  expect(()=>movementOutput([...header,"geometry 0",...result.slice(2)].join("\n"),ref.requests)).toThrow();
  expect(()=>movementOutput(result.slice(0,-1).join("\n"),ref.requests)).toThrow();
  expect(()=>movementOutput(result.join("\n").replace("end 1","end 2"),ref.requests)).toThrow();
});

const packet = (dir:string,id:number,acks:number[]=[]) => ({dir,kind:"packet",t_ms:100,args:{id,acks}});
const moveAt = (stamp:number) => ({...request,args:{...request.args,TimeStamp0:stamp-0.125,TimeStamp:stamp}});

test("receipt grouping uses the first transport ACK only and preserves an unconfirmed tail", () => {
  const events = [
    packet("C2S",4), request, packet("C2S",5), moveAt(0.5),
    packet("S2C",20,[4,5]), packet("C2S",6), moveAt(0.75),
    packet("S2C",21,[4,5,6]), packet("C2S",7), moveAt(1),
  ];
  const ref = capture(...events,ack);
  const grouped = ref.packets!;
  expect(ref.coverage.distinctReportedLocations).toBe(1);
  expect(grouped.gaps).toBe(0);
  expect(grouped.evidence.map(p=>[p.id,p.receipt,p.defer])).toEqual([
    [4,20,true],[5,20,false],[6,21,false],[7,undefined,false],
  ]);
  expect(grouped.rows.replace(" defer 1","")).toBe(ref.rows);
  expect(ref.rows).not.toContain("defer");
  // Deliberately change the expected reply. It must never drive scheduling.
  expect(capture(...events,{...ack,args:{TimeStamp:1}}).packets).toEqual(grouped);
  expect(capture(request,ack).packets).toBeUndefined();
});

test("a diagnostic pass shares one clock across packets and charges transport once per client packet", () => {
  const ref = capture(packet("C2S",4), request, run, {...packet("C2S",5),t_ms:130},
    {...moveAt(0.5),t_ms:130}, {...packet("S2C",20,[4,5]),t_ms:170}, {...ack,t_ms:170});
  expect(ref.rows.match(/ack \d+/g)).toEqual(["ack 4","ack 5"]);
  expect(ref.packets!.rows.split("\n").map(s=>s.match(/defer \d+/)?.[0]))
    .toEqual([undefined,"defer 31","defer 31",undefined]);
  expect(ref.rows).not.toContain("defer");
});

test("shared receipts, separate receipts and an unconfirmed tail do not excuse any strict extra", () => {
  const ref = capture(packet("C2S",1),request,packet("C2S",2),moveAt(0.5),
    packet("S2C",9,[1,2]),packet("S2C",10,[1,2]),packet("C2S",3),moveAt(0.75),
    packet("S2C",11,[3]),{...ack,t_ms:100,args:{TimeStamp:0.75}},packet("C2S",4),moveAt(1));
  const replies = [0.25,0.5,0.75,1].map(timestamp=>({timestamp,name:ack.name}));
  const rust = {replies, receipts: ref.requests.map(r=>({...r,processed:r.samples.length})), passes:[],bodies:undefined,
    survivor:undefined,playerId:undefined,packages:[]};
  const diff = compareMovement(ref,rust);
  expect(diff.repliesMatch).toBe(false);
  const evidence = movementEvidence(ref,rust,diff);
  expect(evidence.counts).toEqual({sharedWithNext:1,lastInReceipt:1,unconfirmed:1});
  expect(evidence.extras[0].packet?.receipts).toEqual([9,10]);
  expect(evidence.firstReceiptReplies).toBe(1);
  ref.replies = [...replies].reverse();
  expect(compareMovement(ref,rust)).toMatchObject({repliesMatch:false,replyDifferences:[]});
});

test("pending and readiness traces stay independent of wire evidence", () => {
  const ref = capture(request,ack);
  const pass = {ms:1,pending:ref.replies[0],ready:false,queuedBits:80,enqueued:0,replicate:true,remaining:null};
  const lines = [...header,first,last,"pass "+JSON.stringify(pass),"processed 2","end 1"];
  const rust = movementOutput(lines.join("\n"),ref.requests);
  expect(rust.passes).toEqual([pass]);
  const withCheck=(timestamp:number,errorSquared:number)=>{
    const positionCheck={timestamp,errorSquared,overridden:true};
    const row="pass "+JSON.stringify({...pass,positionCheck});
    return movementOutput(lines.map(l=>l.startsWith("pass ")?row:l).join("\n"),ref.requests);
  };
  expect(withCheck(0.25,256).passes[0].positionCheck?.overridden).toBe(true);
  const checked=withCheck(0.25,256);
  const evidence=()=>movementEvidence(ref,checked,compareMovement(ref,checked)).positionChecks.ClientAckGoodMove;
  expect(evidence()).toEqual({checked:1,overridden:1,unknown:0});
  checked.passes.push(checked.passes[0]);
  expect(evidence()).toEqual({checked:0,overridden:0,unknown:1});
  expect(()=>withCheck(0.125,256)).toThrow("Invalid movement position check");
  expect(()=>withCheck(0.25,-1)).toThrow("Invalid movement position check");
  expect(compareMovement(ref,rust)).toMatchObject({repliesMatch:false,inputDifferences:[]});
  expect(()=>movementOutput([...lines,...result.slice(2)].join("\n"),capture(request,moveAt(0.5),ack).requests))
    .toThrow("Incomplete movement pass trace");
});

test("packet evidence rejects stale boundaries and exposes capture gaps", () => {
  expect(()=>capture(packet("S2C",1),request,ack)).toThrow("Missing packet");
  expect(()=>capture(packet("C2S",1),request,packet("C2S",1),ack)).toThrow("Repeated packet");
  expect(()=>capture(packet("C2S",1),{...request,t_ms:101},ack)).toThrow("Missing packet");
  expect(capture(packet("C2S",1),request,packet("C2S",3),ack).packets?.gaps).toBe(1);
});

const timeline=(...points:number[])=>({kind:"stockFrames",timeline:[
  "frame\tworld\tconnection\tinPacket\toutPacket\tticks\tqueuedBytes\telapsedNs",
  ...points.map((id,i)=>[10+i,i/30,"111111111111111111",id,5,i,-32,(90+i*25)*1e6].join("\t")),
].join("\n")});

test("measured packet watermarks split shared receipts and combine unacknowledged packets",()=>{
  const events=[packet("C2S",1),request,packet("C2S",2),moveAt(0.5),packet("C2S",3),moveAt(0.75)];
  const single=capture(...events,packet("S2C",5,[1,2]),ack,timeline(0,1,3));
  expect(single.schedule?.passes).toEqual([
    {frame:11,ms:16,defer:false,queuedBytes:-32},{frame:12,ms:41,defer:true,queuedBytes:-32},
    {frame:12,ms:41,defer:false,queuedBytes:-32},
  ]);
  expect(single.rows).toContain("ack 1 dispatch 16 credit -32");
  expect(single.rows).toContain("ack 2 defer 41");
  expect(capture(...events,{...ack,args:{TimeStamp:0.75}},timeline(0,1,3)).rows).toEqual(single.rows);
  expect(capture(...events,ack,timeline(0,3)).schedule?.batches).toBe(1);
  expect(()=>capture(...events,ack,timeline(0,2,1))).toThrow("Discontinuous");
  expect(()=>capture(...events,ack,timeline(1,3))).toThrow("Unbracketed");
  expect(()=>capture(...events,ack,timeline(0,1))).toThrow("timeline ended");
  const broken=timeline(0,1,3);
  for (const body of [broken.timeline.replace("12\t","13\t"),broken.timeline.replace("111111111111111111","111111111111111112")])
    expect(()=>capture(...events,ack,{...broken,timeline:body})).toThrow("Discontinuous");
  const tail=capture(packet("C2S",1),request,ack,{...packet("C2S",2),t_ms:160},
    {...moveAt(0.5),t_ms:160},timeline(0,1));
  expect(tail.schedule?.unmeasured).toBe(1);
  expect(tail.rows.split("\n")).toHaveLength(3);
});

test("rotation-only moves keep the packed view, roll and timestamp without fabricating a location",()=>{
  const turn={...request,name:"ServerMoveOnlyRotation",args:{TimeStamp:0.25,ClientRoll:7,View:4294967295}};
  const ref=capture(turn,ack);
  const actual=movementOutput([...header,"rotation [0.25,7,4294967295]","processed 0",event(ack.name),"end 1"].join("\n"),ref.requests);
  expect(ref.rows).toContain("ServerMoveOnlyRotation 0.25 7 4294967295");
  expect(compareMovement(ref,actual).inputDifferences).toEqual([]);
  expect(ref.coverage.distinctReportedLocations).toBe(0);
  actual.receipts[0].rotation![1]++;
  expect(compareMovement(ref,actual).inputDifferences).toHaveLength(1);
});
