// Scenario: two-way crafting (livemods/src/crafting) on the real server code.
//   1. own inventory + open box: a Stone Pick blueprint in a player holding no resources, crafted
//      while a storage box (100 stone, 50 thatch, 50 wood, 50 fiber) is open -> the box loses
//      exactly the recipe, the player gets the pick, the player's resources are unchanged.
//   2. refused: a Metal Pick blueprint crafted in the player inventory (ARK only crafts it at a
//      smithy) with the box holding its resources -> box and player unchanged.
//   3. closed box: the same Stone Pick craft after the box is closed -> nothing moves, no pick.
//   4. station: a Metal Pick blueprint in a smithy, resources only in the player -> the player
//      loses exactly the recipe, the smithy makes the pick.
//   5. own inventory + open tamed Argentavis: the Stone Pick recipe comes out of the dino.
//   6. own inventory + open smithy: the Stone Pick recipe comes out of the smithy.
//   7. "craft X": five Stone Pick requests back to back from a fresh open box -> five picks.
//   8. the same at a fresh smithy, resources only in the player -> five Metal Picks.
// Every call is ARK's own RPC on a spawned, possessed player controller (the client's path):
// ServerRequestActorItems (open), ServerActorCloseRemoteInventory (close), ServerCraftItem (craft).
import type { SimClient, SimScenarioContext, SimScenarioResult } from "../rpc.ts";

const PC_CLASS = "/Game/PrimalEarth/CoreBlueprints/PlayerControllerBlueprint.PlayerControllerBlueprint_C";
const PAWN = "/Game/PrimalEarth/CoreBlueprints/PlayerPawnTest_Male.PlayerPawnTest_Male_C";
const BOX = "/Game/PrimalEarth/Structures/StorageBox_Small.StorageBox_Small_C";
const SMITHY = "/Game/PrimalEarth/Structures/StorageBox_AnvilBench.StorageBox_AnvilBench_C";
const RES = "/Game/PrimalEarth/CoreBlueprints/Resources";
const STONE = `${RES}/PrimalItemResource_Stone.PrimalItemResource_Stone_C`;
const THATCH = `${RES}/PrimalItemResource_Thatch.PrimalItemResource_Thatch_C`;
const WOOD = `${RES}/PrimalItemResource_Wood.PrimalItemResource_Wood_C`;
const FIBER = `${RES}/PrimalItemResource_Fibers.PrimalItemResource_Fibers_C`;
const INGOT = `${RES}/PrimalItemResource_MetalIngot.PrimalItemResource_MetalIngot_C`;
const HIDE = `${RES}/PrimalItemResource_Hide.PrimalItemResource_Hide_C`;
const STONE_PICK = "/Game/PrimalEarth/CoreBlueprints/Weapons/PrimalItem_WeaponStonePick.PrimalItem_WeaponStonePick_C";
const ARGENTAVIS = "/Game/PrimalEarth/Dinos/Argentavis/Argent_Character_BP.Argent_Character_BP_C";
const TEAM = 50_001;
const METAL_PICK = "/Game/PrimalEarth/CoreBlueprints/Weapons/PrimalItem_WeaponMetalPick.PrimalItem_WeaponMetalPick_C";

type Counts = Record<string, number>;
type Ref = { ptr: string; class: string; name: string };

/** Non-blueprint stack totals per item class in an inventory, as the server holds them. Reads
 *  every element by index (stations hold 200+ engram entries; plain array reads stop at 64). */
async function counts(c: SimClient, inv: string): Promise<Counts> {
  const n = (await c.getProp<number>(inv, "InventoryItems.length")) ?? 0;
  const out: Counts = {};
  const CHUNK = 64;
  for (let start = 0; start < n; start += CHUNK) {
    const idx = Array.from({ length: Math.min(CHUNK, n - start) }, (_, k) => start + k);
    const paths = idx.flatMap((i) => [`InventoryItems[${i}]`, `InventoryItems[${i}].ItemQuantity`, `InventoryItems[${i}].bIsBlueprint`, `InventoryItems[${i}].bIsEngram`]);
    const v = await c.getProps<Record<string, unknown>>(inv, paths);
    for (const i of idx) {
      const it = v[`InventoryItems[${i}]`] as Ref;
      if (!it?.ptr || v[`InventoryItems[${i}].bIsBlueprint`] || v[`InventoryItems[${i}].bIsEngram`]) continue;
      out[it.class] = (out[it.class] ?? 0) + Number(v[`InventoryItems[${i}].ItemQuantity`] ?? 0);
    }
  }
  return out;
}

function delta(before: Counts, after: Counts): Counts {
  const d: Counts = {};
  for (const k of new Set([...Object.keys(before), ...Object.keys(after)])) {
    const v = (after[k] ?? 0) - (before[k] ?? 0);
    if (v !== 0) d[k] = v;
  }
  return d;
}

/** Steps the world until `done` holds or `maxS` world seconds pass; returns seconds waited. */
async function stepUntil(c: SimClient, done: () => Promise<boolean>, maxS: number): Promise<number> {
  let waited = 0;
  while (waited < maxS && !(await done())) {
    const r = await c.stepTicks({ seconds: 2 }, 30_000);
    waited += r.elapsed_world_s;
  }
  return Math.round(waited * 10) / 10;
}

const same = (a: Counts, b: Counts) => JSON.stringify(Object.entries(a).sort()) === JSON.stringify(Object.entries(b).sort());

export async function run(ctx: SimScenarioContext): Promise<SimScenarioResult> {
  const c = ctx.client;
  const at: [number, number, number] = [-8000, 3000, 22_000];
  const { pc, pawn, mine } = await ctx.step("spawn_possessed_player", async () => {
    const pc = await c.spawn(PC_CLASS, { location: at });
    ctx.cleanup(async () => void (await c.destroy(pc.actor)));
    const pawn = await c.spawn(PAWN, { location: at });
    ctx.cleanup(async () => void (await c.destroy(pawn.actor)));
    await c.callUFunc(pc.actor, "Possess", [pawn.actor]);
    await c.setProp(pc.actor, "TargetingTeam", TEAM);
    await c.setProp(pawn.actor, "TargetingTeam", TEAM);
    await c.setProp(pawn.actor, "CharacterMovement.GravityScale", 0);
    await c.setProp(pawn.actor, "CharacterMovement.MovementMode", 5);
    await c.stepTicks({ ticks: 2 });
    const mine = (await c.getProp<Ref>(pawn.actor, "MyInventoryComponent")).ptr;
    return { pc, pawn, mine };
  });
  const spawnStore = async (cls: string, dx: number) => {
    const a = await c.spawn(cls, { location: [at[0] + dx, at[1], at[2]] });
    ctx.cleanup(async () => void (await c.destroy(a.actor)));
    await c.setProp(a.actor, "TargetingTeam", TEAM);
    await c.stepTicks({ ticks: 2 });
    return { actor: a.actor, inv: (await c.getProp<Ref>(a.actor, "MyInventoryComponent")).ptr };
  };
  const box = await ctx.step("spawn_box_with_resources", async () => {
    const b = await spawnStore(BOX, 150);
    for (const [cls, n] of [[STONE, 100], [THATCH, 50], [WOOD, 50], [FIBER, 50]] as const) await c.giveItem(b.actor, cls, { quantity: n });
    return b;
  });
  const open = () => c.callUFunc(pc.actor, "ServerRequestActorItems", [box.inv, true, false]);
  const close = () => c.callUFunc(pc.actor, "ServerActorCloseRemoteInventory", [box.inv]);
  const craft = (inv: string, id: unknown) => c.callUFunc(pc.actor, "ServerCraftItem", [inv, id]);
  const has = async (inv: string, cls: string) => ((await counts(c, inv))[cls.split(".").pop()!] ?? 0) > 0;

  // 1. Own inventory, box open.
  const r1 = await ctx.step("own_craft_with_box_open", async () => {
    const bp = await c.giveItem(pawn.actor, STONE_PICK, { blueprint: true, quantity: 1 });
    const boxBefore = await counts(c, box.inv);
    const meBefore = await counts(c, mine);
    await open();
    await craft(mine, bp.item_id);
    const waited = await stepUntil(c, () => has(mine, STONE_PICK), 40);
    const boxAfter = await counts(c, box.inv);
    const meAfter = await counts(c, mine);
    return { boxBefore, box: delta(boxBefore, boxAfter), player: delta(meBefore, meAfter), waitedS: waited };
  });
  console.error(`[craft-two-way] own_craft_with_box_open: ${JSON.stringify(r1)}`);
  const pick = "PrimalItem_WeaponStonePick_C";
  const boxLost = Object.entries(r1.box).filter(([, v]) => v < 0);
  const ok1 =
    r1.player[pick] === 1 &&
    boxLost.length > 0 &&
    Object.entries(r1.player).every(([k, v]) => k === pick || v === 0) &&
    !Object.values(r1.box).some((v) => v > 0);

  // 2. Refused: Metal Pick can't be crafted in the player inventory.
  const r2 = await ctx.step("own_craft_refused_leaves_both_unchanged", async () => {
    for (const [cls, n] of [[INGOT, 20], [HIDE, 40], [WOOD, 0]] as const) if (n) await c.giveItem(box.actor, cls, { quantity: n });
    const bp = await c.giveItem(pawn.actor, METAL_PICK, { blueprint: true, quantity: 1 });
    const boxBefore = await counts(c, box.inv);
    const meBefore = await counts(c, mine);
    await open();
    await craft(mine, bp.item_id);
    await c.stepTicks({ seconds: 4 }, 30_000);
    return { box: delta(boxBefore, await counts(c, box.inv)), player: delta(meBefore, await counts(c, mine)) };
  });
  console.error(`[craft-two-way] own_craft_refused_leaves_both_unchanged: ${JSON.stringify(r2)}`);
  const ok2 = Object.keys(r2.box).length === 0 && Object.keys(r2.player).length === 0;

  // 3. Box closed: own craft pulls nothing.
  const r3 = await ctx.step("own_craft_after_close_pulls_nothing", async () => {
    await close();
    const bp = await c.giveItem(pawn.actor, STONE_PICK, { blueprint: true, quantity: 1 });
    const boxBefore = await counts(c, box.inv);
    const meBefore = await counts(c, mine);
    await craft(mine, bp.item_id);
    await c.stepTicks({ seconds: 4 }, 30_000);
    return { box: delta(boxBefore, await counts(c, box.inv)), player: delta(meBefore, await counts(c, mine)) };
  });
  console.error(`[craft-two-way] own_craft_after_close_pulls_nothing: ${JSON.stringify(r3)}`);
  const ok3 = Object.keys(r3.box).length === 0 && Object.keys(r3.player).length === 0;

  // 4. Station: resources only in the player, the smithy crafts.
  const r4 = await ctx.step("smithy_craft_pulls_from_player", async () => {
    const smithy = await spawnStore(SMITHY, -150);
    for (const [cls, n] of [[INGOT, 20], [HIDE, 40], [WOOD, 20]] as const) await c.giveItem(pawn.actor, cls, { quantity: n });
    const bp = await c.giveItem(smithy.actor, METAL_PICK, { blueprint: true, quantity: 1 });
    const meBefore = await counts(c, mine);
    const smithyBefore = await counts(c, smithy.inv);
    await c.callUFunc(pc.actor, "ServerRequestActorItems", [smithy.inv, true, false]);
    await craft(smithy.inv, bp.item_id);
    await c.stepTicks({ ticks: 3 });
    const queued = ((await c.getProp<unknown[]>(smithy.inv, "ItemCraftQueueEntries")) ?? []).length;
    const waited = await stepUntil(c, () => has(smithy.inv, METAL_PICK), 180);
    return { player: delta(meBefore, await counts(c, mine)), smithy: delta(smithyBefore, await counts(c, smithy.inv)), queued, waitedS: waited };
  });
  console.error(`[craft-two-way] smithy_craft_pulls_from_player: ${JSON.stringify(r4)}`);
  const mpick = "PrimalItem_WeaponMetalPick_C";
  const ok4 =
    r4.smithy[mpick] === 1 &&
    Object.values(r4.player).some((v) => v < 0) &&
    !Object.values(r4.player).some((v) => v > 0) &&
    Object.entries(r4.smithy).every(([k, v]) => k === mpick || v === 0);

  // 5 + 6. Own inventory with a tamed Argentavis, then the smithy, open.
  const ownFrom = async (container: { actor: string; inv: string }) => {
    for (const [cls, n] of [[STONE, 20], [THATCH, 30], [WOOD, 20]] as const) await c.giveItem(container.actor, cls, { quantity: n });
    const bp = await c.giveItem(pawn.actor, STONE_PICK, { blueprint: true, quantity: 1 });
    const picksBefore = (await counts(c, mine))[pick] ?? 0;
    const fromBefore = await counts(c, container.inv);
    const meBefore = await counts(c, mine);
    await c.callUFunc(pc.actor, "ServerRequestActorItems", [container.inv, true, false]);
    await craft(mine, bp.item_id);
    const waitedS = await stepUntil(c, async () => ((await counts(c, mine))[pick] ?? 0) > picksBefore, 40);
    const r = { container: delta(fromBefore, await counts(c, container.inv)), player: delta(meBefore, await counts(c, mine)), waitedS };
    await c.callUFunc(pc.actor, "ServerActorCloseRemoteInventory", [container.inv]);
    return r;
  };
  // The player's own resources go first and only the shortfall comes from the container, so
  // together they pay exactly the recipe (what the box paid alone in case 1); nothing is gained.
  const recipe: Counts = Object.fromEntries(Object.entries(r1.box).map(([k, v]) => [k, -v]));
  const ownOk = (r: { container: Counts; player: Counts }) => {
    const paid: Counts = {};
    for (const d of [r.container, r.player]) for (const [k, v] of Object.entries(d)) if (k !== pick) paid[k] = (paid[k] ?? 0) - v;
    return r.player[pick] === 1 && Object.values(r.container).some((v) => v < 0) && same(paid, recipe);
  };
  const r5 = await ctx.step("own_craft_from_open_argentavis", async () => {
    const d = await c.spawn(ARGENTAVIS, { location: [at[0], at[1] + 600, at[2]] });
    ctx.cleanup(async () => void (await c.destroy(d.actor)));
    await c.callUFunc(d.actor, "TameDino", [pc.actor, true, TEAM]);
    await c.stepTicks({ ticks: 3 });
    const inv = (await c.getProp<Ref>(d.actor, "MyInventoryComponent")).ptr;
    return ownFrom({ actor: d.actor, inv });
  });
  console.error(`[craft-two-way] own_craft_from_open_argentavis: ${JSON.stringify(r5)}`);
  const ok5 = ownOk(r5);
  const r6 = await ctx.step("own_craft_from_open_smithy", async () => ownFrom(await spawnStore(SMITHY, -400)));
  console.error(`[craft-two-way] own_craft_from_open_smithy: ${JSON.stringify(r6)}`);
  const ok6 = ownOk(r6);

  // 7. "Craft X": five Stone Pick requests back to back (the client sends one ServerCraftItem per
  // craft) with only the open box holding resources -> all five picks, the box pays five recipes.
  // Before Dec 20 the third request moved nothing (the head queue entry's Quantity stays 1).
  const r7 = await ctx.step("own_craft_five_in_a_row_from_open_box", async () => {
    const fresh = await spawnStore(BOX, 300);
    const per: Counts = Object.fromEntries(Object.entries(r1.box).map(([k, v]) => [k, -v]));
    for (const [k, v] of Object.entries(per)) await c.giveItem(fresh.actor, `${RES}/${k.replace(/_C$/, "")}.${k}`, { quantity: v * 5 });
    const bp = await c.giveItem(pawn.actor, STONE_PICK, { blueprint: true, quantity: 1 });
    const picksBefore = (await counts(c, mine))[pick] ?? 0;
    const boxBefore = await counts(c, fresh.inv);
    const meBefore = await counts(c, mine);
    await c.callUFunc(pc.actor, "ServerRequestActorItems", [fresh.inv, true, false]);
    for (let i = 0; i < 5; i++) await craft(mine, bp.item_id);
    const waitedS = await stepUntil(c, async () => ((await counts(c, mine))[pick] ?? 0) >= picksBefore + 5, 120);
    await c.callUFunc(pc.actor, "ServerActorCloseRemoteInventory", [fresh.inv]);
    const player = delta(meBefore, await counts(c, mine));
    return { per, box: delta(boxBefore, await counts(c, fresh.inv)), player, picks: player[pick] ?? 0, waitedS };
  });
  console.error(`[craft-two-way] own_craft_five_in_a_row_from_open_box: ${JSON.stringify(r7)}`);
  const ok7 = r7.picks === 5 && Object.entries(r7.per).every(([k, v]) => (r7.box[k] ?? 0) + (r7.player[k] ?? 0) === -5 * v);

  // 8. The same at a station: five Metal Pick requests in a fresh smithy, resources only in the
  // player -> five picks, the player pays five recipes.
  const r8 = await ctx.step("smithy_five_in_a_row_from_player", async () => {
    const smithy = await spawnStore(SMITHY, -700);
    const per: Counts = Object.fromEntries(Object.entries(r4.player).map(([k, v]) => [k, -v]));
    for (const [k, v] of Object.entries(per)) await c.giveItem(pawn.actor, `${RES}/${k.replace(/_C$/, "")}.${k}`, { quantity: v * 5 });
    const bp = await c.giveItem(smithy.actor, METAL_PICK, { blueprint: true, quantity: 1 });
    const meBefore = await counts(c, mine);
    await c.callUFunc(pc.actor, "ServerRequestActorItems", [smithy.inv, true, false]);
    for (let i = 0; i < 5; i++) await craft(smithy.inv, bp.item_id);
    const waitedS = await stepUntil(c, async () => ((await counts(c, smithy.inv))[mpick] ?? 0) >= 5, 300);
    await c.callUFunc(pc.actor, "ServerActorCloseRemoteInventory", [smithy.inv]);
    return { per, player: delta(meBefore, await counts(c, mine)), picks: (await counts(c, smithy.inv))[mpick] ?? 0, waitedS };
  });
  console.error(`[craft-two-way] smithy_five_in_a_row_from_player: ${JSON.stringify(r8)}`);
  const ok8 = r8.picks === 5 && Object.entries(r8.per).every(([k, v]) => (r8.player[k] ?? 0) === -5 * v);

  return {
    name: "craft-two-way (own inventory <- open box / Argentavis / smithy, five in a row; smithy <- player; refused and closed move nothing)",
    pass: ok1 && ok2 && ok3 && ok4 && ok5 && ok6 && ok7 && ok8,
    metrics: {
      ownCraftFromOpenBox: { pass: ok1, ...r1 },
      refusedOwnCraft: { pass: ok2, ...r2 },
      ownCraftAfterClose: { pass: ok3, ...r3 },
      smithyCraftFromPlayer: { pass: ok4, ...r4 },
      ownCraftFromOpenArgentavis: { pass: ok5, ...r5 },
      ownCraftFromOpenSmithy: { pass: ok6, ...r6 },
      ownCraftFiveInARow: { pass: ok7, ...r7 },
      smithyFiveInARow: { pass: ok8, ...r8 },
    },
    notes: [same(r1.box, {}) ? "box unchanged in case 1: pull did not run" : "box paid the recipe in case 1"],
  };
}
