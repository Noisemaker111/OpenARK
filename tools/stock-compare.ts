// Recorded stock vs Rust. Raw captures are decoded by the same build before comparison.
// A packet replay can fail at a session challenge. Never infer playability from sent input.
import { replayClock } from "./replay-clock.ts";
import { replayObservations } from "./replay-observations.ts";
import { ReplicationCoverage, pairedCoverage, exportedLevelPath } from "./replication-coverage.ts";
import { compareStructureSites } from "./structure-evidence.ts";
import { statSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { basename, dirname, join, resolve } from "node:path";
import { saveFingerprint, detectContentDir, readState, scratchDir, type LoopState } from "./rust-loop.ts";
import { verifiedClonePort } from "./accept/identity.ts";

import { offlineSuite, offlineUsage as suiteUsage } from "./offline-suite.ts";
import { survivorLoop, survivorUsage } from "./survivor-loop.ts";
import { moves, movesUsage } from "./movement-scan.ts";
import { recheckAction, recheckSuite } from "./offline-recheck.ts";
import { offlineInventory } from "./offline-inventory.ts";
import { offlineWorld } from "./offline-world.ts";
import { offlineMovement } from "./offline-movement.ts";
import { offlineEffects } from "./offline-effects.ts";
const root = resolve(import.meta.dir, "..");
const usage = movesUsage + "\nopenark stock-compare fixture <capture> <starting-save> <config-bundle> <server-build> <scenario> <new-manifest>\nopenark stock-compare --stock <trace.jsonl> (--repeat <second-stock.jsonl> [--fixture-a <manifest> --fixture-b <manifest>] | --rust <trace.jsonl> | --replay 127.0.0.1:<clone-query-port> | --clone <backup.ark> [--fixture-a <manifest>] [--map TheIsland]) [--out <directory>] [--rig3]\nopenark stock-compare review <run-dir> [--against <baseline-dir>] [--focus <text>] [--json]";
type Event = { t_ms: number; dir: string; kind: string; name?: string; class?: string; target?: string; guid?: number; actor_guid?: number; actor?: string; args?: unknown; props?: Record<string, unknown>; detail?: string; hex?: string };
type Difference = { kind: string; dir: string; name: string; identity: string; stock?: string | null; rust?: string | null };
type Trace = ReturnType<typeof inspectTrace>;

export function inspectTrace(text: string) {
  const replication = new ReplicationCoverage();
  const inputs: string[] = [];
  const packets = new Bun.CryptoHasher("sha256");
  const startup: {firstRequest?: string; firstReply?: string; requestsBeforeReply:number; repliesBeforeRequest:number} = {
    requestsBeforeReply:0, repliesBeforeRequest:0,
  };
  const requests: number[] = [];
  const routing: {actor?:number; target?:number; args:number}[] = [];
  const responses: string[] = [];
  const changes = new Map<string, { value: string; ms: number }[]>();
  const ids = new Map<number, string>();
  let equipped: number | undefined;
  let controlled: number | undefined;
  const locations = new Map<number,string>();
  const structureSites = new Map<string, Set<number>>();
  const weapons = new Map<number,string>();
  function isEquipped(id:number, cls:string) {
    if (equipped !== undefined) return id === equipped;
    const location = controlled === undefined ? undefined : locations.get(controlled);
    if (!location || locations.get(id) !== location) return false;
    return [...weapons].filter(([g,c])=>c === cls && locations.get(g) === location).length === 1;
  }
  const components = new Map<number, {parent:number; name:string}>();
  const identify = (guid:number) => {
    const part = components.get(guid);
    if (part) return (ids.get(part.parent) ?? "guid:" + part.parent) + "/" + part.name;
    return ids.get(guid) ?? "guid:" + guid;
  };
  const seen = new Map<string, number>();
  let start: number | undefined;
  let datagrams = 0, sends = 0, spawns = 0, fields = 0, replies = 0, unknown = 0;
  let undecodedInputs = 0;
  let firstSpawnMs: number | undefined;
  const actions = new Map<string, number>();
  const errors = new Map<string,{count:number; firstLine:number}>();
  for (const [line, raw] of text.split("\n").entries()) {
    if (!raw.trim()) continue;
    const e: Event = JSON.parse(raw);
    if (!e || !Number.isSafeInteger(e.t_ms) || !["C2S", "S2C"].includes(e.dir) || !e.kind)
      throw Error("Invalid trace event at line " + (line + 1));
    if (e.dir === "S2C") replication.observe(e);
    start ??= e.t_ms;
    const ms = e.t_ms - start;
    if (e.kind === "datagram") {
      if (!e.hex || !/^(?:[0-9a-f]{2})+$/i.test(e.hex)) throw Error("Invalid packet at line " + (line + 1));
      packets.update(e.dir+":"+e.hex.toLowerCase()+"\n");
      datagrams++;
      if (e.dir === "C2S") sends++;
    }
    if (e.kind === "raw_undecoded") {
      unknown++;
      const key = e.dir+" "+((e as Event & {error?:string}).error ?? e.target ?? "unclassified");
      const group = errors.get(key) ?? {count:0, firstLine:line+1};
      group.count++;
      errors.set(key,group);
      if (e.dir === "C2S") undecodedInputs++;
    }
    if (e.kind === "rpc" && e.dir === "C2S" && e.name) {
      startup.firstRequest ??= e.name;
      if (!startup.firstReply) startup.requestsBeforeReply++;
      requests.push(line);
      routing.push({actor:e.actor_guid,target:e.guid,args:Object.keys(e.args ?? {}).length});
      // Resolve object arguments at the time of the request. Static exports
      // and inline references encode the same outer chain in different forms.
      const inline = e.detail?.match(/^inline:([^;]+)/)?.[1]?.split(",") ?? [];
      const exported = new Map([...e.detail?.matchAll(/ref:(\d+)=([a-f0-9]+)/gi) ?? []].map(m => [Number(m[1]),m[2]!]));
      inputs.push(JSON.stringify([e.guid === undefined ? e.target : e.guid === 1 && e.actor_guid !== undefined ? identify(e.actor_guid) + "/" + e.target?.split("/").at(-1) : e.class?.startsWith("Weap") && isEquipped(e.guid,e.class) ? e.class + "#equipped" : identify(e.guid), e.name, e.args], (_,value) => {
        if (typeof value !== "string" || !/^guid:\d+$/.test(value)) return value;
        const guid = Number(value.slice(5));
        const path = guid === 1 ? inline.shift() : exported.get(guid);
        if (!path || ids.has(guid)) return identify(guid);
        const bytes = Buffer.from(path, "hex");
        for (let i = 0; i + 4 <= bytes.length; i += 4) {
          const outer = bytes.readUInt32LE(i);
          if (outer !== 1) return ["path",i,identify(outer),path.slice(2*i+8)];
        }
        return value;
      }));
      actions.set(e.name, (actions.get(e.name) ?? 0) + 1);
    }
    if (e.dir !== "S2C") continue;
    const levelPath = exportedLevelPath(e.detail);
    if (e.kind === "spawn") {
      spawns++;
      firstSpawnMs ??= ms;
      if (e.guid !== undefined && levelPath) {
        locations.delete(e.guid);
        components.delete(e.guid);
        ids.set(e.guid,levelPath);
      } else if (e.guid !== undefined && e.class) {
        locations.delete(e.guid);
        components.delete(e.guid);
        const loc = e.detail?.match(/^loc=\[[^\]]+\]/)?.[0];
        if (loc) locations.set(e.guid,loc);
        if (e.class.startsWith("Weap")) weapons.set(e.guid,e.class);
        const i = seen.get(e.class) ?? 0;
        ids.set(e.guid, e.class + "#" + i);
        seen.set(e.class, i + 1);
      }
    }
    if (e.kind === "subobject" && e.guid !== undefined) {
      if (e.name === "deleted") { ids.delete(e.guid); components.delete(e.guid); }
      else {
        if (e.actor_guid !== undefined && e.name) {
          const name = e.class?.startsWith("DinoTamedInventoryComponent_") && e.name.startsWith(e.class + "_") && /^\d+$/.test(e.name.slice(e.class.length + 1)) ? e.class : e.name;
          components.set(e.guid,{parent:e.actor_guid,name});
        }
        const parent = ids.get(e.actor_guid ?? -1) ?? e.actor ?? "UnknownActor";
        ids.set(e.guid, levelPath ?? parent + "/" + (e.name ?? e.target?.split("/").at(-1) ?? e.class));
      }
    }
    if (e.kind === "rpc" && e.name) {
      startup.firstReply ??= e.name;
      if (!startup.firstRequest) startup.repliesBeforeRequest++;
      replies++;
      responses.push(JSON.stringify([ids.get(e.guid ?? -1) ?? e.target, e.name, e.args]));
    }
    if (e.kind !== "props" || !e.props) continue;
    if (e.guid !== undefined && e.props.DinoID1 && e.props.DinoID2)
      ids.set(e.guid, e.class + "#" + e.props.DinoID1 + "/" + e.props.DinoID2);
    if (e.guid !== undefined && e.props.StructureID) {
      ids.set(e.guid, e.class + "#" + e.props.StructureID);
      const location = locations.get(e.guid);
      if (location && e.class) {
        const key = e.class+" "+location;
        const atSite = structureSites.get(key) ?? new Set<number>();
        atSite.add(e.guid);
        structureSites.set(key,atSite);
      }
    }
    if (e.guid !== undefined && e.class?.startsWith("PlayerPawn") && e.props.Controller && e.props.Controller !== "guid:0")
      { controlled = e.guid; ids.set(e.guid, e.class + "#controlled"); }
    if (e.guid !== undefined && ids.get(e.guid)?.endsWith("#controlled") && typeof e.props.CurrentWeapon === "string")
      equipped = Number(e.props.CurrentWeapon.replace(/^guid:/,""));
    for (const [name, value] of Object.entries(e.props)) {
      fields++;
      const key = [ids.get(e.guid ?? -1) ?? e.target ?? e.class, name].join(".");
      const seq = changes.get(key) ?? [];
      const v = JSON.stringify(value);
      if (seq.at(-1)?.value !== v) seq.push({ value: v, ms });
      changes.set(key, seq);
    }
  }
  return { replication, inputs, requests, routing, responses, changes, coverage: { startup, packetDigest:datagrams ? packets.digest("hex") : undefined, datagrams, sends, spawns, firstSpawnMs, fields, replies, unknown, undecodedInputs,
    ambiguousSites: [...structureSites].filter(([,guids])=>guids.size>1).map(([site,guids])=>({site,actors:guids.size})),
    decoderErrors: [...errors].map(([reason, stats]) => ({reason,...stats})).sort((a,b)=>b.count-a.count),
    decodedRequests: inputs.length, actions: Object.fromEntries(actions) } };
}

// Stop before the first different player request. A later state change could be
// caused by that input, so keep it out of the common-input comparison.
export function prefix(text: string, trace: Trace, count: number) {
  return text.split("\n").slice(0, trace.requests[count]).join("\n");
}

// Keep raw ID differences visible. Compare the referenced sites separately,
// requiring unique IDs in each recording and the same source site and slot.
function structureLinkEvidence(differences: Difference[]) {
  const sites = new Set<string>(), stock = new Map<string,string>(), rust = new Map<string,string>();
  function add(map: Map<string,string>, id: string, site: string) {
    map.set(id,map.has(id) ? "" : site);
  }
  for (const d of differences) {
    if (d.dir !== "S2C" || d.name !== "StructureID" || !d.identity.includes("#site(")) continue;
    if (d.stock && /^[1-9]\d*$/.test(d.stock)) add(stock,d.stock,d.identity);
    if (d.rust && /^[1-9]\d*$/.test(d.rust)) add(rust,d.rust,d.identity);
    if (d.stock && d.rust) sites.add(d.identity);
  }
  const counts = {sameNeighbor:0,differentNeighbor:0,unresolved:0,missing:0,extra:0};
  for (const d of differences) {
    if (d.dir !== "S2C" || !/^LinkedStructuresID\[\d+\]$/.test(d.name)) continue;
    if (d.rust == null) { counts.missing++; continue; }
    if (d.stock == null) { counts.extra++; continue; }
    const a = stock.get(d.stock), b = rust.get(d.rust);
    if (!sites.has(d.identity) || !a || !b) counts.unresolved++;
    else if (a === b) counts.sameNeighbor++;
    else counts.differentNeighbor++;
  }
  return counts;
}

export function compareEvidence(stock: Trace, rust: Trace, differences: Difference[]) {
  const gaps: string[] = [];
  for (const [side, t] of [["stock", stock], ["rust", rust]] as const) {
    if (!t.coverage.spawns || !t.coverage.fields) gaps.push(side + ": no replicated world");
    if (!t.inputs.length) gaps.push(side + ": no decoded player requests");
    if (t.coverage.unknown) gaps.push(side + ": " + t.coverage.unknown + " undecoded events");
    if (t.coverage.ambiguousSites.length) gaps.push(side + ": " + t.coverage.ambiguousSites.length + " structure locations have multiple actors of the same class");
  }
  let index: number | undefined;
  for (let i = 0; i < Math.max(stock.inputs.length, rust.inputs.length); i++) {
    if (stock.inputs[i] !== rust.inputs[i]) { index = i; break; }
  }
  const actionAt = (t: Trace, i: number) => t.inputs[i] ? JSON.parse(t.inputs[i]!)[1] : null;
  const firstInputMismatch = index === undefined ? null : { index, stock: actionAt(stock, index), rust: actionAt(rust, index) };
  if (firstInputMismatch) gaps.push("player requests differ in order, target or arguments");
  const transitions = [];
  for (const field of new Set([...stock.changes.keys(), ...rust.changes.keys()])) {
    const a = stock.changes.get(field) ?? [], b = rust.changes.get(field) ?? [];
    let i = 0;
    while (i < a.length && a[i]?.value === b[i]?.value) i++;
    if (i < a.length || i < b.length) transitions.push({ field, index: i, stock: a[i] ?? null, rust: b[i] ?? null });
  }
  const groups = new Map<string, number>();
  for (const d of differences) {
    const key = [d.dir, d.kind, d.name].join(" ");
    groups.set(key, (groups.get(key) ?? 0) + 1);
  }
  let firstResponseMismatch = null;
  for (let i = 0; i < Math.max(stock.responses.length, rust.responses.length); i++) {
    if (stock.responses[i] !== rust.responses[i]) {
      const name = (t: Trace) => t.responses[i] ? JSON.parse(t.responses[i]!)[1] : null;
      firstResponseMismatch = { index: i, stock: name(stock), rust: name(rust) };
      break;
    }
  }
  const status = gaps.length ? "inconclusive" : differences.length || transitions.length || firstResponseMismatch ? "different" : "observed-match";
  return { replication: pairedCoverage(stock.replication, rust.replication), status, gaps, matchingPrefix: index ?? stock.inputs.length, firstInputMismatch, firstResponseMismatch, stock: stock.coverage, rust: rust.coverage,
    groups: Object.fromEntries([...groups].sort((a,b) => b[1] - a[1])), transitions, differences };
}

export function serverReceipt(text:string, sent:Trace) {
  const received:string[] = [];
  const decisions = new Map<string, number>();
  const previousMove = new Map<string, number>();
  let longestMoveGapMs = 0;
  let routed = 0;
  let firstRouteMismatch: number | undefined;
  const peers = new Set<string>();
  for (const line of text.split("\n")) {
    if (!line.trim()) continue;
    const e = JSON.parse(line);
    if (e.dir === "event" && e.kind === "move_decision" && typeof e.name === "string") {
      decisions.set(e.name, (decisions.get(e.name) ?? 0) + 1);
    }
    if (e.dir !== "in" || e.kind !== "rpc") continue;
    if (/::ServerMove(?:Dual)?$/.test(e.name) && Number.isFinite(e.sim_t)) {
      const last = previousMove.get(e.peer);
      if (last !== undefined) longestMoveGapMs = Math.max(longestMoveGapMs, Math.round((e.sim_t - last) * 1000));
      previousMove.set(e.peer, e.sim_t);
    }
    if (typeof e.peer !== "string" || !e.peer) throw Error("Server RPC missing peer");
    peers.add(e.peer);
    // Compare within the replay session. Stock GUIDs belong to a different connection.
    const route = sent.routing[received.length];
    const m = e.detail?.match(/(?:^| )actor=(\d+) target=(\d+) args=(\d+)(?: |$)/);
    if (route && m && route.actor === Number(m[1]) && route.target === Number(m[2]) && route.args === Number(m[3]))
      routed++;
    else firstRouteMismatch ??= received.length;
    received.push(e.name.split("::").at(-1));
  }
  const first = sent.inputs.findIndex((input,i) => JSON.parse(input)[1] !== received[i]);
  const matched = first < 0 ? sent.inputs.length : first;
  return { movement: { longestMoveGapMs, decisions: Object.fromEntries(decisions) }, received:received.length, sent:sent.inputs.length, matched, routed, firstRouteMismatch, peers:peers.size,
    complete: peers.size === 1 && routed === sent.inputs.length && matched === sent.inputs.length && matched === received.length };
}

// Name-based timing is diagnostic only. Actor histories stop counting aligned
// inputs at the first semantic mismatch, even when RPC names still agree.
export function alignmentEvidence(stock:string, rust:string, limit:number) {
  const events = (text:string) => text.split("\n").filter(line=>line.trim()).map(line=>JSON.parse(line));
  const a = events(stock), b = events(rust);
  // A dropped repeated RPC shifts every later occurrence. Only compare
  // the semantically verified prefix, never search ahead for the same name.
  function prefixEvents(events:any[]) {
    let count = 0;
    const end = events.findIndex(e=>e.dir==="C2S" && e.kind==="rpc" && (!e.name || ++count>limit));
    return end < 0 ? events : events.slice(0,end);
  }
  const clock = replayClock(prefixEvents(a),prefixEvents(b),true);
  const observations = replayObservations(a,b,{stableOnly:true,inputLimit:limit});
  // First observed network time is a sample, never a save timestamp.
  function firstSample(events:any[]) {
    let inputs = 0;
    for (const event of events) {
      if (event.dir === "C2S" && event.kind === "rpc") inputs++;
      if (event.dir !== "S2C" || event.kind !== "props" || event.class !== "ShooterGameState") continue;
      const props = event.props;
      if (!Number.isFinite(props?.NetworkTime)) continue;
      return {networkSeconds:Number(props.NetworkTime), dayTime:Number.isFinite(props.DayTime)?Number(props.DayTime):null, inputs};
    }
    return null;
  }
  const stockSample = firstSample(a), rustSample = firstSample(b);
  const worldClock = {stock:stockSample, rust:rustSample,
    rustMinusStockSeconds:stockSample && rustSample ? rustSample.networkSeconds-stockSample.networkSeconds : null};
  return {clock, observations, worldClock, semanticPrefix:limit};
}

type Report = ReturnType<typeof compareEvidence> & { reference?:Fixture; captureHashes?:[string,string]; alignment?:ReturnType<typeof alignmentEvidence>; clockShifts?:ReturnType<typeof parseClockShifts>; structureSites?: ReturnType<typeof compareStructureSites>; cloneFixture?: LoopState["fixture"]; comparison?: "stock-vs-stock" | "stock-vs-rust"; receipt?: ReturnType<typeof serverReceipt>; itemEvidence?:Record<string,number> };

/** Preserve multiplicity. Changes on two actors can cancel out in a count by name. */
export function reviewEvidence(current: Report, baseline?: Report, focus = "") {
  const byKey = new Map<string, { before: Difference[]; after: Difference[] }>();
  for (const [side, report] of [["before", baseline], ["after", current]] as const) {
    for (const d of report?.differences ?? []) {
      const key = JSON.stringify([d.dir,d.kind,d.name,d.identity]);
      const entry = byKey.get(key) ?? { before: [], after: [] };
      entry[side].push(d);
      byKey.set(key, entry);
    }
  }
  const groups = new Map<string, { name: string; count: number; added: number; removed: number; repeated: number; changed: number; sample: Difference }>();
  for (const {before,after} of byKey.values()) {
    const sample = (after[0] ?? before[0])!;
    const name = [sample.dir,sample.kind,sample.name].join(" ");
    if (!(name + " " + sample.identity).toLowerCase().includes(focus.toLowerCase())) continue;
    const g = groups.get(name) ?? { name, count: 0, added: 0, removed: 0, repeated:0, changed:0, sample };
    g.count += after.length;
    if (baseline) {
      g.added += Math.max(0, after.length - before.length);
      g.removed += Math.max(0, before.length - after.length);
      const counts = new Map<string,number>();
      for (const d of before) {
        const key = JSON.stringify(d);
        counts.set(key,(counts.get(key) ?? 0)+1);
      }
      let repeated = 0;
      for (const d of after) {
        const key = JSON.stringify(d), remaining = counts.get(key) ?? 0;
        if (remaining) { repeated++; counts.set(key,remaining-1); }
      }
      g.repeated += repeated;
      g.changed += Math.min(before.length,after.length)-repeated;
    }
    groups.set(name,g);
  }
  const gaps = [...current.gaps];
  if (current.cloneFixture) {
    const gap = startingStateGap(current.captureHashes?.[0] ?? "",current.reference,current.cloneFixture.sha256);
    if (gap && !gaps.includes(gap)) gaps.push(gap);
  }
  if (baseline && (current.cloneFixture || baseline.cloneFixture) && current.cloneFixture?.sha256 !== baseline.cloneFixture?.sha256)
    gaps.push("different or unverified clone saves and profiles");
  if (baseline && (baseline.firstInputMismatch || current.firstInputMismatch ||
      baseline.matchingPrefix !== current.matchingPrefix)) gaps.push("unequal request coverage");
  if (baseline && (!baseline.receipt?.complete || !current.receipt?.complete)) gaps.push("server receipt unverified");
  const matches = (s:string) => s.toLowerCase().includes(focus.toLowerCase());
  return { comparison:current.comparison ?? "stock-vs-rust", startup:[current.stock.startup,current.rust.startup],
    status: gaps.length ? "inconclusive" : current.status, gaps, prefix: current.matchingPrefix,
    replication: current.replication, alignment:current.alignment, clockShifts:current.clockShifts,
    itemEvidence: current.itemEvidence,
    structureSites: current.structureSites,
    structureLinks: current.structureSites?.slots ?? structureLinkEvidence(current.differences),
    errors: {stock: current.stock.decoderErrors?.filter(e=>matches(e.reason)), rust: current.rust.decoderErrors?.filter(e=>matches(e.reason))},
    firstInput: current.firstInputMismatch, firstReply: current.firstResponseMismatch,
    unknown: {stock: current.stock.unknown, rust: current.rust.unknown},
    total: current.differences.length, histories: current.transitions.length,
    groups: [...groups.values()].sort((a,b) => b.added-a.added || b.count-a.count || b.removed-a.removed || a.name.localeCompare(b.name)) };
}

function review(args: string[]) {
  const dir = args.shift();
  if (!dir || dir.startsWith("--")) throw Error(usage);
  let against: string | undefined, focus = "", json = false;
  while (args.length) {
    const key = args.shift();
    if (key === "--json") { json = true; continue; }
    const value = args.shift();
    if (!value || value.startsWith("--")) throw Error(usage);
    if (key === "--against") against = value;
    else if (key === "--focus") focus = value;
    else throw Error(usage);
  }
  const read = (path: string) => JSON.parse(readFileSync(resolve(root,path,"report.json"),"utf8")) as Report;
  if (against) {
    const digest = (path: string) => new Bun.CryptoHasher("sha256").update(readFileSync(resolve(root,path,"stock.decoded.jsonl"))).digest("hex");
    if (digest(dir) !== digest(against)) throw Error("Stock evidence differs. Re-decode both runs against the same capture.");
  }
  const report = read(dir), prior = against ? read(against) : undefined;
  if (report.alignment?.semanticPrefix !== report.matchingPrefix || !report.alignment) {
    const decoded = (side:string) => readFileSync(resolve(root,dir,side+".decoded.jsonl"),"utf8");
    report.alignment = alignmentEvidence(decoded("stock"),decoded(report.comparison==="stock-vs-stock"?"stock-repeat":"rust"),report.matchingPrefix);
  }
  if (prior && (report.comparison ?? "stock-vs-rust") !== (prior.comparison ?? "stock-vs-rust"))
    throw Error("Cannot compare a stock repeat to a Rust regression run");
  const r = reviewEvidence(report, prior, focus);
  if (json) console.log(JSON.stringify(r));
  else {
    const {clock,observations,worldClock} = report.alignment;
    console.log("First observed world clocks",worldClock);
    console.log("RPC timing (semantic prefix, ms)",clock.timing.stockDurationMs,clock.timing.rustDurationMs,
      "largest increase",clock.timing.largestIncrease);
    console.log("Actor pairs by evidence",observations.pairing.byBasis,observations.appearance,observations.coverage);
    if (r.structureSites) console.log("Linked structure slots",r.structureSites.slots);
    console.log(r.comparison, r.status, r.prefix, "matching requests,", r.total, "differences,", r.histories, "field histories");
    for (const gap of r.gaps) console.log(" ",gap);
    for (const [side,errors] of Object.entries(r.errors)) {
      for (const e of errors?.slice(0,3) ?? []) console.log((side==="rust" && r.comparison==="stock-vs-stock" ? "stock-repeat" : side)+".decoded.jsonl:"+e.firstLine, e.count, e.reason);
    }
    if (r.startup.every(Boolean)) console.log("Startup",...r.startup);
    console.log("First input mismatch", r.firstInput, "first response mismatch", r.firstReply);
    if (r.replication) {
      if (r.replication.staticObjects) console.log("Level objects by export path", r.replication.staticObjects);
      console.log("Matched actor coverage",r.replication.matched,"ambiguous keys",r.replication.ambiguous);
      for (const row of r.replication.fields.filter(row=>!focus || row.field.toLowerCase().includes(focus.toLowerCase())).slice(0,8))
        console.log(row.field,"missing on",row.missing,"of",row.expected,"matched actors across",row.classes,"classes",row.sample);
    }
    if (r.itemEvidence && (!focus || /item/i.test(focus))) console.log("Inventory by item ID",r.itemEvidence);
    if (!focus || /structure/i.test(focus)) console.log(r.structureSites ? "All paired structure sites" : "Structure link differences by neighbor",r.structureSites ?? r.structureLinks);
    if (against) console.log(r.groups.reduce((n,g)=>n+g.repeated,0),"exact repeats in selected groups");
    for (const g of r.groups.slice(0,12)) console.log(g.count, against ? "(+"+g.added+" / -"+g.removed+", "+g.changed+" changed)" : "", g.name, g.sample.identity);
    if (focus && r.groups.length) console.log("Example", JSON.stringify(r.groups[0]!.sample).slice(0,1200));
    if (!r.groups.length) console.log("No matching groups");
  }
  return r.status === "inconclusive" ? 2 : r.status === "observed-match" ? 0 : 1;
}

// Bind the bytes of each capture to its independently recorded starting state.
// Never infer a shared fixture from two filenames or matching request counts.
type Fixture = {bundleSha256?:string; captureSha256:string; saveSha256:string; configSha256:string; buildSha256:string; scenarioSha256:string};
export function startingStateGap(capture:string, reference:Pick<Fixture,"captureSha256"|"bundleSha256">|undefined, clone?:string) {
  if (!reference || !reference.bundleSha256 || !clone) return "unverified starting save, profiles and tribes";
  if (reference.captureSha256 !== capture) return "reference manifest belongs to another capture";
  if (reference.bundleSha256 !== clone) return "different starting save, profiles or tribes";
  return undefined;
}

export function repeatGaps(a:Trace,b:Trace, manifests?:[Fixture,Fixture], hashes?:[string,string]) {
  const gaps:string[] = [];
  if (!a.coverage.packetDigest || !b.coverage.packetDigest) gaps.push("both stock runs require raw datagrams");
  else if (a.coverage.packetDigest === b.coverage.packetDigest) gaps.push("same packet stream supplied twice");
  if (!manifests || !hashes) gaps.push("unverified stock fixtures");
  else {
    const valid = (s:unknown) => typeof s === "string" && /^[0-9a-f]{64}$/.test(s);
    if (manifests.some((m,i)=>!valid(m.captureSha256) || m.captureSha256 !== hashes[i]))
      gaps.push("capture hash does not match fixture");
    const gap = startingStateGap(hashes[0],manifests[0],manifests[1].bundleSha256);
    if (gap) gaps.push(gap);
    for (const key of ["saveSha256","configSha256","buildSha256","scenarioSha256"] as const) {
      if (!valid(manifests[0][key]) || manifests[0][key] !== manifests[1][key]) gaps.push("missing or different "+key);
    }
  }
  return gaps;
}

export function main(args: string[]) {
  const offlineUsage = suiteUsage + "\n" + "openark stock-compare inventory|world <stock.decoded.jsonl> --save <world.ark> [--profile <survivor.arkprofile>] [--content <Content-directory>] [--supplement <missing-base-packages>]\nopenark stock-compare effects <stock.decoded.jsonl>\nopenark stock-compare movement <stock.decoded.jsonl> [--physics <Content-directory-or-physnav.bin>]";
  if (args.includes("--help")) { console.log(usage + "\n" + offlineUsage + "\n" + survivorUsage); return 0; }
  if (args[0] === "moves") return moves(args.slice(1));
  if (["pin","snapshot","loop","bench","checklist","projectile","transfer"].includes(args[0])) return survivorLoop(args);
  if (args[0] === "recheck") {
    if (args.length !== 2 && args.length !== 3) throw Error(survivorUsage);
    const result=args.length===3 ? recheckAction(resolve(root,args[1]),resolve(root,args[2]))
      : recheckSuite(resolve(root,args[1]));
    console.log(JSON.stringify(result,null,2));
    return result.code;
  }
  if (args[0] === "offline") return offlineSuite(args.slice(1));
  if (args[0] === "inventory") return offlineInventory(args.slice(1));
  if (args[0] === "world") return offlineWorld(args.slice(1));
  if (args[0] === "effects" || args[0] === "movement") {
    if (args[0] === "movement" && args.length === 4 && args[2] === "--physics" && args[3])
      return offlineMovement(args[1], args[3]);
    if (args.length !== 2) throw Error(offlineUsage);
    return args[0] === "movement" ? offlineMovement(args[1]) : offlineEffects(args[1]);
  }
  if (args[0] === "review") return review(args.slice(1));
  if (args[0] === "fixture") {
    if (args.length !== 7) throw Error(usage);
    const digest = (file:string) => {
      const data = readFileSync(resolve(root,file));
      if (!data.length) throw Error("Empty fixture input");
      return new Bun.CryptoHasher("sha256").update(data).digest("hex");
    };
    // Only persist digests. Config bundles and server paths may contain secrets.
    const fixture: Fixture = {captureSha256:digest(args[1]!),saveSha256:digest(args[2]!),
      bundleSha256:saveFingerprint(resolve(root,args[2]!)).sha256,configSha256:digest(args[3]!),buildSha256:digest(args[4]!),scenarioSha256:digest(args[5]!)};
    writeFileSync(resolve(root,args[6]!),JSON.stringify(fixture,null,2)+"\n",{flag:"wx"});
    return 0;
  }
  const rig3 = args.includes("--rig3");
  args = args.filter(arg => arg !== "--rig3");
  const opts = new Map<string, string>();
  for (let i = 0; i < args.length; i += 2) {
    const k = args[i]!, v = args[i+1];
    if (!["--stock", "--repeat", "--fixture-a", "--fixture-b", "--rust", "--replay", "--out", "--clone", "--map"].includes(k) || opts.has(k) || !v || v.startsWith("--")) throw Error(usage);
    opts.set(k, v);
  }
  const stockPath = opts.get("--stock"), candidate = opts.get("--rust"), replay = opts.get("--replay");
  const save = opts.get("--clone"), repeat = opts.get("--repeat");
  const fa = opts.get("--fixture-a"), fb = opts.get("--fixture-b");
  if ((fa || fb) && !(fa && fb && repeat) && !(fa && !fb && save)) throw Error(usage);
  if (repeat && rig3) throw Error(usage);
  if (!stockPath || [candidate,replay,save,repeat].filter(Boolean).length !== 1 || (rig3 && candidate) || (opts.has("--map") && !save)) throw Error(usage);
  const reference = save && fa ? readFixture(fa) : undefined;
  const base = resolve(root, opts.get("--out") ?? "target/stock-compare");
  mkdirSync(base, { recursive: true });
  const dir = mkdtempSync(join(base, "run-"));
  console.log("Evidence directory", dir);
  // Build before starting the isolated world so Cargo waits cannot age the save.
  const windows = process.platform === "win32";
  const started = performance.now();
  const build = Bun.spawnSync([windows ? "cargo.exe" : "cargo", "build", "--manifest-path", "games/evolved/ark-server-net/Cargo.toml", "--profile", "fast", "--bin", "ark-wire-tool", "--target-dir", join(root, "target")],
    {cwd:root, stdout:"pipe", stderr:"pipe", timeout:900000});
  if (build.exitCode !== 0) throw Error("build failed " + build.stderr.toString().trim());
  const buildMs = Math.round(performance.now() - started);
  if (save) {
    if (!statSync(resolve(root,stockPath)).isFile()) throw Error("Missing Stock trace");
    const trace = join(dir,"server.jsonl");
    const loop = (...argv: string[]) => {
      const proc = Bun.spawnSync([process.execPath,join(root,"tools/rust-loop.ts"),...argv],
        {cwd:root,stdout:"inherit",stderr:"inherit",timeout:argv[0]==="serve"?900000:30000});
      if (proc.exitCode !== 0) throw Error("rust-loop "+argv[0]+" failed");
    };
    let owned:LoopState | undefined;
    try {
      loop("serve","--fresh-save","--map",opts.get("--map") ?? "TheIsland","--from-save",resolve(root,save),"--trace",trace,
        "--port","17887","--query-port","27887","--rcon-port","32887");
      owned = readState(root) ?? undefined;
      if (owned?.tracePath !== trace) throw Error("Scratch server ownership changed");
      return compareRun(buildMs,stockPath,undefined,"127.0.0.1:"+owned.ports.query,rig3,dir,undefined,reference);
    } finally {
      if (readState(root)?.tracePath === trace) {
        loop("stop");
        if (owned?.fixture && owned.savePath) {
          const staged = dirname(owned.savePath);
          if (dirname(staged) === scratchDir(root,owned.map) && /^fixture-[a-z0-9]+$/i.test(basename(staged)))
            rmSync(staged,{recursive:true,force:true});
        }
      }
    }
  }
  function readFixture(path:string):Fixture {
    const {bundleSha256,captureSha256,saveSha256,configSha256,buildSha256,scenarioSha256} = JSON.parse(readFileSync(resolve(root,path),"utf8"));
    const fields = {captureSha256,saveSha256,configSha256,buildSha256,scenarioSha256};
    if (!Object.values(fields).every(v=>typeof v === "string" && /^[a-f0-9]{64}$/.test(v))) throw Error("Malformed fixture digest");
    if (bundleSha256 !== undefined && (typeof bundleSha256 !== "string" || !/^[a-f0-9]{64}$/.test(bundleSha256))) throw Error("Malformed bundle digest");
    return {...fields,bundleSha256};
  }
  const manifests:[Fixture,Fixture] | undefined = fa && fb ? [readFixture(fa),readFixture(fb)] : undefined;
  return compareRun(buildMs,stockPath,candidate ?? repeat,replay,rig3,dir,repeat ? {manifests} : undefined);
}

export function parseClockShifts(text:string) {
  const shifts = [];
  for (const line of text.split(/\r?\n/)) {
    if (!line.startsWith("replay-clock ")) continue;
    const match = /^replay-clock request=(\d+) name=(.+?) shift_us=(\d+)$/.exec(line);
    if (!match) throw Error("Malformed replay clock record");
    shifts.push({request:Number(match[1]),name:match[2]!,shiftUs:Number(match[3])});
  }
  return shifts;
}

function compareRun(buildMs:number, stockPath:string, candidate:string | undefined, replay:string | undefined, rig3:boolean, dir:string, repeat?:{manifests:[Fixture,Fixture] | undefined},reference?:Fixture) {
  const times: Record<string, number> = {build: buildMs};
  const content = detectContentDir();
  const env = content ? {...process.env, OPENARK_CONTENT_DIR: content} : process.env;
  let replayStop: string | undefined;
  const clockShifts: {request:number; name:string; shiftUs:number}[] = [];
  function run(stage: string, cmd: string[], allowDiff = false) {
    const start = performance.now();
    const p = Bun.spawnSync(cmd, {cwd: root, env, stdout: "pipe", stderr: "pipe", timeout: 300000});
    times[stage] = Math.round(performance.now() - start);
    if (stage === "replay") {
      const diagnostics = p.stderr.toString();
      writeFileSync(join(dir,"replay.stderr.log"),diagnostics);
      clockShifts.push(...parseClockShifts(diagnostics));
    }
    if (stage === "replay" && p.exitCode === 1 && p.stderr.toString().match(/^gameplay: (stopped at|unresolved) request /)) {
      replayStop = p.stderr.toString().trim();
      console.error(replayStop);
    } else if (p.exitCode !== 0 && !(allowDiff && p.exitCode === 1)) throw Error(stage + " failed " + p.stderr.toString().trim());
    return p.stdout.toString();
  }
  const windows = process.platform === "win32";
  const tool = join(root, "target", "fast", windows ? "ark-wire-tool.exe" : "ark-wire-tool");
  function load(path: string, side: string) {
    const bytes = readFileSync(path);
    const hash = new Bun.CryptoHasher("sha256").update(bytes).digest("hex");
    const trace = inspectTrace(bytes.toString("utf8"));
    const decoded = join(dir, side + ".decoded.jsonl");
    if (!trace.coverage.datagrams) {
      writeFileSync(decoded,bytes);
      return { path: decoded, trace, hash };
    }
    run(side, [tool, "redecode", "--in", resolve(path), "--out", decoded]);
    if (new Bun.CryptoHasher("sha256").update(readFileSync(path)).digest("hex") !== hash)
      throw Error("Capture changed during decoding");
    const parsed = inspectTrace(readFileSync(decoded, "utf8"));
    parsed.coverage.datagrams = trace.coverage.datagrams;
    parsed.coverage.sends = trace.coverage.sends;
    parsed.coverage.packetDigest = trace.coverage.packetDigest;
    return { path: decoded, trace: parsed, hash };
  }
  const stock = load(resolve(root, stockPath), "stock");
  let rustPath = candidate;
  let serverLog: string | undefined, offset = 0;
  if (replay) {
    if (!stock.trace.inputs.length) throw Error("Replay needs decoded client requests.");
    const port = verifiedClonePort(replay);
    serverLog = readState(root)?.tracePath;
    if (serverLog) offset = statSync(serverLog).size;
    rustPath = join(dir, "replay.wire.jsonl");
    const receipt = run("replay", [tool, "replay", "--gameplay", "--diagnostic", ...(rig3 ? ["--rig3"] : []), "--trace", resolve(root,stockPath), "--server", "127.0.0.1:" + port, "--out", rustPath]);
    if (receipt) console.log(receipt.trim());
  }
  const rust = load(resolve(root, rustPath!), repeat ? "stock-repeat" : "rust");
  const diff = JSON.parse(run("diff", [tool, "diff", "--stock", resolve(stock.path), "--rust", resolve(rust.path), "--json"], true));
  const result = compareEvidence(stock.trace, rust.trace, diff.divergences);
  if (clockShifts.length) {
    const shiftedMs = Math.round(clockShifts.reduce((sum,e)=>sum+e.shiftUs,0)/1000);
    result.gaps.push("replay schedule shifted "+shiftedMs+" ms across "+clockShifts.length+" requests");
    result.status = "inconclusive";
  }
  const cloneFixture = serverLog ? readState(root)?.fixture : undefined;
  if (reference || cloneFixture) {
    const gap = startingStateGap(stock.hash,reference,cloneFixture?.sha256);
    if (gap) {
      result.gaps.push(gap);
      result.status = "inconclusive";
    }
  }
  const comparison = repeat ? "stock-vs-stock" : "stock-vs-rust";
  const captureHashes:[string,string] = [stock.hash,rust.hash];
  if (repeat) {
    result.gaps = result.gaps.map(g=>g.replace(/^rust:/,"stock repeat:"));
    result.gaps.push(...repeatGaps(stock.trace,rust.trace,repeat.manifests,captureHashes));
    if (result.gaps.length) result.status = "inconclusive";
  }
  console.log(comparison, "startup",stock.trace.coverage.startup,rust.trace.coverage.startup);
  const receipt = serverLog ? serverReceipt(readFileSync(serverLog).subarray(offset).toString(),rust.trace) : undefined;
  if (receipt) console.log("Server movement", receipt.movement);
  if (receipt) console.log("Server received",receipt.received,"RPCs,",receipt.matched,"names matched in order,",receipt.routed,"actor, target and argument counts matched");
  if (replay && !receipt?.complete) {
    result.gaps.push(receipt ? "server receipt differs from sent requests" : "missing server receipt, start the clone with --trace");
    result.status = "inconclusive";
  }
  if (replayStop) {
    result.status = "inconclusive";
    result.gaps.unshift(replayStop);
  }
  let commonInputDiff;
  if (result.firstInputMismatch) {
    const count = result.firstInputMismatch.index;
    const cut = (side: string, source: typeof stock) => {
      const path = join(dir, side + ".prefix.jsonl");
      writeFileSync(path, prefix(readFileSync(source.path, "utf8"), source.trace, count));
      return path;
    };
    const before = JSON.parse(run("prefix", [tool, "diff", "--stock", cut("stock", stock), "--rust", cut("rust", rust), "--json"], true));
    commonInputDiff = { matchedRequests: count, ...before };
    console.log("Before requests diverged:", count, "matching requests,", before.divergences.length, "semantic differences");
  }
  console.log("Decoded requests", rust.trace.inputs.length, "of", stock.trace.inputs.length, "matching prefix", result.matchingPrefix);
  const a = readFileSync(stock.path,"utf8"), b = readFileSync(rust.path,"utf8");
  const structureSites = compareStructureSites(a,b);
  const alignment = alignmentEvidence(a,b,result.matchingPrefix);
  writeFileSync(join(dir, "report.json"), JSON.stringify({ ...result, alignment, structureSites, comparison, clockShifts, cloneFixture, reference, captureHashes, fixtures:repeat?.manifests, receipt, commonInputDiff, itemEvidence:diff.itemEvidence, timesMs: times }, null, 2));
  console.log(result.status, diff.divergences.length, "semantic differences,", result.transitions.length, "field histories differ");
  for (const gap of result.gaps) console.log("  " + gap);
  for (const [key,n] of Object.entries(result.groups).slice(0, 10)) console.log(" ", n, key);
  console.log("Stage times (ms)", times);
  return result.status === "observed-match" ? 0 : result.status === "different" ? 1 : 2;
}

if (import.meta.main) {
  try { process.exit(await main(process.argv.slice(2))); }
  catch (e) { console.error((e as Error).message); process.exitCode = 2; }
}
