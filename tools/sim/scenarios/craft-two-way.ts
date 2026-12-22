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
//   9. not enough in the box: 100 Stone, 50 Wood, only 5 Thatch (needs 10) -> 0 picks, nothing moved.
//  10. box closed mid-batch: 2 requests, close box, 3 more requests -> 2 picks, exact 2 recipes.
//  11. box out of reach mid-batch: 2 requests, teleport player 50 m away without closing, 3 more
//      requests -> 2 picks, exact 2 recipes (RemoteInventoryAllowViewing blocks the remaining 3).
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
  for (let attempt = 0; attempt < 4; attempt++) {
    try {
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
    } catch (e) {
      if (!/out of bounds/i.test(String(e)) || attempt === 3) throw e;
    }
  }
  return {};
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
const STONE_PICK_RECIPE: Counts = { PrimalItemResource_Stone_C: 1, PrimalItemResource_Thatch_C: 10, PrimalItemResource_Wood_C: 1 };
const METAL_PICK_RECIPE: Counts = { PrimalItemResource_MetalIngot_C: 1, PrimalItemResource_Hide_C: 10, PrimalItemResource_Wood_C: 1 };
const scaleCounts = (c: Counts, n: number): Counts => Object.fromEntries(Object.entries(c).map(([k, v]) => [k, v * n]));
const negateCounts = (c: Counts): Counts => scaleCounts(c, -1);
const addCounts = (a: Counts, b: Counts): Counts => {
  const out: Counts = { ...a };
  for (const [k, v] of Object.entries(b)) out[k] = (out[k] ?? 0) + v;
  for (const k of Object.keys(out)) if (out[k] === 0) delete out[k];
  return out;
};
const withoutKeys = (c: Counts, ...keys: string[]): Counts => Object.fromEntries(Object.entries(c).filter(([k]) => !keys.includes(k)));
const noPositive = (c: Counts) => !Object.values(c).some((v) => v > 0);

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
    return { boxBefore, boxAfter, playerBefore: meBefore, playerAfter: meAfter, box: delta(boxBefore, boxAfter), player: delta(meBefore, meAfter), waitedS: waited };
  });
  console.error(`[craft-two-way] own_craft_with_box_open: ${JSON.stringify(r1)}`);
  const pick = "PrimalItem_WeaponStonePick_C";
  const ok1 =
    r1.player[pick] === 1 &&
    same(r1.box, negateCounts(STONE_PICK_RECIPE)) &&
    same(withoutKeys(r1.player, pick), {});

  // 2. Refused: Metal Pick can't be crafted in the player inventory.
  const r2 = await ctx.step("own_craft_refused_leaves_both_unchanged", async () => {
    for (const [cls, n] of [[INGOT, 20], [HIDE, 40], [WOOD, 0]] as const) if (n) await c.giveItem(box.actor, cls, { quantity: n });
    const bp = await c.giveItem(pawn.actor, METAL_PICK, { blueprint: true, quantity: 1 });
    const boxBefore = await counts(c, box.inv);
    const meBefore = await counts(c, mine);
    await open();
    await craft(mine, bp.item_id);
    await c.stepTicks({ seconds: 4 }, 30_000);
    const boxAfter = await counts(c, box.inv);
    const meAfter = await counts(c, mine);
    return { boxBefore, boxAfter, playerBefore: meBefore, playerAfter: meAfter, box: delta(boxBefore, boxAfter), player: delta(meBefore, meAfter) };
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
    const boxAfter = await counts(c, box.inv);
    const meAfter = await counts(c, mine);
    return { boxBefore, boxAfter, playerBefore: meBefore, playerAfter: meAfter, box: delta(boxBefore, boxAfter), player: delta(meBefore, meAfter) };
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
    const meAfter = await counts(c, mine);
    const smithyAfter = await counts(c, smithy.inv);
    return { playerBefore: meBefore, playerAfter: meAfter, smithyBefore, smithyAfter, player: delta(meBefore, meAfter), smithy: delta(smithyBefore, smithyAfter), queued, waitedS: waited };
  });
  console.error(`[craft-two-way] smithy_craft_pulls_from_player: ${JSON.stringify(r4)}`);
  const mpick = "PrimalItem_WeaponMetalPick_C";
  const ok4 =
    r4.smithy[mpick] === 1 &&
    same(r4.player, negateCounts(METAL_PICK_RECIPE)) &&
    same(withoutKeys(r4.smithy, mpick), {});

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
    const fromAfter = await counts(c, container.inv);
    const meAfter = await counts(c, mine);
    const r = { containerBefore: fromBefore, containerAfter: fromAfter, playerBefore: meBefore, playerAfter: meAfter, container: delta(fromBefore, fromAfter), player: delta(meBefore, meAfter), waitedS };
    await c.callUFunc(pc.actor, "ServerActorCloseRemoteInventory", [container.inv]);
    return r;
  };
  // The player's own resources go first and only the shortfall comes from the container, so
  // together they pay exactly the Stone Pick recipe; nothing is gained or lost. Independent of r1.
  const ownOk = (r: { container: Counts; player: Counts }) => {
    const combined = withoutKeys(addCounts(r.container, r.player), pick);
    return (
      r.player[pick] === 1 &&
      Object.values(r.container).some((v) => v < 0) &&
      noPositive(r.container) &&
      noPositive(withoutKeys(r.player, pick)) &&
      same(combined, negateCounts(STONE_PICK_RECIPE))
    );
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
  // craft) with the open box holding 5 recipes -> all five picks, exact 5 recipes paid.
  // Independent of r1 so a case 1 failure never masks or alters case 7.
  const r7 = await ctx.step("own_craft_five_in_a_row_from_open_box", async () => {
    const fresh = await spawnStore(BOX, 300);
    const per: Counts = { ...STONE_PICK_RECIPE };
    for (const [k, v] of Object.entries(per)) await c.giveItem(fresh.actor, `${RES}/${k.replace(/_C$/, "")}.${k}`, { quantity: v * 5 });
    const bp = await c.giveItem(pawn.actor, STONE_PICK, { blueprint: true, quantity: 1 });
    const picksBefore = (await counts(c, mine))[pick] ?? 0;
    const boxBefore = await counts(c, fresh.inv);
    const meBefore = await counts(c, mine);
    await c.callUFunc(pc.actor, "ServerRequestActorItems", [fresh.inv, true, false]);
    for (let i = 0; i < 5; i++) await craft(mine, bp.item_id);
    const waitedS = await stepUntil(c, async () => ((await counts(c, mine))[pick] ?? 0) >= picksBefore + 5, 120);
    await c.callUFunc(pc.actor, "ServerActorCloseRemoteInventory", [fresh.inv]);
    const boxAfter = await counts(c, fresh.inv);
    const meAfter = await counts(c, mine);
    const player = delta(meBefore, meAfter);
    return { per, boxBefore, boxAfter, playerBefore: meBefore, playerAfter: meAfter, box: delta(boxBefore, boxAfter), player, picks: player[pick] ?? 0, waitedS };
  });
  console.error(`[craft-two-way] own_craft_five_in_a_row_from_open_box: ${JSON.stringify(r7)}`);
  const ok7 =
    r7.picks === 5 &&
    noPositive(r7.box) &&
    noPositive(withoutKeys(r7.player, pick)) &&
    same(withoutKeys(addCounts(r7.box, r7.player), pick), negateCounts(scaleCounts(STONE_PICK_RECIPE, 5)));

  // 8. The same at a station: five Metal Pick requests in a fresh smithy, resources only in the
  // player -> five picks, the player pays five recipes.
  const r8 = await ctx.step("smithy_five_in_a_row_from_player", async () => {
    const smithy = await spawnStore(SMITHY, -700);
    const per: Counts = { ...METAL_PICK_RECIPE };
    for (const [k, v] of Object.entries(per)) await c.giveItem(pawn.actor, `${RES}/${k.replace(/_C$/, "")}.${k}`, { quantity: v * 5 });
    const bp = await c.giveItem(smithy.actor, METAL_PICK, { blueprint: true, quantity: 1 });
    const meBefore = await counts(c, mine);
    const smithyBefore = await counts(c, smithy.inv);
    await c.callUFunc(pc.actor, "ServerRequestActorItems", [smithy.inv, true, false]);
    for (let i = 0; i < 5; i++) await craft(smithy.inv, bp.item_id);
    const waitedS = await stepUntil(c, async () => ((await counts(c, smithy.inv))[mpick] ?? 0) >= 5, 300);
    await c.callUFunc(pc.actor, "ServerActorCloseRemoteInventory", [smithy.inv]);
    const meAfter = await counts(c, mine);
    const smithyAfter = await counts(c, smithy.inv);
    return { per, playerBefore: meBefore, playerAfter: meAfter, smithyBefore, smithyAfter, player: delta(meBefore, meAfter), smithy: delta(smithyBefore, smithyAfter), picks: smithyAfter[mpick] ?? 0, waitedS };
  });
  console.error(`[craft-two-way] smithy_five_in_a_row_from_player: ${JSON.stringify(r8)}`);
  const ok8 =
    r8.picks === 5 &&
    same(r8.player, negateCounts(scaleCounts(METAL_PICK_RECIPE, 5))) &&
    same(withoutKeys(r8.smithy, mpick), {});

  // 9. Not enough in the box: enough Stone and Wood, only 5 Thatch (needs 10) -> 0 picks, nothing moved.
  const spawnStoreAt = async (cls: string, dx: number, dy: number) => {
    const a = await c.spawn(cls, { location: [at[0] + dx, at[1] + dy, at[2]] });
    ctx.cleanup(async () => void (await c.destroy(a.actor)));
    await c.setProp(a.actor, "TargetingTeam", TEAM);
    await c.stepTicks({ ticks: 2 });
    return { actor: a.actor, inv: (await c.getProp<Ref>(a.actor, "MyInventoryComponent")).ptr };
  };
  const r9 = await ctx.step("own_craft_not_enough_in_box", async () => {
    const shortBox = await spawnStoreAt(BOX, 0, 180);
    for (const [cls, n] of [[STONE, 100], [THATCH, 5], [WOOD, 50]] as const) await c.giveItem(shortBox.actor, cls, { quantity: n });
    const bp = await c.giveItem(pawn.actor, STONE_PICK, { blueprint: true, quantity: 1 });
    const boxBefore = await counts(c, shortBox.inv);
    const meBefore = await counts(c, mine);
    await c.callUFunc(pc.actor, "ServerRequestActorItems", [shortBox.inv, true, false]);
    await craft(mine, bp.item_id);
    await c.stepTicks({ seconds: 4 }, 30_000);
    await c.callUFunc(pc.actor, "ServerActorCloseRemoteInventory", [shortBox.inv]);
    const boxAfter = await counts(c, shortBox.inv);
    const meAfter = await counts(c, mine);
    const player = delta(meBefore, meAfter);
    return { boxBefore, boxAfter, playerBefore: meBefore, playerAfter: meAfter, box: delta(boxBefore, boxAfter), player, picks: player[pick] ?? 0 };
  });
  console.error(`[craft-two-way] own_craft_not_enough_in_box: ${JSON.stringify(r9)}`);
  const ok9 =
    (r9.playerBefore["PrimalItemResource_Thatch_C"] ?? 0) === 0 &&
    r9.picks === 0 &&
    Object.keys(r9.box).length === 0 &&
    Object.keys(r9.player).length === 0;

  // 10. Box closed mid-batch: 2 requests, close box, 3 more requests -> 2 picks, exact 2 recipes.
  const r10 = await ctx.step("own_craft_box_closed_mid_batch", async () => {
    const fresh = await spawnStoreAt(BOX, 0, -180);
    for (const [k, v] of Object.entries(STONE_PICK_RECIPE)) await c.giveItem(fresh.actor, `${RES}/${k.replace(/_C$/, "")}.${k}`, { quantity: v * 5 });
    const bp = await c.giveItem(pawn.actor, STONE_PICK, { blueprint: true, quantity: 1 });
    const picksBefore = (await counts(c, mine))[pick] ?? 0;
    const boxBefore = await counts(c, fresh.inv);
    const meBefore = await counts(c, mine);
    await c.callUFunc(pc.actor, "ServerRequestActorItems", [fresh.inv, true, false]);
    await craft(mine, bp.item_id);
    await craft(mine, bp.item_id);
    await c.callUFunc(pc.actor, "ServerActorCloseRemoteInventory", [fresh.inv]);
    for (let i = 0; i < 3; i++) await craft(mine, bp.item_id);
    const waitedS = await stepUntil(c, async () => ((await counts(c, mine))[pick] ?? 0) >= picksBefore + 2, 60);
    await c.stepTicks({ seconds: 4 }, 30_000);
    const boxAfter = await counts(c, fresh.inv);
    const meAfter = await counts(c, mine);
    const player = delta(meBefore, meAfter);
    return { boxBefore, boxAfter, playerBefore: meBefore, playerAfter: meAfter, box: delta(boxBefore, boxAfter), player, picks: player[pick] ?? 0, waitedS };
  });
  console.error(`[craft-two-way] own_craft_box_closed_mid_batch: ${JSON.stringify(r10)}`);
  const ok10 =
    r10.picks === 2 &&
    noPositive(r10.box) &&
    noPositive(withoutKeys(r10.player, pick)) &&
    same(withoutKeys(addCounts(r10.box, r10.player), pick), negateCounts(scaleCounts(STONE_PICK_RECIPE, 2)));

  // 11. Box out of reach mid-batch: 2 requests, teleport player 50 m away without closing,
  // 3 more requests -> 2 picks, exact 2 recipes (RemoteInventoryAllowViewing blocks the rest).
  const r11 = await ctx.step("own_craft_box_out_of_reach_mid_batch", async () => {
    const fresh = await spawnStoreAt(BOX, 180, -180);
    for (const [k, v] of Object.entries(STONE_PICK_RECIPE)) await c.giveItem(fresh.actor, `${RES}/${k.replace(/_C$/, "")}.${k}`, { quantity: v * 5 });
    const bp = await c.giveItem(pawn.actor, STONE_PICK, { blueprint: true, quantity: 1 });
    const picksBefore = (await counts(c, mine))[pick] ?? 0;
    const boxBefore = await counts(c, fresh.inv);
    const meBefore = await counts(c, mine);
    try {
      await c.callUFunc(pc.actor, "ServerRequestActorItems", [fresh.inv, true, false]);
      await craft(mine, bp.item_id);
      await craft(mine, bp.item_id);
      await c.teleport(pawn.actor, [at[0] + 5000, at[1], at[2]]);
      await c.stepTicks({ ticks: 2 });
      for (let i = 0; i < 3; i++) await craft(mine, bp.item_id);
      const waitedS = await stepUntil(c, async () => ((await counts(c, mine))[pick] ?? 0) >= picksBefore + 2, 60);
      await c.stepTicks({ seconds: 4 }, 30_000);
      const boxAfter = await counts(c, fresh.inv);
      const meAfter = await counts(c, mine);
      const player = delta(meBefore, meAfter);
      return { boxBefore, boxAfter, playerBefore: meBefore, playerAfter: meAfter, box: delta(boxBefore, boxAfter), player, picks: player[pick] ?? 0, waitedS };
    } finally {
      await c.callUFunc(pc.actor, "ServerActorCloseRemoteInventory", [fresh.inv]);
      await c.teleport(pawn.actor, at);
    }
  });
  console.error(`[craft-two-way] own_craft_box_out_of_reach_mid_batch: ${JSON.stringify(r11)}`);
  const ok11 =
    r11.picks === 2 &&
    noPositive(r11.box) &&
    noPositive(withoutKeys(r11.player, pick)) &&
    same(withoutKeys(addCounts(r11.box, r11.player), pick), negateCounts(scaleCounts(STONE_PICK_RECIPE, 2)));

  return {
    name: "craft-two-way (own inventory <- open box / Argentavis / smithy, five in a row, short box, closed/out-of-reach mid-batch; smithy <- player; refused and closed move nothing)",
    pass: ok1 && ok2 && ok3 && ok4 && ok5 && ok6 && ok7 && ok8 && ok9 && ok10 && ok11,
    metrics: {
      ownCraftFromOpenBox: { pass: ok1, ...r1 },
      refusedOwnCraft: { pass: ok2, ...r2 },
      ownCraftAfterClose: { pass: ok3, ...r3 },
      smithyCraftFromPlayer: { pass: ok4, ...r4 },
      ownCraftFromOpenArgentavis: { pass: ok5, ...r5 },
      ownCraftFromOpenSmithy: { pass: ok6, ...r6 },
      ownCraftFiveInARow: { pass: ok7, ...r7 },
      smithyFiveInARow: { pass: ok8, ...r8 },
      ownCraftNotEnoughInBox: { pass: ok9, ...r9 },
      ownCraftBoxClosedMidBatch: { pass: ok10, ...r10 },
      ownCraftBoxOutOfReachMidBatch: { pass: ok11, ...r11 },
    },
    notes: [same(r1.box, {}) ? "box unchanged in case 1: pull did not run" : "box paid the recipe in case 1"],
  };
}
