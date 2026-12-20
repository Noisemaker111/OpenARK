#!/usr/bin/env bun
// server-ledger.ts — Stage 148-A: un-gameable static completeness ledger for the
// pure-Rust ASE server (`games/evolved/ark-server` + `ark-server-net`).
//
// The old 252/252 gate was tautological: `covered_server_rpcs()` returned
// `stock_server_rpc_names()` by construction. This ledger instead derives every
// verdict from independent evidence:
//   1. Denominator: demangled `ShooterGame.pdb` `Server*_Implementation` symbols
//      (via `openark pdb client search _Implementation`) when a local PDB exists,
//      else the effective `gen_layouts.rs`+`stock_layouts.rs` RPC tables (Linux CI).
//   2. Layout membership: effective RPC tables parsed with wire-pdb-lint helpers.
//   3. Handler evidence: category arms / pre-dispatch blocks / typed `.register`
//      closures / runtime special cases parsed out of `ark-server/src` source.
//      `LIVE_WIRED` requires BOTH real wire-arg extraction AND an outbound push
//      traced to that route; anything less degrades to STATE_ONLY / NOOP_OR_DROPPED.
//   4. Replicated props: `StockRepCmd` + gen fields vs `set_actor_property` /
//      `set_subobject_property` write sites (by-name attribution, constant-only
//      writes flagged), plus critical subobject attachment evidence.
import { existsSync, readdirSync, readFileSync } from "node:fs";
import { homedir } from "node:os";
import { join, relative, resolve } from "node:path";
import { demangleMsvcRpc, parseEffectiveRpcs, parseStockRepCmds, type EffectiveRpc, type RepCmd } from "./wire-pdb-lint.ts";
import { type ReplicatedFieldClass } from "./replicated-field-classification.ts";

const REPO = resolve(import.meta.dir, "..");
const GEN_LAYOUTS = join(REPO, "games", "evolved", "ark-server-net", "src", "gen_layouts.rs");
const GEN_REPLICATED = join(REPO, "games", "evolved", "ark-server-net", "src", "gen_replicated_classes.rs");
const STOCK_LAYOUTS = join(REPO, "games", "evolved", "ark-server-net", "src", "stock_layouts.rs");
const SERVER_SRC = join(REPO, "games", "evolved", "ark-server", "src");
const SERVER_NET_SRC = join(REPO, "games", "evolved", "ark-server-net", "src");
const DEFAULT_GAME = String.raw`C:\Program Files (x86)\Steam\steamapps\common\ARK`;

export type RpcClassification =
  | "MISSING_FROM_LAYOUT"
  | "NOOP_OR_DROPPED"
  | "HARDCODED_STUB"
  | "STATE_ONLY"
  | "LIVE_WIRED";
export const RPC_CLASSIFICATIONS: RpcClassification[] = [
  "MISSING_FROM_LAYOUT",
  "NOOP_OR_DROPPED",
  "HARDCODED_STUB",
  "STATE_ONLY",
  "LIVE_WIRED",
];

export interface SourceFile {
  file: string;
  text: string;
}

export interface RpcVerdict {
  cls: string;
  name: string;
  area: string;
  classification: RpcClassification;
  category: string;
  evidence: string[];
}

export interface RepClassVerdict {
  cls: string;
  totalFields: number;
  writtenFields: number;
  specificFields: number;
  specificWritten: number;
  unwrittenSpecific: string[];
  constantOnlyProps: string[];
}

export interface Ledger {
  denominatorSource: "pdb" | "layouts";
  pdbAvailable: boolean;
  elapsedMs: number;
  rpcs: RpcVerdict[];
  counts: Record<RpcClassification, number>;
  totalServerRpcs: number;
  pdbClientMulticastRpcs: number | null;
  pdbRpcClasses: number | null;
  replicated: {
    classes: RepClassVerdict[];
    totalFields: number;
    writtenFields: number;
    pdbReplicatedClasses: string[];
    pdbClassesMissingFromLayouts: string[];
    constantHardcodedWrites: Array<{ prop: string; file: string; line: number; expr: string }>;
    neverAttachedCritical: Array<{ cls: string; token: string; kind: string }>;
    fieldClassification: {
      byClass: Record<ReplicatedFieldClass, number>;
      byOwner: Record<string, number>;
      unclassified: Array<{ cls: string; field: string }>;
      realMissing: Array<{ cls: string; field: string; owner: string }>;
    };
  };
}

// ---------------------------------------------------------------------------
// Area grouping (deterministic keyword buckets for --category / scoreboard)
// ---------------------------------------------------------------------------

export function areaOf(cls: string, name: string): string {
  const s = `${cls} ${name}`;
  if (/Dino|Whistle|Cryo|Taming|Mating|Imprint|Rider|Passenger|Download.*Dino|UploadDino/i.test(s)) return "dino";
  if (/Weapon|Fire|Projectile|Attack|Grap|LevelUp|Suicide|Respawn|Reload|Ammo|Melee|Bola|C4|Consum|Ballista/i.test(s)) return "combat";
  if (/Inventory|Craft|Equip|Item|Engram|Folder|Recipe|Grind|Skin/i.test(s)) return "inventory";
  if (/Structure|Turret|Bed|Pin|Place|Demolish|Seating|FastTravel/i.test(s)) return "structure";
  if (/Tribe|Alliance|Chat|Admin|Motd|MessageOfTheDay|Voice|Vivox|Emote|Paint|Cheat|Exec|Kick|Ban|Mute/i.test(s)) return "social-admin";
  if (/Move|Camera|Spectat|Velocity|Rotation/i.test(s)) return "movement-camera";
  return "player-controller";
}

// ---------------------------------------------------------------------------
// Mirror of `classify_server_rpc` in ark-server/src/net_bridge.rs.
// Kept honest by a unit test that asserts every keyword below appears in the
// real `classify_server_rpc` source; spot-checked against the Rust test.
// ---------------------------------------------------------------------------

export type ServerCategory = "Bp" | "Inventory" | "Structure" | "Combat" | "DinoCluster" | "Other" | "TribeSocial";

export function classifyServerRpcName(name: string): ServerCategory {
  if (name.includes("MultiUse") || name.includes("NetExec") || name.includes("DataSetRPC")) return "Bp";
  if (
    name.includes("Tribe") ||
    name.includes("Alliance") ||
    name === "CheckCheatsPassword" ||
    name === "ServerExec" ||
    name.includes("MessageOFTheDay") ||
    name.includes("MessageOfTheDay") ||
    name === "PlayEmoteAnimation" ||
    name === "InitCharacterPainting" ||
    name === "ServerPaint"
  ) {
    return "TribeSocial";
  }
  if (
    name.includes("Dino") ||
    name.includes("Whistle") ||
    name.startsWith("ServerCall") ||
    name.includes("Cryopod") ||
    name.includes("Taming") ||
    name.includes("DownloadTransferredPlayer") ||
    name.includes("UploadCurrentCharacter") ||
    name.includes("UploadCharater") ||
    name.includes("LoadUploadedCharacters") ||
    name.includes("RequestDownloadPlayerCharacter") ||
    name.includes("LaunchMountedDino") ||
    name.includes("PrepareMountedDino") ||
    name.includes("RemovePassenger")
  ) {
    return "DinoCluster";
  }
  if (
    name.includes("Inventory") ||
    name.includes("ArkInventory") ||
    name.includes("Craft") ||
    name.includes("Equip") ||
    name.includes("RemoteDrop") ||
    name.includes("DropAll") ||
    name.includes("DropFrom") ||
    name.includes("TransferToRemote") ||
    name.includes("TransferFromRemote") ||
    name.includes("TransferAll") ||
    name.includes("MergeItem") ||
    name.includes("SplitItem") ||
    name.includes("CustomFolder") ||
    name.includes("RepairItem") ||
    name.includes("GrindItem") ||
    name.includes("ItemSkin") ||
    name.includes("ItemToSlot") ||
    name.includes("ItemFromSlot") ||
    name.includes("MakeRecipe") ||
    name.includes("SteamItem") ||
    name.includes("SteamInventory") ||
    name.includes("WeaponAccessory") ||
    name.includes("WeaponClipAmmo") ||
    name.includes("DefaultItemSlot") ||
    name.includes("SelectedCustomItem")
  ) {
    return "Inventory";
  }
  if (
    name.includes("Structure") ||
    name.includes("Ballista") ||
    name.includes("RequestSetPin") ||
    name.includes("EnterPin") ||
    name.includes("EnterPIN") ||
    name.includes("FastTravel") ||
    name.includes("Seating")
  ) {
    return "Structure";
  }
  if (
    name.includes("Weapon") ||
    name.includes("StartFire") ||
    name.includes("StopFire") ||
    name.includes("AltFire") ||
    name.includes("Suicide") ||
    name.includes("Respawn") ||
    name.includes("LevelUp") ||
    name.includes("GrapHook") ||
    name.includes("Grapple") ||
    name.includes("RequestAttack") ||
    name.includes("Charging")
  ) {
    return "Combat";
  }
  return "Other";
}

// ---------------------------------------------------------------------------
// Source-scanning helpers (brace/paren-balanced extraction, string-aware)
// ---------------------------------------------------------------------------

/** Extract a balanced `{...}` block starting at the `{` at/after `start`. */
export function extractBalanced(src: string, openIdx: number, openCh = "{", closeCh = "}"): string | null {
  let depth = 0;
  let inStr = false;
  for (let i = openIdx; i < src.length; i++) {
    const ch = src[i] as string;
    if (inStr) {
      if (ch === "\\") i++;
      else if (ch === '"') inStr = false;
      continue;
    }
    if (ch === '"') inStr = true;
    else if (ch === openCh) depth++;
    else if (ch === closeCh) {
      depth--;
      if (depth === 0) return src.slice(openIdx, i + 1);
    }
  }
  return null;
}

/** Body of `fn <name>(...) { ... }` (first occurrence), or null. */
export function extractFnBody(src: string, fnName: string): string | null {
  const m = src.match(new RegExp(`fn\\s+${fnName}\\s*\\(`));
  if (!m || m.index === undefined) return null;
  const open = src.indexOf("{", m.index);
  if (open === -1) return null;
  return extractBalanced(src, open);
}

export interface ExplicitOther {
  names: Set<string>;
  prefixes: string[];
  contains: string[];
}

/** Parse `is_explicit_other_server_rpc` in net_bridge.rs. */
export function parseExplicitOther(netBridgeSrc: string): ExplicitOther {
  const body = extractFnBody(netBridgeSrc, "is_explicit_other_server_rpc") ?? "";
  const names = new Set<string>();
  const mm = body.match(/matches!\s*\([\s\S]*?\)\s*(?:\|\||$)/);
  if (mm) for (const q of mm[0].matchAll(/"([A-Za-z0-9_]+)"/g)) names.add(q[1] as string);
  const prefixes: string[] = [];
  for (const q of body.matchAll(/starts_with\("([^"]+)"\)/g)) prefixes.push(q[1] as string);
  const contains: string[] = [];
  for (const q of body.matchAll(/\.contains\("([^"]+)"\)/g)) contains.push(q[1] as string);
  return { names, prefixes, contains };
}

export function isExplicitOther(name: string, ex: ExplicitOther): boolean {
  if (ex.names.has(name)) return true;
  if (ex.prefixes.some((p) => name.startsWith(p))) return true;
  return ex.contains.some((c) => name.includes(c));
}

export interface Registrations {
  real: Set<string>;
  noop: Set<string>;
  bodies: Map<string, string>;
}

const EMPTY_CLOSURE_RE = /\|\s*(?:_ctx|_)\s*,\s*(?:_args|_)\s*\|\s*Ok\(\s*\(\s*\)\s*\)/;

// Read only the registration's second argument. Names mentioned in an
// unrelated closure, or another loop using the same variable, are not routes.
function* registrationCalls(src: string) {
  const loops: {start:number; end:number; variable:string; names:string[]}[] = [];
  for (const m of src.matchAll(/for\s+(?:\((\w+),[^)]*\)|(\w+))\s+in\s*\[([^\]]*)\]\s*\{/g)) {
    const start = m.index + m[0].length - 1;
    const body = extractBalanced(src, start);
    if (!body) continue;
    const names = [...m[3].matchAll(/(?:^|,)\s*\(?\s*"(Server\w+)"/g)].map(q => q[1]);
    loops.push({start, end:start+body.length, variable:m[1] ?? m[2], names});
  }
  for (const m of src.matchAll(/\.register\s*\(/g)) {
    const call = extractBalanced(src, m.index + m[0].length - 1, "(", ")");
    if (!call) continue;
    const arg = /^\(\s*[^,]+,\s*(?:"(Server\w+)"|(\w+))\s*,/.exec(call);
    if (!arg) continue;
    const names = arg[1] ? [arg[1]] : loops.findLast(l =>
      l.variable === arg[2] && l.start < m.index && m.index < l.end)?.names ?? [];
    for (const name of names) yield {name, call};
  }
}

export function extractRegistrations(src: string): Registrations {
  const real = new Set<string>();
  const noop = new Set<string>();
  const bodies = new Map<string, string>();
  for (const {name, call} of registrationCalls(src)) {
    if (EMPTY_CLOSURE_RE.test(call)) noop.add(name);
    else {
      real.add(name);
      if (!bodies.has(name)) bodies.set(name, call);
    }
  }
  // Name-level inventory only. Class-specific shadows need dispatch tests.
  for (const n of real) noop.delete(n);
  return { real, noop, bodies };
}

export interface CategoryArm {
  tokens: string[];
  usesArgs: boolean;
  pushesOutbound: boolean;
  body: string;
}

/** Parse `ServerRpcCategory::<Cat>` arms (+ TribeSocial helper fn) in handle_stock_rpc. */
export function extractCategoryArms(netBridgeSrc: string): Map<string, CategoryArm> {
  const out = new Map<string, CategoryArm>();
  const fnBody = extractFnBody(netBridgeSrc, "handle_stock_rpc") ?? "";
  const markers = [...fnBody.matchAll(/ServerRpcCategory::([A-Za-z]+)\s*=>/g)];
  for (let i = 0; i < markers.length; i++) {
    const cat = markers[i]?.[1] as string;
    const start = (markers[i]?.index ?? 0) + (markers[i]?.[0].length ?? 0);
    const end = i + 1 < markers.length ? markers[i + 1]?.index ?? fnBody.length : fnBody.length;
    let body = fnBody.slice(start, end);
    if (cat === "TribeSocial" && body.includes("handle_tribe_social_rpc")) {
      body += "\n" + (extractFnBody(netBridgeSrc, "handle_tribe_social_rpc") ?? "");
    }
    const tokens = new Set<string>();
    for (const q of body.matchAll(/rpc_name\.contains\("([^"]+)"\)/g)) tokens.add(q[1] as string);
    for (const q of body.matchAll(/rpc_name\s*==\s*"([^"]+)"/g)) tokens.add(q[1] as string);
    for (const q of body.matchAll(/rpc_name\.starts_with\("([^"]+)"\)/g)) tokens.add(q[1] as string);
    out.set(cat, {
      tokens: [...tokens],
      usesArgs: /arg_\w+_at\(args|\bargs\.(?:get|first|iter)\b|_of_guid_at\(args|arg_first_vec3\(args/.test(body),
      pushesOutbound: body.includes("outbound.push_back"),
      body,
    });
  }
  return out;
}

/** Names special-cased at the top of `handle_stock_rpc` before the category match. */
export function extractPreDispatchNames(netBridgeSrc: string): Set<string> {
  const fnBody = extractFnBody(netBridgeSrc, "handle_stock_rpc") ?? "";
  const head = fnBody.slice(0, fnBody.indexOf("let events = match"));
  const names = new Set<string>();
  for (const q of head.matchAll(/rpc_name\s*==\s*"([^"]+)"/g)) names.add(q[1] as string);
  return names;
}

const OUTBOUND_TOKENS_RE =
  /set_actor_property|set_subobject_property|send_stock_client_rpc|send_client_rpc|send_client_\w+|send_subobject_client_rpc|\.send_\w+\(|replicate_actor_for_client|emit_queued_client_events|outbound\.push_back|sync_player_status|sync_player_state/;

/**
 * Runtime (`runtime.rs` StockServerRpc arm) special cases: names whose
 * balanced `if rpc_name == "X" { ... }` block returns `Ok(())` with no
 * outbound emission (noop) vs blocks that emit wire updates. Balanced-block
 * extraction (not a fixed window) so a long handler that sends client RPCs
 * before its final `return Ok(())` (e.g. `ServerRequestCreateNewPlayer`)
 * is credited, while a genuine early return is not.
 */
export function extractRuntimeSpecials(runtimeSrc: string): { noop: Set<string>; outbound: Set<string> } {
  const noop = new Set<string>();
  const outbound = new Set<string>();
  // Only a direct name test can unconditionally drop an RPC. A boolean
  // assignment followed by an unrelated guard is not a dispatch arm.
  for (const m of runtimeSrc.matchAll(/\bif\s+rpc_name\s*==\s*"\w+"(?:\s*\|\|\s*rpc_name\s*==\s*"\w+")*\s*\{/g)) {
    const block = extractBalanced(runtimeSrc, m.index! + m[0].length - 1) ?? "";
    for (const [,name] of m[0].matchAll(/"(\w+)"/g)) {
      if (OUTBOUND_TOKENS_RE.test(block)) outbound.add(name);
      else if (/^\{\s*return Ok\(\(\)\);\s*\}$/.test(block.trim())) noop.add(name);
    }
  }
  return { noop, outbound };
}

export interface WorldToolsHandler {
  mutates: boolean;
  emitsEvent: boolean;
  usesArgs: boolean;
  body: string;
}

/**
 * Parse `rpc_world_tools.rs` exact-name dispatch arms: `"Name" => { ... }`.
 * An honestly-live arm must reference the extracted wire args (`args.`),
 * mutate authoritative dispatcher state (`self.<map>` entry/insert/assign),
 * and construct a typed `WorldToolsClientEvent` for outbound emission.
 */
export function extractWorldToolsHandlers(worldToolsSrc: string): Map<string, WorldToolsHandler> {
  const out = new Map<string, WorldToolsHandler>();
  for (const m of worldToolsSrc.matchAll(/"([A-Za-z0-9_]+)"\s*=>\s*\{/g)) {
    const name = m[1] as string;
    if (!name.startsWith("Server")) continue;
    const braceIdx = worldToolsSrc.indexOf("{", m.index ?? 0);
    const body = braceIdx === -1 ? "" : extractBalanced(worldToolsSrc, braceIdx) ?? "";
    out.set(name, {
      mutates: /self\.[A-Za-z_][A-Za-z0-9_]*(?:\.[A-Za-z_][A-Za-z0-9_]*)?\s*(?:=|\+=|\.insert\(|\.push\(|\.entry\()/.test(body),
      emitsEvent: body.includes("WorldToolsClientEvent::"),
      usesArgs: /\bargs\b/.test(body),
      body,
    });
  }
  return out;
}

export interface WorldToolsRuntime {
  names: Set<string>;
  usesArgs: boolean;
  outbound: boolean;
}

/**
 * Runtime evidence for the world-tools families: the exact-name
 * `matches!(rpc_name, ...)` gate in `handle_world_tools_rpc` plus wire-arg
 * extraction (`PropValue::Bool/Int/Float/Str/Object` reads) and a real
 * outbound send (`send_stock_client_rpc`) in the same helper.
 */
export function extractWorldToolsRuntime(runtimeSrc: string): WorldToolsRuntime {
  const body = extractFnBody(runtimeSrc, "handle_world_tools_rpc") ?? "";
  const names = new Set<string>();
  const mm = body.indexOf("matches!");
  if (mm !== -1) {
    const open = body.indexOf("(", mm);
    const region = open === -1 ? "" : extractBalanced(body, open, "(", ")") ?? "";
    for (const q of region.matchAll(/"([A-Za-z0-9_]+)"/g)) names.add(q[1] as string);
  }
  return {
    names,
    usesArgs: /PropValue::(Bool|Int32|Int64|Float|Double|Str|Object|Name)/.test(body),
    outbound: body.includes("send_stock_client_rpc") || body.includes("set_actor_property"),
  };
}

/**
 * Honest `PendingRpc` evidence: a stock RPC earns `LIVE_WIRED` when its
 * typed `RpcRouter` registration (in `net_bridge.rs`) actually reads wire
 * args and queues a `PendingRpc::<Variant>`, AND the matching
 * `PendingRpc::<Variant>` arm in `runtime.rs` emits a real outbound wire
 * update (client RPC / property push / replication). The generic
 * `PendingRpc::StockServerRpc` variant is excluded — those names are
 * credited (or not) by the stock-dispatch paths above.
 */
export function extractPendingRpcLiveNames(netBridgeSrc: string, runtimeSrc: string): Set<string> {
  // name -> variants whose registration reads args
  const byName = new Map<string, Set<string>>();
  for (const {name, call} of registrationCalls(netBridgeSrc)) {
    const variants = [...call.matchAll(/PendingRpc::([A-Za-z0-9_]+)/g)]
      .map((m) => m[1] as string)
      .filter((v) => v !== "StockServerRpc");
    if (!variants.length) continue;
    const usesArgs = /\bargs\.(?:first|get|iter|len)\b|\bargs\[|match\s+args|match\s*\([^)]*\bargs\b|\]\s*=\s*args\b|\barg_i32_at\(args,/.test(call);
    if (!usesArgs) continue;
    const set = byName.get(name) ?? new Set<string>();
    for (const v of variants) set.add(v);
    byName.set(name, set);
  }
  if (!byName.size) return new Set();
  // A pending adjustment alone is only state. Trace it through the batch
  // that dispatches the request, consumes that value and sends the reply.
  const batch = extractFnBody(runtimeSrc, "process_rpc_batch") ?? "";
  const dispatch = extractFnBody(runtimeSrc, "dispatch_rpc_batch") ?? "";
  const replies = extractFnBody(runtimeSrc, "send_movement_replies") ?? "";
  const send = extractFnBody(runtimeSrc, "send_client_adjustment") ?? "";
  // SendClientAdjustment: sends while the pending TimeStamp is positive, then clears it.
  const sendsAdjustment = /self\.process_rpc_batch\(pending_rpcs,/.test(runtimeSrc) &&
    // Order matters, not adjacency: other per-batch steps may run between dispatch and reply.
    /self\.dispatch_rpc_batch\(rpcs,\s*now\)\?;[\s\S]*?self\.send_movement_replies\(\)/.test(batch) &&
    /self\.dispatch_pending_rpc\(rpc,\s*now\)/.test(dispatch) &&
    /\bsend_client_adjustment\([^;]*&mut\s+player\.prediction\s*,?\s*\)/.test(replies) &&
    /0\.0\s*<\s*data\.pending_adjustment\.time_stamp\b/.test(send) &&
    /\.send_subobject_client_rpc\(/.test(send) &&
    /data\.pending_adjustment\.time_stamp\s*=\s*0\.0\s*;/.test(send);
  const respawn = extractFnBody(runtimeSrc, "respawn_survivor") ?? "";
  // variant -> runtime arm body emits outbound?
  const armOutbound = new Map<string, boolean>();
  for (const m of runtimeSrc.matchAll(/PendingRpc::([A-Za-z0-9_]+)(?:\s*\{[^}]*\})?\s*(?:\|[^=]*)?=>\s*\{/g)) {
    const variant = m[1] as string;
    const braceIdx = runtimeSrc.indexOf("{", (m.index ?? 0) + m[0].length - 1);
    if (braceIdx === -1) continue;
    const body = extractBalanced(runtimeSrc, braceIdx) ?? "";
    if (OUTBOUND_TOKENS_RE.test(body) ||
        // Movement handlers record the pending adjustment inside ark-movement's server_move.
        (sendsAdjustment && (/\.prediction\.pending_adjustment\s*=\s*(?:Some\(|ack\b)/.test(body) ||
          /\.handle_(?:mounted_)?server_move\(/.test(body))) ||
        (/self\.respawn_survivor\(/.test(body) && OUTBOUND_TOKENS_RE.test(respawn))) armOutbound.set(variant, true);
    else if (!armOutbound.has(variant)) armOutbound.set(variant, false);
  }
  const live = new Set<string>();
  for (const [name, variants] of byName) {
    for (const v of variants) if (armOutbound.get(v)) live.add(name);
  }
  return live;
}

const HARDCODED_RULES: Array<{ test: RegExp; token: RegExp; label: string }> = [
  {
    test: /Engram/i,
    token: /let cost = 3i?32;/,
    label: "flat `let cost = 3` engram-point cost (gameplay_world::unlock_engram), not the stock engram cost table",
  },
  {
    test: /CraftItem|MakeRecipe/i,
    token: /survival_recipe_for\s*\(/,
    label: "hardcoded `survival_recipe_for` survival-only recipe table (gameplay_world::craft_item_by_class)",
  },
  {
    test: /Melee|RequestAttack/i,
    token: /rng\.next_u64\(\)\s*%\s*4/,
    label: "`rng % 4` beach-harvest table (gameplay_world::perform_melee_or_harvest), not target-driven harvest",
  },
];

export interface ClassifyContext {
  layoutNames: Set<string>;
  explicitOther: ExplicitOther;
  registrations: Registrations;
  arms: Map<string, CategoryArm>;
  preDispatch: Set<string>;
  runtimeNoop: Set<string>;
  runtimeOutbound: Set<string>;
  worldTools: Map<string, WorldToolsHandler>;
  worldToolsRuntime: WorldToolsRuntime;
  pendingRpcLive: Set<string>;
  allServerSource: string;
}

export function buildClassifyContext(input: {
  effectiveRpcs: EffectiveRpc[];
  netBridgeSrc: string;
  runtimeSrc: string;
  worldToolsSrc?: string;
  allServerSource: string;
}): ClassifyContext {
  const runtime = extractRuntimeSpecials(input.runtimeSrc);
  return {
    layoutNames: new Set(input.effectiveRpcs.filter((r) => r.name.startsWith("Server")).map((r) => r.name)),
    explicitOther: parseExplicitOther(input.netBridgeSrc),
    registrations: extractRegistrations(input.netBridgeSrc),
    arms: extractCategoryArms(input.netBridgeSrc),
    preDispatch: extractPreDispatchNames(input.netBridgeSrc),
    runtimeNoop: runtime.noop,
    runtimeOutbound: runtime.outbound,
    worldTools: extractWorldToolsHandlers(input.worldToolsSrc ?? ""),
    worldToolsRuntime: extractWorldToolsRuntime(input.runtimeSrc),
    pendingRpcLive: extractPendingRpcLiveNames(input.netBridgeSrc, input.runtimeSrc),
    allServerSource: input.allServerSource,
  };
}

export function classifyRpc(cls: string, name: string, ctx: ClassifyContext): RpcVerdict {
  const category = classifyServerRpcName(name);
  const done = (classification: RpcClassification, evidence: string[]): RpcVerdict => ({
    cls,
    name,
    area: areaOf(cls, name),
    classification,
    category,
    evidence,
  });

  if (!ctx.layoutNames.has(name)) {
    return done("MISSING_FROM_LAYOUT", [`${name} absent from effective gen_layouts.rs + stock_layouts.rs RPC tables`]);
  }
  if (ctx.registrations.noop.has(name) && !ctx.registrations.real.has(name)) {
    return done("NOOP_OR_DROPPED", [`registered with empty closure |_ctx, _args| Ok(()) in net_bridge.rs RpcRouter`]);
  }
  if (ctx.runtimeNoop.has(name)) {
    return done("NOOP_OR_DROPPED", [`runtime.rs StockServerRpc arm returns Ok(()) immediately for ${name}`]);
  }
  for (const rule of HARDCODED_RULES) {
    if (rule.test.test(name) && rule.token.test(ctx.allServerSource)) {
      return done("HARDCODED_STUB", [rule.label]);
    }
  }

  // World-tools dispatcher (`rpc_world_tools.rs`): LIVE only when the
  // exact-name arm mutates authoritative state from extracted wire args,
  // constructs a typed outbound event, AND `runtime.rs` both gates the
  // name in its stock-dispatch helper (with arg extraction) and emits a
  // real outbound client RPC — or the name has a balanced runtime stock
  // block emitting wire updates (e.g. `ServerRequestCreateNewPlayer`).
  // A noop Router registration above still wins: the generic stock route
  // never reaches the runtime for such names, so they stay dropped.
  const wt = ctx.worldTools.get(name);
  if (wt) {
    const runtimeWired =
      (ctx.worldToolsRuntime.names.has(name) && ctx.worldToolsRuntime.usesArgs && ctx.worldToolsRuntime.outbound) ||
      ctx.runtimeOutbound.has(name);
    // Wire-arg extraction is satisfied by the arm consuming `args` or by
    // the runtime helper extracting typed PropValues for every gated name
    // before dispatch (zero-param stock RPCs like `ServerShowMapOnly`
    // legitimately consume none).
    const argEvidence = wt.usesArgs || ctx.worldToolsRuntime.usesArgs;
    if (wt.mutates && wt.emitsEvent && argEvidence && runtimeWired) {
      return done("LIVE_WIRED", [
        "rpc_world_tools.rs exact-name arm extracts typed wire args, mutates authoritative dispatcher state, and constructs a WorldToolsClientEvent",
        "runtime.rs StockServerRpc world-tools dispatch extracts PropValues and sends outbound stock client RPC(s) (send_stock_client_rpc)",
      ]);
    }
    if (wt.mutates && wt.emitsEvent) {
      return done("STATE_ONLY", [
        "rpc_world_tools.rs arm mutates dispatcher state and constructs an outbound event, but no runtime.rs stock-dispatch emission traced to this name",
      ]);
    }
    return done("NOOP_OR_DROPPED", [
      "rpc_world_tools.rs arm exists but does not both mutate state from wire args and construct an outbound WorldToolsClientEvent",
    ]);
  }

  // Typed PendingRpc path: registration reads wire args -> runtime arm
  // emits a real outbound wire update.
  if (ctx.pendingRpcLive.has(name)) {
    return done("LIVE_WIRED", [
      "net_bridge.rs RpcRouter registration extracts wire args and queues a typed PendingRpc",
      "Runtime dispatch reaches an outbound client RPC or replication update directly or through its reply handler",
    ]);
  }

  const typedReal = ctx.registrations.real.has(name);
  const arm = ctx.arms.get(category);

  if (category === "Bp") {
    return done("LIVE_WIRED", [
      "runtime.rs Bp branch extracts wire args (MultiUse UseIndex / NetExecCommand 10-field decode)",
      "runtime.rs emits queued client events after Bp bridge execution",
    ]);
  }
  if (category === "Other") {
    if (ctx.preDispatch.has(name)) {
      return done("LIVE_WIRED", [
        "handle_stock_rpc pre-dispatch block for this name extracts args and pushes outbound client events",
      ]);
    }
    if (ctx.runtimeOutbound.has(name)) {
      return done("LIVE_WIRED", [`runtime.rs special case for ${name} writes actor properties / sends client RPCs`]);
    }
    if (typedReal) {
      return done("STATE_ONLY", [
        "explicit-other typed RpcRouter route queues PendingRpc / records connection state from wire args; no outbound Client*/set_*_property emission traced to this name",
      ]);
    }
    return done("NOOP_OR_DROPPED", [
      "classifies to ServerRpcCategory::Other and lands in `ServerRpcCategory::Other => 0` in handle_stock_rpc",
    ]);
  }

  // Dispatcher categories (Inventory / Structure / Combat / DinoCluster / TribeSocial).
  if (typedReal && !arm) {
    return done("STATE_ONLY", ["typed RpcRouter route exists but no category arm traced"]);
  }
  if (arm && arm.tokens.length > 0) {
    const matched = arm.tokens.some((t) => name.includes(t) || name === t);
    if (!matched) {
      if (typedReal) {
        return done("STATE_ONLY", [
          "no sub-condition in the category arm matches this name (falls to None); a typed RpcRouter route still records it",
        ]);
      }
      return done("NOOP_OR_DROPPED", [
        `no sub-condition in the ${category} category arm matches this name; falls through to None => 0`,
      ]);
    }
    if (arm.usesArgs && arm.pushesOutbound) {
      return done("LIVE_WIRED", [
        `${category} arm extracts positional wire args (arg_*_at / guid resolution)`,
        `${category} arm dispatches and pushes OutboundClientEvent(s) to the client`,
      ]);
    }
    return done("STATE_ONLY", [
      `${category} arm matches and extracts args but no outbound.push_back traced in the arm`,
    ]);
  }
  if (typedReal) {
    return done("STATE_ONLY", ["typed RpcRouter route records wire args; no category-arm outbound traced"]);
  }
  return done("STATE_ONLY", [`${category} route mutates live dispatcher state; no outbound traced to this name`]);
}

export {
  CRITICAL_SUBOBJECTS,
  buildReplicatedVerdict,
  parseConstStrArrays,
  parseGenFields,
  propNamesFromExpr,
  scanAttachSites,
  scanPropWrites,
  splitTopLevelArgs,
  stripTestModule,
  type AttachSite,
  type CriticalSubobject,
  type PropWrite,
} from "./server-ledger-replicated.ts";
import { buildReplicatedVerdict, parseGenFields, scanAttachSites, scanPropWrites } from "./server-ledger-replicated.ts";

// ---------------------------------------------------------------------------
// PDB denominator (optional; offline fallback to layouts)
// ---------------------------------------------------------------------------

export interface PdbDenominator {
  serverEntries: Array<{ cls: string; name: string }>;
  clientMulticastCount: number;
  rpcClasses: number;
  replicatedClasses: string[];
}

function findClientPdb(): string | null {
  const candidates = [process.env.ARK_DIR, DEFAULT_GAME, join(homedir(), ".openark", "ase-dev", "ARK")].filter(
    (x): x is string => Boolean(x),
  );
  for (const base of candidates) {
    const p = join(base, "ShooterGame", "Binaries", "Win64", "ShooterGame.pdb");
    if (existsSync(p)) return p;
  }
  return null;
}

function stripCppPrefix(cls: string): string {
  return cls.replace(/^[AUF]/, "");
}

export function parsePdbSearchOutput(implOut: string): { serverEntries: Array<{ cls: string; name: string }>; clientMulticastCount: number; rpcClasses: number } {
  const serverEntries: Array<{ cls: string; name: string }> = [];
  const seen = new Set<string>();
  const classes = new Set<string>();
  let clientMulticastCount = 0;
  for (const line of implOut.split(/\r?\n/)) {
    const m = line.match(/(\?[A-Za-z0-9_]+_Implementation@[A-Za-z0-9_]+@@[A-Za-z0-9_@$?]+)/);
    if (!m) continue;
    const d = demangleMsvcRpc(m[1] as string);
    if (!d) continue;
    if (d.fn.startsWith("Server")) {
      const cls = stripCppPrefix(d.cls);
      const key = `${cls}::${d.fn}`;
      classes.add(cls);
      if (!seen.has(key)) {
        seen.add(key);
        serverEntries.push({ cls, name: d.fn });
      }
    } else if (d.fn.startsWith("Client") || d.fn.startsWith("Multicast")) {
      clientMulticastCount++;
      classes.add(stripCppPrefix(d.cls));
    }
  }
  return { serverEntries, clientMulticastCount, rpcClasses: classes.size };
}

export function parseGlrpOutput(out: string): string[] {
  const classes = new Set<string>();
  for (const m of out.matchAll(/GetLifetimeReplicatedProps@([A-Za-z0-9_]+)@@/g)) {
    classes.add(stripCppPrefix(m[1] as string));
  }
  return [...classes].sort();
}

export function scanPdbDenominator(): PdbDenominator | null {
  if (!findClientPdb()) return null;
  const run = (arg: string): string => {
    const proc = Bun.spawnSync([process.execPath, join(REPO, "tools", "openark.ts"), "pdb", "client", "search", arg], {
      cwd: REPO,
      stdout: "pipe",
      stderr: "pipe",
    });
    if (proc.exitCode !== 0) return "";
    return proc.stdout.toString();
  };
  const impl = parsePdbSearchOutput(run("_Implementation"));
  if (!impl.serverEntries.length) return null;
  return {
    serverEntries: impl.serverEntries,
    clientMulticastCount: impl.clientMulticastCount,
    rpcClasses: impl.rpcClasses,
    replicatedClasses: parseGlrpOutput(run("GetLifetimeReplicatedProps")),
  };
}

// ---------------------------------------------------------------------------
// Ledger assembly
// ---------------------------------------------------------------------------

export interface LedgerInputs {
  effectiveRpcs: EffectiveRpc[];
  repCmds: RepCmd[];
  genFields: Map<string, string[]>;
  denominator: Array<{ cls: string; name: string }> | null;
  clientMulticastCount: number | null;
  rpcClasses: number | null;
  pdbReplicatedClasses: string[];
  netBridgeSrc: string;
  runtimeSrc: string;
  serverFiles: SourceFile[];
  netFiles: SourceFile[];
}

export function buildLedgerFromInputs(inputs: LedgerInputs, startedAt = Date.now()): Ledger {
  const allServerSource = [...inputs.serverFiles, ...inputs.netFiles].map((f) => f.text).join("\n");
  const ctx = buildClassifyContext({
    effectiveRpcs: inputs.effectiveRpcs,
    netBridgeSrc: inputs.netBridgeSrc,
    runtimeSrc: inputs.runtimeSrc,
    worldToolsSrc: inputs.serverFiles.find((f) => f.file.endsWith("rpc_world_tools.rs"))?.text ?? "",
    allServerSource,
  });

  let entries: Array<{ cls: string; name: string }>;
  if (inputs.denominator && inputs.denominator.length) {
    entries = inputs.denominator;
  } else {
    const seen = new Set<string>();
    entries = [];
    for (const r of inputs.effectiveRpcs) {
      if (!r.name.startsWith("Server")) continue;
      const key = `${r.cls}::${r.name}`;
      if (seen.has(key)) continue;
      seen.add(key);
      entries.push({ cls: r.cls, name: r.name });
    }
  }

  const rpcs = entries.map((e) => classifyRpc(e.cls, e.name, ctx));
  const counts = Object.fromEntries(RPC_CLASSIFICATIONS.map((c) => [c, 0])) as Record<RpcClassification, number>;
  for (const r of rpcs) counts[r.classification]++;

  const writes = scanPropWrites([...inputs.serverFiles, ...inputs.netFiles]);
  const attachSites = scanAttachSites([...inputs.serverFiles, ...inputs.netFiles]);
  const replicated = buildReplicatedVerdict(
    inputs.repCmds,
    inputs.genFields,
    writes,
    attachSites,
    inputs.pdbReplicatedClasses,
  );

  return {
    denominatorSource: inputs.denominator?.length ? "pdb" : "layouts",
    pdbAvailable: Boolean(inputs.denominator?.length),
    elapsedMs: Date.now() - startedAt,
    rpcs,
    counts,
    totalServerRpcs: rpcs.length,
    pdbClientMulticastRpcs: inputs.clientMulticastCount,
    pdbRpcClasses: inputs.rpcClasses,
    replicated,
  };
}

/** A Rust module file plus every production submodule it declares (`mod x;`, `pub(crate) mod x;`),
 *  recursively, never `#[cfg(test)]` ones. Only one level was read before, so splitting
 *  net_bridge/dispatchers.rs into submodules dropped its RPC registrations from the ledger. */
export function moduleTreeSource(files: SourceFile[], rootFile: string): string {
  const byPath = new Map(files.map((f) => [f.file, f.text]));
  const out: string[] = [];
  const seen = new Set<string>();
  const visit = (file: string) => {
    const text = byPath.get(file);
    if (text === undefined || seen.has(file)) return;
    seen.add(file);
    out.push(text);
    const dir = /\/(mod|lib|main)\.rs$/.test(file) ? file.slice(0, file.lastIndexOf("/")) : file.slice(0, -3);
    const production = text.replace(/^\s*#\[cfg\(test\)\]\s*(?:pub(?:\([^)]*\))?\s+)?mod\s+\w+\s*;/gm, "");
    for (const [, name] of production.matchAll(/^\s*(?:pub(?:\([^)]*\))?\s+)?mod\s+(\w+)\s*;/gm)) {
      visit(byPath.has(`${dir}/${name}.rs`) ? `${dir}/${name}.rs` : `${dir}/${name}/mod.rs`);
    }
  };
  visit(rootFile);
  return out.join("\n");
}

export function readRsDir(dir: string): SourceFile[] {
  const out: SourceFile[] = [];
  for (const entry of readdirSync(dir, { withFileTypes: true }).sort((a, b) => a.name.localeCompare(b.name))) {
    const p = join(dir, entry.name);
    if (entry.isDirectory()) {
      out.push(...readRsDir(p));
    } else if (entry.name.endsWith(".rs") && entry.name !== "tests.rs" && !entry.name.endsWith("_tests.rs")) {
      out.push({
        file: relative(REPO, p).replace(/\\/g, "/"),
        text: readFileSync(p, "utf8"),
      });
    }
  }
  return out;
}

export function buildLedger(opts: { usePdb?: boolean } = {}): Ledger {
  const startedAt = Date.now();
  const genSrc = readFileSync(GEN_LAYOUTS, "utf8");
  const replicatedSrc = existsSync(GEN_REPLICATED) ? readFileSync(GEN_REPLICATED, "utf8") : "";
  const stockSrc = readFileSync(STOCK_LAYOUTS, "utf8");
  const { rpcs: effectiveRpcs } = parseEffectiveRpcs(genSrc, stockSrc);
  const repCmds = parseStockRepCmds(stockSrc);
  const genFields = parseGenFields(genSrc, replicatedSrc);
  const serverFiles = readRsDir(SERVER_SRC);
  const netFiles = readRsDir(SERVER_NET_SRC);
  // Registrations and dispatch helpers live in declared submodules at any depth
  // (net_bridge/dispatchers/stock_rpc.rs). A file split must not hide them.
  const netBridgeSrc = moduleTreeSource(serverFiles, "games/evolved/ark-server/src/net_bridge.rs");
  const runtimeSrc = moduleTreeSource(serverFiles, "games/evolved/ark-server/src/runtime.rs");

  const pdb = opts.usePdb === false ? null : scanPdbDenominator();
  return buildLedgerFromInputs(
    {
      effectiveRpcs,
      repCmds,
      genFields,
      denominator: pdb ? pdb.serverEntries : null,
      clientMulticastCount: pdb ? pdb.clientMulticastCount : null,
      rpcClasses: pdb ? pdb.rpcClasses : null,
      pdbReplicatedClasses: pdb ? pdb.replicatedClasses : [],
      netBridgeSrc,
      runtimeSrc,
      serverFiles,
      netFiles,
    },
    startedAt,
  );
}

// ---------------------------------------------------------------------------
// CLI
// ---------------------------------------------------------------------------

function pct(n: number, total: number): string {
  return total === 0 ? "0.0%" : `${((n / total) * 100).toFixed(1)}%`;
}

export function formatScoreboard(ledger: Ledger, opts: { category?: string; only?: string }): string {
  const lines: string[] = [];
  const srcNote =
    ledger.denominatorSource === "pdb"
      ? `PDB denominator (ShooterGame.pdb _Implementation scan; ${ledger.pdbRpcClasses} RPC classes, ${ledger.pdbClientMulticastRpcs} Client*/Multicast*)`
      : "layout denominator (no local ShooterGame.pdb; gen_layouts.rs + stock_layouts.rs)";
  lines.push(`server-ledger: ${ledger.totalServerRpcs} Server* RPCs (${srcNote}) in ${ledger.elapsedMs}ms`);
  for (const c of RPC_CLASSIFICATIONS) {
    lines.push(`  ${c.padEnd(20)} ${String(ledger.counts[c]).padStart(4)} (${pct(ledger.counts[c], ledger.totalServerRpcs)})`);
  }
  const live = ledger.counts.LIVE_WIRED;
  lines.push(`  LIVE_WIRED share: ${pct(live, ledger.totalServerRpcs)} of true denominator (not layout count)`);

  const missingByCls = new Map<string, string[]>();
  for (const r of ledger.rpcs) {
    if (r.classification !== "MISSING_FROM_LAYOUT") continue;
    const a = missingByCls.get(r.cls) ?? [];
    a.push(r.name);
    missingByCls.set(r.cls, a);
  }
  const topMissing = [...missingByCls.entries()].sort((a, b) => b[1].length - a[1].length).slice(0, 12);
  if (topMissing.length) {
    lines.push("top missing-by-class (MISSING_FROM_LAYOUT):");
    for (const [cls, names] of topMissing) lines.push(`  ${cls}: ${names.length} — ${names.slice(0, 6).join(", ")}${names.length > 6 ? ", …" : ""}`);
  }

  const rep = ledger.replicated;
  lines.push(
    `replicated: ${rep.totalFields} fields across ${rep.classes.length} classes, ${rep.writtenFields} written by-name; ` +
      `PDB GetLifetimeReplicatedProps classes=${rep.pdbReplicatedClasses.length || "n/a"}, missing-from-layouts=${rep.pdbClassesMissingFromLayouts.length}` +
      (rep.pdbClassesMissingFromLayouts.length ? ` (${rep.pdbClassesMissingFromLayouts.slice(0, 12).join(", ")})` : ""),
  );
  for (const c of rep.classes) {
    lines.push(`  ${c.cls}: ${c.writtenFields}/${c.totalFields} written, specific ${c.specificWritten}/${c.specificFields}, constant-only=[${c.constantOnlyProps.join(", ")}]`);
  }
  if (rep.neverAttachedCritical.length) {
    lines.push("never-attached / never-written critical:");
    for (const n of rep.neverAttachedCritical) lines.push(`  ${n.cls} :: ${n.token} (${n.kind})`);
  }
  const fc = rep.fieldClassification;
  const unwrittenTotal = Object.values(fc.byClass).reduce((a, b) => a + b, 0) + fc.unclassified.length;
  lines.push(
    `field classification (${unwrittenTotal} unwritten specific): DEFAULT_CORRECT=${fc.byClass.DEFAULT_CORRECT} CONSTANT=${fc.byClass.CONSTANT} CLIENT_IRRELEVANT=${fc.byClass.CLIENT_IRRELEVANT} REAL_MISSING=${fc.byClass.REAL_MISSING} UNCLASSIFIED=${fc.unclassified.length}`,
  );
  const owners = Object.entries(fc.byOwner).sort((a, b) => b[1] - a[1]);
  if (owners.length) lines.push(`  REAL_MISSING by owner: ${owners.map(([o, n]) => `${o}=${n}`).join(" ")}`);
  if (fc.unclassified.length) {
    lines.push("UNCLASSIFIED unwritten fields (classify in tools/replicated-field-classification.ts):");
    for (const u of fc.unclassified.slice(0, 40)) lines.push(`  ${u.cls}::${u.field}`);
    if (fc.unclassified.length > 40) lines.push(`  … +${fc.unclassified.length - 40} more`);
  }

  const filtered = ledger.rpcs.filter(
    (r) =>
      (!opts.category || r.area === opts.category) && (!opts.only || r.classification === opts.only),
  );
  if (opts.category || opts.only) {
    lines.push(`filtered (${filtered.length}):`);
    for (const r of filtered.slice(0, 80)) lines.push(`  ${r.classification.padEnd(20)} ${r.cls}::${r.name} — ${r.evidence[0] ?? ""}`);
    if (filtered.length > 80) lines.push(`  … +${filtered.length - 80} more (use --json)`);
  }
  return lines.join("\n");
}

export function main(argv: string[]): number {
  const json = argv.includes("--json");
  let category: string | undefined;
  let only: string | undefined;
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i] as string;
    if (a === "--category") category = argv[++i];
    else if (a.startsWith("--category=")) category = a.slice("--category=".length);
    else if (a === "--only") only = argv[++i];
    else if (a.startsWith("--only=")) only = a.slice("--only=".length);
    else if (a === "--json" || a === "--help" || a === "-h") continue;
    else {
      console.error(`server-ledger: unknown argument "${a}" (usage: server-ledger [--json] [--category <area>] [--only <classification>])`);
      return 2;
    }
  }
  if (only && !RPC_CLASSIFICATIONS.includes(only as RpcClassification)) {
    console.error(`server-ledger: --only must be one of ${RPC_CLASSIFICATIONS.join("|")}`);
    return 2;
  }
  const ledger = buildLedger();
  if (json) {
    const out = { ...ledger };
    if (category || only) {
      out.rpcs = ledger.rpcs.filter(
        (r) => (!category || r.area === category) && (!only || r.classification === only),
      );
    }
    console.log(JSON.stringify(out, null, 1));
  } else {
    console.log(formatScoreboard(ledger, { category, only }));
  }
  // Fail CI when a replicated field appears without a classification entry:
  // new fields must be classified from stock decompile/capture evidence first.
  return ledger.replicated.fieldClassification.unclassified.length ? 1 : 0;
}

if (import.meta.main) {
  process.exit(main(process.argv.slice(2)));
}
