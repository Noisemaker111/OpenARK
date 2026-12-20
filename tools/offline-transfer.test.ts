import {expect,test} from "bun:test";
import {transferPlan,compareTransfer,type TransferPlan} from "./offline-transfer.ts";
import {recheckAction} from "./offline-recheck.ts";
import {mkdtempSync,writeFileSync,rmSync} from "node:fs";
import {join as pathJoin} from "node:path";
import {tmpdir} from "node:os";

const body=(guid:number)=>({guid,actor_guid:guid});
const spawn=(guid:number,cls:string,detail="loc=[0,0,0] vel=[0,0,0]")=>({dir:"S2C",kind:"spawn",...body(guid),class:cls,detail});
const props=(guid:number,props:object)=>({dir:"S2C",kind:"props",...body(guid),props});
const rpc=(name:string,args:object={})=>({dir:name.startsWith("Server")?"C2S":"S2C",kind:"rpc",name,...body(2),args});
const join=[
  {dir:"S2C",kind:"control",name:"NMT_Welcome"},{dir:"C2S",kind:"control",name:"NMT_Join"},
  spawn(2,"PlayerControllerBlueprint_C"),props(2,{PlayerState:"guid:4"}),
  rpc("ClientRestart",{NewPawn:"guid:8"}),rpc("ClientGameStarted"),rpc("ServerReceivedPlayerControllerAck"),
  spawn(4,"ShooterPlayerState"),props(4,{Owner:"guid:2","MyPlayerDataStruct.PlayerDataID":57}),
  spawn(8,"PlayerPawnTest_Female_C"),
  props(8,{Controller:"guid:2",PlayerState:"guid:4",LinkedPlayerDataID:57,bIsConnected:true}),
];
const possess=rpc("ServerAcknowledgePossession",{P:"guid:8"});
const bag="guid:12", box="guid:20", itemID=[4,5];
const path="/Game/PrimalEarth/Weapons/PrimalItem_WeaponMetalPick.PrimalItem_WeaponMetalPick_C";
const info=(slot:number)=>`ItemNetInfo(ItemNetInfo { item_archetype: NetworkGuid(7), item_id1: 4, item_id2: 5, item_quantity: 2, slot_index: ${slot}, is_engram: false, item_stat_values: [2, 1] })`;
const add=(forInventory:string,slot=3)=>({...rpc("ClientAddActorItem",{forInventory,bEquipItem:false,ShowHUDNotification:true,ItemInfo:info(slot)}),
  detail:`;item_path=${path}`});
const refHex=(actor:number,name:string)=>{
  const n=Buffer.from(name+"\0");
  const head=Buffer.alloc(8); head.writeUInt32LE(actor,0); head.writeUInt32LE(n.length,4);
  return Buffer.concat([head,n]).toString("hex");
};
const boxRef=`;ref:20=${refHex(30,"PrimalInventoryBP_PreservingBin_C1")}`;
const deposit={...rpc("ServerTransferToRemoteInventory",{inventoryComp:box,itemID,requestedQuantity:3,bAlsoTryToEqup:false}),detail:boxRef};
const withdraw={...rpc("ServerTransferFromRemoteInventory",{inventoryComp:box,itemID,requestedQuantity:3,ToSlotIndex:-1,bEquipItem:false}),detail:boxRef};
const zero=(forInventory:string)=>rpc("ClientUpdateItemQuantity",{forInventory,ItemId:itemID,ItemQuantity:0});
const remove=(forInventory:string)=>rpc("ClientRemoveActorItem",{forInventory,ItemId:itemID,showHUDMessage:true});
const inventory=[
  ...[false,true].map(bInventoryItems=>({...rpc("ServerRequestActorItems",{forInventory:bag,bInventoryItems,bIsFirstSpawn:true}),
    detail:";ref:12=08000000110000005072696d616c496e76656e746f72793100"})),
  ...[true,false].flatMap(bEquippedItems=>[
    rpc("ClientStartReceivingActorItems",{forInventory:bag,bEquippedItems}),...bEquippedItems?[]:[add(bag)],
    rpc("ClientFinishedReceivingActorItems",{forInventory:bag,bEquippedItems})]),
];
const remoteAdd={...rpc("ClientAddActorItem",{forInventory:box,bEquipItem:false,ShowHUDNotification:true,
  ItemInfo:"ItemNetInfo(ItemNetInfo { item_archetype: NetworkGuid(8), item_id1: 9, item_id2: 9, item_quantity: 7, slot_index: 0, is_engram: false, item_stat_values: [0, 0] })"}),
  detail:";item_path=/Game/X.PrimalItemResource_Stone_C"};
const rows=[...join,possess,spawn(30,"PreservingBin_C","loc=[10,20,30] vel=[0,0,0]"),...inventory,
  {...rpc("ServerActorViewRemoteInventory",{InventoryComp:box}),detail:boxRef},
  {...rpc("ServerRequestActorItems",{forInventory:box,bInventoryItems:true,bIsFirstSpawn:false}),detail:boxRef},
  rpc("ClientStartReceivingActorItems",{forInventory:box,bEquippedItems:false}),remoteAdd,
  rpc("ClientFinishedReceivingActorItems",{forInventory:box,bEquippedItems:false}),
  deposit,zero(bag),remove(bag),add(box,0),
  withdraw,zero(box),remove(box),add(bag,0),add(bag,3)];
const text=rows.map((e,i)=>JSON.stringify({t_ms:i,...e})).join("\n");

const planOf=()=>transferPlan(text);

const ev=(name:string,args:object,detail="")=>`event ${JSON.stringify({dir:"S2C",kind:"rpc",name,guid:2,actor_guid:2,args,...(detail?{detail}:{})})}`;
const rustInfo=(slot:number)=>`ItemNetInfo(ItemNetInfo { item_archetype: NetworkGuid(9), item_id1: 4, item_id2: 5, item_quantity: 2, slot_index: ${slot}, is_engram: false, item_stat_values: [2, 1] })`;
const rustAdd=(inv:string,slot:number)=>ev("ClientAddActorItem",{forInventory:inv,ItemInfo:rustInfo(slot),bEquipItem:false,ShowHUDNotification:true},`;item_path=${path}`);
function rustOutput({restored=3,controlLeak=false,depositState="0 3"}: {restored?:number;controlLeak?:boolean;depositState?:string}={}) {
  const cls="PrimalItem_WeaponMetalPick_C";
  return [
    "survivor 57","pawn 8","inventory 2 12","container 30 20 99",
    "end join",`state initial 3 0 ${cls} -`,"end open",`state open 3 0 ${cls} -`,
    ...(controlLeak?[rustAdd(bag,0)]:[]),
    "end control-withdraw-before-deposit","state control-withdraw-before-deposit 3 0 "+cls+" -",
    "end control-unknown-remote","state control-unknown-remote 3 0 "+cls+" -",
    ev("ClientUpdateItemQuantity",{forInventory:bag,ItemId:itemID,ItemQuantity:0}),
    ev("ClientRemoveActorItem",{forInventory:bag,ItemId:itemID,showHUDMessage:true}),
    rustAdd(box,0),"end deposit",`state deposit ${depositState} ${depositState.startsWith("0")?"-":cls} ${cls}`,
    "saved deposit PreservingBin_C 3 1",
    "end control-deposit-again","state control-deposit-again 0 3 - "+cls,
    ev("ClientUpdateItemQuantity",{forInventory:box,ItemId:itemID,ItemQuantity:0}),
    ev("ClientRemoveActorItem",{forInventory:box,ItemId:itemID,showHUDMessage:true}),
    rustAdd(bag,0),rustAdd(bag,restored),"end withdraw","state withdraw 3 0 "+cls+" -",
    "saved withdraw PlayerPawnTest_Female_C 3 1",
    "end control-withdraw-again","state control-withdraw-again 3 0 "+cls+" -","drained",
  ].join("\n")+"\n";
}

test("plan is derived from the recording, not from session GUIDs",()=>{
  const p=planOf();
  expect(p.itemID).toEqual([4,5]);
  expect(p.quantity).toBe(3);
  expect(p.actorClass).toBe("PreservingBin_C");
  expect(p.inventoryClass).toBe("PrimalInventoryBP_PreservingBin_C");
  expect(p.location).toEqual([10,20,30]);
  expect(p.initialSlot).toBe(3);
  expect(p.pawnClass).toBe("PlayerPawnTest_Female_C");
  expect(p.remoteItems).toEqual(["9 9"]);
  expect(p.deposit).toMatchObject({removeNotice:true,addNotice:true,equipped:false});
  expect(p.withdraw.restoredSlot).toBe(3);
});

test("matching Rust receipts, conservation and saved ownership pass",()=>{
  const r=compareTransfer(planOf(),rustOutput());
  expect(r.problems).toEqual([]);
  expect(r.status).toBe("observed-match");
  expect(()=>compareTransfer(planOf(),rustOutput().replace("survivor 57","survivor 58"))).toThrow();
});

test("standalone recheck refuses altered replies and flags a changed verdict",()=>{
  const dir=mkdtempSync(pathJoin(tmpdir(),"transfer-check-"));
  const decoded=pathJoin(dir,"stock.decoded.jsonl"), file=pathJoin(dir,"report.json"), reply=pathJoin(dir,"rust.txt");
  const hash=(s:string)=>new Bun.CryptoHasher("sha256").update(s).digest("hex");
  try {
    writeFileSync(decoded,text);
    const output=rustOutput();
    writeFileSync(reply,output);
    const report={plan:planOf(),capture:hash(text),responseHash:hash(output),adapter:"a",save:"s",profile:"p"};
    writeFileSync(file,JSON.stringify({...report,status:"observed-match"}));
    expect(recheckAction(file,decoded).code).toBe(0);
    writeFileSync(file,JSON.stringify({...report,status:"different"}));
    expect(recheckAction(file,decoded).code).toBe(2);
    writeFileSync(reply,output+"\n");
    expect(()=>recheckAction(file,decoded)).toThrow("changed evidence");
  } finally {rmSync(dir,{recursive:true,force:true});}
});

test("wrong restored slot, leaked control transfer and lost deposit all differ",()=>{
  const p=planOf();
  expect(compareTransfer(p,rustOutput({restored:2})).problems.join(" ")).toContain("restored-slot");
  expect(compareTransfer(p,rustOutput({controlLeak:true})).problems.join(" ")).toContain("control-withdraw-before-deposit emitted");
  expect(compareTransfer(p,rustOutput({depositState:"3 0"})).problems.join(" ")).toContain("state deposit");
});

test("unsupported transfer flags in the recording are rejected, never replayed differently",()=>{
  const bad=rows.map(e=>JSON.stringify(e)==JSON.stringify(withdraw)?{...withdraw,args:{...withdraw.args,ToSlotIndex:0}}:e);
  expect(()=>transferPlan(bad.map((e,i)=>JSON.stringify({t_ms:i,...e})).join("\n"))).toThrow("Unsupported transfer flags");
  expect(()=>transferPlan(text.split("\n").slice(0,-5).join("\n"))).toThrow();
});
