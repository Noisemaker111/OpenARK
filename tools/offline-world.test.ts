import { expect, test } from "bun:test";
import { compareWorld, worldReference } from "./offline-world.ts";

const spawn = (guid:number, cls:string, detail="loc=[1.0,2.0,3.0]") =>
  ({kind:"spawn",guid,actor_guid:guid,class:cls,detail});
const props = (guid:number,fields:object,actor_guid=guid) => ({kind:"props",guid,actor_guid,props:fields});
const requests = [
  {dir:"C2S",kind:"rpc",guid:2,name:"ServerReceivedPlayerControllerAck"},
  {dir:"C2S",kind:"rpc",guid:2,name:"ServerAcknowledgePossession",args:{P:"guid:8"}},
];
const player = [spawn(8,"PlayerPawn_C"),props(8,{LinkedPlayerDataID:42,Controller:"guid:2"})];
const json = (e:object) => JSON.stringify({dir:"S2C",t_ms:1,...e});
const trace = (extra:object[]) => [...requests,...player,...extra].map(json).join("\n");
const replay = (extra:object[]) => ["survivor 42","pawn 8",...[...player,...extra].map(e=>"event "+json(e)),
  "world drained 9"].join("\n");
const compare = (a:object[],b:object[]) => compareWorld(worldReference(trace(a)),replay(b));

function dino(guid:number, id:number, health:number, level=12) {
  return [spawn(guid,"Dodo_C"),props(guid,{DinoID1:9,DinoID2:id,ReplicatedCurrentHealth:health,Instigator:"guid:"+guid}),
    {kind:"subobject",actor_guid:guid,guid:guid+1,class:"PrimalCharacterStatusComponent",name:"DinoStatus"},
    props(guid+1,{BaseCharacterLevel:level},guid)];
}

test("reordering and session GUIDs do not choose a dino or hide changed actor and component state", () => {
  const a = [...dino(10,1,80),...dino(12,2,60)];
  const b = [...dino(10,2,60),...dino(12,1,80)];
  const baseline = compare(a,b);
  expect(baseline.status).toBe("inconclusive");
  expect(baseline.byKind.dino).toBe(2);
  expect(baseline.dinoObservations.ReplicatedMaxTorpor).toEqual({
    matched:0,changed:0,stockOnly:0,rustOnly:0,unobserved:2,
  });
  expect(baseline.byField).toEqual({Controller:{unresolved:1}});
  const changes = compare(a,[...dino(10,2,60),...dino(12,1,78,13),
    {...props(12,{ReplicatedCurrentHealth:80}),t_ms:2}]);
  expect(changes.pairs.find(p=>p.key==="dino:9:1")?.changes).toEqual([
    {field:"ReplicatedCurrentHealth",kind:"changed",stock:80,rust:78},
    {field:"DinoStatus.BaseCharacterLevel",kind:"changed",stock:12,rust:13},
  ]);
  expect(changes.rust.laterProps).toBe(1);
  expect(changes.dinoObservations.ReplicatedCurrentHealth).toEqual({
    matched:1,changed:1,stockOnly:0,rustOnly:0,unobserved:0,
  });
});

test("private controller references must be unique, stable, dynamic and never addressed", () => {
  const animal=(guid:number,id:number,controller:number)=>[
    ...dino(guid,id,80),props(guid,{Controller:"guid:"+controller})];
  const a=animal(10,1,20), b=animal(12,1,24);
  const good=compare(a,b);
  expect(good.controllerReferences.bothPrivate).toBe(1);
  expect(good.byField.Controller.unresolved).toBe(2); // player and dino remain unresolved
  for (const bad of [dino(12,1,80),animal(12,1,25),animal(12,1,2),[...b,spawn(24,"Controller_C")],
    [...b,...animal(14,2,24)],[...b,...animal(12,1,28).map(e=>({...e,t_ms:2}))]])
    expect(compare(a,bad).controllerReferences.stockOnlyPrivate).toBe(1);
});

test("opening world keeps unmatched actors on both sides of the first observed pawn move", () => {
  const result=compare([
    ...dino(10,1,80),
    {dir:"C2S",kind:"rpc",name:"ServerMove",actor_guid:18,t_ms:2},
    {dir:"C2S",kind:"rpc",name:"ServerMove",actor_guid:8,t_ms:3},
    ...dino(12,2,60).map(e=>({...e,t_ms:3})),
  ],dino(14,3,70));
  expect(result.unmatchedActors.stockWindow).toMatchObject({firstMove:{ms:3},beforeMove:{Dodo_C:1},
    atOrAfterMove:{Dodo_C:1}});
  expect(result.unmatchedActors.rustByClass).toEqual({Dodo_C:1});
  expect(result.stockOnly).toHaveLength(2);
  expect(result.status).toBe("inconclusive");
});

test("opening stream requests come from the acknowledged controller before travel", () => {
  const level=(guid:number,t_ms:number,bIsVisible:boolean)=>({
    dir:"C2S",kind:"rpc",guid,t_ms,name:"ServerUpdateLevelVisibility",
    args:{PackageName:"/Game/Maps/PersistentGameplaySublevel_0",bIsVisible},
  });
  const ref=worldReference(trace([
    level(2,1,true),level(9,2,true),level(2,3,false),
    {dir:"C2S",kind:"rpc",name:"ServerMove",actor_guid:8,t_ms:4},
    level(2,5,true),
  ]));
  expect(ref.stock.openingLevels).toEqual([
    {ms:0,packageName:"/Game/Maps/PersistentGameplaySublevel_0",visible:true},
    {ms:2,packageName:"/Game/Maps/PersistentGameplaySublevel_0",visible:false},
  ]);
  const result=(n:number)=>compareWorld(ref,replay([]).replace("world drained","opening-levels "+n+"\nworld drained"));
  expect(result(2).openingLevelUpdates).toBe(2);
  expect(()=>result(1)).toThrow("Invalid opening streaming receipt");
  expect(compareWorld(ref,replay([])).openingLevelUpdates).toBeUndefined();
});

test("persistent level evidence retains channel and clock timing without aligning replay timestamps", () => {
  const base="/Game/Maps/Test/Test.Test";
  const placed=(name:string)=>";object_path="+base+".PersistentLevel."+name;
  const clock=(t_ms:number,dayTime:number,networkTime:number)=>(
    {...props(22,{DayTime:dayTime,NetworkTime:networkTime}),t_ms}
  );
  const packet=(t_ms:number,id:number,dir="S2C")=>({kind:"packet",dir,t_ms,args:{id}});
  const frames=[
    "frame\tworld\tconnection\tinPacket\toutPacket\tticks\tqueuedBytes\telapsedNs",
    "9\t2\t8\t3\t6\t0\t0\t0",
    "10\t3\t8\t4\t7\t0\t0\t1000000",
    "11\t4\t8\t4\t8\t0\t0\t2000000",
    "12\t5\t8\t4\t9\t0\t0\t3000000",
  ].join("\n");
  const input=[
    {kind:"control",name:"NMT_Welcome",detail:"level=/Game/Maps/Test/Test game=/Game/Game.Game"},
    packet(1,4,"C2S"), ...requests,...player,
    {...spawn(22,"ShooterGameState"),t_ms:2},clock(2,8100,123),
    packet(3,9),{...spawn(31,"MatineeActor",placed("Door")),ch_index:9,t_ms:3},
    {...props(31,{InterpPosition:0}),t_ms:3},
    {...props(31,{InterpPosition:1}),t_ms:4},
    {...spawn(33,"Actor",placed("Door.Component")),t_ms:4},
    {...spawn(35,"Actor",placed("OtherLevel").replace("Test.Test","Test.Other")),t_ms:4},
    {kind:"stockFrames",timeline:frames},
  ];
  const simulated=replay([spawn(22,"ShooterGameState"),clock(1,7900,120),spawn(17,"MatineeActor",placed("Door"))]);
  const result=compareWorld(worldReference(input.map(json).join("\n")),simulated);
  expect(result.firstGameClock).toMatchObject({
    stock:{ms:2,dayTime:8100,networkTime:123},rust:{ms:1,dayTime:7900,networkTime:120},
  });
  expect(result.persistentLevelOpenings).toMatchObject({
    controllerAck:{ms:1,packet:4,frame:10},
    stock:[{channel:9,packet:9,ms:3,afterAckMs:2,framesAfterAck:2,props:{InterpPosition:0}}],
    rust:[{ms:1,props:{}}],
  });
  expect(result.persistentLevelOpenings?.rust[0].afterAckMs).toBeUndefined();
  const untimed=compareWorld(worldReference(input.slice(0,-1).map(json).join("\n")),simulated);
  expect(untimed.persistentLevelOpenings?.stock[0].framesAfterAck).toBeUndefined();
  const late=compareWorld(worldReference([...input.slice(0,-1),{
    kind:"stockFrames",timeline:frames.split("\n").filter((_,i)=>i!==1).join("\n"),
  }].map(json).join("\n")),simulated);
  expect(late.persistentLevelOpenings?.controllerAck.frame).toBeUndefined();
  expect(late.persistentLevelOpenings?.stock[0].framesAfterAck).toBeUndefined();
});

const tamedInv = (actor:number,guid:number,name:string,cls:string,fields:object) => [
  {kind:"subobject",actor_guid:actor,guid,class:cls,name},props(guid,fields,actor)];
const invCls = "DinoTamedInventoryComponent_Argent_C";
const invFields = {MaxInventoryWeight:100};

test("differently named tamed inventory components alias only on unique owner, base name and class", () => {
  const stock = [...dino(10,1,80),...tamedInv(10,13,invCls,invCls,invFields)];
  const rust = [...dino(12,1,80),...tamedInv(12,15,invCls+"_0",invCls,{...invFields,bIsActive:true})];
  const r = compare(stock,rust);
  expect(r.componentIdentity.aliased).toBe(1);
  expect(r.componentIdentity.exactName).toBe(1); // DinoStatus stays with the raw comparison
  expect(r.componentIdentity.wrongClass).toBe(0);
  expect(r.componentIdentity.ambiguous).toBe(0);
  expect(r.componentIdentity.unpairedStock).toBe(0);
  expect(r.componentIdentity.unpairedRust).toBe(0);
  expect(r.componentIdentity.fields.$class).toEqual({equal:1,changed:0,stockOnly:0,rustOnly:0,unresolved:0});
  expect(r.componentIdentity.fields.MaxInventoryWeight).toEqual({equal:1,changed:0,stockOnly:0,rustOnly:0,unresolved:0});
  expect(r.componentIdentity.fields.bIsActive).toEqual({equal:0,changed:0,stockOnly:0,rustOnly:1,unresolved:0});
  expect(r.componentIdentity.samples).toEqual([
    {key:"dino:9:1",stockName:invCls,rustName:invCls+"_0",class:invCls}]);
  // Raw exact-name counts are preserved, not rewritten by the audit.
  expect(r.byField[invCls+".$class"]).toEqual({stockOnly:1});
  expect(r.byField[invCls+"_0.$class"]).toEqual({rustOnly:1});
  expect(r.byField[invCls+".MaxInventoryWeight"]).toEqual({stockOnly:1});
  // A different value is a changed field in the audit, still raw stock/rust only.
  const changed = compare(stock,[...dino(12,1,80),
    ...tamedInv(12,15,invCls+"_0",invCls,{MaxInventoryWeight:101})]);
  expect(changed.componentIdentity.fields.MaxInventoryWeight.changed).toBe(1);
  // The suffix may be on either side.
  const flipped = compare([...dino(10,1,80),...tamedInv(10,13,invCls+"_2",invCls,invFields)],
    [...dino(12,1,80),...tamedInv(12,15,invCls,invCls,invFields)]);
  expect(flipped.componentIdentity.aliased).toBe(1);
  const numbered = compare([...dino(10,1,80),...tamedInv(10,13,invCls+"_2",invCls,invFields)],rust);
  expect(numbered.componentIdentity.aliased).toBe(0);
  expect(numbered.componentIdentity.ambiguous).toBe(1);
});

test("the identity audit fails missing, wrong-class, duplicate and wrong-owner controls", () => {
  const stock = [...dino(10,1,80),...tamedInv(10,13,invCls,invCls,invFields)];
  const bareRust = dino(12,1,80);
  const missing = compare(stock,bareRust);
  expect(missing.componentIdentity.aliased).toBe(0);
  expect(missing.componentIdentity.unpairedStock).toBe(1);
  const wrongClass = compare(stock,[...bareRust,...tamedInv(12,15,invCls+"_0",
    "DinoTamedInventoryComponent_Rex_C",invFields)]);
  expect(wrongClass.componentIdentity.aliased).toBe(0);
  expect(wrongClass.componentIdentity.wrongClass).toBe(1);
  expect(wrongClass.componentIdentity.fields.MaxInventoryWeight).toBeUndefined();
  const duplicate = compare(stock,[...bareRust,...tamedInv(12,15,invCls+"_0",invCls,invFields),
    ...tamedInv(12,16,invCls+"_1",invCls,invFields)]);
  expect(duplicate.componentIdentity.aliased).toBe(0);
  expect(duplicate.componentIdentity.ambiguous).toBe(1);
  // The same component under a different dino is not this pair's counterpart.
  const wrongOwnerStock = [...stock,...dino(20,2,80)];
  const wrongOwnerRust = [...bareRust,...dino(22,2,80),...tamedInv(22,25,invCls+"_0",invCls,invFields)];
  const wrongOwner = compare(wrongOwnerStock,wrongOwnerRust);
  expect(wrongOwner.componentIdentity.aliased).toBe(0);
  expect(wrongOwner.componentIdentity.unpairedStock).toBe(1);
  expect(wrongOwner.componentIdentity.unpairedRust).toBe(1);
});

test("a floor link needs a unique paired destination even when the GUID numbers agree", () => {
  const child=(target:number)=>[spawn(10,"Bed_C"),props(10,{StructureID:5,PlacedOnFloorStructure:"guid:"+target})];
  const floor=(guid:number,x:number)=>[spawn(guid,"Floor_C","loc=["+x+",0,0]"),props(guid,{StructureID:guid})];
  const stock=[...child(12),...floor(12,1),...floor(14,2)];
  const floors=[...floor(12,2),...floor(14,1)];
  const good=compare(stock,[...child(14),...floors]);
  expect(good.byField.PlacedOnFloorStructure).toEqual({unresolved:1});
  expect(good.referenceTargets.PlacedOnFloorStructure).toEqual({same:1,different:0,unknown:0});
  expect(compare(stock,[...child(12),...floors]).referenceTargets.PlacedOnFloorStructure.different).toBe(1);
  for (const rows of [child(14),[...child(14),...floors,...floor(16,1)],[...child(14),...floors,...floor(14,3)]])
    expect(compare(stock,rows).referenceTargets.PlacedOnFloorStructure.unknown).toBe(1);
});

test("overlapping structures stay ambiguous and raw ID changes retain same-neighbor evidence", () => {
  const wall = (guid:number,id:number,x:number,link:number) =>
    [spawn(guid,"Wall_C","loc=["+x+",0,0]"),props(guid,{StructureID:id,"LinkedStructuresID[0]":link})];
  const a = [...wall(10,51,2,52),...wall(12,52,3,51)];
  const b = [...wall(24,3,3,4),...wall(26,4,2,3)];
  const r = compare(a,b);
  expect(r.byField.StructureID.changed).toBe(2);
  expect(r.structureSites.slots.sameNeighbor).toBe(2);
  const collision = compare([...a,...wall(14,53,2,52)],b);
  expect(collision.ambiguous[0].stock).toHaveLength(2);
  expect(collision.byKind.structure).toBe(1);
  expect(collision.structureSites.slots.unresolved).toBe(1);
  const unreadable = compare([...a,spawn(14,"Wall_C","loc=[2,0,0]"),
    {kind:"raw_undecoded",guid:14,error:"bad block"}],b);
  expect(unreadable.ambiguous[0].stock).toHaveLength(2);
  expect(unreadable.byKind.structure).toBe(1);
  expect(unreadable.structureSites.pairedSites).toBe(1);
  expect(compare(a,wall(10,51,4,52)).byKind.structure).toBeUndefined();
});

test("bed identity survives a reordered stack and exposes a swapped cooldown", () => {
  const bed = (guid:number, BedID:number, NextAllowedUseTime:number) =>
    [spawn(guid,"Bed_C"),props(guid,{StructureID:guid+100,BedID,NextAllowedUseTime})];
  const a = [...bed(10,71,500),...bed(12,72,600)];
  const reversed = compare(a,[...bed(20,72,600),...bed(22,71,500)]);
  expect(reversed.byKind.structure).toBe(2);
  expect(reversed.byField.NextAllowedUseTime).toBeUndefined();
  expect(compare(a,[...bed(20,72,500),...bed(22,71,600)]).byField.NextAllowedUseTime.changed).toBe(2);
  expect(compare(a,[...bed(20,71,500),...bed(22,71,600)]).ambiguous).toHaveLength(1);
  expect(compare(a,[...bed(20,71,500),spawn(22,"Bed_C")]).ambiguous).toHaveLength(1);
  expect(compare(a,bed(20,71,500)).stockOnly[0].fields.BedID).toBe(72);
});

test("links into a stack require independent BedIDs even when every runtime ID changes", () => {
  const bed = (guid:number, BedID:number) => [spawn(guid,"Bed_C"),props(guid,{StructureID:guid+100,BedID})];
  const wall = (guid:number, target:number) => [spawn(guid,"Wall_C"),
    props(guid,{StructureID:guid+200,"LinkedStructuresID[0]":target})];
  const a = [...wall(14,110),...bed(10,71),...bed(12,72)];
  const b = [...bed(20,72),...bed(22,71)];
  const links = (rows:object[]) => compare(a,rows).structureSites;
  expect(links([...b,...wall(24,122)]).slots.sameNeighbor).toBe(1);
  const changed = links([...b,...wall(24,120)]);
  expect(changed.slots.differentNeighbor).toBe(1);
  expect(changed.samples.differentNeighbor[0]).toMatchObject({stockNeighbor:{bedId:71},rustNeighbor:{bedId:72}});
  for (const other of [bed(22,72),[spawn(22,"Bed_C")]]) {
    const ambiguous = links([...bed(20,72),...other,...wall(24,120)]);
    expect(ambiguous.slots).toMatchObject({total:1,unresolved:1,sameNeighbor:0,differentNeighbor:0});
    expect(ambiguous.samples.unresolved[0].rustReason).toBe("ambiguous-site");
  }
});

test("a missing spawn and an unreadable spawn stay distinct without assigning either the unknown ID", () => {
  const wall = (id:number, link:number) => [spawn(10,"Wall_C"),props(10,{StructureID:id,"LinkedStructuresID[0]":link})];
  const floor = spawn(12,"Floor_C"), b = [...wall(9,90),floor,props(12,{StructureID:90})];
  const absent = compare(wall(1,80),b).structureSites;
  const unreadable = compare([...wall(1,80),floor,{kind:"raw_undecoded",guid:12,error:"bad block"},
    {...props(12,{StructureID:80}),t_ms:2}],b).structureSites;
  for (const r of [absent,unreadable]) {
    expect(r.slots).toMatchObject({total:1,unresolved:1,sameNeighbor:0,differentNeighbor:0});
    expect(r.samples.unresolved[0]).toMatchObject({stockNeighbor:null,stockReason:"unknown-id"});
  }
  expect(absent.samples.unresolved[0].stockSpawnsAtRustSite).toBe(0);
  expect(unreadable.samples.unresolved[0].stockSpawnsAtRustSite).toBe(1);
  expect(compare(b,wall(1,80)).structureSites.samples.unresolved[0].rustSpawnsAtStockSite).toBe(0);
});

test("a later channel reopen preserves the first health difference and the later observation", () => {
  const first = dino(10,1,80);
  const again = dino(10,1,60).map(e=>({...e,t_ms:2}));
  const r = compare([...first,...again],dino(14,1,60));
  expect(r.byKind.dino).toBe(1);
  expect(r.byField.ReplicatedCurrentHealth.changed).toBe(1);
  expect(r.reopens.stock[0].fields.ReplicatedCurrentHealth).toBe(60);
  expect(compare([...first,...first],dino(14,1,60)).ambiguous).toHaveLength(1);
});

test("omissions, collisions, unknown fields and extra actors remain visible", () => {
  const r = compare([...dino(10,1,80),...dino(12,1,80),...dino(14,3,60),
    spawn(18,"Mod_C"),{kind:"raw_undecoded",guid:18,error:"missing schema"}],
    [...dino(10,1,80),...dino(14,4,60)]);
  expect(r.stockOnly.map(a=>a.guid)).toEqual([14]);
  expect(r.rustOnly.map(a=>a.guid)).toEqual([14]);
  expect(r.ambiguous.map(a=>a.key)).toEqual(["dino:9:1"]);
  expect(r.byKind.dino).toBeUndefined();
  expect(r.unkeyed.stock[0].errors).toEqual([r.stock.undecoded[0].line]);
  const missing = compare(dino(10,1,80),[spawn(12,"Dodo_C"),props(12,{DinoID1:9,DinoID2:1})]);
  expect(missing.byField.ReplicatedCurrentHealth).toEqual({stockOnly:1});
  expect(missing.dinoObservations.ReplicatedCurrentHealth.stockOnly).toBe(1);
  expect(missing.byField["DinoStatus.BaseCharacterLevel"]).toEqual({stockOnly:1});
});

test("static paths pair across GUIDs and large survivor IDs stay distinct", () => {
  const path = "object_path=/Game/World.World.PersistentLevel.Tree";
  const side = (guid:number) => [spawn(guid,"Tree",path),props(guid,{Visible:true}),
    spawn(14,"PlayerPawn_C"),props(14,{LinkedPlayerDataID:1001})];
  const result = compareWorld(worldReference(trace(side(10)).replace("1001","76561198000000001")),
    replay(side(12)).replace("1001","76561198000000002"));
  expect(result.byKind).toEqual({static:1,player:1});
  expect(result.stockOnly[0].fields.LinkedPlayerDataID).toBe("76561198000000001");
  expect(result.rustOnly[0].fields.LinkedPlayerDataID).toBe("76561198000000002");
});

test("insufficient evidence cannot be called a world match", () => {
  expect(() => worldReference(trace([]).split("\n").slice(1).join("\n"))).toThrow();
  expect(() => worldReference(trace([]).replace('"guid":2','"guid":3'))).toThrow();
  const ref = worldReference(trace([]));
  expect(() => compareWorld(ref,replay([]).replace("survivor 42","survivor 43"))).toThrow();
  expect(() => compareWorld(ref,replay([]).replace("pawn 8","pawn 12"))).toThrow();
  expect(() => compareWorld(ref,replay([]).replace("world drained 9",""))).toThrow();
  expect(compare([],[]).status).toBe("inconclusive");
});
