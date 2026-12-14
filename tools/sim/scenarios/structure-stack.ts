// Scenario: stacked work structures (livemods/src/stacking) on the real server code. Every step
// stands on its own (its own fresh survivor, items and spot), so `--only <step>` reruns one on a
// warm testmap (four 3.5-min full reruns went into one-at-a-time fixes, Dec 14):
//   five_mortars_one_actor: five Mortar and Pestle items placed onto one spot -> one actor, "x5",
//      CraftingItemSpeed 5;
//   stack_crafts_5x: 20 Stone Pick crafts (a real blueprint, 5 s each) in a mortar x5 and in a single
//      mortar beside it: the stack takes 1/5 of the time (both measured in the same run);
//   forge_stack_smelts_5x: five refining forges stacked and one single, both lit with metal and wood:
//      the stack smelts 5x as fast and burns 5x the wood (FuelConsumptionIntervalsMultiplier / 5);
//   eleventh_stays_separate: ten mortars make x10; the 11th lands beside it as its own structure;
//   pickup_and_demolish_give_everything_back: demolishing an x10 gives back the other 9 mortars; a
//      fresh x5 picked up gives back all 5 (ARK allows pickup only shortly after placement); three
//      beds stacked -> "x3" with a third of the respawn cooldown, and demolishing them gives back 2;
//   forge_stack_for_restart: a forge x5 is left in place and the world saved; after a restart of the
//      testmap, `--only after_restart` finds it again as x5 with its rates back, then picks it up.
// Placement is ARK's own ServerRequestPlaceStructure, pickup and demolish ServerMultiUse, crafting
// ServerCraftItem, all from a stand-in survivor (player.ts) the way a client asks.
import { type Survivor, USE, inventoryOf, spawnSurvivor, stepUntil } from "../player.ts";
import type { SimClient, Vec3 } from "../rpc.ts";
import { type SimScenarioContext, type StepVerdict, defineScenario } from "../runner.ts";

type Ref = { ptr: string; class: string; name: string };
const MISC = "/Game/PrimalEarth/CoreBlueprints/Items/Structures/Misc";
const RES = "/Game/PrimalEarth/CoreBlueprints/Resources";
const item = (dir: string, n: string) => `${dir}/${n}.${n}_C`;
const MORTAR = item(MISC, "PrimalItemStructure_MortarAndPestle");
const FORGE = item(MISC, "PrimalItemStructure_Forge");
const BED = item(MISC, "PrimalItemStructure_Bed_Simple");
const PICK = "/Game/PrimalEarth/CoreBlueprints/Weapons/PrimalItem_WeaponStonePick.PrimalItem_WeaponStonePick_C";
const METAL = item(RES, "PrimalItemResource_Metal");
const WOOD = item(RES, "PrimalItemResource_Wood");
const INGOT = item(RES, "PrimalItemResource_MetalIngot");
const TEAM = 50_085;
/** Where the survivor of the first step stands; each step works 3000 cm further along Y. */
const AT: Vec3 = [-12_000, 3000, 22_000];
const STRUCTURES = ["MortarAndPestle_C", "Forge_C", "SimpleBed_C"];

const dist2 = (a: Vec3, b: Vec3) => (a[0] - b[0]) ** 2 + (a[1] - b[1]) ** 2;
const within = (x: number, want: number, tol: number) => Math.abs(x - want) <= want * tol;
const count = async (c: SimClient, inv: string, cls: string) => (await inventoryOf(c, inv, cls)).total;

/** Structures of `cls` this scenario's team owns within `radius` cm of `at` (sideways). */
async function near(c: SimClient, cls: string, at: Vec3, radius = 400) {
  const out: { actor: string; at: Vec3 }[] = [];
  for (const a of (await c.findActors({ class: cls, limit: 1000 })).actors) {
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

/** A fresh survivor at step `slot`'s spot, with that spot cleared of this team's structures and the items handed over. */
async function stage(ctx: SimScenarioContext, slot: number, give: Array<[string, number]>) {
  const c = ctx.client;
  const at: Vec3 = [AT[0], AT[1] + slot * 3000, AT[2]];
  for (const cls of STRUCTURES) for (const a of await near(c, cls, at, 1500)) await c.destroy(a.actor);
  const p = await spawnSurvivor(c, at, { team: TEAM, cleanup: ctx.cleanup });
  for (const [cls, n] of give) await c.giveItem(p.pawn, cls, { quantity: n });
  const me = await p.at();
  /** A spot in front of the survivor (+X) at floor height. */
  const below = (dx: number, dy: number): Vec3 => [me[0] + dx, me[1] + dy, me[2] - 80];
  return { p, below };
}

/** `n` of `cls` placed onto one spot; returns the stack actor. */
async function build(p: Survivor, cls: string, at: Vec3, n: number, lift = 40) {
  const first = await p.place(cls, at);
  for (let i = 1; i < n; i++) await p.place(cls, [first.at[0], first.at[1], first.at[2] + lift]);
  return first;
}

export const scenario = defineScenario({
  name: "structure-stack",
  steps: [
    {
      name: "five_mortars_one_actor",
      async run(ctx): Promise<StepVerdict> {
        const c = ctx.client;
        const { p, below } = await stage(ctx, 0, [[MORTAR, 5]]);
        const first = await build(p, MORTAR, below(200, 0), 5);
        const r = { actors: (await near(c, "MortarAndPestle_C", first.at)).length, ...(await stack(c, first.actor)), itemsLeft: await count(c, p.inv, MORTAR) };
        return { pass: r.actors === 1 && r.box === "x5" && r.speed === 5 && r.itemsLeft === 0, metrics: r };
      },
    },
    {
      name: "stack_crafts_5x",
      timeoutS: 570,
      async run(ctx): Promise<StepVerdict> {
        const c = ctx.client;
        const { p, below } = await stage(ctx, 1, [[MORTAR, 6]]);
        const stacked = await build(p, MORTAR, below(200, 0), 5);
        const single = await p.place(MORTAR, below(200, 400));
        const crafts = 20;
        const before = await stack(c, stacked.actor);
        const invs: string[] = [];
        for (const s of [single, stacked]) invs.push((await p.craft(s.actor, PICK, crafts)).inv);
        const stackS = await stepUntil(c, async () => (await count(c, invs[1]!, PICK)) >= crafts, 60, 0.25);
        const stackDone = await count(c, invs[1]!, PICK);
        const singleDone = await count(c, invs[0]!, PICK);
        const singleS = stackS + (await stepUntil(c, async () => (await count(c, invs[0]!, PICK)) >= crafts, 200, 0.25));
        const r = {
          crafts, stackBox: before.box, stackSpeed: before.speed, stackS, stackDone, singleS, singleDoneWhenStackFinished: singleDone,
          speedup: Math.round((singleS / stackS) * 100) / 100,
        };
        return { pass: r.stackS < 60 && within(r.speedup, 5, 0.15), metrics: r };
      },
    },
    {
      name: "forge_stack_smelts_5x",
      timeoutS: 570,
      async run(ctx): Promise<StepVerdict> {
        const c = ctx.client;
        const { p, below } = await stage(ctx, 2, [[FORGE, 6]]);
        const f = await build(p, FORGE, below(200, 300), 5, 60);
        const single = await p.place(FORGE, below(200, -300));
        const sides = [single.actor, f.actor];
        const invs: string[] = [];
        for (const a of sides) {
          invs.push((await c.getProp<Ref>(a, "MyInventoryComponent")).ptr);
          await c.giveItem(a, METAL, { quantity: 100 });
          await c.giveItem(a, WOOD, { quantity: 100 });
        }
        const wood0 = await Promise.all(invs.map((i) => count(c, i, WOOD)));
        for (const a of sides) await c.callUFunc(a, "SetContainerActive", [true]);
        const stackS = await stepUntil(c, async () => (await count(c, invs[1]!, INGOT)) >= 15, 200, 1);
        const singleAtStack = await count(c, invs[0]!, INGOT);
        const singleS = stackS + (await stepUntil(c, async () => (await count(c, invs[0]!, INGOT)) >= 3, 200, 1));
        const wood1 = await Promise.all(invs.map((i) => count(c, i, WOOD)));
        for (const a of sides) await c.callUFunc(a, "SetContainerActive", [false]);
        const st = await stack(c, f.actor);
        const r = {
          stack: st, forgesNear: (await near(c, "Forge_C", f.at, 150)).length, stackSPer: stackS / 15, singleSPer: singleS / 3,
          speedup: Math.round((singleS / 3 / (stackS / 15)) * 100) / 100, singleIngotsWhenStackHad15: singleAtStack,
          woodUsed: { single: wood0[0]! - wood1[0]!, stack: wood0[1]! - wood1[1]! },
        };
        return { pass: r.forgesNear === 1 && st.box === "x5" && within(r.speedup, 5, 0.2) && within(st.fuel, 0.2, 0.01), metrics: r };
      },
    },
    {
      name: "eleventh_stays_separate",
      async run(ctx): Promise<StepVerdict> {
        const c = ctx.client;
        const { p, below } = await stage(ctx, 3, [[MORTAR, 11]]);
        const first = await build(p, MORTAR, below(200, 0), 10);
        const ten = await stack(c, first.actor);
        await p.place(MORTAR, [first.at[0], first.at[1], first.at[2] + 40]);
        const others = (await near(c, "MortarAndPestle_C", first.at)).filter((a) => a.actor !== first.actor && dist2(a.at, first.at) < 150 ** 2);
        const r = { ten: ten.box, tenSpeed: ten.speed, afterEleventh: (await stack(c, first.actor)).box, separate: others.length, itemsLeft: await count(c, p.inv, MORTAR) };
        return { pass: r.ten === "x10" && r.tenSpeed === 10 && r.afterEleventh === "x10" && r.separate === 1, metrics: r };
      },
    },
    {
      name: "pickup_and_demolish_give_everything_back",
      async run(ctx): Promise<StepVerdict> {
        const c = ctx.client;
        const { p, below } = await stage(ctx, 4, [[MORTAR, 15], [BED, 3]]);
        const ten = await build(p, MORTAR, below(200, 0), 10);
        const before = await count(c, p.inv, MORTAR);
        const demolished = await p.use(ten.actor, USE.demolish);
        const demolishGaveMortars = (await count(c, p.inv, MORTAR)) - before;
        const fresh = await build(p, MORTAR, below(200, 0), 5);
        const freshBox = (await stack(c, fresh.actor)).box;
        const beforePickup = await count(c, p.inv, MORTAR);
        const picked = await p.use(fresh.actor, USE.pickup);
        const pickedUp = (await count(c, p.inv, MORTAR)) - beforePickup;
        const bed = await build(p, BED, below(200, 0), 3, 30);
        const beds = await near(c, "SimpleBed_C", bed.at);
        const b = await c.getProps<Record<string, unknown>>(bed.actor, ["BedName", "UseCooldownTime"]);
        const bedsBefore = await count(c, p.inv, BED);
        const bedGone = await p.use(bed.actor, USE.demolish);
        const r = {
          demolishGaveMortars, stackGone: demolished.gone, freshBox, pickedUp, freshGone: picked.gone, bedActors: beds.length, bedName: b.BedName,
          bedCooldown: b.UseCooldownTime, demolishGaveBeds: (await count(c, p.inv, BED)) - bedsBefore, bedGone: bedGone.gone,
        };
        const pass = r.demolishGaveMortars === 9 && r.stackGone && r.freshBox === "x5" && r.pickedUp === 5 && r.freshGone && r.bedActors === 1
          && r.bedName === "x3" && within(Number(r.bedCooldown), 100, 0.01) && r.demolishGaveBeds === 2 && r.bedGone;
        return { pass, metrics: r };
      },
    },
    {
      name: "forge_stack_for_restart",
      async run(ctx): Promise<StepVerdict> {
        const c = ctx.client;
        const { p, below } = await stage(ctx, 5, [[FORGE, 5]]);
        const f = await build(p, FORGE, below(200, 0), 5, 60);
        const st = await stack(c, f.actor);
        await c.exec("saveworld");
        return { pass: st.box === "x5", metrics: st, notes: ["forge x5 left in place and saved: restart the testmap, then run with `--only after_restart`"] };
      },
    },
    {
      name: "after_restart",
      manual: true,
      async run(ctx): Promise<StepVerdict> {
        const c = ctx.client;
        const at: Vec3 = [AT[0], AT[1] + 5 * 3000, AT[2]];
        const found = await near(c, "Forge_C", [at[0] + 200, at[1], at[2]]);
        const stacks = await Promise.all(found.map((f) => stack(c, f.actor)));
        const i = stacks.findIndex((x) => x.box === "x5");
        const p = await spawnSurvivor(c, at, { team: TEAM, cleanup: ctx.cleanup });
        const forgesBefore = await count(c, p.inv, FORGE);
        if (i >= 0) await p.use(found[i]!.actor, USE.pickup);
        const s = stacks[i] ?? null;
        const r = { forges: found.length, stack: s, pickedUpForges: (await count(c, p.inv, FORGE)) - forgesBefore };
        return { pass: r.forges === 1 && s?.speed === 5 && within(s.fuel, 0.2, 0.01) && r.pickedUpForges === 5, metrics: r };
      },
    },
  ],
});
