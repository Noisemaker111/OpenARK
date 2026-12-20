// Replay the controller ACK and the recorded streaming inputs before travel.
// Compare what each decoder observed at spawn, never the server's actor table.
import { writeFileSync } from "node:fs";
import { join } from "node:path";
import { isDeepStrictEqual } from "node:util";
import { objectId, runOffline } from "./offline-effects.ts";
import { restoreInputs } from "./offline-inventory.ts";
import { exportedLevelPath } from "./replication-coverage.ts";
import { stockFrames } from "./stock-frames.ts";
import { compareStructureSites } from "./structure-evidence.ts";

const ack = "ServerReceivedPlayerControllerAck";
const levelVisibility = "ServerUpdateLevelVisibility";
type Fields = Record<string,unknown>;
type Event = {
  t_ms:number; dir:string; kind:string; guid?:number; actor_guid?:number; name?:string;
  class?:string; detail?:string; props?:Fields; args?:Fields; error?:string; ch_index?:number; timeline?:string;
};
type Component = {guid:number; line:number; name:string; fields:Fields};
type Actor = {
  guid:number; line:number; ms:number; fields:Fields; path?:string; components:Component[];
  errors:number[]; conflicts:string[]; channel?:number; packet?:number;
};

function decode(line:string): Event {
  // LinkedPlayerDataID can exceed 2^53. Two adjacent sleepers can round
  // to the same JS number. Retain the decoder's decimal digits exactly.
  return JSON.parse(line, (_,v,ctx?:{source:string}) => {
    if (typeof v === "number" && Number.isInteger(v) && !Number.isSafeInteger(v)) {
      if (!ctx?.source) throw Error("Cannot recover lossless integer");
      return ctx.source;
    }
    return v;
  });
}

function validGuid(n:unknown): n is number {
  return typeof n === "number" && Number.isInteger(n) && n > 1 && n <= 0xffffffff;
}

function survivorId(n:unknown) {
  if (typeof n === "number" && Number.isSafeInteger(n) && n > 0) return String(n);
  if (typeof n === "string" && /^[1-9]\d{0,19}$/.test(n) && BigInt(n) <= 0xffffffffffffffffn) return n;
}

function snapshot(text:string, replay:boolean) {
  const addressed=new Set<number>();
  const actors:Actor[] = [], open = new Map<number,Actor>();
  const errors:{line:number; reason:string; guid?:number}[] = [], orphan:number[] = [];
  const mods = new Set<string>(), controllers = new Set<number>(), pawns = new Set<number>();
  const welcomeLevels = new Set<string>();
  const packets:Partial<Record<Event["dir"],{ms:number;id:number}>> = {};
  const openingLevels:{ms:number;packageName:string;visible:boolean}[]=[];
  let laterProps = 0, skippedInputs = 0, undecodedInputs = 0;
  let firstMove:{line:number;ms:number}|undefined;
  let ackMs:number|undefined;
  let ackPacket:number|undefined, timeline:string|undefined;
  let firstGameClock:{line:number;ms:number;dayTime:number;networkTime:number}|undefined;
  for (const [i,raw] of text.split(/\r?\n/).entries()) {
    if (!raw.trim() || replay && !raw.startsWith("event ")) continue;
    const line = i+1, json = replay ? raw.slice(6) : raw, e = decode(json);
    if (!replay && e.kind==="stockFrames") { timeline=e.timeline; continue; }
    if (!Number.isSafeInteger(e.t_ms) || !["C2S","S2C"].includes(e.dir) || !e.kind)
      throw Error("Invalid world event at " + line);
    if (e.kind==="packet") {
      const id=e.args?.id;
      if (typeof id==="number" && Number.isSafeInteger(id) && id>=0) packets[e.dir]={ms:e.t_ms,id};
      else delete packets[e.dir];
      continue;
    }
    const seenPacket=packets[e.dir];
    const packet=seenPacket?.ms===e.t_ms ? seenPacket.id : undefined;
    if (validGuid(e.guid)) addressed.add(e.guid);
    if (validGuid(e.actor_guid)) addressed.add(e.actor_guid);
    if (e.dir === "C2S") {
      if (e.kind === "raw_undecoded" || e.error) { undecodedInputs++; continue; }
      if (e.kind === "rpc" && e.name === ack && validGuid(e.guid)) {
        controllers.add(e.guid);
        if (ackMs===undefined) {
          ackMs=e.t_ms;
          ackPacket=packet;
        }
      } else if (!replay && !firstMove && ackMs!==undefined && e.kind==="rpc" && e.name===levelVisibility &&
          e.guid!==undefined && controllers.has(e.guid) && (e.actor_guid===undefined || e.actor_guid===e.guid)) {
        const {PackageName:packageName,bIsVisible:visible}=e.args??{};
        const ms=e.t_ms-ackMs;
        if (typeof packageName!=="string" || !packageName.startsWith("/") || /\s|\p{Cc}/u.test(packageName) ||
            typeof visible!=="boolean" || ms<(openingLevels.at(-1)?.ms??0))
          throw Error("Invalid opening streaming input at "+line);
        openingLevels.push({ms,packageName,visible});
      } else if (e.kind === "rpc") {
        skippedInputs++;
        if (!firstMove && e.name?.startsWith("ServerMove") && e.actor_guid && pawns.has(e.actor_guid))
          firstMove={line,ms:e.t_ms};
        if (e.name === "ServerAcknowledgePossession") {
          if (!e.guid || !controllers.has(e.guid)) throw Error("Possession from an unacknowledged controller");
          pawns.add(objectId(e.args?.P));
        }
      }
      continue;
    }
    if (e.kind==="control" && e.name==="NMT_Welcome") {
      const packageName=/^level=(\/Game\/[^.\s]+)(?:\s|$)/i.exec(e.detail??"")?.[1];
      if (packageName) welcomeLevels.add(packageName.toLowerCase());
    }
    if (e.kind === "control" && e.name === "NMT_ArkModInfo") {
      const id = /^id=([1-9]\d*)\b/.exec(e.detail ?? "")?.[1];
      if (!id) throw Error("Missing mod identity at " + line);
      mods.add(id);
    }
    if (e.kind === "spawn") {
      if (!validGuid(e.guid)) { orphan.push(line); continue; }
      const actor:Actor = {guid:e.guid,line,ms:e.t_ms,path:exportedLevelPath(e.detail),
        channel:e.ch_index,packet,
        fields:Object.create(null),components:[],errors:[],conflicts:[]};
      if (e.class) actor.fields.$class = e.class;
      if (e.detail) actor.fields.$spawn = e.detail;
      actors.push(actor);
      open.set(e.guid,actor);
      continue;
    }
    const actor = open.get(e.actor_guid ?? e.guid ?? 0);
    if (e.kind === "raw_undecoded" || e.error) {
      errors.push({line,reason:e.error ?? "undecoded",guid:e.guid});
      if (actor?.ms === e.t_ms) actor.errors.push(line);
      continue;
    }
    if (e.kind !== "props" && e.kind !== "subobject") continue;
    if (!actor || !validGuid(e.guid)) { orphan.push(line); continue; }
    if (!firstGameClock && e.kind==="props" && e.guid===actor.guid && actor.fields.$class==="ShooterGameState") {
      const {DayTime:dayTime,NetworkTime:networkTime}=e.props??{};
      if (typeof dayTime==="number" && Number.isFinite(dayTime) &&
          typeof networkTime==="number" && Number.isFinite(networkTime))
        firstGameClock={line,ms:e.t_ms,dayTime,networkTime};
    }
    // Later updates can be well after movement or other gameplay. They
    // cannot fill a hole in the initial bunch. A reopen starts a new record.
    if (e.t_ms !== actor.ms) {
      if (e.kind === "props") laterProps++;
      continue;
    }
    if (e.kind === "subobject") {
      if (!e.name || e.name === "deleted") { orphan.push(line); continue; }
      const component = {guid:e.guid,line,name:e.name,fields:Object.create(null)};
      if (e.class) component.fields.$class = e.class;
      actor.components.push(component);
      continue;
    }
    const target = e.guid === actor.guid ? actor : actor.components.find(c => c.guid === e.guid);
    if (!target || !e.props) { orphan.push(line); continue; }
    for (const [field,value] of Object.entries(e.props)) {
      if (Object.hasOwn(target.fields,field) && !isDeepStrictEqual(target.fields[field],value))
        actor.conflicts.push(field);
      else target.fields[field] = value;
    }
  }
  const mapPackage=welcomeLevels.size===1 ? [...welcomeLevels][0] : undefined;
  return {actors,errors,orphan,laterProps,skippedInputs,undecodedInputs,mods:[...mods],controllers,pawns,addressed,firstMove,
    openingLevels,mapPackage,ackMs,ackPacket,timeline,firstGameClock};
}

export function worldReference(text:string) {
  const stock = snapshot(text,false);
  const [controller] = stock.controllers, [pawn] = stock.pawns;
  const owned = stock.actors.filter(a => a.guid === pawn && a.fields.Controller === "guid:"+controller);
  const survivor = survivorId(owned[0]?.fields.LinkedPlayerDataID);
  if (stock.controllers.size !== 1 || stock.pawns.size !== 1 || owned.length !== 1 || owned[0].conflicts.length || !survivor)
    throw Error("Missing or ambiguous controller acknowledgement and survivor possession");
  return {survivor,stock};
}

function persistentLevelOpenings(stock:ReturnType<typeof snapshot>,rust:ReturnType<typeof snapshot>) {
  const {mapPackage,ackMs,ackPacket}=stock;
  if (!mapPackage) return;
  const mapName=mapPackage.split("/").at(-1);
  const prefix=`${mapPackage}.${mapName}.persistentlevel.`;
  let frames:ReturnType<typeof stockFrames> = [];
  try { if (stock.timeline) frames=stockFrames(stock.timeline); }
  catch { /* Keep the packet observations if the frame evidence is invalid. */ }
  const frameCovering=(id:number|undefined,direction:"input"|"output")=>{
    if (id===undefined) return;
    const index=frames.findIndex(f=>f[direction]>=id);
    if (index>0) return frames[index].frame;
  };
  const ackFrame=frameCovering(ackPacket,"input");
  // DEAD-END: Cooked-only registration paired 6/6 Matinees in each recording and left 5/6 opening payloads different.
  const opens=(side:typeof stock)=>{
    return side.actors.flatMap(a=>{
      if (!a.path?.startsWith(prefix) || a.path.slice(prefix.length).includes(".")) return [];
      const afterAckMs=side===stock && ackMs!==undefined ? a.ms-ackMs : undefined;
      const outputFrame=side===stock ? frameCovering(a.packet,"output") : undefined;
      return [{path:a.path,class:a.fields.$class,line:a.line,ms:a.ms,channel:a.channel,packet:a.packet,
        afterAckMs,framesAfterAck:outputFrame!==undefined && ackFrame!==undefined ? outputFrame-ackFrame : undefined,
        props:Object.fromEntries(Object.entries(a.fields).filter(([field])=>!field.startsWith("$"))),
        undecoded:a.errors,conflicts:a.conflicts}];
    });
  };
  return {mapPackage,controllerAck:{ms:ackMs,packet:ackPacket,frame:ackFrame},firstMove:stock.firstMove,
    stock:opens(stock),rust:opens(rust)};
}

function identity(a:Actor, structureClasses:Set<string>) {
  const {$class:cls,$spawn:spawn,DinoID1:x,DinoID2:y,LinkedPlayerDataID:player} = a.fields;
  if (a.path) return "static:"+a.path;
  if (typeof cls !== "string" || !cls) return;
  const id = (n:unknown) => typeof n === "number" && Number.isInteger(n) && n > 0 && n <= 0xffffffff;
  if (x !== undefined || y !== undefined) return id(x) && id(y) ? "dino:"+x+":"+y : undefined;
  if (player !== undefined) return survivorId(player) ? "player:"+player : undefined;
  // StructureID and NetGUID are local to each recording. Require the
  // exact decoded site on both sides, including class and all three axes.
  // Count even unreadable spawns at a known structure site. A missing
  // property block must never turn a pair of stacked beds into one bed.
  if (!structureClasses.has(cls) || typeof spawn !== "string") return;
  const loc = /^loc=\[([^\]]+)\]/.exec(spawn)?.[1];
  const axes = loc?.split(",");
  if (axes?.length === 3 && axes.every(v => v.trim() && Number.isFinite(Number(v))))
    return "structure:"+cls+"@"+loc;
}

function group(actors:Actor[], structureClasses:Set<string>) {
  const keyed = new Map<string,Actor[]>(), unkeyed:Actor[] = [];
  const reopens:Actor[] = [];
  for (const a of actors) {
    const key = identity(a,structureClasses);
    if (!key) { unkeyed.push(a); continue; }
    const group = keyed.get(key) ?? [];
    group.push(a);
    keyed.set(key,group);
  }
  for (const [key,rows] of keyed) {
    // A returning creature can reopen its channel after leaving view.
    // Keep the first observation intact. Never fill in fields from later play.
    if (key.startsWith("dino:") && rows.length > 1 && rows.every((a,i) =>
      a.guid === rows[0].guid && a.fields.$class === rows[0].fields.$class &&
      !a.conflicts.length && (!i || a.ms > rows[i-1].ms))) {
      reopens.push(...rows.splice(1));
    }
  }
  return {keyed,unkeyed,reopens};
}

// APrimalStructureBed saves its spawn point across sessions. Only refine
// overlapping sites when every observation has a unique, readable BedID.
function splitBedSites(stock:Map<string,Actor[]>, rust:Map<string,Actor[]>) {
  for (const key of new Set([...stock.keys(),...rust.keys()])) {
    if (!key.startsWith("structure:")) continue;
    const sides = [stock,rust].map(side => side.get(key) ?? []);
    if (!sides.some(rows => rows.length > 1)) continue;
    if (!sides.every(rows => rows.every(a => {
      const id = a.fields.BedID;
      return !a.conflicts.length && typeof id === "number" && Number.isInteger(id) && id > 0 && id <= 0x7fffffff;
    }) && new Set(rows.map(a => a.fields.BedID)).size === rows.length)) continue;
    for (const side of [stock,rust]) {
      const rows = side.get(key) ?? [];
      side.delete(key);
      for (const row of rows) side.set(key+"#bed:"+row.fields.BedID,[row]);
    }
  }
}

// Retain even unreadable spawns for site coverage and ambiguity. Conflicting
// properties and later updates cannot establish an initial actor identity.
function structureRows(groups:Map<string,Actor[]>) {
  const rows:string[] = [];
  for (const [key,actors] of groups) {
    if (!key.startsWith("structure:")) continue;
    for (const {guid,fields,conflicts} of actors) {
      rows.push(JSON.stringify({dir:"S2C",kind:"spawn",guid,class:fields.$class,detail:fields.$spawn}));
      if (!conflicts.length) rows.push(JSON.stringify({dir:"S2C",kind:"props",guid,props:fields}));
    }
  }
  return rows.join("\n");
}

function compareField(stock:Actor, rust:Actor, a:Fields, b:Fields, field:string) {
  const x=a[field], y=b[field];
  // A non-null object reference is session-local. Only self references
  // are independently attributable here. Even equal GUIDs can be unrelated.
  const unresolved = (v:unknown,owner:Actor) => typeof v === "string" &&
    /^(guid:[1-9]\d*$)|NetworkGuid\(/.test(v) && v !== "guid:"+owner.guid;
  return !Object.hasOwn(b,field) ? "stockOnly" : !Object.hasOwn(a,field) ? "rustOnly" :
    unresolved(x,stock) || unresolved(y,rust) ? "unresolved" :
    isDeepStrictEqual(x,y) || x === "guid:"+stock.guid && y === "guid:"+rust.guid ? "equal" : "changed";
}

function compareActor(stock:Actor, rust:Actor) {
  const changes:{field:string; kind:string; stock?:unknown; rust?:unknown}[] = [];
  const ambiguousComponents:string[] = [];
  let equal = 0;
  function compare(a:Fields,b:Fields,prefix:string) {
    for (const field of new Set([...Object.keys(a),...Object.keys(b)])) {
      const x = a[field], y = b[field];
      const kind = compareField(stock,rust,a,b,field);
      if (kind === "equal") equal++;
      else changes.push({field:prefix+field,kind,stock:x,rust:y});
    }
  }
  compare(stock.fields,rust.fields,"");
  const names = new Set([...stock.components,...rust.components].map(c => c.name));
  for (const name of names) {
    const a = stock.components.filter(c => c.name === name), b = rust.components.filter(c => c.name === name);
    if (a.length > 1 || b.length > 1) { ambiguousComponents.push(name); continue; }
    compare(a[0]?.fields ?? {},b[0]?.fields ?? {},name+".");
  }
  return {stock,rust,equal,changes,ambiguousComponents};
}

// Preserve the raw GUID comparison above. Only a unique, readable actor
// on each side of an independent pair can prove a reference's destination.
function referenceTargets(pairs:({key:string}&ReturnType<typeof compareActor>)[], stock:Actor[], rust:Actor[]) {
  function index(side:"stock"|"rust", actors:Actor[]) {
    const counts=new Map<number,number>();
    for (const {guid} of actors) counts.set(guid,(counts.get(guid)??0)+1);
    const keys=new Map<string,string>();
    for (const p of pairs) {
      const a=p[side];
      if (counts.get(a.guid)!==1 || a.errors.length || a.conflicts.length) continue;
      if (p.key.startsWith("structure:") && !(Number(a.fields.StructureID)>0)) continue;
      keys.set("guid:"+a.guid,p.key);
    }
    return keys;
  }
  const a=index("stock",stock), b=index("rust",rust);
  const fields:Record<string,{same:number;different:number;unknown:number}>=Object.create(null);
  for (const p of pairs) for (const c of p.changes) {
    if (c.kind!=="unresolved" || typeof c.stock!=="string" || typeof c.rust!=="string" ||
        !/^guid:[1-9]\d*$/.test(c.stock) || !/^guid:[1-9]\d*$/.test(c.rust)) continue;
    const x=a.get(c.stock), y=b.get(c.rust);
    const row=fields[c.field]??={same:0,different:0,unknown:0};
    row[!x || !y?"unknown":x===y?"same":"different"]++;
  }
  return fields;
}

// A server-only controller has no decoded actor of its own to pair. Check
// its observable behavior separately, without treating it as a resolved ID.
function controllerReferences(pairs:({key:string}&ReturnType<typeof compareActor>)[],
    stock:ReturnType<typeof snapshot>, rust:ReturnType<typeof snapshot>) {
  function classify(side:ReturnType<typeof snapshot>) {
    const owners=new Map<string,Set<number>>(), refs=new Map<number,Set<unknown>>();
    for (const a of side.actors) {
      const value=a.fields.Controller;
      const seen=refs.get(a.guid)??new Set();
      seen.add(value);
      refs.set(a.guid,seen);
      if (typeof value!=="string") continue;
      const users=owners.get(value)??new Set();
      users.add(a.guid);
      owners.set(value,users);
    }
    return (a:Actor)=>{
      const v=a.fields.Controller;
      if (typeof v!=="string" || !/^guid:[1-9]\d*$/.test(v)) return false;
      const guid=Number(v.slice(5));
      // An unreadable component (e.g. painting data) does not invalidate
      // a decoded Controller. Preserve every such error in coverage.
      return validGuid(guid) && guid%2===0 && !side.addressed.has(guid) &&
        !a.conflicts.length && refs.get(a.guid)?.size===1 && owners.get(v)?.size===1;
    };
  }
  const left=classify(stock),right=classify(rust);
  const counts={pairedDinos:0,bothPrivate:0,stockOnlyPrivate:0,rustOnlyPrivate:0,neitherPrivate:0};
  for(const p of pairs) {
    if (!p.key.startsWith("dino:")) continue;
    counts.pairedDinos++;
    const a=left(p.stock), b=right(p.rust);
    counts[a && b?"bothPrivate":a?"stockOnlyPrivate":b?"rustOnlyPrivate":"neitherPrivate"]++;
  }
  return counts;
}

// Dynamically created subobjects (a tame's DinoTamedInventoryComponent_*_C_0,
// made by NewObject at tame time) carry a trailing _<digits> instance suffix on
// one side only; stock-compare.ts already aliases name == class + "_<digits>"
// for them. Preserve the raw exact-name comparison above and independently
// prove destination identity for the differently named remainder: same paired
// owner, exactly one candidate per side after stripping one trailing
// _<digits>, and identical $class. Only then compare that pair's fields, with
// the same self-reference rule as compareActor. Missing, wrong-class,
// duplicate and wrong-owner counterparts stay counted, never aliased.
function componentIdentity(pairs:({key:string}&ReturnType<typeof compareActor>)[]) {
  const report={aliased:0,exactName:0,wrongClass:0,ambiguous:0,unpairedStock:0,unpairedRust:0,
    fields:Object.create(null) as Record<string,{equal:number;changed:number;stockOnly:number;rustOnly:number;unresolved:number}>,
    samples:[] as {key:string;stockName:string;rustName:string;class:string}[]};
  const base=(name:string)=>name.replace(/_\d+$/,"");
  const group=(comps:Component[])=>{
    const held=new Map<string,Component[]>();
    for(const c of comps) held.set(base(c.name),[...held.get(base(c.name))??[],c]);
    return held;
  };
  for(const p of pairs) {
    // Exact-name pairs with one candidate per side are already compared raw.
    const stock=[...p.stock.components], rust=[...p.rust.components];
    for(const name of new Set(stock.map(c=>c.name))) {
      const a=stock.filter(c=>c.name===name), b=rust.filter(c=>c.name===name);
      if(a.length!==1||b.length!==1) continue;
      report.exactName++;
      stock.splice(stock.indexOf(a[0]),1); rust.splice(rust.indexOf(b[0]),1);
    }
    const left=group(stock), right=group(rust);
    for(const key of new Set([...left.keys(),...right.keys()])) {
      const a=left.get(key)??[], b=right.get(key)??[];
      if(!a.length){report.unpairedRust+=b.length;continue;}
      if(!b.length){report.unpairedStock+=a.length;continue;}
      if(a.length>1||b.length>1){report.ambiguous++;continue;}
      const cls=a[0].fields.$class;
      if(typeof cls!=="string"||cls!==b[0].fields.$class){report.wrongClass++;continue;}
      // Two differently numbered instances could be distinct components.
      if (key!==cls || (a[0].name!==cls && b[0].name!==cls)) {report.ambiguous++;continue;}
      report.aliased++;
      if(report.samples.length<32) report.samples.push({key:p.key,stockName:a[0].name,rustName:b[0].name,class:cls});
      for(const field of new Set([...Object.keys(a[0].fields),...Object.keys(b[0].fields)])) {
        const row=report.fields[field]??={equal:0,changed:0,stockOnly:0,rustOnly:0,unresolved:0};
        row[compareField(p.stock,p.rust,a[0].fields,b[0].fields,field)]++;
      }
    }
  }
  return report;
}

// Both sides may omit a default. Only compare numbers actually transmitted.
function dinoObservations(pairs:{key:string;stock:Actor;rust:Actor}[]) {
  const dinos = pairs.filter(p=>p.key.startsWith("dino:"));
  const fields = ["ReplicatedMaxHealth","ReplicatedCurrentHealth","ReplicatedMaxTorpor","ReplicatedMovementMode"];
  return Object.fromEntries(fields.map(field => {
    const counts = {matched:0,changed:0,stockOnly:0,rustOnly:0,unobserved:0};
    for (const {stock,rust} of dinos) {
      const a = stock.fields[field], b = rust.fields[field];
      if (Number.isFinite(a) && Number.isFinite(b)) counts[a === b ? "matched" : "changed"]++;
      else if (Number.isFinite(a)) counts.stockOnly++;
      else if (Number.isFinite(b)) counts.rustOnly++;
      else counts.unobserved++;
    }
    return [field,counts] as const;
  }));
}

export function compareWorld(ref:ReturnType<typeof worldReference>, output:string) {
  const frames = /^world drained (\d+)$/.exec(output.trimEnd().split("\n").at(-1)!)?.[1];
  const levelReceipts=[...output.matchAll(/^opening-levels (\d+)\r?$/gm)];
  const openingLevelUpdates=levelReceipts.length?Number(levelReceipts[0][1]):undefined;
  if (levelReceipts.length>1 || (openingLevelUpdates!==undefined && openingLevelUpdates!==ref.stock.openingLevels.length))
    throw Error("Invalid opening streaming receipt");
  const pawn = Number(/^pawn (\d+)\r?$/m.exec(output)?.[1]);
  if (!frames || /^survivor (\d+)\r?$/m.exec(output)?.[1] !== ref.survivor)
    throw Error("Survivor mismatch or incomplete world replay");
  const {stock} = ref, rust = snapshot(output,true);
  if (!rust.actors.some(a => a.guid === pawn && survivorId(a.fields.LinkedPlayerDataID) === ref.survivor))
    throw Error("Missing restored survivor on the wire");
  const nearby = [...output.matchAll(/^nearby (\d+)\r?$/gm)].map(m => Number(m[1]));
  const sent = new Set(rust.actors.map(a => a.guid));
  const structures = new Set<string>();
  for (const {fields} of [...stock.actors,...rust.actors]) {
    if (typeof fields.$class === "string" && typeof fields.StructureID === "number" && fields.StructureID > 0)
      structures.add(fields.$class);
  }
  const a = group(stock.actors,structures), b = group(rust.actors,structures);
  splitBedSites(a.keyed,b.keyed);
  const stockOnly:Actor[] = [], rustOnly:Actor[] = [], ambiguous = [], pairs = [];
  const byKind:Record<string,number> = {}, byField:Record<string,Record<string,number>> = Object.create(null);
  for (const key of new Set([...a.keyed.keys(),...b.keyed.keys()])) {
    const left = a.keyed.get(key) ?? [], right = b.keyed.get(key) ?? [];
    if (left.length > 1 || right.length > 1 || left[0]?.conflicts.length || right[0]?.conflicts.length) {
      ambiguous.push({key,stock:left,rust:right});
      continue;
    }
    if (!left.length) { rustOnly.push(...right); continue; }
    if (!right.length) { stockOnly.push(...left); continue; }
    const pair = compareActor(left[0],right[0]), kind = key.split(":")[0];
    pairs.push({key,...pair});
    byKind[kind] = (byKind[kind] ?? 0)+1;
    for (const change of pair.changes) {
      const counts = byField[change.field] ??= {};
      counts[change.kind] = (counts[change.kind] ?? 0)+1;
    }
  }
  const coverage = (side:typeof stock) => ({spawns:side.actors.length,undecoded:side.errors,
    orphan:side.orphan,laterProps:side.laterProps,skippedInputs:side.skippedInputs,undecodedInputs:side.undecodedInputs});
  const countsByClass=(actors:Actor[])=>{
    const counts:Record<string,number>=Object.create(null);
    for (const actor of actors) {
      const cls=String(actor.fields.$class??"Unresolved class");
      counts[cls]=(counts[cls]??0)+1;
    }
    return counts;
  };
  // Packet order at equal timestamps does not establish game-thread order.
  // Keep all unmatched actors, including the ones first seen during travel.
  const stockWindow=stock.firstMove && {
    firstMove:stock.firstMove,
    beforeMove:countsByClass(stockOnly.filter(a=>a.ms<stock.firstMove!.ms)),
    atOrAfterMove:countsByClass(stockOnly.filter(a=>a.ms>=stock.firstMove!.ms)),
  };
  return {status:"inconclusive",survivor:ref.survivor,mods:stock.mods,openingLevelUpdates,
    persistentLevelOpenings:persistentLevelOpenings(stock,rust),
    firstGameClock:{stock:stock.firstGameClock,rust:rust.firstGameClock},
    scope:"Spawn-time fields only. The original includes later spawns after other inputs. Rust advances packet time only. Save time, settings, build, assets and input timing are unverified. Raw structure IDs are local. See structureSites for resolved links.",
    stock:{...coverage(stock),skippedInputs:stock.skippedInputs+(openingLevelUpdates===undefined?stock.openingLevels.length:0)},
    rust:{...coverage(rust),frames:Number(frames),nearby:nearby.length,
      notObserved:nearby.filter(guid => !sent.has(guid))},
    reopens:{stock:a.reopens,rust:b.reopens},
    unkeyed:{stock:a.unkeyed,rust:b.unkeyed},ambiguous,stockOnly,rustOnly,byKind,byField,pairs,
    unmatchedActors:{stockWindow,rustByClass:countsByClass(rustOnly)},
    dinoObservations:dinoObservations(pairs),
    referenceTargets:referenceTargets(pairs,stock.actors,rust.actors),
    controllerReferences:controllerReferences(pairs,stock,rust),
    componentIdentity:componentIdentity(pairs),
    structureSites:compareStructureSites(structureRows(a.keyed),structureRows(b.keyed))};
}

export async function offlineWorld(args:string[], onReport?: (file:string) => void, prepared?:string) {
  const begin = performance.now();
  const {text,fixture} = restoreInputs(args,"world");
  const ref = worldReference(text);
  const inputs=[ack,...ref.stock.openingLevels.map(({ms,packageName,visible})=>[ms,Number(visible),packageName].join(" "))];
  const {dir,output,evidence} = await runOffline(text,inputs.join("\n"),begin,{...fixture,mods:ref.stock.mods}, prepared);
  const packages = output.split(/\r?\n/).filter(s => s.startsWith("package ")).map(s => s.slice(8)).sort();
  if (fixture.supplement && !packages.length) throw Error("Missing package verification");
  const result = compareWorld(ref,output);
  const totalMs = performance.now()-begin;
  if (result.openingLevelUpdates===undefined) throw Error("Missing opening streaming receipt");
  writeFileSync(join(dir,"report.json"),JSON.stringify({totalMs,packages,...evidence,...result},null,2)+"\n");
  onReport?.(join(dir,"report.json"));
  console.log(result.status,result.pairs.length,"unique pairs",result.byKind);
  console.log("Stock only",result.stockOnly.length,"Rust only",result.rustOnly.length,"ambiguous groups",result.ambiguous.length,
    "without identity",result.unkeyed.stock.length,result.unkeyed.rust.length,"undecoded",result.stock.undecoded.length,result.rust.undecoded.length);
  console.log("Structure links",result.structureSites.slots);
  console.log("Changed structure IDs",result.structureSites.idChanges,"Reference targets",result.referenceTargets);
  console.log("Creature controller references (wire shape only)",result.controllerReferences);
  console.log("Differently named subobject identity (independent audit)",result.componentIdentity);
  console.log("Unclaimed structure IDs in paired slots",result.structureSites.unclaimedIds);
  console.log("Paired creature observations",result.dinoObservations);
  console.log(result.scope);
  console.log("ms",evidence.timesMs,"total",totalMs,dir);
  return 2;
}
