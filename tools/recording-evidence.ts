// One stock connection and one survivor. Report protocol evidence only. Neither
// a good-move ACK nor inventory notifications establish durable world state.
import {itemId, objectId} from "./offline-effects.ts";
import {inventoryReference} from "./offline-inventory.ts";
import {movementInputs} from "./offline-movement.ts";

type Row = {
  line:number; dir:string; kind:string; name?:string; class?:string; guid?:number; actor_guid?:number;
  args?:Record<string,unknown>; props?:Record<string,unknown>; error?:string;
};
const to = "ServerTransferToRemoteInventory", from = "ServerTransferFromRemoteInventory";
const unique = (rows:Row[]) => rows.length===1 ? rows[0] : undefined;
function ref(value:unknown) {
  try { const id=objectId(value); if (id>1) return id; } catch { /* unresolved or inline */ }
}
function actor(e:Row, id:number) {
  return e.guid===id && e.actor_guid===id;
}

function session(rows:Row[]) {
  const event = (dir:string, name:string, kind="rpc") =>
    unique(rows.filter(e=>e.dir===dir && e.kind===kind && e.name===name));
  const spawn = (id:number) => unique(rows.filter(e=>e.dir==="S2C" && e.kind==="spawn" && actor(e,id)));
  const fields = (id:number) => rows.filter(e=>e.dir==="S2C" && e.kind==="props" && actor(e,id));
  const welcome=event("S2C","NMT_Welcome","control"), join=event("C2S","NMT_Join","control");
  const ack=event("C2S","ServerReceivedPlayerControllerAck"), controller=ack?.guid;
  if (!welcome || !join || welcome.line>=join.line || !ack || !controller || !Number.isInteger(controller) ||
      controller<=1 || controller>0xffffffff ||
      !actor(ack,controller)) return;
  const pc=spawn(controller), started=event("S2C","ClientGameStarted");
  if (pc?.class!=="PlayerControllerBlueprint_C" || pc.line<=join.line || pc.line>=ack.line ||
      !started || !actor(started,controller) || started.line<=pc.line) return;
  const restart=event("S2C","ClientRestart"), possession=event("C2S","ServerAcknowledgePossession");
  const pawn=ref(restart?.args?.NewPawn);
  const joined={controller, possession:undefined};
  if (!restart || !pawn || !actor(restart,controller) || restart.line<=pc.line ||
      !possession || !actor(possession,controller) || possession.line<=Math.max(ack.line,restart.line) ||
      ref(possession.args?.P)!==pawn) return joined;
  const body=spawn(pawn), player=fields(pawn), control=fields(controller);
  const links=unique(player.filter(e=>e.props?.Controller!==undefined));
  const state=ref(links?.props?.PlayerState), survivor=links?.props?.LinkedPlayerDataID;
  const owner=state && unique(fields(state).filter(e=>e.props?.Owner!==undefined));
  if (!body || !/^PlayerPawnTest_(Male|Female)_C$/.test(body.class??"") || body.line<=join.line ||
      !links || links.line<=body.line || links.line>=possession.line || ref(links.props?.Controller)!==controller ||
      links.props?.bIsConnected!==true || typeof survivor!=="number" || !Number.isSafeInteger(survivor) || survivor<=0 ||
      !state || spawn(state)?.class!=="ShooterPlayerState" ||
      !owner || owner.line>=possession.line || ref(owner.props?.Owner)!==controller ||
      owner.props?.["MyPlayerDataStruct.PlayerDataID"]!==survivor ||
      ref(unique(control.filter(e=>e.props?.PlayerState!==undefined))?.props?.PlayerState)!==state ||
      control.some(e=>e.props?.Pawn!==undefined && ref(e.props.Pawn)!==pawn)) return joined;
  return {controller, possession:{pawn,line:possession.line}};
}

// movementInputs checks actor ownership, input order and that each reply
// follows its sample. Only the current half of a dual move carries ClientLoc.
function movement(text:string,rows:Row[],pawn?:number) {
  // The strict decoder requires a reply. Retain client-only input coverage
  // even if the recording stopped before the first reply.
  const moves=rows.filter(e=>e.dir==="C2S" && e.kind==="rpc" && e.actor_guid===pawn &&
    e.class==="CharacterMovementComponent" && (e.name==="ServerMove" || e.name==="ServerMoveDual"));
  const vector=(v:unknown):v is number[]=>Array.isArray(v) && v.length===3 && v.every(Number.isFinite);
  const positions=new Set(moves.flatMap(e=>vector(e.args?.ClientLoc)?[e.args.ClientLoc.join(",")]:[]));
  const input=!!pawn && positions.size>1 && moves.some(e=>[e.args?.InAccel,e.args?.InAccel0].some(v=>vector(v) && v.some(Boolean)));
  const none={input, goodMoves:0, locations:0, acknowledged:false};
  if (!pawn || !moves.length) return none;
  if (rows.some(e=>e.dir==="S2C" && e.name==="ClientAckGoodMove" && e.class!=="CharacterMovementComponent"))
    return {...none,reason:"Unknown movement component"};
  try {
    const {requests,replies,coverage}=movementInputs(text);
    const input=coverage.distinctReportedLocations>1 && coverage.acceleratedSamples>0;
    const good=new Set<number>(), seen=new Set<number>();
    for (const r of replies) {
      if (seen.has(r.timestamp)) return {...none,input,reason:"Duplicate movement reply"};
      seen.add(r.timestamp);
      if (r.name==="ClientAckGoodMove") good.add(r.timestamp);
    }
    const locations=new Set<string>();
    let accelerated=false;
    for (const {samples} of requests) {
      const current=samples.at(-1);
      if (!current?.[9] || !good.has(current[0])) continue;
      locations.add(current[9].join(","));
      if (samples.some(s=>s[1] || s[2] || s[3])) accelerated=true;
    }
    return {input,goodMoves:good.size,locations:locations.size,acknowledged:locations.size>1 && accelerated};
  } catch { return {...none,reason:"Missing or ambiguous movement samples or replies"}; }
}

type Receipt = {request:number; removed:number; added:number; zeroed?:number; restoredSlot?:number;
  removeNotice?:boolean; addNotice?:boolean; equipped?:boolean};
type Transfers = {deposit:Receipt[];withdraw:Receipt[];roundTrips:{deposit:number;withdraw:number}[]};
function transfers(text:string, rows:Row[], controller:number, after:number) {
  const receipts:Transfers={deposit:[],withdraw:[],roundTrips:[]};
  let inventory:number;
  try {
    // Require the survivor's own PrimalInventory1 and completed initial
    // snapshots. Never guess the local inventory from the first item event.
    const {stock}=inventoryReference(text);
    inventory=stock.inventory;
    after=Math.max(after,stock.snapshots.at(-1)!.finish!);
  } catch { return receipts; }
  const requests=rows.flatMap((e,i)=>e.dir==="C2S" && e.kind==="rpc" && (e.name===to || e.name===from)?[i]:[]);
  const owners=new Map<string,number>();
  const deposits=new Map<string,{request:number;remote:number;quantity:number}>();
  for (const [i,start] of requests.entries()) {
    const r=rows[start];
    const remote=ref(r.args?.inventoryComp), quantity=r.args?.requestedQuantity;
    if (r.line<=after || !actor(r,controller) || !remote || remote===inventory ||
        typeof quantity!=="number" || !Number.isInteger(quantity) || quantity<1 || quantity>0x7fffffff) continue;
    const deposit=r.name===to, source=deposit?inventory:remote, destination=deposit?remote:inventory;
    const replies=rows.slice(start+1,requests[i+1]).filter(e=>e.dir==="S2C" && e.kind==="rpc" && actor(e,controller));
    // Stock splits can mint a new ID and merges can update a quantity.
    // Support only a full stack with one source removal and one destination
    // addition, outside a bulk refresh and before the next transfer request.
    if (replies.some(e=>e.name==="ClientStartReceivingActorItems" || e.name==="ClientFinishedReceivingActorItems")) continue;
    try {
      const id=itemId(r.args?.itemID);
      if (owners.has(id) && owners.get(id)!==source) continue;
      const removed=unique(replies.filter(e=>e.name==="ClientRemoveActorItem" && itemId(e.args?.ItemId)===id));
      const additions=replies.filter(e=>e.name==="ClientAddActorItem" && itemId(e.args?.ItemInfo)===id);
      const [added,update]=additions;
      if (!removed || !added || removed.line>=added.line || ref(removed.args?.forInventory)!==source ||
          ref(added.args?.forInventory)!==destination) continue;
      const info=String(added.args?.ItemInfo);
      let restoredSlot:number|undefined;
      if (update) {
        // The inventory first receives an unslotted item. A matching empty
        // default hotbar slot can then produce a second copy of the same
        // notification with only the one-based slot changed.
        if (deposit || additions.length!==2 || update.line!==added.line+1 ||
            !info.includes(", slot_index: 0,") || ref(update.args?.forInventory)!==destination ||
            update.args?.bEquipItem!==added.args?.bEquipItem ||
            update.args?.ShowHUDNotification!==added.args?.ShowHUDNotification) continue;
        const initial=unique(rows.filter(e=>e.line<=after && actor(e,controller) &&
          e.dir==="S2C" && e.name==="ClientAddActorItem" && ref(e.args?.forInventory)===inventory &&
          itemId(e.args?.ItemInfo)===id));
        const slot=/, slot_index: ([1-9]|10),/.exec(String(initial?.args?.ItemInfo))?.[1];
        if (!slot || !deposits.has(id) ||
            update.args?.ItemInfo!==info.replace(", slot_index: 0,",", slot_index: "+slot+",")) continue;
        restoredSlot=Number(slot);
      }
      const count=/^ItemNetInfo\(ItemNetInfo \{ item_archetype: NetworkGuid\(\d+\), item_id1: \d+, item_id2: \d+, item_quantity: (\d+),/.exec(info);
      if (!count || Number(count[1])+1!==quantity) continue;
      owners.set(id,destination);
      const zero=unique(replies.filter(e=>e.name==="ClientUpdateItemQuantity" && e.line<removed.line &&
        e.args?.ItemQuantity===0 && ref(e.args.forInventory)===source && itemId(e.args.ItemId)===id));
      const flag=(v:unknown)=>typeof v==="boolean" ? v : undefined;
      receipts[deposit?"deposit":"withdraw"].push({request:r.line,removed:removed.line,added:added.line,
        zeroed:zero?.line,restoredSlot,removeNotice:flag(removed.args?.showHUDMessage),
        addNotice:flag(added.args?.ShowHUDNotification),equipped:flag(added.args?.bEquipItem)});
      if (deposit) deposits.set(id,{request:r.line,remote,quantity});
      else {
        const sent=deposits.get(id);
        if (sent?.remote===remote && sent.quantity===quantity)
          receipts.roundTrips.push({deposit:sent.request,withdraw:r.line});
        deposits.delete(id);
      }
    } catch { /* A malformed identity cannot establish a matching pair. */ }
  }
  return receipts;
}

// Single-shot proof. Follow the possessed pawn to its actual weapon, then
// require the echoed projectile, both clip transitions and the reload RPCs.
// A second shot or a switch inside the window makes attribution ambiguous.
function projectileCycle(rows:Row[], possession?:{pawn:number;line:number}) {
  if (!possession) return;
  const {pawn,line}=possession;
  const start=unique(rows.filter(e=>e.kind==="rpc" && e.dir==="C2S" && e.name==="ServerStartFire"));
  const weapon=start?.guid;
  if (!start || !weapon || start.line<=line || !actor(start,weapon)) return;
  const props=(id:number)=>rows.filter(e=>e.kind==="props" && e.dir==="S2C" && actor(e,id));
  const current=props(pawn).filter(e=>e.props?.CurrentWeapon!==undefined);
  if (ref(current.filter(e=>e.line<start.line).at(-1)?.props?.CurrentWeapon)!==weapon) return;
  const initial=props(weapon).filter(e=>e.line<start.line);
  const before=(key:string)=>initial.filter(e=>e.props?.[key]!==undefined).at(-1)?.props?.[key];
  if (ref(before("Owner"))!==pawn || ref(before("MyPawn"))!==pawn || before("CurrentAmmoInClip")!==1) return;
  const rpc=(dir:string,name:string)=>unique(rows.filter(e=>e.line>start.line && actor(e,weapon) &&
    e.dir===dir && e.kind==="rpc" && e.name===name));
  const shot=rpc("C2S","ServerFireProjectile"), echo=rpc("S2C","ClientsFireProjectile");
  const reload=rpc("C2S","ServerStartReload"), ack=rpc("S2C","ClientStartReload");
  if (!shot || !echo || !reload || !ack || !(shot.line<echo.line && echo.line<reload.line && reload.line<ack.line)) return;
  for (const key of ["Origin","ShootDir"]) {
    const vec=shot.args?.[key], answer=echo.args?.[key];
    if (!Array.isArray(vec) || vec.length!==3 || !vec.every(Number.isFinite) ||
        !Array.isArray(answer) || answer.length!==3 || vec.some((n,i)=>n!==answer[i])) return;
  }
  const changes=props(weapon).filter(e=>e.line>start.line && e.props?.CurrentAmmoInClip!==undefined);
  const [empty,loaded]=changes;
  if (changes.length!==2 || empty.props?.CurrentAmmoInClip!==0 || loaded.props?.CurrentAmmoInClip!==1 ||
      empty.line<=shot.line || empty.line>=reload.line || loaded.line<=ack.line ||
      current.some(e=>e.line>start.line && e.line<loaded.line && ref(e.props?.CurrentWeapon)!==weapon)) return;
  return {weapon,shot:shot.line,echo:echo.line,reload:reload.line,reloaded:loaded.line,clip:[1,0,1]};
}

export function recordingEvidence(text:string) {
  const requests:Record<string,number>=Object.create(null);
  let unknown=0;
  const rows:Row[]=[];
  for (const [i,line] of text.split("\n").entries()) {
    if (!line.trim()) continue;
    const e:Row=JSON.parse(line);
    if (e.kind==="raw_undecoded" || e.error) {
      if (e.dir==="C2S") unknown++;
      continue;
    }
    e.line=i+1;
    rows.push(e);
    if (e.dir==="C2S" && e.kind==="rpc" && typeof e.name==="string") requests[e.name]=(requests[e.name]??0)+1;
  }
  const player=session(rows), joined=!!player, possessed=!!player?.possession;
  const travel=movement(text,rows,player?.possession?.pawn);
  const pairs=player?.possession && (requests[to] || requests[from]) ?
    transfers(text,rows,player.controller,player.possession.line) : {deposit:[],withdraw:[],roundTrips:[]};
  const deposit={inputs:requests[to]??0,receipts:pairs.deposit};
  const withdraw={inputs:requests[from]??0,receipts:pairs.withdraw};
  const checks={joined,possessed,travel:travel.acknowledged,
    deposit:deposit.inputs>0 && deposit.inputs===deposit.receipts.length,
    withdraw:withdraw.inputs>0 && withdraw.inputs===withdraw.receipts.length};
  const missingReceipts=Object.entries(checks).filter(([,ok])=>!ok).map(([key])=>key);
  return {requests,unknown,evidence:{joined,possessed,travel,deposit,withdraw,projectile:projectileCycle(rows,player?.possession),roundTrips:pairs.roundTrips,missingReceipts,
    unverified:["authoritative travel path","split or merged stacks","saved inventory ownership"]}};
}
