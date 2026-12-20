import {expect,test} from "bun:test";
import {compareProjectile,hasProjectile,weaponReceipts} from "./offline-projectile.ts";

const row=(guid:number,props:Record<string,unknown>)=>({guid,props,kind:"props",t_ms:1,dir:"S2C"});
const link={Owner:"guid:8",Instigator:"guid:8",MyPawn:"guid:8",AssociatedItemNetInfo:[5,7]};
const initial=[{...row(10,{}),kind:"spawn",class:"Bow"},row(10,{...link,CurrentAmmoInClip:1,CurrentAmmo:3}),
  row(8,{CurrentWeapon:"guid:10"})];
const clip={...row(10,{}),kind:"rpc",name:"ClientSetClipAmmo",args:{NewClipAmmo:0,bOnlyUpdateItem:true}};
const events=[...initial,clip,row(10,{CurrentAmmoInClip:0}),row(10,{CurrentAmmoInClip:1,CurrentAmmo:2})];
const output=(rows:typeof initial)=>["pawn 8",...rows.map(e=>"event "+JSON.stringify(e)),"drained"].join("\n");
const expected=weaponReceipts(events,8);
const ref={expected,rows:"",initial:"",actions:[],mods:[]};
const restarted=output([initial[0],row(10,{...link,CurrentAmmoInClip:1,CurrentAmmo:2}),initial[2]]);

test("the shot check requires owner, weapon identity and an uninterrupted reference",()=>{
  expect(()=>weaponReceipts([...events,row(10,{Owner:"guid:4"})],8)).toThrow("Foreign");
  expect(()=>weaponReceipts([...events,row(10,{AssociatedItemNetInfo:[1,2]})],8)).toThrow("item changed");
  expect(()=>weaponReceipts([...events,row(8,{CurrentWeapon:"guid:3"})],8)).toThrow("changed");
  expect(hasProjectile(JSON.stringify({...clip,name:"ServerFireProjectile"}))).toBe(false);
  expect(hasProjectile(JSON.stringify({...clip,name:"ServerFireProjectile",dir:"C2S"}))).toBe(true);
});
test("correct final clip cannot hide a missing RPC, reserve drift or stale rejoin",()=>{
  expect(compareProjectile(ref,output(events),restarted).status).toBe("observed-match");
  expect(compareProjectile(ref,output(events.filter(e=>e!==clip)),restarted).differences).toEqual(["sequence"]);
  expect(compareProjectile(ref,output(events),output(initial)).preserved).toBe(false);
  const omitted=output([initial[0],row(10,{...link,CurrentAmmoInClip:1}),initial[2]]);
  expect(compareProjectile(ref,output(events),omitted).preserved).toBe(false);
  expect(compareProjectile(ref,output([...events,row(10,{CurrentAmmo:0})]),omitted).preserved).toBe(false);
  expect(compareProjectile(ref,output([...events,row(10,{CurrentAmmo:10})]),restarted).differences).toEqual(["reserve"]);
});

test("unreplayed inventory additions keep absolute reserve open and expose a wrong reload debit",()=>{
  const stock=[...initial,clip,row(10,{CurrentAmmoInClip:0}),row(10,{CurrentAmmo:4}),
    row(10,{CurrentAmmo:5}),row(10,{CurrentAmmoInClip:1,CurrentAmmo:4})];
  const interleaved={...ref,expected:weaponReceipts(stock,8),reserveInterleaved:{added:2,reloadDebit:1}};
  const result=compareProjectile(interleaved,output(events),restarted);
  expect(result.status).toBe("incomplete");
  expect(result.rawDifferences).toEqual(["reserve"]);
  expect(result.unverified).toEqual(["reserve additions missing from replay inputs"]);
  expect(result.preserved).toBe(true);
  const wrong=events.map(e=>e===events.at(-1)?row(10,{CurrentAmmoInClip:1,CurrentAmmo:1}):e);
  expect(compareProjectile(interleaved,output(wrong),restarted).differences).toEqual(["reserve at equip or reload debit"]);
});

test("an omitted zero reserve requires the same initial ammo stack and a complete empty restart bag",()=>{
  const forInventory="guid:84";
  const rpc=(name:string,args:Record<string,unknown>)=>({dir:"S2C",kind:"rpc",guid:2,name,args:{forInventory,...args},detail:"item_path=/game/arrow"});
  const bag=(n:number,rows:typeof initial)=>{
    const items=n?[rpc("ClientAddActorItem",{bEquipItem:false,ShowHUDNotification:false,
      ItemInfo:`ItemNetInfo(ItemNetInfo { item_id1: 4, item_id2: 5, item_quantity: ${n-1}, slot_index: 3, is_engram: false, is_blueprint: false, item_stat_values: [] })`})]:[];
    const messages=[rpc("ClientStartReceivingActorItems",{bEquippedItems:false}),...items,
      rpc("ClientFinishedReceivingActorItems",{bEquippedItems:false})];
    return ["survivor 42","inventory 2 84 0 "+(n?1:0)+" 0",...messages.map(m=>"event "+JSON.stringify(m)),output(rows)].join("\n");
  };
  const inventory={survivor:"42",requests:[],mods:[],stock:{inventory:84,original:true,snapshots:[
    {equipped:false,start:1,finish:3,items:[],unknown:[]}],outside:[],problems:[],bindings:[],snippets:[]}};
  const known={...ref,inventory,ammoPath:"/game/arrow",ammoId:"4 5"};
  const spent=bag(3,[...events,row(10,{CurrentAmmo:0})]);
  const omitted=[initial[0],row(10,{...link,CurrentAmmoInClip:1}),initial[2]];
  const empty=bag(0,omitted);
  expect(compareProjectile(known,spent,empty).preserved).toBe(true);
  expect(compareProjectile({...known,ammoId:"6 7"},spent,empty).preserved).toBe(false);
  expect(compareProjectile(known,spent,empty.replace("84 0 0","84 0 1")).preserved).toBe(false);
  expect(compareProjectile(known,bag(3,events),bag(2,omitted)).preserved).toBe(false);
});
