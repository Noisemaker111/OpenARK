import {expect,test} from "bun:test";
import {capturePlan} from "./survivor-loop.ts";

const body=(guid:number)=>({guid,actor_guid:guid});
const spawn=(guid:number,cls:string)=>({dir:"S2C",kind:"spawn",...body(guid),class:cls,detail:"loc=[0,0,0] vel=[0,0,0]"});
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
const move=(TimeStamp:number,x:number)=>({...rpc("ServerMove",{TimeStamp,ClientLoc:[x,0,0],InAccel:[x,0,0],
  CompressedMoveFlags:0,View:0,ClientRoll:0,ClientMovementBase:"guid:0",ClientBaseBoneName:"#0",ClientMovementMode:1}),
  actor_guid:8,class:"CharacterMovementComponent"});
const ack=(TimeStamp:number)=>({...rpc("ClientAckGoodMove",{TimeStamp}),actor_guid:8,class:"CharacterMovementComponent"});
const route=[move(1,0),ack(1),move(2,120),ack(2)];
const bag="guid:12", box="guid:20";
const itemID=[4,5], transfer={inventoryComp:box,itemID,requestedQuantity:3};
const deposit=rpc("ServerTransferToRemoteInventory",transfer), withdraw=rpc("ServerTransferFromRemoteInventory",transfer);
const add=(forInventory:string)=>({...rpc("ClientAddActorItem",{forInventory,bEquipItem:false,ShowHUDNotification:true,
  ItemInfo:"ItemNetInfo(ItemNetInfo { item_archetype: NetworkGuid(7), item_id1: 4, item_id2: 5, item_quantity: 2, slot_index: 3, is_engram: false, item_stat_values: [2, 1] })"}),
  detail:";item_path=/Game/A.A_C"});
const remove=(forInventory:string)=>rpc("ClientRemoveActorItem",{forInventory,ItemId:itemID});
const inventory=[
  ...[false,true].map(bInventoryItems=>({...rpc("ServerRequestActorItems",{forInventory:bag,bInventoryItems,bIsFirstSpawn:true}),
    detail:";ref:12=08000000110000005072696d616c496e76656e746f72793100"})),
  ...[true,false].flatMap(bEquippedItems=>[
    rpc("ClientStartReceivingActorItems",{forInventory:bag,bEquippedItems}),...bEquippedItems?[]:[add(bag)],
    rpc("ClientFinishedReceivingActorItems",{forInventory:bag,bEquippedItems})]),
];
const both=[deposit,remove(bag),add(box),withdraw,remove(box),add(bag)];
const plan=(...rows:object[])=>capturePlan(rows.map((e,i)=>JSON.stringify({t_ms:i,...e})).join("\n"));

test("one survivor, acknowledged travel and two distinct full-stack notification pairs",()=>{
  const p=plan(...join,possess,...route,...inventory,...both);
  expect(p.evidence.missingReceipts).toEqual([]);
  expect(p.evidence.travel).toMatchObject({goodMoves:2,locations:2,acknowledged:true});
  expect(p.evidence.deposit.receipts[0].added).toBeLessThan(p.evidence.withdraw.receipts[0].request);
  expect(p.evidence.roundTrips).toEqual([{deposit:p.evidence.deposit.receipts[0].request,withdraw:p.evidence.withdraw.receipts[0].request}]);
  expect(p.missing).toEqual(["craft","build","fire","reload","dismount"]);
  expect(p.evidence.unverified).toContain("saved inventory ownership");
});

test("join, stationary ACKs, missing replies and transport receipts never prove travel",()=>{
  const inputOnly=plan(...join,possess,move(1,0),move(2,120));
  expect(inputOnly.evidence.travel).toMatchObject({input:true,acknowledged:false});
  expect(inputOnly.missing).not.toContain("travel");
  for (const rows of [[],[move(1,0),ack(1),move(2,0),ack(2)],route.slice(0,3),
      [...route.slice(0,3),{dir:"S2C",kind:"packet",args:{id:2,acks:[1]}}],
      [...route,ack(2)],[...route.slice(0,3),ack(3)],[...route.slice(0,3),{...ack(2),actor_guid:9}],
      [move(1,0),ack(1),{...move(2,120),actor_guid:9},ack(2)]]) {
    expect(plan(...join,possess,...rows).evidence.missingReceipts).toEqual(["travel","deposit","withdraw"]);
  }
});

test("missing, duplicated or conflicting player links cannot support later receipts",()=>{
  for (const setup of [join,[...join,possess,possess],[...join,{...possess,...body(9)}],
      [...join,rpc("ServerAcknowledgePossession",{P:"guid:9"})],[...join.slice(0,-2),join.at(-1)!,possess],
      [...join,possess,props(2,{Pawn:"guid:9"})],[...join.slice(1),possess]]) {
    const e=plan(...setup,...route,...inventory,...both).evidence;
    expect(e.possessed).toBe(false);
    expect(e.missingReceipts).toContain("travel");
    expect(e.deposit.receipts).toEqual([]);
    expect(e.withdraw.receipts).toEqual([]);
  }
});

test("the same container and item must return the entire stack",()=>{
  const zero=rpc("ClientUpdateItemQuantity",{forInventory:bag,ItemId:itemID,ItemQuantity:0});
  const take=rpc("ClientRemoveActorItem",{forInventory:bag,ItemId:itemID,showHUDMessage:true});
  const out=[...join,possess,...inventory,deposit,zero,take,add(box)];
  const p=plan(...out,withdraw,remove(box),add(bag)).evidence;
  expect(p.deposit.receipts[0]).toMatchObject({zeroed:out.length-2,removeNotice:true,addNotice:true,equipped:false});
  expect(p.roundTrips).toHaveLength(1);
  const other=JSON.parse(JSON.stringify([withdraw,remove(box),add(bag)]).replaceAll("[4,5]","[4,6]").replace("item_id2: 5","item_id2: 6"));
  const different=plan(...out,...other).evidence;
  expect(different.withdraw.receipts).toHaveLength(1);
  expect(different.roundTrips).toEqual([]);
});

test("only the original hotbar assignment may follow the unslotted withdrawal",()=>{
  const alternate=(f:string,t:string)=>JSON.parse(JSON.stringify(add(bag)).replace(f,t));
  const unslotted=alternate("slot_index: 3","slot_index: 0");
  const prefix=[...join,possess,...inventory,...both.slice(0,-1),unslotted];
  const correct=plan(...prefix,add(bag)).evidence;
  expect(correct.roundTrips).toHaveLength(1);
  expect(correct.withdraw.receipts[0].restoredSlot).toBe(3);
  for (const extra of [unslotted,alternate("slot_index: 3","slot_index: 2"),alternate("NetworkGuid(7)","NetworkGuid(8)"),
      alternate("item_quantity: 2","item_quantity: 1"),add(box)]) {
    expect(plan(...prefix,extra).evidence.withdraw.receipts).toEqual([]);
  }
  expect(plan(...prefix,add(bag),add(bag)).evidence.roundTrips).toEqual([]);
});

test("withdrawal cannot reuse a deposit, and inputs stay visible without matched receipts",()=>{
  for (const replies of [[],[add(box)],[remove(bag)],[remove(box),add(bag)],[remove(bag),add("guid:99")],
      [remove(bag),{...add(box),...body(9)}],[remove(bag),add(box),add(box)],
      [remove(bag),rpc("ClientStartReceivingActorItems"),add(box)],
      [rpc("ClientRemoveActorItem",{forInventory:bag,ItemId:[4,9]}),add(box)],
      [deposit,remove(bag),add(box)],[remove(bag),add(box),deposit,remove(bag),add(box)]]) {
    const p=plan(...join,possess,...inventory,deposit,...replies,withdraw);
    expect(p.missing).not.toContain("deposit");
    expect(p.evidence.missingReceipts).toContain("deposit");
    expect(p.evidence.missingReceipts).toContain("withdraw");
  }
  const p=plan(...join,possess,...inventory,...both.slice(0,4));
  expect(p.evidence.deposit.receipts).toHaveLength(1);
  expect(p.evidence.withdraw.receipts).toHaveLength(0);
  const wrongCount=rpc(deposit.name,{...transfer,requestedQuantity:2});
  expect(plan(...join,possess,...inventory,wrongCount,remove(bag),add(box)).evidence.deposit.receipts).toEqual([]);
  expect(plan(...join,possess,...both).evidence.deposit.receipts).toEqual([]);
});
test("require the possessed weapon, same projectile and both clip changes",()=>{
  const weapon=(name:string,args:object={})=>({...rpc(name,args),...body(22)});
  const aim={Origin:[1,2,3],ShootDir:[0,1,0]};
  const evidence=(reply:object,finish:object[])=>plan(...join,possess,props(8,{CurrentWeapon:"guid:22"}),
    props(22,{Owner:"guid:8",MyPawn:"guid:8",CurrentAmmoInClip:1}),weapon("ServerStartFire"),
    weapon("ServerFireProjectile",aim),reply,props(22,{CurrentAmmoInClip:0}),
    weapon("ServerStartReload"),weapon("ClientStartReload"),...finish).evidence.projectile;
  const echo=weapon("ClientsFireProjectile",aim), end=props(22,{CurrentAmmoInClip:1});
  expect(evidence(echo,[end])?.clip).toEqual([1,0,1]);
  expect(evidence(echo,[])).toBeUndefined();
  expect(evidence({...echo,...body(24)},[end])).toBeUndefined();
  expect(evidence(echo,[props(8,{CurrentWeapon:"guid:24"}),end])).toBeUndefined();
  expect(evidence(weapon("ClientsFireProjectile",{...aim,Origin:[1,2,4]}),[end])).toBeUndefined();
});
