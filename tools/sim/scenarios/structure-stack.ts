// Scenario: stacked work structures (livemods/src/stacking) on the real server code.
//   1. five Mortar and Pestle items placed onto one spot -> one actor, "x5", CraftingItemSpeed 5;
//   2. 20 Stone Pick crafts (a real blueprint, 5 s each) in that stack and in a single mortar placed
//      beside it: the stack takes 1/5 of the time (both measured in the same run);
//   3. five refining forges stacked and one single, both lit with metal and wood: the stack smelts
//      5x as fast and burns 5x the wood (FuelConsumptionIntervalsMultiplier / 5);
//   4. five more mortars make x10; the 11th lands beside it as its own structure;
//   5. demolishing the x10 stack gives back the other 9 mortars; a fresh x5 picked up gives back
//      all 5 (ARK allows pickup only shortly after placement); three beds stacked -> "x3" with a
//      third of the respawn cooldown, and demolishing them gives back the other 2 beds;
//   6. a fresh forge x5 is left in front of the survivor and the world saved; after a restart of
//      the testmap, `-- -- after` (openark eats the first `--`) finds it again as x5 with its rates back, then picks it up (+5 forges).
// Every placement is ARK's own ServerRequestPlaceStructure on a spawned, possessed player
// controller with ARK's StructurePlacer (the client's path); pickup and demolish are ServerMultiUse.
import type { SimClient, SimScenarioContext, SimScenarioResult } from "../rpc.ts";

type Vec3 = [number, number, number];
type Ref = { ptr: string; class: string; name: string };
const PC_CLASS = "/Game/PrimalEarth/CoreBlueprints/PlayerControllerBlueprint.PlayerControllerBlueprint_C";
const PAWN = "/Game/PrimalEarth/CoreBlueprints/PlayerPawnTest_Male.PlayerPawnTest_Male_C";
const MISC = "/Game/PrimalEarth/CoreBlueprints/Items/Structures/Misc";
const RES = "/Game/PrimalEarth/CoreBlueprints/Resources";
const item = (dir: string, n: string) => `${dir}/${n}.${n}_C`;
const MORTAR = item(MISC, "PrimalItemStructure_MortarAndPestle");
const FORGE = item(MISC, "PrimalItemStructure_Forge");
const BED = item(MISC, "PrimalItemStructure_Bed_Simple");
const PICK = "/Game/PrimalEarth/CoreBlueprints/Weapons/PrimalItem_WeaponStonePick.PrimalItem_WeaponStonePick_C";
const STONE = item(RES, "PrimalItemResource_Stone");
const THATCH = item(RES, "PrimalItemResource_Thatch");
const METAL = item(RES, "PrimalItemResource_Metal");
const WOOD = item(RES, "PrimalItemResource_Wood");
const TEAM = 50_085;
const USE_DEMOLISH = 201;
const USE_PICKUP = 203;
const AT: Vec3 = [-12_000, 3000, 22_000];

const short = (cls: string) => cls.split(".").pop()!;
const dist2 = (a: Vec3, b: Vec3) => (a[0] - b[0]) ** 2 + (a[1] - b[1]) ** 2;

/** Total of one item class (non-blueprint) in an inventory. Crafting adds and removes items while
 *  it is read, so a read that runs past the end starts over. */
async function count(c: SimClient, inv: string, cls: string): Promise<number> {
  for (let attempt = 0; ; attempt++) {
    try {
      return await countOnce(c, inv, cls);
    } catch (e) {
      if (attempt >= 4 || !String(e).includes("out of bounds")) throw e;
    }
  }
}

async function countOnce(c: SimClient, inv: string, cls: string): Promise<number> {
  const n = (await c.getProp<number>(inv, "InventoryItems.length")) ?? 0;
  let total = 0;
  for (let start = 0; start < n; start += 64) {
    const idx = Array.from({ length: Math.min(64, n - start) }, (_, k) => start + k);
    const v = await c.getProps<Record<string, unknown>>(inv, idx.flatMap((i) => [`InventoryItems[${i}]`, `InventoryItems[${i}].ItemQuantity`, `InventoryItems[${i}].bIsBlueprint`]));
    for (const i of idx) {
      const it = v[`InventoryItems[${i}]`] as Ref | null;
      if (it?.class === short(cls) && !v[`InventoryItems[${i}].bIsBlueprint`]) total += Number(v[`InventoryItems[${i}].ItemQuantity`] ?? 0);
    }
  }
  return total;
}

/** A spawned, possessed survivor that can place structures the way a client does. */
async function player(ctx: SimScenarioContext, at: Vec3) {
  const c = ctx.client;
  const pc = await c.spawn(PC_CLASS, { location: at });
  ctx.cleanup(async () => void (await c.destroy(pc.actor)));
  const pawn = await c.spawn(PAWN, { location: at });
  ctx.cleanup(async () => void (await c.destroy(pawn.actor)));
  await c.callUFunc(pc.actor, "Possess", [pawn.actor]);
  await c.setProp(pc.actor, "TargetingTeam", TEAM);
  await c.setProp(pawn.actor, "TargetingTeam", TEAM);
  await c.stepTicks({ seconds: 3 }, 30_000);
  const placer = (await c.getProp<Ref>(pc.actor, "StructurePlacer")).ptr;
  const mine = (await c.getProp<Ref>(pawn.actor, "MyInventoryComponent")).ptr;
  const me = (await c.findActors({ name: pawn.name, limit: 1 })).actors[0]!.location as Vec3;
  const index = new Map<string, number>();
  const n = (await c.getProp<number>(placer, "PlaceableStructures.length")) ?? 0;
  for (let start = 0; start < n; start += 64) {
    const idx = Array.from({ length: Math.min(64, n - start) }, (_, k) => start + k);
    const v = await c.getProps<Record<string, Ref | null>>(placer, idx.map((i) => `PlaceableStructures[${i}]`));
    for (const i of idx) if (v[`PlaceableStructures[${i}]`]) index.set(v[`PlaceableStructures[${i}]`]!.name, i);
  }
  /** ARK's own placement of one `itemCls` from the survivor's inventory at `loc`. */
  const place = async (itemCls: string, loc: Vec3) => {
    const structure = (await c.getProp<Ref>((await c.loadClass(itemCls)).cdo!, "StructureToBuild")).name;
    const items = await c.getProp<number>(mine, "InventoryItems.length");
    let id: unknown = null;
    for (let i = 0; i < items && id === null; i++) {
      const v = await c.getProps<Record<string, unknown>>(mine, [`InventoryItems[${i}]`, `InventoryItems[${i}].ItemID.ItemID1`, `InventoryItems[${i}].ItemID.ItemID2`]);
      if ((v[`InventoryItems[${i}]`] as Ref | null)?.class === short(itemCls)) id = [v[`InventoryItems[${i}].ItemID.ItemID1`], v[`InventoryItems[${i}].ItemID.ItemID2`]];
    }
    if (id === null) throw new Error(`no ${short(itemCls)} left to place`);
    await c.callUFunc(pc.actor, "ServerRequestPlaceStructure", {
      StructureIndex: index.get(structure) ?? -1, BuildLocation: loc, BuildRotation: [0, 0, 0], PlayerViewRotation: [0, 0, 0],
      PlaceUsingItemID: id, SnapPointCycle: 0,
    });
    await c.stepTicks({ seconds: 1 }, 30_000); // ARK throttles placement requests per controller
    return structure;
  };
  /** ARK's own multi-use (203 pick up, 202 demolish) on a structure in front of the survivor (it
   *  looks along +X; ARK checks reach and aim, and a teleported survivor fails both). */
  const use = async (actor: string, index: number) => {
    await c.stepTicks({ seconds: 1 }, 30_000); // ARK throttles multi-use per controller
    await c.callUFunc(pc.actor, "ServerMultiUse", [actor, index]);
    await c.stepTicks({ ticks: 3 });
  };
  return { pc, pawn, mine, me, place, use };
}

/** Structures of `cls` this scenario's team owns within `radius` cm of `at` (sideways). */
async function near(c: SimClient, cls: string, at: Vec3, radius = 400) {
  const all = (await c.findActors({ class: cls, limit: 500 })).actors;
  const out: { actor: string; at: Vec3 }[] = [];
  for (const a of all) {
    if (!a.location || dist2(a.location as Vec3, at) > radius ** 2) continue;
    if ((await c.getProp<number>(a.actor, "TargetingTeam")) === TEAM) out.push({ actor: a.actor, at: a.location as Vec3 });
  }
  return out;
}

async function stack(c: SimClient, actor: string) {
  const inv = await c.getProp<Ref | null>(actor, "MyInventoryComponent");
  const v = await c.getProps<Record<string, unknown>>(actor, ["BoxName", "StructureID", "FuelConsumptionIntervalsMultiplier"]);
  const speed = inv ? await c.getProp<number>(inv.ptr, "CraftingItemSpeed") : null;
  return { inv: inv?.ptr ?? "", box: String(v.BoxName ?? ""), id: Number(v.StructureID), fuel: Number(v.FuelConsumptionIntervalsMultiplier), speed };
}

/** Steps until `done()` or `maxS` world seconds; returns world seconds waited. */
async function stepUntil(c: SimClient, done: () => Promise<boolean>, maxS: number, stepS = 0.5): Promise<number> {
  let waited = 0;
  while (waited < maxS && !(await done())) waited += (await c.stepTicks({ seconds: stepS }, 30_000)).elapsed_world_s;
  return Math.round(waited * 100) / 100;
}

const within = (x: number, want: number, tol: number) => Math.abs(x - want) <= want * tol;

async function after(ctx: SimScenarioContext): Promise<SimScenarioResult> {
  const c = ctx.client;
  const r = await ctx.step("forge_stack_survived_restart", async () => {
    const p = await player(ctx, AT);
    const found = await near(c, "Forge_C", [p.me[0] + 200, p.me[1], p.me[2]]);
    const stacks = await Promise.all(found.map((f) => stack(c, f.actor)));
    const s = stacks.find((x) => x.box === "x5");
    const forgesBefore = await count(c, p.mine, FORGE);
    const hit = found[stacks.indexOf(s!)];
    if (hit) await p.use(hit.actor, USE_PICKUP);
    return { forges: found.length, stack: s ?? null, pickedUpForges: (await count(c, p.mine, FORGE)) - forgesBefore };
  });
  console.error(`[structure-stack] after restart: ${JSON.stringify(r)}`);
  const pass = r.forges === 1 && r.stack?.speed === 5 && within(r.stack.fuel, 0.2, 0.01) && r.pickedUpForges === 5;
  return { name: "structure-stack after restart (forge x5 still x5, rates back, pickup gives 5)", pass, metrics: { afterRestart: { pass, ...r } } };
}

export async function run(ctx: SimScenarioContext): Promise<SimScenarioResult> {
  if (ctx.args.includes("after")) return after(ctx);
  const c = ctx.client;
  let p = await ctx.step("spawn_possessed_player", () => player(ctx, AT));
  // Leftovers of an earlier run on this testmap would be merged into: clear this team's structures here.
  await ctx.step("clear_earlier_runs", async () => {
    for (const cls of ["MortarAndPestle_C", "Forge_C", "SimpleBed_C"]) for (const a of await near(c, cls, p.me, 1500)) await c.destroy(a.actor);
  });
  const below = (dx: number, dy: number): Vec3 => [p.me[0] + dx, p.me[1] + dy, p.me[2] - 80];
  for (const [cls, n] of [[MORTAR, 12], [FORGE, 6]] as const) await c.giveItem(p.pawn.actor, cls, { quantity: n });

  // 1. Five mortars onto one spot.
  const r1 = await ctx.step("five_mortars_one_actor", async () => {
    await p.place(MORTAR, below(200, 0));
    const first = (await near(c, "MortarAndPestle_C", below(200, 0)))[0];
    if (!first) throw new Error("ARK did not place the first mortar");
    for (let i = 0; i < 4; i++) await p.place(MORTAR, [first.at[0], first.at[1], first.at[2] + 40]);
    const actors = await near(c, "MortarAndPestle_C", below(200, 0));
    return { actors: actors.length, ...(await stack(c, first.actor)), actor: first.actor, at: first.at, itemsLeft: await count(c, p.mine, MORTAR) };
  });
  console.error(`[structure-stack] five_mortars_one_actor: ${JSON.stringify(r1)}`);
  const ok1 = r1.actors === 1 && r1.box === "x5" && r1.speed === 5 && r1.itemsLeft === 7;

  // 2. Crafting: the stack against a single mortar placed beside it.
  const r2 = await ctx.step("stack_crafts_5x", async () => {
    await p.place(MORTAR, below(-200, 0));
    const single = (await near(c, "MortarAndPestle_C", below(-200, 0))).find((a) => dist2(a.at, r1.at) > 150 ** 2)!;
    const crafts = 20;
    const stations = [{ name: "single", actor: single.actor }, { name: "stack", actor: r1.actor }];
    const invs: string[] = [];
    for (const s of stations) {
      const inv = (await c.getProp<Ref>(s.actor, "MyInventoryComponent")).ptr;
      invs.push(inv);
      for (const [cls, n] of [[STONE, crafts], [THATCH, 10 * crafts], [WOOD, crafts]] as const) await c.giveItem(s.actor, cls, { quantity: n });
      const bp = await c.giveItem(s.actor, PICK, { blueprint: true, quantity: 1 });
      await c.callUFunc(p.pc.actor, "ServerRequestActorItems", [inv, true, false]);
      for (let i = 0; i < crafts; i++) await c.callUFunc(p.pc.actor, "ServerCraftItem", [inv, bp.item_id]);
    }
    const t0 = Date.now();
    const stackS = await stepUntil(c, async () => (await count(c, invs[1]!, PICK)) >= crafts, 60, 0.25);
    const singleDone = await count(c, invs[0]!, PICK);
    const singleS = stackS + (await stepUntil(c, async () => (await count(c, invs[0]!, PICK)) >= crafts, 200, 0.25));
    return { crafts, stackS, singleS, singleDoneWhenStackFinished: singleDone, speedup: Math.round((singleS / stackS) * 100) / 100, wallMs: Date.now() - t0 };
  });
  console.error(`[structure-stack] stack_crafts_5x: ${JSON.stringify(r2)}`);
  const ok2 = r2.stackS < 60 && within(r2.speedup, 5, 0.15);

  // 3. Forges: five stacked against one, both lit.
  const r3 = await ctx.step("forge_stack_smelts_5x", async () => {
    const fat: Vec3 = below(0, 500);
    await p.place(FORGE, fat);
    const f = (await near(c, "Forge_C", fat))[0];
    if (!f) throw new Error("ARK did not place the first forge");
    for (let i = 0; i < 4; i++) await p.place(FORGE, [f.at[0], f.at[1], f.at[2] + 60]);
    const sat: Vec3 = below(0, -500);
    await p.place(FORGE, sat);
    const single = (await near(c, "Forge_C", sat))[0]!;
    const sides = [single.actor, f.actor];
    const invs: string[] = [];
    for (const a of sides) {
      invs.push((await c.getProp<Ref>(a, "MyInventoryComponent")).ptr);
      await c.giveItem(a, METAL, { quantity: 100 });
      await c.giveItem(a, WOOD, { quantity: 100 });
    }
    const wood0 = await Promise.all(invs.map((i) => count(c, i, WOOD)));
    for (const a of sides) await c.callUFunc(a, "SetContainerActive", [true]);
    const INGOT = item(RES, "PrimalItemResource_MetalIngot");
    const stackS = await stepUntil(c, async () => (await count(c, invs[1]!, INGOT)) >= 15, 200, 1);
    const singleAtStack = await count(c, invs[0]!, INGOT);
    const singleS = stackS + (await stepUntil(c, async () => (await count(c, invs[0]!, INGOT)) >= 3, 200, 1));
    const wood1 = await Promise.all(invs.map((i) => count(c, i, WOOD)));
    for (const a of sides) await c.callUFunc(a, "SetContainerActive", [false]);
    return {
      stack: await stack(c, f.actor), forgesNear: (await near(c, "Forge_C", fat)).length, stackSPer: stackS / 15, singleSPer: singleS / 3,
      speedup: Math.round((singleS / 3 / (stackS / 15)) * 100) / 100, singleIngotsWhenStackHad15: singleAtStack,
      woodUsed: { single: wood0[0]! - wood1[0]!, stack: wood0[1]! - wood1[1]! }, singleWoodSecondsAtStackEnd: stackS,
    };
  });
  console.error(`[structure-stack] forge_stack_smelts_5x: ${JSON.stringify(r3)}`);
  const ok3 = r3.forgesNear === 1 && r3.stack.box === "x5" && within(r3.speedup, 5, 0.2) && within(r3.stack.fuel, 0.2, 0.01);

  // 4. x10, then the 11th stands alone.
  const r4 = await ctx.step("eleventh_stays_separate", async () => {
    for (let i = 0; i < 5; i++) await p.place(MORTAR, [r1.at[0], r1.at[1], r1.at[2] + 40]);
    const ten = await stack(c, r1.actor);
    await p.place(MORTAR, [r1.at[0], r1.at[1], r1.at[2] + 40]);
    const actors = await near(c, "MortarAndPestle_C", r1.at);
    const others = actors.filter((a) => a.actor !== r1.actor && dist2(a.at, r1.at) < 150 ** 2);
    return { ten: ten.box, tenSpeed: ten.speed, afterEleventh: (await stack(c, r1.actor)).box, separate: others.length, itemsLeft: await count(c, p.mine, MORTAR) };
  });
  console.error(`[structure-stack] eleventh_stays_separate: ${JSON.stringify(r4)}`);
  const ok4 = r4.ten === "x10" && r4.tenSpeed === 10 && r4.afterEleventh === "x10" && r4.separate === 1;

  // 5. Pickup gives all 10 back; beds stack and demolish gives the others back.
  const r5 = await ctx.step("pickup_and_demolish_give_everything_back", async () => {
    // A survivor that has crafted at stations here no longer gets ARK's pickup/demolish on this
    // testmap (a fresh one does, every time): this step uses a fresh one in the same spot.
    await c.destroy(p.pawn.actor);
    await c.destroy(p.pc.actor);
    p = await player(ctx, AT);
    for (const [cls, n] of [[BED, 3], [FORGE, 5]] as const) await c.giveItem(p.pawn.actor, cls, { quantity: n });
    // The 11th stands on the stack and would take the survivor's aim: it goes first.
    for (const a of await near(c, "MortarAndPestle_C", r1.at)) if (a.actor !== r1.actor) await c.destroy(a.actor);
    const before = await count(c, p.mine, MORTAR);
    await p.use(r1.actor, USE_DEMOLISH);
    const demolishGaveMortars = (await count(c, p.mine, MORTAR)) - before;
    const stackGone = !(await near(c, "MortarAndPestle_C", r1.at)).some((a) => a.actor === r1.actor);
    for (const a of await near(c, "MortarAndPestle_C", below(-200, 0))) await c.destroy(a.actor);
    await p.place(MORTAR, below(200, 0));
    const fresh = (await near(c, "MortarAndPestle_C", below(200, 0)))[0];
    if (!fresh) throw new Error("ARK did not place the fresh mortar");
    for (let i = 0; i < 4; i++) await p.place(MORTAR, [fresh.at[0], fresh.at[1], fresh.at[2] + 40]);
    const freshBox = (await stack(c, fresh.actor)).box;
    const beforePickup = await count(c, p.mine, MORTAR);
    await p.use(fresh.actor, USE_PICKUP);
    const pickedUp = (await count(c, p.mine, MORTAR)) - beforePickup;
    const freshGone = !(await near(c, "MortarAndPestle_C", below(200, 0))).some((a) => a.actor === fresh.actor);
    const bat: Vec3 = below(200, 0);
    await p.place(BED, bat);
    const bed = (await near(c, "SimpleBed_C", bat))[0];
    if (!bed) throw new Error("ARK did not place the first bed");
    for (let i = 0; i < 2; i++) await p.place(BED, [bed.at[0], bed.at[1], bed.at[2] + 30]);
    const beds = await near(c, "SimpleBed_C", bat);
    const b = await c.getProps<Record<string, unknown>>(bed.actor, ["BedName", "UseCooldownTime"]);
    const bedsBefore = await count(c, p.mine, BED);
    await p.use(bed.actor, USE_DEMOLISH);
    return {
      demolishGaveMortars, stackGone, freshBox, pickedUp, freshGone, bedActors: beds.length, bedName: b.BedName, bedCooldown: b.UseCooldownTime,
      demolishGaveBeds: (await count(c, p.mine, BED)) - bedsBefore, bedGone: !(await near(c, "SimpleBed_C", bat)).some((a) => a.actor === bed.actor),
    };
  });
  console.error(`[structure-stack] pickup_and_demolish: ${JSON.stringify(r5)}`);
  const ok5 = r5.demolishGaveMortars === 9 && r5.stackGone && r5.freshBox === "x5" && r5.pickedUp === 5 && r5.freshGone && r5.bedActors === 1 && r5.bedName === "x3" && within(Number(r5.bedCooldown), 100, 0.01) && r5.demolishGaveBeds === 2 && r5.bedGone;

  // 6. A forge x5 in front of the survivor (where the restart check stands), lit-free, saved.
  const r6 = await ctx.step("forge_stack_for_restart", async () => {
    for (const side of [below(0, 500), below(0, -500)]) for (const a of await near(c, "Forge_C", side)) await c.destroy(a.actor);
    await p.place(FORGE, below(200, 0));
    const f = (await near(c, "Forge_C", below(200, 0)))[0];
    if (!f) throw new Error("ARK did not place the restart forge");
    for (let i = 0; i < 4; i++) await p.place(FORGE, [f.at[0], f.at[1], f.at[2] + 60]);
    const st = await stack(c, f.actor);
    await c.exec("saveworld");
    return st;
  });
  console.error(`[structure-stack] forge_stack_for_restart: ${JSON.stringify(r6)}`);

  const pass = ok1 && ok2 && ok3 && ok4 && ok5 && r6.box === "x5";
  return {
    name: "structure-stack (5 mortars -> one x5 crafting 5x, forge x5 smelting 5x, 11th separate, pickup/demolish give all back)",
    pass,
    metrics: {
      fiveMortarsOneActor: { pass: ok1, ...r1 },
      craftSpeed: { pass: ok2, ...r2 },
      forgeSmelt: { pass: ok3, ...r3 },
      eleventh: { pass: ok4, ...r4 },
      pickupDemolish: { pass: ok5, ...r5 },
      savedForRestart: r6,
    },
    notes: ["forge x5 left in place and saved: restart the testmap, then run with `-- -- after`"],
  };
}
