import {expect,test} from "bun:test";
import {episodes,kind,passByStamp,replyRows} from "./movement-scan.ts";

const diff=(timestamp:number,expected:string[],actual:string[],mode=3)=>({timestamp,mode,expected,actual});

test("differences split into episodes at gaps and keep kinds, modes and fallback overrides", () => {
  const passes=new Map([[1.1,{positionCheck:{timestamp:1.1,errorSquared:200,overridden:true}}]]);
  const groups=episodes([
    diff(5,["ClientAckGoodMove"],["ClientAdjustPosition"]),
    diff(1,["ClientAckGoodMove"],["ClientAdjustPosition"]),
    diff(1.1,["ClientAdjustPosition"],["ClientAckGoodMove"],1),
    diff(1.5,["ClientAckGoodMove"],["ClientAdjustPosition"]),
    diff(1.9,["ClientAckGoodMove"],["ClientAdjustPosition"]),
  ],passes);
  // 1.9 is 0.9 s after the episode began but only 0.4 s after its last difference.
  expect(groups.map(g=>[g.from,g.to,g.count,g.fallback])).toEqual([[1,1.9,4,1],[5,5,1,0]]);
  expect(groups[0].kinds).toEqual({"Ack -> Adjust":3,"Adjust -> Ack":1});
  expect(groups[0].modes).toEqual({swim:3,walk:1});
});

test("a missing reply reads as none", () => {
  expect(kind(diff(1,["ClientAckGoodMove"],[]))).toBe("Ack -> none");
  expect(kind(diff(1,[],["ClientVeryShortAdjustPosition"]))).toBe("none -> VeryShortAdjust");
});

test("each checked client timestamp maps to the Rust pass for its request", () => {
  const sample=(t:number,loc:number[]|null)=>[t,0,0,0,0,0,0,0,1,loc];
  const passes=passByStamp({
    requests:[{line:1,ms:1,name:"ServerMoveDual",samples:[sample(0.5,null),sample(0.6,[1,2,3])]},
      {line:2,ms:2,name:"ServerMoveOnlyRotation",samples:[],rotation:[0.7,0,0]}],
    rust:{replies:[],passes:[{mode:1},{mode:3}]},
  });
  expect([...passes.entries()]).toEqual([[0.6,{mode:1}],[0.7,{mode:3}]]);
});

test("reply rows keep the payload and match the float32 client timestamp", () => {
  const row=(name:string,args:object)=>JSON.stringify({dir:"S2C",kind:"rpc",name,args});
  const rows=replyRows([
    "pass {}",
    "event "+row("ClientAdjustPosition",{TimeStamp:3.8452513,NewLoc:[1,2,3],NewVel:[0,0,0],NewBase:"guid:7",ServerMovementMode:3}),
    "event "+row("ClientAckGoodMove",{TimeStamp:3.9}),
    "event "+row("ServerMove",{TimeStamp:4}),
  ],"event ");
  expect(rows.get(Math.fround(3.8452513))).toEqual([{name:"Adjust",text:"loc [1.0,2.0,3.0] vel [0.0,0.0,0.0] mode swim base guid:7"}]);
  expect(rows.get(Math.fround(3.9))).toEqual([{name:"Ack",text:""}]);
  expect(rows.size).toBe(2);
});
