import {expect, test} from "bun:test";
import {compareMovement, movementInputs, movementOutput} from "./offline-movement.ts";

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
