// Input preservation and wire replies are distinct checks. A capture clock
// cannot reconstruct original server tick boundaries, terrain or packet loss.
import { statSync, closeSync, openSync, readFileSync, readSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { isDeepStrictEqual } from "node:util";
import { objectId, runOffline } from "./offline-effects.ts";
import { frameSchedule, stockFrames } from "./stock-frames.ts";
import { restoreInputs } from "./offline-inventory.ts";
import { worldReference } from "./offline-world.ts";

type Row = {
  t_ms: number; dir: string; kind: string; name?: string; class?: string; guid?: number;
  actor_guid?: number; detail?: string; error?: string; args?: Record<string, unknown>; timeline?:string;
};
type Sample = [stamp: number, ax: number, ay: number, az: number, flags: number, view: number | null,
  roll: number, base: number, mode: number, clientLocation: number[] | null];
type Rotation=[stamp:number,roll:number,view:number];
type Request = {line: number; ms: number; name: string; running?: boolean; samples: Sample[]; rotation?:Rotation};
type Reply = {timestamp: number; name: string};
type Receipt = {running?: boolean; samples: Sample[]; processed: number; rotation?:Rotation};
type Pass = {ms:number; pending:Reply|null; replicate:boolean; queuedBits:number; ready:boolean;
  velocity?:number[];location?:number[];penetrating?:boolean;mode?:number;
  enqueued:number; remaining:Reply|null; positionCheck?:{timestamp:number;errorSquared:number;overridden:boolean}|null};

function float(x: unknown) {
  if (typeof x !== "number" || !Number.isFinite(Math.fround(x))) throw Error("Invalid movement float");
  return Math.fround(x) || 0;
}
function uint(x: unknown, max = 255) {
  if (typeof x !== "number" || !Number.isInteger(x) || x < 0 || x > max) throw Error("Invalid movement integer");
  return x;
}
function vector(v: unknown): [number, number, number] {
  if (!Array.isArray(v) || v.length !== 3) throw Error("Invalid movement vector");
  return [float(v[0]), float(v[1]), float(v[2])];
}
function reply(row: Row): Reply | undefined {
  if (row.dir !== "S2C" || row.kind !== "rpc" || !row.name ||
      !/^Client(AckGoodMove|.*Adjust.*Position)/.test(row.name)) return;
  return {timestamp: float(row.args?.TimeStamp), name: row.name};
}

// UE ACKs describe transport receipt, independent of the gameplay replies
// being tested. Never infer a replication boundary from a reply or from two
// datagrams having the same capture timestamp.
class MovementPackets {
  current?: {dir:string; ms:number; id:number};
  inputs: (number | undefined)[] = [];
  receipts = new Map<number,number[]>();
  last = new Map<string,number>();
  gaps = 0;

  observe(e:Row) {
    if (e.kind !== "packet") return;
    const id = uint(e.args?.id, 0x7fffffff);
    const acks = e.args?.acks;
    if (!["C2S","S2C"].includes(e.dir) || !Array.isArray(acks)) throw Error("Invalid packet boundary");
    const prev = this.last.get(e.dir);
    if (prev !== undefined) {
      if (id <= prev) throw Error("Repeated packet sequence");
      this.gaps += id - prev - 1;
    }
    this.last.set(e.dir,id);
    this.current = {dir:e.dir,ms:e.t_ms,id};
    if (e.dir === "S2C") for (const value of acks) {
      const input = uint(value, 0x7fffffff);
      const seen = this.receipts.get(input) ?? [];
      seen.push(id);
      this.receipts.set(input,seen);
    }
  }

  input(e:Row) {
    const p = this.current;
    this.inputs.push(p && p.dir === e.dir && p.ms === e.t_ms ? p.id : undefined);
  }

  schedule(requests:Request[], rows:string[]) {
    if (!this.last.size) return;
    const evidence = this.inputs.map((id,i) => {
      if (id === undefined) throw Error("Missing packet boundary at line " + requests[i].line);
      // Send one ACK per movement-bearing client packet, independently of
      // whether the stock server ever confirmed receiving that packet.
      if (id !== this.inputs[i-1]) rows[i+1] += " ack " + id;
      const receipts = this.receipts.get(id) ?? [];
      const receipt = receipts.at(0);
      // Preserve inputs without a receipt, including a truncated final move.
      // A repeated transport ACK must not join otherwise independent groups.
      const next = this.inputs[i+1];
      const defer = next !== undefined && receipt !== undefined && receipt === this.receipts.get(next)?.[0];
      return {line:requests[i].line, id, receipt, receipts, defer};
    });
    const grouped = [...rows];
    let end = 0;
    for (let i = evidence.length-1; i >= 0; i--) {
      if (evidence[i].defer) grouped[i+1] += " defer " + end; // row zero sets the spawn
      else end = requests[i].ms;
    }
    return {rows:grouped.join("\n"), evidence, gaps:this.gaps};
  }
}

export function movementInputs(text: string) {
  const requests: Request[] = [], replies: Reply[] = [], rows: string[] = [];
  const spawns = new Map<number, Row>();
  const transport = new MovementPackets();
  let frames:ReturnType<typeof stockFrames>|undefined;
  const replyPackets: (number|undefined)[] = [];
  const unresolved = new Set<number>();
  const sent = new Set<number>();
  let pawn = 0, first = 0, last = -1, other = 0;
  for (const [i, line] of text.split("\n").entries()) {
    if (!line.trim()) continue;
    const e: Row = JSON.parse(line);
    if (e.kind==="stockFrames") {
      if (frames || !e.timeline) throw Error("Missing or duplicate stock timeline");
      frames=stockFrames(e.timeline);
      continue;
    }
    transport.observe(e);
    if (e.error || e.kind === "raw_undecoded") {
      const actor = e.actor_guid ?? e.guid;
      if (actor) unresolved.add(actor);
      if (e.class === "CharacterMovementComponent" || e.name?.startsWith("ServerMove"))
        throw Error("Undecoded movement at line " + (i + 1));
      continue;
    }
    if (e.dir === "S2C" && e.kind === "spawn" && e.guid && e.class?.startsWith("PlayerPawn"))
      spawns.set(e.guid, e);
    if (e.kind !== "rpc") continue;
    if (e.dir === "C2S" && e.name === "ServerAcknowledgePossession") {
      const id = objectId(e.args?.P);
      if (!id || pawn && pawn !== id) throw Error("Movement requires one possessed survivor");
      pawn = id;
    }
    const response = reply(e);
    if (response) {
      if (!pawn || e.actor_guid !== pawn) throw Error("Movement reply for another pawn");
      if (!sent.has(response.timestamp)) throw Error("Reply without a recorded movement input at line " + (i+1));
      replies.push(response);
      const p = transport.current;
      replyPackets.push(p?.dir === e.dir && p.ms === e.t_ms ? p.id : undefined);
    }
    if (e.dir !== "C2S") continue;
    if (!e.name) throw Error("Unnamed client request");
    const sprint = e.name === "ServerSetRunning";
    if (!sprint && !e.name?.startsWith("ServerMove")) { other++; continue; }
    const dual = e.name === "ServerMoveDual";
    if (!sprint && !dual && e.name !== "ServerMove" && e.name !== "ServerMoveOld" && e.name !== "ServerMoveOnlyRotation")
      throw Error("Unsupported movement input " + e.name);
    if (!pawn || e.actor_guid !== pawn || (!sprint && e.class !== "CharacterMovementComponent"))
      throw Error("Unresolved movement owner at line " + (i + 1));
    if (!requests.length) {
      const initial = spawns.get(pawn);
      const spawn = /loc=(\[[^\]]+\]) vel=(\[[^\]]+\])/.exec(initial?.detail ?? "");
      if (!spawn) throw Error("Missing starting pawn position or velocity");
      first = e.t_ms;
      const elapsed = first - (initial?.t_ms ?? first);
      if (!Number.isSafeInteger(elapsed) || elapsed < 0) throw Error("Invalid spawn clock");
      rows.push(["spawn", ...vector(JSON.parse(spawn[1])), ...vector(JSON.parse(spawn[2])), elapsed].join(" "));
    }
    transport.input(e);
    const ms = e.t_ms - first + 1;
    if (!Number.isSafeInteger(e.t_ms) || ms < (requests.at(-1)?.ms ?? 1)) throw Error("Invalid movement clock");
    const a = e.args;
    if (sprint) {
      if (typeof a?.bNewRunning !== "boolean") throw Error("Invalid sprint state");
      requests.push({line:i+1, ms, name:"ServerSetRunning", samples:[], running:a.bNewRunning});
      rows.push([ms, e.name, a.bNewRunning].join(" "));
      continue;
    }
    if (e.name==="ServerMoveOnlyRotation") {
      if (!a || Object.keys(a).length!==3) throw Error("Unexpected fields on rotation-only move");
      const rotation:Rotation=[float(a?.TimeStamp),uint(a?.ClientRoll),uint(a?.View,0xffffffff)];
      if (rotation[0]<=last) throw Error("Repeated or reset move timestamp requires a separate segment");
      last=rotation[0];
      sent.add(last);
      requests.push({line:i+1,ms,name:e.name,samples:[],rotation});
      rows.push([ms,e.name,...rotation].join(" "));
      continue;
    }
    if (e.name === "ServerMoveOld") {
      const old = [float(a?.OldTimeStamp), ...vector(a?.OldAccel), uint(a?.OldMoveFlags)] as const;
      sent.add(old[0]);
      requests.push({line:i+1, ms, name:e.name, samples:[[...old, null, 0, 0, 0, null]]});
      rows.push([ms, e.name, ...old].join(" "));
      continue;
    }
    if (!a || a.ClientBaseBoneName !== "#0") throw Error("Missing movement arguments or unsupported base bone");
    const roll = uint(a.ClientRoll), base = objectId(a.ClientMovementBase), mode = uint(a.ClientMovementMode);
    const samples: Sample[] = [];
    const fields: (number|string)[] = [ms, e.name];
    // ServerMoveDual_Implementation sends two samples through ServerMove.
    // The pending sample has no client position. Both share the current base, roll and mode.
    if (dual) {
      const old = [float(a.TimeStamp0), ...vector(a.InAccel0), uint(a.PendingFlags), uint(a.View0, 0xffffffff)] as const;
      fields.push(...old);
      samples.push([...old, roll, base, mode, null]);
    }
    const t = float(a.TimeStamp), accel = vector(a.InAccel), loc = vector(a.ClientLoc);
    const flags = uint(dual ? a.NewFlags : a.CompressedMoveFlags), view = uint(a.View, 0xffffffff);
    fields.push(t, ...accel, ...loc, flags, roll, view, base, mode);
    samples.push([t, ...accel, flags, view, roll, base, mode, loc]);
    for (const [stamp] of samples) {
      if (stamp <= last) throw Error("Repeated or reset move timestamp requires a separate segment");
      last = stamp;
      sent.add(stamp);
    }
    requests.push({line:i+1, ms, name:e.name, samples});
    rows.push(fields.join(" "));
  }
  if (!requests.length || !replies.length || unresolved.has(pawn)) throw Error("Incomplete movement evidence");
  const samples = requests.flatMap(r=>r.samples);
  const coverage = {
    distinctReportedLocations:new Set(samples.flatMap(s=>s[9] ? [s[9].join(",")] : [])).size,
    acceleratedSamples:samples.filter(s=>s[1] || s[2] || s[3]).length,
    sprintCommands:requests.filter(r=>r.running !== undefined).length,
  };
  const packets = transport.schedule(requests,rows);
  if (frames && (!packets || packets.gaps)) throw Error("Incomplete packet sequence for measured movement");
  const schedule=frames && packets ? frameSchedule(frames,packets.evidence,requests,first,rows):undefined;
  return {requests, replies, replyPackets, other, coverage, rows:schedule?.rows ?? rows.join("\n"), packets,schedule};
}

export function verifyMovementSchedule(ref:ReturnType<typeof movementInputs>,passes:Pass[]) {
  if (passes.length!==ref.requests.length || passes.some((p,i)=>{
    const step=ref.schedule?.passes[i];
    return p.replicate!==(step ? !step.defer : true) || p.ms!==(step?.ms ?? ref.requests[i].ms) ||
      (step?.queuedBytes!==undefined && p.replicate && p.queuedBits!==step.queuedBytes*8);
  })) throw Error("Missing or shifted movement passes");
}

export function movementOutput(output: string, requests: Request[]) {
  const receipts: Receipt[] = [], replies: Reply[] = [];
  const passes: Pass[] = [];
  let bodies: number | undefined, running: boolean | undefined;
  let rotation:Rotation|undefined, survivor:Record<string,number|boolean>|undefined;
  let playerId:string|undefined;
  const packages:string[]=[];
  let pawn = 0, initial = false, processed: number | undefined, samples: Sample[] = [];
  for (const line of output.trim().split(/\r?\n/)) {
    if (!pawn && line.startsWith("package ")) packages.push(line);
    else if (!pawn && !playerId && /^survivor [1-9]\d*$/.test(line)) playerId=line.slice(9);
    else if (!pawn && line.startsWith("pawn ")) {
      pawn = objectId("guid:" + line.slice(5));
    } else if (!pawn || receipts.length === requests.length) throw Error("Unexpected movement output");
    else if (initial && bodies === undefined && !receipts.length && /^geometry [1-9]\d*$/.test(line)) {
      bodies = uint(Number(line.slice(9)), 0xffffffff);
    } else if (initial && !receipts.length && !survivor && line.startsWith("survivor-state ")) {
      survivor=JSON.parse(line.slice(15));
    } else if (initial && !rotation && processed===undefined && line.startsWith("rotation ")) {
      const v=JSON.parse(line.slice(9));
      if (!Array.isArray(v)||v.length!==3) throw Error("Invalid rotation receipt");
      rotation=[float(v[0]),uint(v[1]),uint(v[2],0xffffffff)];
    } else if (line.startsWith("event ")) {
      const e: Row = JSON.parse(line.slice(6));
      if (e.error || e.kind === "raw_undecoded") throw Error("Undecoded movement output");
      const r = reply(e);
      if (r) {
        if (e.actor_guid !== pawn || !initial) throw Error("Unexpected movement reply owner");
        replies.push(r);
      }
    } else if (initial && processed === undefined && line.startsWith("sample ")) {
      const v = JSON.parse(line.slice(7));
      if (!Array.isArray(v) || v.length !== 10) throw Error("Invalid sample receipt");
      samples.push([float(v[0]), float(v[1]), float(v[2]), float(v[3]), uint(v[4]), v[5] === null ? null : uint(v[5], 0xffffffff),
        uint(v[6]), uint(v[7], 0xffffffff), uint(v[8]), v[9] === null ? null : vector(v[9])]);
    } else if (initial && processed === undefined && line.startsWith("pass ")) {
      const p: Pass = JSON.parse(line.slice(5));
      if (passes.length !== receipts.length || !Number.isSafeInteger(p.ms) || p.ms < requests[receipts.length].ms ||
          typeof p.replicate !== "boolean" || typeof p.ready !== "boolean" || !Number.isSafeInteger(p.queuedBits) ||
          !Number.isSafeInteger(p.enqueued) || p.enqueued < 0) throw Error("Invalid movement pass");
      for (const v of [p.pending,p.remaining]) if (v !== null) {
        if (!/^Client(AckGoodMove|.*Adjust.*Position)$/.test(v.name)) throw Error("Invalid pending reply");
        v.timestamp = float(v.timestamp);
      }
      if (p.positionCheck != null) {
        const check=p.positionCheck;
        check.timestamp=float(check.timestamp);
        check.errorSquared=float(check.errorSquared);
        if (check.errorSquared<0 || typeof check.overridden!=="boolean" ||
            !samples.some(s=>s[0]===check.timestamp && s[9]!==null)) throw Error("Invalid movement position check");
      }
      passes.push(p);
    } else if (initial && running === undefined && /^running (true|false)$/.test(line)) {
      running = line === "running true";
    } else if (initial && processed === undefined && /^processed \d+$/.test(line)) {
      processed = uint(Number(line.slice(10)));
    } else if (!initial && line === "end 0") initial = true;
    else if (initial && processed !== undefined && line === "end " + requests[receipts.length].ms) {
      receipts.push({samples, processed, running,rotation});
      rotation=undefined;
      running = undefined;
      samples = [];
      processed = undefined;
    } else throw Error("Unexpected movement receipt " + line.slice(0, 50));
  }
  if (receipts.length !== requests.length) throw Error("Incomplete movement replay");
  // Old saved replays predate pass diagnostics. Never accept a partial trace.
  if (passes.length && passes.length !== requests.length) throw Error("Incomplete movement pass trace");
  return {receipts, replies, bodies, passes,survivor,playerId,packages};
}

export function compareMovement(ref: ReturnType<typeof movementInputs>, rust: ReturnType<typeof movementOutput>) {
  if (!ref.requests.length || ref.requests.length !== rust.receipts.length) throw Error("Incomplete comparison");
  const inputDifferences = ref.requests.flatMap(({line, samples, running,rotation}, i) => {
    const actual = rust.receipts[i];
    return actual.running === running && actual.processed === samples.length && isDeepStrictEqual(samples, actual.samples) &&
      isDeepStrictEqual(rotation,actual.rotation) ? [] : [{line, expected:samples, running,rotation, actual}];
  });
  // Replies may arrive many requests later. Align by the client's own timestamp,
  // preserving repeated responses and checking order independently.
  const group = (replies: Reply[]) => {
    const map = new Map<number,string[]>();
    for (const r of replies) {
      const names = map.get(r.timestamp) ?? [];
      names.push(r.name);
      map.set(r.timestamp, names);
    }
    return map;
  };
  const expected = group(ref.replies), actual = group(rust.replies);
  const source = new Map<number, {line: number; mode: number}>();
  for (const {samples, line,rotation} of ref.requests) {
    if (rotation) source.set(rotation[0],{line,mode:-1});
    for (const sample of samples) if (sample[9]) source.set(sample[0], {line, mode:sample[8]});
  }
  const replyDifferences = [...new Set([...expected.keys(), ...actual.keys()])].flatMap(timestamp => {
    const a = expected.get(timestamp) ?? [], b = actual.get(timestamp) ?? [];
    return isDeepStrictEqual(a,b) ? [] : [{timestamp, ...source.get(timestamp), expected:a, actual:b}];
  });
  const byMode: Record<string, {missing: number; extra: number; changed: number}> = {};
  for (const d of replyDifferences) {
    const counts = byMode[d.mode===-1 ? "rotation" : d.mode ?? "unattributed"] ??= {missing:0, extra:0, changed:0};
    if (!d.expected.length) counts.extra++;
    else if (!d.actual.length) counts.missing++;
    else counts.changed++;
  }
  const repliesMatch = isDeepStrictEqual(ref.replies, rust.replies);
  const timestampsMatch=isDeepStrictEqual(ref.replies.map(r=>r.timestamp),rust.replies.map(r=>r.timestamp));
  return {inputDifferences, replyDifferences, repliesMatch, timestampsMatch, byMode};
}

// Join the evidence only after comparing ordered output. A packet boundary
// locates a receipt, but tells us neither the stock pass nor its byte credit.
export function movementEvidence(ref: ReturnType<typeof movementInputs>, rust: ReturnType<typeof movementOutput>,
    diff: ReturnType<typeof compareMovement>) {
  const byStamp = new Map<number,number>();
  for (const [i, request] of ref.requests.entries()) {
    if (request.rotation) byStamp.set(request.rotation[0],i);
    for (const sample of request.samples) if (sample[9]) byStamp.set(sample[0],i);
  }
  const packets = ref.packets?.evidence;
  const firstReceiptReplies = ref.replies.filter(({timestamp},i) => {
    const index = byStamp.get(timestamp);
    return index !== undefined && ref.replyPackets[i] !== undefined && packets?.[index].receipt === ref.replyPackets[i];
  }).length;
  const extras = diff.replyDifferences.flatMap(d => {
    if (d.expected.length) return [];
    const index = byStamp.get(d.timestamp);
    const packet = index === undefined ? undefined : packets?.[index];
    const category = !packet ? "unknown" : packet.receipt === undefined ? "unconfirmed"
      : packet.defer ? "sharedWithNext" : "lastInReceipt";
    return [{timestamp:d.timestamp, category, packet, pass:index === undefined ? undefined : rust.passes[index]}];
  });
  const counts:Record<string,number> = {};
  for (const {category} of extras) counts[category] = (counts[category] ?? 0) + 1;
  // A correction overridden by the static-map fallback may also occur on
  // moves stock accepted. Preserve both populations and reject ambiguous ties.
  const checks = new Map<number,boolean|null>();
  for (const {positionCheck:c} of rust.passes) if (c)
    checks.set(c.timestamp, checks.has(c.timestamp) ? null : c.overridden);
  const positionChecks:Record<string,{checked:number;overridden:number;unknown:number}>={};
  for (const {name,timestamp} of ref.replies) {
    const group=positionChecks[name]??={checked:0,overridden:0,unknown:0};
    const overridden=checks.get(timestamp);
    if (overridden==null) group.unknown++;
    else {
      group.checked++;
      if (overridden) group.overridden++;
    }
  }
  const checked=rust.passes.filter(p=>p.positionCheck && p.velocity && p.penetrating!==undefined);
  const motion=checked.length ? {
    checked:checked.length,
    penetrating:checked.filter(p=>p.penetrating).length,
    fallback:checked.filter(p=>p.positionCheck!.overridden).length,
    movingWithoutFallback:checked.filter(p=>!p.positionCheck!.overridden && p.velocity!.some(Boolean)).length,
  }:undefined;
  return {firstReceiptReplies, counts, extras, positionChecks,motion};
}

function cacheDigest(path: string) {
  const hash = new Bun.CryptoHasher("sha256");
  const buffer = Buffer.allocUnsafe(1024 * 1024);
  const fd = openSync(path, "r");
  try {
    for (;;) {
      const n = readSync(fd, buffer, 0, buffer.length, null);
      if (!n) return hash.digest("hex");
      hash.update(buffer.subarray(0, n));
    }
  } finally { closeSync(fd); }
}

export async function offlineMovement(file: string, cache?: string, onReport?: (file:string) => void, prepared?:string, inputs?:string[]) {
  const start = performance.now();
  const text = readFileSync(resolve(import.meta.dir, "..", file), "utf8");
  const ref = movementInputs(text);
  const physics = cache ? resolve(import.meta.dir, "..", cache) : undefined;
  const geometry = !physics ? {floor:"spawn"} : statSync(physics).isDirectory()
    ? {map:"TheIsland", source:"local content directory"} : {cache:cacheDigest(physics)};
  const restored=inputs && physics ? restoreInputs(inputs,"world"):undefined;
  if (restored && restored.text!==text) throw Error("Movement recording changed during preparation");
  const owner=restored && worldReference(text);
  const source=restored && owner ? {...restored.fixture,mods:owner.stock.mods,movementPhysics:physics} : physics;
  const {dir, binary, output, evidence} = await runOffline(text, ref.rows, start, source, prepared);
  const rust = movementOutput(output, ref.requests);
  if (restored && (!rust.playerId || rust.playerId!==owner?.survivor || !rust.survivor || restored.fixture.supplement && !rust.packages.length))
    throw Error("Missing movement survivor or package evidence");
  verifyMovementSchedule(ref,rust.passes);
  if (!!physics !== !!rust.bodies) throw Error("Missing or unexpected map geometry receipt");
  const diff = compareMovement(ref, rust);
  const transport = movementEvidence(ref,rust,diff);
  let grouped;
  // When actual frame boundaries are available, no second boot is needed
  // to approximate them from transport receipts.
  if (ref.packets && !ref.schedule) {
    const {rows, evidence:packets, gaps} = ref.packets;
    const replay = await runOffline(text, rows, performance.now(), source, binary);
    const result = movementOutput(replay.output, ref.requests);
    if (result.passes.length !== packets.length || result.passes.some((p,i)=>p.replicate === packets[i].defer ||
        p.ms !== (p.replicate ? ref.requests[i].ms : result.passes[i+1]?.ms))) throw Error("Shifted diagnostic movement passes");
    if (replay.evidence.adapter !== evidence.adapter || result.bodies !== rust.bodies || result.playerId!==rust.playerId ||
        !isDeepStrictEqual(result.survivor,rust.survivor) ||
        !isDeepStrictEqual(result.receipts, rust.receipts)) throw Error("Movement grouping changed replay inputs");
    const comparison = compareMovement(ref, result);
    const deferred = packets.filter(p=>p.defer).length;
    const unconfirmed = packets.filter(p=>p.receipt === undefined).length;
    console.log("First packet receipt grouping:", deferred, "deferred,", unconfirmed, "unconfirmed,",
      gaps, "packet sequence gaps,", comparison.replyDifferences.length, "timestamps differ.");
    grouped = {scope:"Diagnostic only. Shared first packet receipt is not proof of a shared server tick.",
      packets, gaps, deferred, unconfirmed, dir:replay.dir, timesMs:replay.evidence.timesMs,
      passes:result.passes, replies:result.replies, ...comparison};
    console.log(transport.firstReceiptReplies, "stock replies in first receipt packet. Extra timestamps", transport.counts);
  }
  const timeline=ref.schedule && {batches:ref.schedule.batches,unmeasured:ref.schedule.unmeasured,
    blocked:rust.passes.filter(p=>p.replicate && !p.ready && p.pending).length,
    first:ref.schedule.first,last:ref.schedule.last,passes:ref.schedule.passes};
  if (timeline) console.log(timeline.batches,"measured movement batches,",timeline.unmeasured,"unmeasured tail inputs.");
  const different = diff.inputDifferences.length > 0 || !diff.repliesMatch;
  const report = {
    totalMs: performance.now()-start,
    ...evidence, geometry, timeline, status:timeline?.unmeasured ? "incomplete" : different ? "different" : "observed-match",
    scope:"Ordered movement replies and inputs. "+(timeline?"Measured GameMode frame batches and queued bytes, individual unmeasured tail inputs. ":"One pass per request on the capture clock. ")+
      "Exact dispatch timing, buffered traffic, autonomous bandwidth prediction, positions and correction payloads unverified.",
    requests:ref.requests, coverage:ref.coverage, skippedInputs:ref.other, expectedReplies:ref.replies,
    replyPackets:ref.replyPackets, transport, rust, ...diff, grouped,
  };
  writeFileSync(join(dir,"report.json"), JSON.stringify(report)+"\n");
  onReport?.(join(dir,"report.json"));
  console.log(ref.requests.length, "movement requests,", ref.requests.reduce((n,r)=>n+r.samples.length,0),
    "samples,", rust.receipts.reduce((n,r)=>n+r.processed,0), "processed,", diff.inputDifferences.length, "requests differ.");
  console.log(ref.replies.length, "original replies,", rust.replies.length, "Rust replies,", diff.replyDifferences.length,
    "reply timestamps with missing, extra or changed responses. Ordered match:", diff.repliesMatch);
  console.log("Reply differences by recorded movement mode", diff.byMode);
  console.log("Ordered timestamps match",diff.timestampsMatch,"Physical movement checks",transport.motion);
  console.log("Rust collision overrides by original reply",transport.positionChecks);
  console.log(ref.other, "other requests skipped. Processed counts include stale inputs.");
  console.log("Recorded movement coverage",ref.coverage);
  console.log(rust.bodies ? rust.bodies + " collision bodies." : "Flat floor at spawn height.", report.scope, report.timesMs, dir);
  return timeline?.unmeasured ? 2 : different ? 1 : 0;
}
