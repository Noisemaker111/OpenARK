// player.ts — A stand-in survivor that does what a real player does, the way a client asks the server:
// ARK's own ServerRequestPlaceStructure (through the controller's StructurePlacer), ServerCraftItem,
// and ServerMultiUse, standing in reach, facing the target and spacing calls past ARK's per-controller
// throttles. Scenarios use it; `openark sim place|craft|use` are the same calls from the shell.
// (A worker disassembled placement, guessed a craft throttle and ran 3 full scenarios to learn the
// use distance and aim, Dec 14: those facts live here now.)
import type { ObjRef, SimClient, Vec3 } from "./rpc.ts";
import { connectTestmap } from "./harness.ts";
import { getFlag } from "./runner.ts";

export const PC_CLASS = "/Game/PrimalEarth/CoreBlueprints/PlayerControllerBlueprint.PlayerControllerBlueprint_C";
export const PAWN_CLASS = "/Game/PrimalEarth/CoreBlueprints/PlayerPawnTest_Male.PlayerPawnTest_Male_C";
/** The team stand-in survivors play on unless told otherwise. */
export const SIM_TEAM = 50_085;
/** ServerMultiUse indices on a structure (ARK 4.5 `EMultiUseActions`, checked on stacked structures Dec 14). */
export const USE = { demolish: 201, pickup: 203 } as const;
/** How far in front of a structure a survivor stands to use it (cm, sideways). */
export const USE_REACH_CM = 200;
/** A placed structure's base sits this far below the survivor's capsule centre. */
export const STAND_HEIGHT_CM = 80;
/** `EMovementMode::MOVE_Walking`: the survivor stands on the floor. */
export const MOVE_WALKING = 1;
/** Farther than this (cm, sideways) from a spot, the survivor walks up to it before placing or
 *  using (ARK placed forges 500 cm to the side of a survivor that never moved, Dec 14). */
export const PLACE_REACH_CM = 500;
/** ARK drops a placement or multi-use request that comes within ~1 s of the last from one controller. */
export const THROTTLE_S = 1;

const short = (cls: string) => cls.split(".").pop()!;

type Ref = { ptr: string; name: string; class: string };

/** Yaw (deg) and pitch (deg) that look from `from` at `to`. */
export function lookAt(from: Vec3, to: Vec3): { yaw: number; pitch: number } {
  const dx = to[0] - from[0];
  const dy = to[1] - from[1];
  const dz = to[2] - from[2];
  const yaw = (Math.atan2(dy, dx) * 180) / Math.PI;
  const pitch = (Math.atan2(dz, Math.hypot(dx, dy)) * 180) / Math.PI;
  return { yaw: Math.round(yaw * 100) / 100, pitch: Math.round(pitch * 100) / 100 };
}

/** Where a survivor stands to use a structure at `target`: `reach` cm back along the line from
 *  `from` (or along -X), at standing height above the structure's base. */
export function standPoint(target: Vec3, from: Vec3 | null, reach = USE_REACH_CM): Vec3 {
  let dx = from ? from[0] - target[0] : -1;
  let dy = from ? from[1] - target[1] : 0;
  const len = Math.hypot(dx, dy);
  if (len < 1) {
    dx = -1;
    dy = 0;
  } else {
    dx /= len;
    dy /= len;
  }
  return [target[0] + dx * reach, target[1] + dy * reach, target[2] + STAND_HEIGHT_CM];
}

/** Reads every element of a `TArray` property through indexed reads (works for any length). */
export async function readArray<T = unknown>(c: SimClient, target: string, prop: string, fields: string[] = []): Promise<Array<{ i: number; v: Record<string, T> }>> {
  const n = (await c.getProp<number>(target, `${prop}.length`)) ?? 0;
  const out: Array<{ i: number; v: Record<string, T> }> = [];
  for (let start = 0; start < n; start += 64) {
    const idx = Array.from({ length: Math.min(64, n - start) }, (_, k) => start + k);
    const paths = idx.flatMap((i) => [`${prop}[${i}]`, ...fields.map((f) => `${prop}[${i}].${f}`)]);
    const v = await c.getProps<Record<string, T>>(target, paths);
    for (const i of idx) {
      const row: Record<string, T> = { "": v[`${prop}[${i}]`]! };
      for (const f of fields) row[f] = v[`${prop}[${i}].${f}`]!;
      out.push({ i, v: row });
    }
  }
  return out;
}

/** Items of one class in an inventory: total quantity and the first item's id (non-blueprints only
 *  unless `blueprint`). A station's built-in engram entries are never counted: crafting from one needs
 *  the survivor to know the engram (a smithy lists ~200 of them). */
export async function inventoryOf(c: SimClient, inv: string, itemCls: string, blueprint = false) {
  // Crafting adds and removes items while this reads; a read that runs past the end starts over.
  for (let attempt = 0; ; attempt++) {
    try {
      const rows = await readArray<unknown>(c, inv, "InventoryItems", ["ItemQuantity", "bIsBlueprint", "bIsEngram", "ItemID.ItemID1", "ItemID.ItemID2"]);
      let total = 0;
      let id: [number, number] | null = null;
      for (const r of rows) {
        const it = r.v[""] as Ref | null;
        if (it?.class !== short(itemCls) || Boolean(r.v.bIsBlueprint) !== blueprint || r.v.bIsEngram) continue;
        total += Number(r.v.ItemQuantity ?? 0);
        id ??= [Number(r.v["ItemID.ItemID1"]), Number(r.v["ItemID.ItemID2"])];
      }
      return { total, id };
    } catch (e) {
      if (attempt >= 4 || !String(e).includes("out of bounds")) throw e;
    }
  }
}

export interface Survivor {
  pc: string;
  pawn: string;
  inv: string;
  /** Where the survivor stands now. */
  at: () => Promise<Vec3>;
  /** Places one `itemCls` from the survivor's inventory at `loc`; returns the structure actor ARK made or stacked into. */
  place: (itemCls: string, loc: Vec3) => Promise<{ actor: string; at: Vec3; class: string; box: string }>;
  /** Puts `n` crafts of `itemCls` in `station`'s queue (blueprint and resources handed to the station first unless `give: false`). */
  craft: (station: string, itemCls: string, n: number, opts?: { give?: boolean }) => Promise<{ station: string; inv: string; queued: number; blueprint: [number, number] }>;
  /** Stands in reach of `actor`, faces it, waits out the throttle and asks ARK for multi-use `index`. */
  use: (actor: string, index: number) => Promise<{ actor: string; index: number; gone: boolean; from: Vec3 }>;
  /** Teleports the survivor to `loc`, facing `face` when given. */
  moveTo: (loc: Vec3, face?: Vec3) => Promise<void>;
  destroy: () => Promise<void>;
}

/** Pointer, name, class and location of `actor` (`0x..` ptr or actor name). */
export async function locate(c: SimClient, actor: string): Promise<{ actor: string; at: Vec3; class: string; name: string }> {
  const d = await c.describe(actor);
  if (!d.valid || !d.location) throw new Error(`${actor} (${d.name}) is not a live actor with a location`);
  return { actor: d.actor, at: d.location, class: d.class, name: d.name };
}

/** Whether an actor of that name is still in the world (never dereferences a destroyed one's pointer). */
export async function stillThere(c: SimClient, name: string): Promise<boolean> {
  return (await c.findActors({ name, limit: 1000 })).actors.some((a) => a.name === name);
}

/** Spawns a possessed survivor at `at` on `team` that places, crafts and uses the way a client does.
 *  Each call makes a fresh one: a survivor that crafted at stations stopped getting multi-use (Dec 14). */
export async function spawnSurvivor(c: SimClient, at: Vec3, opts: { team?: number; cleanup?: (fn: () => Promise<void>) => void } = {}): Promise<Survivor> {
  const team = opts.team ?? SIM_TEAM;
  const pc = await c.spawn(PC_CLASS, { location: at });
  const pawn = await c.spawn(PAWN_CLASS, { location: at });
  let alive = true;
  const destroy = async () => {
    if (!alive) return;
    alive = false;
    await c.destroy(pawn.actor).catch(() => undefined);
    await c.destroy(pc.actor).catch(() => undefined);
  };
  opts.cleanup?.(destroy);
  await c.callUFunc(pc.actor, "Possess", [pawn.actor]);
  await c.setProp(pc.actor, "TargetingTeam", team);
  await c.setProp(pawn.actor, "TargetingTeam", team);
  // The controller makes its StructurePlacer a few ticks after it possesses a pawn.
  let placer: string | null = null;
  for (let waited = 0; waited < 10 && !placer; waited++) {
    await c.stepTicks({ seconds: 0.5 }, 30_000);
    placer = (await c.getProp<Ref | null>(pc.actor, "StructurePlacer"))?.ptr ?? null;
  }
  if (!placer) throw new Error("the stand-in controller never made its StructurePlacer");
  const inv = (await c.getProp<Ref>(pawn.actor, "MyInventoryComponent")).ptr;
  // ServerRequestPlaceStructure takes an index into the placer's list, not a class.
  const placeIndex = new Map<string, number>();
  for (const r of await readArray<Ref | null>(c, placer, "PlaceableStructures")) if (r.v[""]) placeIndex.set((r.v[""] as Ref).name, r.i);

  let lastServerCall = 0;
  const spaced = async () => {
    const since = (performance.now() - lastServerCall) / 1000;
    if (lastServerCall && since < THROTTLE_S) await c.stepTicks({ seconds: THROTTLE_S }, 30_000);
    lastServerCall = performance.now();
  };
  const here = async (): Promise<Vec3> => (await locate(c, pawn.actor)).at;
  const movement = (await c.getProp<Ref | null>(pawn.actor, "CharacterMovement"))?.ptr ?? null;
  const moveTo = async (loc: Vec3, face?: Vec3) => {
    const { yaw, pitch } = face ? lookAt(loc, face) : { yaw: 0, pitch: 0 };
    await c.teleport(pawn.actor, loc, [0, yaw, 0]);
    await c.setProp(pc.actor, "ControlRotation", [pitch, yaw, 0]);
    // A teleported survivor settles onto the floor first; ARK refuses to place while it falls, and
    // one teleported past a ledge falls for kilometres (22016 -> 1115 in 3 s on TheIsland, Dec 14).
    let mode = MOVE_WALKING;
    for (let i = 0; i < 12; i++) {
      await c.stepTicks({ seconds: 0.25 }, 30_000);
      mode = movement ? await c.getProp<number>(movement, "MovementMode") : MOVE_WALKING;
      if (mode === MOVE_WALKING) return;
    }
    const at = await here();
    throw new Error(`the survivor did not land at ${loc.slice(0, 2).map(Math.round).join(",")} (movement mode ${mode}, now at z ${Math.round(at[2])}): no floor at that height there`);
  };
  /** Looks at `target`; walks up first (keeping its own height) only when it is out of `reach`.
   *  In reach it only turns its view: a teleport, even in place, wakes the movement, and a
   *  survivor spawned in the air (scenarios build there) then falls instead of placing. */
  const approach = async (target: Vec3, reach: number): Promise<Vec3> => {
    const me = await here();
    if (Math.hypot(target[0] - me[0], target[1] - me[1]) <= reach) {
      const { yaw, pitch } = lookAt(me, target);
      await c.setProp(pc.actor, "ControlRotation", [pitch, yaw, 0]);
      return me;
    }
    const sp = standPoint(target, me);
    sp[2] = me[2];
    await moveTo(sp, target);
    return here();
  };

  const place: Survivor["place"] = async (itemCls, loc) => {
    const structure = (await c.getProp<Ref>((await c.loadClass(itemCls)).cdo!, "StructureToBuild")).name;
    const index = placeIndex.get(structure);
    if (index === undefined) throw new Error(`${structure} is not in the placer's PlaceableStructures (${placeIndex.size} entries)`);
    const { id } = await inventoryOf(c, inv, itemCls);
    if (!id) throw new Error(`no ${short(itemCls)} in the survivor's inventory to place`);
    const before = new Set((await c.findActors({ class: structure, limit: 1000 })).actors.map((a) => a.actor));
    // A player walks into reach before placing; ARK refuses a spot too far from the survivor.
    const me = await approach(loc, PLACE_REACH_CM);
    const { yaw } = lookAt(me, loc);
    await spaced();
    await c.callUFunc(pc.actor, "ServerRequestPlaceStructure", {
      StructureIndex: index, BuildLocation: loc, BuildRotation: [0, 0, 0], PlayerViewRotation: [0, yaw, 0], PlaceUsingItemID: id, SnapPointCycle: 0,
    });
    await c.stepTicks({ ticks: 3 });
    const after = (await c.findActors({ class: structure, limit: 1000 })).actors.filter((a) => a.location);
    const made = after.find((a) => !before.has(a.actor));
    // A stacking placement merges into the structure already there instead of making one.
    const near = made ?? after.filter((a) => (a.location![0] - loc[0]) ** 2 + (a.location![1] - loc[1]) ** 2 < 150 ** 2)[0];
    if (!near) throw new Error(`ARK did not place ${structure} at ${loc.map(Math.round).join(",")} (out of reach, blocked, or not allowed there)`);
    const box = String((await c.getProp<string>(near.actor, "BoxName").catch(() => "")) ?? "");
    return { actor: near.actor, at: near.location as Vec3, class: near.class, box };
  };

  const craft: Survivor["craft"] = async (station, itemCls, n, o = {}) => {
    const st = await locate(c, station);
    const sinv = (await c.getProp<Ref | null>(st.actor, "MyInventoryComponent"))?.ptr;
    if (!sinv) throw new Error(`${st.name} has no inventory to craft in`);
    if (o.give !== false) {
      const cdo = (await c.loadClass(itemCls)).cdo!;
      const reqs = await readArray<unknown>(c, cdo, "BaseCraftingResourceRequirements", ["ResourceItemType", "BaseResourceRequirement"]);
      for (const r of reqs) {
        const res = r.v.ResourceItemType as Ref | null;
        const per = Math.ceil(Number(r.v.BaseResourceRequirement ?? 0));
        if (res?.ptr && per > 0) await c.giveItem(st.actor, { ptr: res.ptr }, { quantity: per * n });
      }
    }
    const given = o.give !== false ? (await c.giveItem(st.actor, itemCls, { blueprint: true, quantity: 1 })).item_id : null;
    const bp = given ? { id: given } : await inventoryOf(c, sinv, itemCls, true);
    if (!bp.id) throw new Error(`${st.name} holds no ${short(itemCls)} blueprint (its engram entries need a survivor who learned them)`);
    await approach(st.at, PLACE_REACH_CM);
    await c.callUFunc(pc.actor, "ServerRequestActorItems", [sinv, true, false]);
    for (let i = 0; i < n; i++) await c.callUFunc(pc.actor, "ServerCraftItem", [sinv, bp.id]);
    return { station: st.actor, inv: sinv, queued: n, blueprint: bp.id };
  };

  const use: Survivor["use"] = async (actor, index) => {
    const t = await locate(c, actor);
    const from = await approach(t.at, PLACE_REACH_CM);
    await spaced();
    await c.callUFunc(pc.actor, "ServerMultiUse", [t.actor, index]);
    await c.stepTicks({ ticks: 3 });
    const gone = !(await stillThere(c, t.name));
    return { actor: t.actor, index, gone, from };
  };

  return { pc: pc.actor, pawn: pawn.actor, inv, at: here, place, craft, use, moveTo, destroy };
}

/** Steps world time until `done()` or `maxS` world seconds; returns the seconds waited. */
export async function stepUntil(c: SimClient, done: () => Promise<boolean>, maxS: number, stepS = 0.5): Promise<number> {
  let waited = 0;
  while (waited < maxS && !(await done())) waited += (await c.stepTicks({ seconds: stepS }, 30_000)).elapsed_world_s;
  return Math.round(waited * 100) / 100;
}

/** `x,y,z` or `[x,y,z]` as a Vec3. */
export function parseVec3(s: string): Vec3 {
  const n = s.replace(/[[\]\s]/g, "").split(",").map(Number);
  if (n.length !== 3 || n.some((x) => !Number.isFinite(x))) throw new Error(`expected x,y,z, got '${s}'`);
  return n as Vec3;
}

/** `x5` / `5` as a count. */
export function parseCount(s: string | undefined, dflt = 1): number {
  if (!s) return dflt;
  const n = Number(s.replace(/^x/i, ""));
  if (!Number.isInteger(n) || n < 1) throw new Error(`expected a count like x5, got '${s}'`);
  return n;
}

function positionals(args: string[]): string[] {
  const out: string[] = [];
  for (let i = 0; i < args.length; i++) {
    const a = args[i]!;
    if (["--testmap", "--socket", "--team", "--wait"].includes(a)) {
      i++;
      continue;
    }
    if (a.startsWith("--")) continue;
    out.push(a);
  }
  return out;
}

/** `openark sim place|craft|use ...`: one survivor, one action, the result as JSON on stdout. */
export async function cmdSimPlayer(verb: "place" | "craft" | "use", args: string[]): Promise<number> {
  const pos = positionals(args);
  const team = Number(getFlag(args, "--team") ?? SIM_TEAM);
  const usage = {
    place: "openark sim place <item-class-path> at <x,y,z> [x<N>] --testmap <name>",
    craft: "openark sim craft <station-actor> <item-class-path> x<N> --testmap <name> [--wait <s>] [--no-give]",
    use: "openark sim use <actor> <index|pickup|demolish> --testmap <name>",
  }[verb];
  const c = await connectTestmap({ testmap: getFlag(args, "--testmap"), socket: getFlag(args, "--socket"), stage: !args.includes("--no-stage") });
  let me: Survivor | null = null;
  try {
    let out: unknown;
    if (verb === "place") {
      const [itemCls, at, loc, count] = pos;
      if (!itemCls || at !== "at" || !loc) throw new Error(`usage: ${usage}`);
      const where = parseVec3(loc);
      const n = parseCount(count);
      me = await spawnSurvivor(c, standPoint(where, null), { team });
      await me.moveTo(standPoint(where, null), where);
      await c.giveItem(me.pawn, itemCls, { quantity: n });
      const placed = [];
      for (let i = 0; i < n; i++) placed.push(await me.place(itemCls, i === 0 ? where : [where[0], where[1], where[2] + 40]));
      out = { placed: placed.length, last: placed.at(-1) };
    } else if (verb === "craft") {
      const [station, itemCls, count] = pos;
      if (!station || !itemCls) throw new Error(`usage: ${usage}`);
      const n = parseCount(count);
      const st = await locate(c, station);
      me = await spawnSurvivor(c, standPoint(st.at, null), { team });
      const q = await me.craft(st.actor, itemCls, n, { give: !args.includes("--no-give") });
      const waitS = Number(getFlag(args, "--wait") ?? "0");
      const before = (await inventoryOf(c, q.inv, itemCls)).total;
      const waited = waitS > 0 ? await stepUntil(c, async () => (await inventoryOf(c, q.inv, itemCls)).total >= before + n, waitS) : 0;
      out = { ...q, crafted: (await inventoryOf(c, q.inv, itemCls)).total - before, waitedWorldS: waited };
    } else {
      const [actor, idx] = pos;
      if (!actor || !idx) throw new Error(`usage: ${usage}`);
      const index = idx in USE ? USE[idx as keyof typeof USE] : Number(idx);
      if (!Number.isInteger(index)) throw new Error(`index must be a number or one of ${Object.keys(USE).join(", ")}`);
      const t = await locate(c, actor);
      me = await spawnSurvivor(c, standPoint(t.at, null), { team });
      const r = await me.use(t.actor, index);
      out = { ...r, survivorInventoryItems: await c.getProp<number>(me.inv, "InventoryItems.length") };
    }
    console.log(JSON.stringify(out, null, 2));
    return 0;
  } finally {
    await me?.destroy();
    c.close();
  }
}
