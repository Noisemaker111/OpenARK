import {expect,test} from "bun:test";
import {baseDifferences,episodes,kind,parseExport,passByStamp,replyRows,stockBaseNames} from "./movement-scan.ts";

const diff=(timestamp:number,expected:string[],actual:string[],mode=3)=>({timestamp,mode,expected,actual});

test("differences split into episodes at gaps and keep kinds and modes", () => {
  const groups=episodes([
    diff(5,["ClientAckGoodMove"],["ClientAdjustPosition"]),
    diff(1,["ClientAckGoodMove"],["ClientAdjustPosition"]),
    diff(1.1,["ClientAdjustPosition"],["ClientAckGoodMove"],1),
    diff(1.5,["ClientAckGoodMove"],["ClientAdjustPosition"]),
    diff(1.9,["ClientAckGoodMove"],["ClientAdjustPosition"]),
  ]);
  // 1.9 is 0.9 s after the episode began but only 0.4 s after its last difference.
  expect(groups.map(g=>[g.from,g.to,g.count])).toEqual([[1,1.9,4],[5,5,1]]);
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

test("stock base GUIDs resolve through exports to the spawned actor or the map path", () => {
  const mesh="d40200000e0000005374727563747572654d65736800";
  expect(parseExport(mesh)).toEqual({outer:724,names:["StructureMesh"]});
  const name=stockBaseNames([
    JSON.stringify({dir:"S2C",kind:"spawn",guid:724,class:"Floor_Stone_C",detail:"loc=[66237.0,251015.1,-14359.5] vel=[0.0,0.0,0.0]"}),
    `{"x":"guid:1174;ref:1174=${mesh}"}`,
    `{"x":"ref:3343=0100000001000000000000000c0000004c616e6473636170655f3000080000004d6573685f313200"}`,
  ]);
  expect(name("guid:1174")).toBe("Floor_Stone_C.StructureMesh@[66237.0,251015.1,-14359.5]");
  expect(name("guid:3343")).toBe("Landscape_0.Mesh_12");
  expect(name("guid:9")).toBeUndefined();
});

test("base fields compare only corrections both servers sent, matching structures by class and place", () => {
  const mesh="d40200000e0000005374727563747572654d65736800";
  const adjust=(t:number,base:string,hasBase:boolean,relative=false)=>JSON.stringify({dir:"S2C",kind:"rpc",name:"ClientAdjustPosition",
    args:{TimeStamp:t,NewBase:base,bHasBase:hasBase,bBaseRelativePosition:relative}});
  const stock=[
    JSON.stringify({dir:"S2C",kind:"spawn",guid:724,class:"Floor_Stone_C",detail:"loc=[66237.0,251015.1,-14359.5]"}),
    `{"x":"ref:1174=${mesh}"}`,
    adjust(1,"guid:1174",true), adjust(2,"guid:1174",true), adjust(3,"guid:1174",true), adjust(4,"guid:1174",true),
  ];
  const rust=[adjust(1,"guid:1210",true),adjust(2,"guid:0",true),adjust(3,"guid:1210",false,true)].map(x=>"event "+x);
  const pending=(t:number,base:string)=>({pending:{name:"ClientAdjustPosition",timestamp:t,base}});
  const passes=new Map([[1,pending(1,"Floor_Stone_C.StructureMesh@[66237.03,251015.1,-14359.5]")],
    [2,pending(2,"Floor_Stone_C.StructureMesh@[66237.0,251015.1,-14359.5]")],[3,pending(3,"Wall_Stone_C.StructureMesh@[1,2,3]")]]);
  expect(baseDifferences(stock,rust,passes).map(d=>[d.timestamp,d.field])).toEqual([
    [2,"wire base null"],[3,"hasBase"],[3,"relative"],[3,"base component"],
  ]);
});
