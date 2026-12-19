import {expect,test} from "bun:test";
import {inventoryReference,compareInventory,attachPrefixes} from "./offline-inventory.ts";
import {checkpointSequence,compareRejoin,compareRestoredWeapons,weaponSequence} from "./offline-restored-weapons.ts";
import {repeatSequence} from "./survivor-bench.ts";

const inline = "08000000110000005072696d616c496e76656e746f72793100";
function row(name:string, args: Record<string,unknown>, detail = "") {
  return {dir:name.startsWith("Server")?"C2S":"S2C",kind:"rpc",guid:2,name,args,detail};
}
const forInventory = "guid:84";
const begin = (equipped:boolean) => row("ClientStartReceivingActorItems",{forInventory,bEquippedItems:equipped});
const end = (equipped:boolean) => row("ClientFinishedReceivingActorItems",{forInventory,bEquippedItems:equipped});
const item = row("ClientAddActorItem", {forInventory,bEquipItem:false,ShowHUDNotification:true,
  ItemInfo:'ItemNetInfo(ItemNetInfo { item_archetype: NetworkGuid(7), item_id1: 4, item_id2: 5, item_quantity: 2, slot_index: 3, is_engram: true, custom_item_name: "a, b", item_stat_values: [2, 1] })'
}, ";item_path=/Game/A.A_C");
const inputs = [
  {dir:"S2C",kind:"props",guid:8,props:{Controller:"guid:2",LinkedPlayerDataID:42}},
  row("ServerAcknowledgePossession",{P:"guid:8"}),
  ...[false,true].map(bInventoryItems => row("ServerRequestActorItems",
    {forInventory:"guid:1",bInventoryItems,bIsFirstSpawn:true},"inline:"+inline)),
];
const received = [begin(true),end(true),begin(false),item,end(false)];
test("a walking survivor needs no later item use to identify the inventory",()=>{
  const check=(link:string)=>inventoryReference([...inputs,{...begin(true),detail:";ref:84="+link},
    ...received.slice(1)].map(e=>JSON.stringify(e)).join("\n"));
  expect(check(inline).stock.inventory).toBe(84);
  expect(()=>check("12000000"+inline.slice(8))).toThrow(/Cannot tie/);
});
const ref = (events:unknown[]=received, link=inline) => inventoryReference([...inputs,...events,
  item,row("ServerRequestInventoryUseItem",{},";ref:84="+link)].map(e => JSON.stringify(e)).join("\n"));
const replay = (events:unknown[]) => ["survivor 42","inventory 2 84 0 0 1",
  ...events.map(e => "event "+JSON.stringify(e)),"drained"].join("\n");

const timed = (time:number) => [...received.slice(0,3), {...item,args:{...item.args,
  ItemInfo:String(item.args.ItemInfo).replace("slot_index: 3","slot_index: 3, creation_time: "+time)}},end(false)];
const inherit = "-,-,-,-";
function evidence(parent=inherit, child=inherit, instance=inherit) {
  return ["item-time 4 5","/Game/A.A_C","12.512","-","-",instance,"/Game/A.A_C|"+child,
    "/Game/Mods/M/Base.Base_C|"+parent,"/Script/ShooterGame.PrimalItem|false,0,false,false"].join("\t")+"\n";
}

test("both native guards must be closed, while preserving the save, raw wire differences and other fields", () => {
  const original = ref(timed(7.25));
  const result = compareInventory(original,evidence("true,900,-,-","false,0,-,-")+replay(timed(12.5)));
  expect(result.status).toBe("observed-match");
  expect(result.byField).toEqual({});
  expect(result.rawByField).toEqual({creation_time:1});
  expect(result.creationTimes[0]).toMatchObject({rule:"unused",stock:"7.25",rust:"12.5",evidence:{saved:12.512},
    client:{usesCreation:false,spoiling:0},server:{usesCreation:false,spoiling:0}});
  expect(compareInventory(original,evidence()+replay(timed(12.5)).replace("slot_index: 3","slot_index: 4"))
    .byField).toEqual({slot_index:1});
  expect(compareInventory(original,evidence()+replay(timed(13))).byField).toEqual({creation_time:1});
  expect(compareInventory({...original,stock:result.rust},evidence().replace("12.512","8")+replay(timed(8)))
    .byField).toEqual({creation_time:1});
});

test("inherited, client-only, instance-only and dynamic timing, spoilage and missing mod defaults stay strict", () => {
  for (const input of [
    evidence("true,-,-,-"), evidence("-,2,-,-"), evidence("true,2,-,-","false,-,-,-"),
    evidence("true,2,-,-","-,0,-,-"), evidence("true,2,-,-",inherit,"false,0,-,-"),
    evidence(inherit,inherit,"true,-,-,-"), evidence(inherit,inherit,"-,1,-,-"),
    evidence("-,-,true,-"), evidence(inherit,inherit,"-,-,-,true"),
    evidence().replace("12.512\t-\t-","12.512\t13\t1"),
    evidence().replace(/\t\/Game\/Mods.*$/m,"\tunknown|/Game/Mods/M/Base.Base_C"),
    evidence().replace("/Game/A.","/Game/Mods/M/A."), evidence().replace("4 5","7 5"),
    evidence().replace("/Script/ShooterGame.PrimalItem","/Script/Unknown.Base"),
    "item-time 4 5\tunknown\tA_C\n", "",
  ]) {
    const result = compareInventory(ref(timed(7.25)),input+replay(timed(12.5)));
    expect(result.status).toBe("different");
    expect(result.byField).toEqual({creation_time:1});
  }
  expect(()=>compareInventory(ref(timed(7)),evidence()+evidence()+replay(timed(12.5)))).toThrow("duplicate");
});

test("restored switches require the specific item delivered to the survivor before use", () => {
  const links = {TargetingTeam:7,Owner:"guid:8",MyPawn:"guid:8",Instigator:"guid:8"};
  const weapon = (guid:number, name:string, fields={}) => [
    {dir:"S2C",kind:"spawn",guid,class:name},
    {dir:"S2C",kind:"props",guid,props:{...links,...fields}},
    {dir:"S2C",kind:"props",class:"PlayerPawn_C",guid:8,
      props:{TargetingTeam:7,Controller:"guid:2",CurrentWeapon:"guid:"+guid}},
  ];
  const fists = weapon(10,"WeapFists_C");
  const picked = weapon(12,"WeapPick_C",{AssociatedItemNetInfo:[4,5]});
  const use = {...row("ServerRequestInventoryUseItem",{InventoryComp:forInventory,ItemId:[4,5]},";ref:84="+inline),t_ms:300};
  const sequence = (target=use) => weaponSequence([...fists,...inputs,...received,target,...picked]
    .map(e=>JSON.stringify({t_ms:100,...e})).join("\n"));
  const ref = sequence();
  const release = (guid:number) => weaponSequence([...fists,...inputs,...received,use,
    {...row("ServerStopFire",{}),guid,t_ms:320},...picked]
    .map(e=>JSON.stringify({t_ms:100,...e})).join("\n"));
  expect(release(10).rows).toEndWith("221 release ServerStopFire");
  expect(()=>release(12)).toThrow("outgoing weapon");
  expect(ref.rows).toBe("false true\ntrue true\nweapons\n201 4 5");
  const events = (rows:unknown[])=>rows.map(e=>"event "+JSON.stringify(e)).join("\n");
  const good = ["pawn 8",events(fists),"end 0",replay(received),events(picked),"end 201"].join("\n");
  const check = (s:string) => compareRestoredWeapons(ref,s);
  expect(check(good).status).toBe("observed-match");
  const rejoined = ["pawn 8",events(picked),"end 0",replay(received)].join("\n");
  expect(compareRejoin(ref,good,rejoined).status).toBe("preserved");
  expect(compareRejoin(ref,good,rejoined.replace(events(picked),events(fists))).status).toBe("different");
  expect(compareRejoin(ref,good,rejoined.replace("item_quantity: 2","item_quantity: 1")).status).toBe("different");
  expect(()=>compareRejoin(ref,good,rejoined.replace("survivor 42","survivor 43"))).toThrow();
  expect(checkpointSequence(ref,"changed").rows).toBe(ref.rows);
  expect(()=>checkpointSequence(ref,"holstered")).toThrow();
  expect(check(good.replace("/Game/A","/Game/B")).status).toBe("different");
  expect(check(good.replace(events([item]),"")).missing).toHaveLength(1);
  expect(check(good.replace(events(picked),"")).differences).toHaveLength(1);
  expect(()=>check(good.replace("survivor 42","survivor 43"))).toThrow();
  expect(()=>check(good.replace("drained",""))).toThrow();
  expect(()=>sequence({...use,t_ms:99})).toThrow();
  const view = {...row("ServerSetViewingInventory",{bIsViewing:true}),guid:8,t_ms:150};
  const visible = {dir:"S2C",kind:"props",guid:8,props:{bIsViewingInventory:true}};
  const holster = {...row("ServerGiveDefaultWeapon",{}),guid:8,t_ms:150};
  const full = weaponSequence([...picked,...inputs,...received,holster,view,...fists,visible,use,...picked]
    .map(e=>JSON.stringify({t_ms:100,...e})).join("\n"));
  expect(full.rows).toEndWith("51 holster\n51 view true\n201 4 5");
  const output = ["pawn 8",events(picked),"end 0",replay(received),events(fists),"end 51",
    events([visible]),"end 51",events(picked),"end 201"].join("\n");
  expect(compareRestoredWeapons(full,output).status).toBe("observed-match");
  const delayed = ["pawn 8",events(picked),"end 0",replay(received),"end 51",events([visible]),"end 51",
    "timer 151",events(fists),"end 151",events(picked),"end 201"].join("\n");
  const reordered = compareRestoredWeapons(full,delayed);
  expect(reordered.viewingMatch).toBe(true);
  expect(reordered.differences).toEqual([]);
  expect(reordered.orderMatch).toBe(false);
  expect(reordered.status).toBe("different");
  expect(()=>compareRestoredWeapons(full,delayed.replace("timer 151","timer 152"))).toThrow();
  expect(()=>checkpointSequence(full,"changed")).toThrow();
  const holstered = checkpointSequence(full,"holstered");
  expect(holstered.rows).toEndWith("weapons\n51 holster");
  expect(compareRejoin(holstered,output.split("end 51")[0]+"end 51",rejoined).weaponMatch).toBe(false);
  expect(compareRestoredWeapons(full,output.replace(events([visible]),"")).status).toBe("different");
  const badClip = output.replace('"MyPawn":"guid:8"', '"MyPawn":"guid:8","CurrentAmmoInClip":1');
  expect(compareRestoredWeapons(full,badClip).initialMatch).toBe(false);
  const zeroReserve = output.replaceAll('"MyPawn":"guid:8"', '"MyPawn":"guid:8","CurrentAmmo":0');
  expect(compareRestoredWeapons(full,zeroReserve).differences).toHaveLength(2);
  expect(compareRestoredWeapons(full,output.replace(events(picked),events(fists))).initialMatch).toBe(false);
  expect(()=>compareRestoredWeapons(full,output.replace("end 51","end 52"))).toThrow();

  expect(()=>repeatSequence(ref,2)).toThrow("original weapon");
  expect(()=>repeatSequence(full,2)).toThrow("inventory closed");
  const closed=weaponSequence([...picked,...inputs,...received,holster,...fists,use,...picked]
    .map(e=>JSON.stringify({t_ms:100,...e})).join("\n"));
  expect(()=>repeatSequence(closed,0)).toThrow();
  const twice=repeatSequence(closed,2);
  expect(twice.rows).toEndWith("51 holster\n201 4 5\ncycle\n1252 holster\n1402 4 5\ncycle");
  const batch=["pawn 8",events(picked),"end 0",replay(received),
    events(fists),"end 51",events(picked),"end 201","cycle 1000",
    events(fists),"end 1252",events(picked),"end 1402","cycle 2000"].join("\n");
  const repeated=(s:string)=>compareRestoredWeapons(twice,s,closed.actions.length);
  expect(repeated(batch).status).toBe("observed-match");
  expect(repeated(batch).cyclesMs).toEqual([0.001,0.002]);
  expect(()=>repeated(batch.replace("cycle 2000",""))).toThrow();
  expect(()=>repeated(batch.replace("cycle 1000","cycle 1000\ncycle 1000"))).toThrow();
  expect(()=>repeated(batch.replace("end 201\ncycle 1000","cycle 1000\nend 201"))).toThrow();
  const last=batch.lastIndexOf('"AssociatedItemNetInfo"');
  for (const wrong of ['"AssociatedItemNetInfo":[4,5],"CurrentAmmoInClip":0','"AssociatedItemNetInfo":[6,7]']) {
    const changed=batch.slice(0,last)+batch.slice(last).replace('"AssociatedItemNetInfo":[4,5]',wrong);
    expect(repeated(changed).status).toBe("different");
    expect(repeated(changed).differences).toHaveLength(1);
  }
});

test("resolve the owning pawn even when the request predates the GUID export", () => {
  expect(() => ref(received, "09"+inline.slice(2))).toThrow();
  expect(() => ref(received.slice(0,-1))).toThrow();
  expect(() => compareInventory(ref(),replay(received).replace("survivor 42","survivor 43"))).toThrow();
  const result = compareInventory(ref(),replay(received).replace("NetworkGuid(7)","NetworkGuid(9)").replace("/Game/A","/game/a"));
  expect(result.status).toBe("observed-match");
  expect(result.common).toBe(1);
});

test("missing, duplicate, late, and changed items cannot pass", () => {
  const noItem = received.filter(e => e !== item);
  expect(compareInventory(ref(),replay(noItem)).missing).toHaveLength(1);
  expect(compareInventory(ref(),replay([...noItem,item])).rust.outside).toHaveLength(1);
  expect(compareInventory(ref(),replay([...received.slice(0,-1),item,end(false)])).problems).toContain("duplicate item 4 5");
  expect(compareInventory(ref(),replay(received).replace("slot_index: 3","slot_index: 0")).byField).toEqual({slot_index:1});
  expect(compareInventory(ref(),replay(received.slice(0,-1))).status).toBe("different");
});

test("unknown original rows block a match without inventing extra items", () => {
  const partial = ref([...received.slice(0,-1),{dir:"S2C",kind:"raw_undecoded",guid:2},end(false)]);
  expect(compareInventory(partial,replay(received)).status).toBe("incomplete");
  const second = {...item,args:{...item.args,ItemInfo:String(item.args.ItemInfo).replace("id1: 4","id1: 7")}};
  const result = compareInventory(partial,replay([...received.slice(0,-1),second,end(false)]).replace("0 0 1","0 0 2"));
  expect(result.unverified).toHaveLength(1);
  expect(result.extra).toHaveLength(0);
  expect(result.status).toBe("incomplete");
});

test("an independently recovered prefix proves identity but never full fields", () => {
  const partial = ref([...received.slice(0,-1),{dir:"S2C",kind:"raw_undecoded",guid:2,
    bytes:61,hex:"7a",error:"ItemNetInfo frame mismatch"},end(false)]);
  attachPrefixes(partial,["84 7 5 2 0 3 1.0"]);
  const prefixItem = {...item,args:{...item.args,ItemInfo:String(item.args.ItemInfo)
    .replace("id1: 4","id1: 7").replace("slot_index: 3","slot_index: 3, custom_item_id: 0, creation_time: 1.0")}};
  const output = replay([...received.slice(0,-1),prefixItem,end(false)]).replace("0 0 1","0 0 2");
  const result = compareInventory(partial,output);
  expect(result.partialMatches).toBe(1);
  expect(result.status).toBe("incomplete");
  expect(compareInventory(partial,output.replace("time: 1.0","time: 2.0")).byField).toEqual({creation_time:1});
});

test("order uses original message positions, including recovered headers and gaps", () => {
  const second = {...item,args:{...item.args,ItemInfo:String(item.args.ItemInfo).replace("id1: 4","id1: 7")}};
  const pair = (...items: unknown[]) => [...received.slice(0,3), ...items, end(false)];
  const send = (...items: unknown[]) => replay(pair(...items)).replace("0 0 1","0 0 "+items.length);
  const source = ref(pair(second,item));
  expect(compareInventory(source,send(second,item)).status).toBe("observed-match");
  const reversed = compareInventory(source,send(item,second));
  expect(reversed.status).toBe("different");
  expect(reversed.order[1].firstDifference).toEqual({index:0,expected:"7 5",actual:"4 5"});
  const missing = compareInventory(source,send(item));
  expect(missing.missing).toHaveLength(1);
  expect(missing.order[1]).toMatchObject({compared:1,firstDifference:null});
  const partial = ref(pair({dir:"S2C",kind:"raw_undecoded",guid:2,
    bytes:61,hex:"7a",error:"ItemNetInfo frame mismatch"},item));
  attachPrefixes(partial,["84 7 5 2 0 3 1.0"]);
  expect(compareInventory(partial,send(second,item)).order[1].firstDifference).toBeNull();
  expect(compareInventory(partial,send(item,second)).order[1].firstDifference?.index).toBe(0);
});

test("nested mod settings use exported paths and preserve quoted strings and array order", () => {
  const withData = (guid:number, path:string, values:string) => received.map(e => e !== item ? e : {
    ...item, detail:item.detail + (path ? ";item_ref:"+guid+"="+path : ""),
    args:{...item.args,ItemInfo:String(item.args.ItemInfo).replace(" })",
      ', custom_item_data: CustomItemFields { records: [CustomItemData { strings: ["], NetworkGuid(3), [{", "a, b"], floats: ['+values+'], classes: [NetworkGuid('+guid+')] }], colors: [], resources: [] } })')},
  });
  const original = ref(withData(3,"/Game/One.A","0.1, 2.0"));
  expect(compareInventory(original,replay(withData(7,"/Game/One.A","0.1, 2.0"))).status).toBe("observed-match");
  for (const changed of [withData(3,"/Game/Two.A","0.1, 2.0"),withData(3,"/Game/One.A","2.0, 0.1"),received])
    expect(compareInventory(original,replay(changed)).byField).toEqual({custom_item_data:1});
  expect(() => ref(withData(3,"","0.1, 2.0"))).toThrow("Unresolved");
});
