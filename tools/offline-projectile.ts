// One possession, one equipped projectile weapon, one shot and one reload.
// Only the inventory request flags, input clock and client RPCs reach Rust.
import {writeFileSync} from "node:fs";
import {join} from "node:path";
import {isDeepStrictEqual} from "node:util";
import {itemId,objectId,runOffline} from "./offline-effects.ts";
import {compareInventory,inventoryReference,restoreInputs} from "./offline-inventory.ts";
import {recordingEvidence} from "./recording-evidence.ts";

type Row={dir:string;kind:string;t_ms:number;guid:number;class?:string;name?:string;
  props?:Record<string,unknown>;args?:Record<string,unknown>;error?:string};
const parse=(line:string):Row=>JSON.parse(line);

function reloadInterval(rows:Row[],guid:number) {
  const replies=rows.filter(e=>e.dir==="S2C" && e.guid===guid && e.kind==="rpc");
  const start=replies.find(e=>e.name==="ClientStartReload");
  const end=start && replies.find(e=>e.t_ms>=start.t_ms && e.name==="ClientSetClipAmmo" &&
    (e.args?.bOnlyUpdateItem??e.args?.bIsClip)===false);
  return start && end ? end.t_ms-start.t_ms : undefined;
}

export function hasProjectile(text:string) {
  return text.split("\n").some(line=>{
    if (!line.includes("ServerFireProjectile")) return false;
    const e=parse(line);
    return e.dir==="C2S" && e.kind==="rpc" && e.name==="ServerFireProjectile";
  });
}

export function weaponReceipts(rows:Row[],pawn:number) {
  const refs=rows.filter(e=>e.guid===pawn && e.kind==="props" && e.props?.CurrentWeapon!==undefined);
  if (!refs.length) throw Error("Missing current weapon");
  const guid=objectId(refs[0].props!.CurrentWeapon);
  if (!guid || refs.some(e=>objectId(e.props!.CurrentWeapon)!==guid)) throw Error("Weapon changed during shot");
  const events=rows.filter(e=>e.dir==="S2C" && e.guid===guid);
  const spawns=events.filter(e=>e.kind==="spawn");
  if (spawns.length!==1 || !spawns[0].class || events.some(e=>e.error || e.kind==="raw_undecoded"))
    throw Error("Unresolved weapon responses");
  const fields:Record<string,unknown>={};
  const clip:number[]=[],reserve:number[]=[],sequence:unknown[]=[];
  const count=(value:unknown)=>{
    if (typeof value!=="number" || !Number.isSafeInteger(value) || value<0) throw Error("Invalid ammo");
    return value;
  };
  let item:string|undefined;
  for (const e of events) {
    if (e.kind==="props" && e.props) {
      Object.assign(fields,e.props);
      for (const key of ["Owner","MyPawn","Instigator"])
        if (key in fields && objectId(fields[key])!==pawn) throw Error("Foreign weapon");
      if ("AssociatedItemNetInfo" in e.props) {
        const id=itemId(e.props.AssociatedItemNetInfo);
        if (item && item!==id) throw Error("Weapon item changed");
        item=id;
      }
      if ("CurrentAmmoInClip" in e.props) {
        clip.push(count(e.props.CurrentAmmoInClip));
        sequence.push(["clip",clip.at(-1)]);
      }
      if ("CurrentAmmo" in e.props) reserve.push(count(e.props.CurrentAmmo));
    }
    if (e.kind!=="rpc") continue;
    const a=e.args??{};
    if (e.name==="ClientSetClipAmmo") {
      // Older generated definitions name the same two positional parameters differently.
      const only=a.bOnlyUpdateItem??a.bIsClip;
      if (typeof only!=="boolean") throw Error("Unresolved clip update");
      sequence.push([e.name,count(a.NewClipAmmo??a.Ammo),only]);
    } else if (e.name==="ClientsFireProjectile") sequence.push([e.name,a.Origin,a.ShootDir]);
    else if (e.name==="ClientStartReload") sequence.push([e.name]);
  }
  if (!item || !["Owner","MyPawn","Instigator"].every(k=>k in fields) || !clip.length)
    throw Error("Missing equipped item or pawn link");
  return {weapon:spawns[0].class,item,clip,reserve,sequence};
}

export function projectileInputs(text:string) {
  const cycle=recordingEvidence(text).evidence.projectile;
  if (!cycle) throw Error("No unique possessed projectile and confirmed reload");
  const inventory=inventoryReference(text);
  const rows=text.trimEnd().split("\n").map(parse).slice(0,cycle.reloaded);
  const possession=rows.find(e=>e.dir==="C2S" && e.name==="ServerAcknowledgePossession")!;
  const expected=weaponReceipts(rows,objectId(possession.args?.P));
  const items=inventory.stock.snapshots.flatMap(s=>s.items).filter(i=>i.id===expected.item);
  if (items.length!==1) throw Error("Weapon missing or ambiguous in survivor inventory");
  const finish=Math.max(...inventory.stock.snapshots.map(s=>s.finish!));
  const start=rows[inventory.requests[0].line-1].t_ms;
  const inputs=rows.slice(finish).filter(e=>e.dir==="C2S" && e.guid===cycle.weapon);
  if (inputs.some(e=>e.kind!=="rpc" || e.error) ||
      inputs.map(e=>e.name).join(" ")!=="ServerStartFire ServerFireProjectile ServerStopFire ServerStartReload")
    throw Error("Unsupported projectile input sequence");
  const actions=inputs.map((e,i)=>{
    const ms=e.t_ms-start+1;
    if (!Number.isSafeInteger(ms) || ms<1 || (i && e.t_ms<inputs[i-1].t_ms)) throw Error("Invalid projectile clock");
    if (i===1) return [ms,"projectile",e.args!.Origin,e.args!.ShootDir].flat().join(" ");
    if (Object.keys(e.args??{}).length) throw Error("Unexpected trigger parameters");
    return [ms,"trigger",e.name].join(" ");
  });
  const initial=inventory.requests.map(r=>[r.bag,r.first].join(" ")).join("\n");
  // Correlate only a single real stack whose quantity changes track every
  // reserve update. Never inject those additions into the Rust inventory.
  const stacks=inventory.stock.snapshots.flatMap(s=>s.items).filter(i=>
    i.fields.is_engram==="false" && i.fields.is_blueprint==="false" &&
    Number(i.fields.item_quantity)+1===expected.reserve[0]);
  const updates=rows.slice(finish).filter(e=>e.dir==="S2C" && e.name==="ClientUpdateItemQuantity" &&
    e.guid===possession.guid && e.args?.forInventory==="guid:"+inventory.stock.inventory);
  const stackUpdates=(id:string)=>updates.filter(e=>itemId(e.args?.ItemId)===id);
  const candidates=stacks.filter(i=>expected.reserve.length>1 && isDeepStrictEqual(expected.reserve.slice(1),
    stackUpdates(i.id).map(e=>e.args?.ItemQuantity)));
  const ammo=candidates.length===1?candidates[0]:undefined;
  const stockUpdates=ammo?stackUpdates(ammo.id):[];
  const debit=stockUpdates.at(-1);
  const prior=expected.reserve.at(-2);
  const after=expected.reserve.at(-1);
  const added=stockUpdates.slice(0,-1).reduce((total,e,i)=>
    total+Math.max(0,Number(e.args?.ItemQuantity)-expected.reserve[i]),0);
  const reserveInterleaved=added>0 && debit?.t_ms===rows.at(-1)?.t_ms && prior!==undefined && after!==undefined && after<prior
    ? {added,reloadDebit:prior-after} : undefined;
  return {expected,inventory,ammoPath:ammo?.fields.path,ammoId:ammo?.id,reserveInterleaved,
    stockReloadMs:reloadInterval(rows,cycle.weapon),mods:inventory.mods,initial,actions,rows:[initial,"weapons",...actions].join("\n")};
}

type Shot=ReturnType<typeof projectileInputs>;
export function compareProjectile(ref:Pick<Shot,"expected"> & Partial<Pick<Shot,"inventory"|"ammoPath"|"ammoId"|"reserveInterleaved"|"stockReloadMs">>,output:string,rejoin:string) {
  const read=(s:string)=>{
    const pawn=/^pawn (\d+)\r?$/m.exec(s);
    if (!pawn || s.split(/^drained\r?$/m).length!==2) throw Error("Missing player or inventory drain");
    const rows=s.split(/\r?\n/).filter(l=>l.startsWith("event ")).map(l=>parse(l.slice(6)));
    const weapon=objectId(rows.find(e=>e.guid===+pawn[1] && e.kind==="props" && e.props?.CurrentWeapon!==undefined)?.props?.CurrentWeapon);
    return {weapon:weaponReceipts(rows,+pawn[1]),reloadMs:reloadInterval(rows,weapon)};
  };
  const {weapon:observed,reloadMs}=read(output), {weapon:restarted}=read(rejoin);
  const {expected}=ref;
  const rawDifferences=(Object.keys(expected) as (keyof typeof expected)[])
    .filter(k=>!isDeepStrictEqual(expected[k],observed[k]));
  const differences:string[]=rawDifferences.filter(k=>k!=="reserve" || !ref.reserveInterleaved);
  const unverified:string[]=[];
  if (ref.reserveInterleaved) {
    unverified.push("reserve additions missing from replay inputs");
    if (observed.reserve[0]!==expected.reserve[0] || observed.reserve.length!==2 ||
        observed.reserve[0]-observed.reserve[1]!==ref.reserveInterleaved.reloadDebit)
      differences.push("reserve at equip or reload debit");
  }
  const equippedPreserved=observed.item===restarted.item && observed.weapon===restarted.weapon &&
    isDeepStrictEqual(restarted.clip,[observed.clip.at(-1)]);
  let savedStackTotal:number|undefined;
  if (ref.inventory && ref.ammoPath && ref.ammoId) {
    // The first drain ends the initial bag response, before the shot mutates it.
    const before=compareInventory(ref.inventory,output.split(/^drained\r?$/m)[0]+"drained");
    const after=compareInventory(ref.inventory,rejoin);
    const stacks=(s:typeof before)=>s.rust.snapshots.flatMap(section=>section.items)
      .filter(i=>i.fields.path===ref.ammoPath && i.fields.is_engram==="false" && i.fields.is_blueprint==="false");
    const initial=stacks(before);
    if ([before,after].every(s=>!s.problems.length && !s.unreadable.rust && !s.undelivered) &&
        initial.length===1 && initial[0].id===ref.ammoId && Number(initial[0].fields.item_quantity)+1===observed.reserve[0])
      savedStackTotal=stacks(after).reduce((n,i)=>n+Number(i.fields.item_quantity)+1,0);
  }
  const end=observed.reserve.at(-1);
  const propertyMatch=restarted.reserve.length ? isDeepStrictEqual(restarted.reserve,[end]) : undefined;
  const preserved=equippedPreserved && end!==undefined &&
    (propertyMatch===true || (propertyMatch===undefined && end===0 && savedStackTotal===0)) &&
    (!ref.ammoPath || savedStackTotal===end);
  return {status:differences.length || !preserved?"different":unverified.length?"incomplete":"observed-match",
    differences,rawDifferences,unverified,reserveInterleaved:ref.reserveInterleaved,preserved,equippedPreserved,
    ammoPath:ref.ammoPath,savedStackTotal,restartReserveProperty:propertyMatch??"omitted",expected,observed,restarted,
    reloadMs:{stockWire:ref.stockReloadMs,rustReplay:reloadMs}};
}

export async function offlineProjectile(args:string[],publish:(path:string)=>void,binary?:string) {
  const start=performance.now();
  const {text,fixture}=restoreInputs(args,"inventory");
  const ref=projectileInputs(text);
  const {dir,output,restart,evidence}=await runOffline(text,ref.rows,start,
    {...fixture,mods:ref.mods,rejoinRequests:ref.initial},binary);
  if (!restart) throw Error("Missing projectile rejoin");
  const result=compareProjectile(ref,output,restart.output);
  const path=join(dir,"report.json");
  writeFileSync(path,JSON.stringify({...evidence,...result,actions:ref.actions,
    scope:"Equipped item, clip, reserve and reload messages, plus Rust restart. Stock wire intervals and Rust simulation intervals have different clocks. Hits and other actors are unverified."},null,2)+"\n");
  publish(path);
  console.log("Projectile",result.status,result.differences,"Rust restart preserved",result.preserved,dir);
  return result.status==="observed-match"?0:result.status==="different"?1:2;
}
