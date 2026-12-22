// Scenario: an ammo wheel pick swaps directly to the new ammo weapon WITHOUT ever putting the
// gun away to WeapFists_C, and conserves every arrow/dart (zero lost or duplicated).
// On a server with `livemods` active, `ServerRequestInventoryUseItemWithItem` swaps the weapon
// directly in one tick (`livemods/src/weapons/live.rs`); `afterDrop` must ALREADY be the new
// weapon class, never `WeapFists_C`.
import type { ObjRef, SimClient, SimScenarioContext, SimScenarioResult } from "../rpc.ts";

const PC_CLASS = "/Game/PrimalEarth/CoreBlueprints/PlayerControllerBlueprint.PlayerControllerBlueprint_C";
const PAWN = "/Game/PrimalEarth/CoreBlueprints/PlayerPawnTest_Male.PlayerPawnTest_Male_C";
const W = "/Game/PrimalEarth/CoreBlueprints/Weapons";
const CROSSBOW = `${W}/PrimalItem_WeaponCrossbow.PrimalItem_WeaponCrossbow_C`;
const STONE = `${W}/PrimalItemAmmo_ArrowStone.PrimalItemAmmo_ArrowStone_C`;
const TRANQ = `${W}/PrimalItemAmmo_ArrowTranq.PrimalItemAmmo_ArrowTranq_C`;

interface InHand {
  weapon: string | null;
  ammo: string | null;
  clip: number;
}

async function inHand(c: SimClient, pawn: string): Promise<InHand> {
  const w = await c.getProp<ObjRef | null>(pawn, "CurrentWeapon");
  if (!w?.ptr) return { weapon: null, ammo: null, clip: 0 };
  const ammo = await c.getProp<ObjRef | null>(w.ptr, "WeaponAmmoItemTemplate").catch(() => null);
  const clip = await c.getProp<number>(w.ptr, "CurrentAmmoInClip").catch(() => 0);
  return { weapon: w.class, ammo: ammo?.name ?? null, clip: typeof clip === "number" ? clip : 0 };
}

async function itemQty(c: SimClient, itemPtr: string): Promise<number> {
  const q = await c.getProp<number>(itemPtr, "ItemQuantity").catch(() => 0);
  return typeof q === "number" ? q : 0;
}

export async function run(ctx: SimScenarioContext): Promise<SimScenarioResult> {
  const c = ctx.client;
  const at: [number, number, number] = [6000, -2000, 22_000];
  const { pc, pawn } = await ctx.step("spawn_possessed_player", async () => {
    const pc = await c.spawn(PC_CLASS, { location: at });
    ctx.cleanup(async () => void (await c.destroy(pc.actor)));
    const pawn = await c.spawn(PAWN, { location: at });
    ctx.cleanup(async () => void (await c.destroy(pawn.actor)));
    await c.callUFunc(pc.actor, "Possess", [pawn.actor]);
    await c.setProp(pawn.actor, "CharacterMovement.GravityScale", 0);
    await c.setProp(pawn.actor, "CharacterMovement.MovementMode", 5);
    await c.stepTicks({ ticks: 2 });
    return { pc, pawn };
  });
  const items = await ctx.step("give_crossbow_and_arrows", async () => {
    const stone = await c.giveItem(pawn.actor, STONE, { quantity: 25 });
    const tranq = await c.giveItem(pawn.actor, TRANQ, { quantity: 25 });
    const bow = await c.giveItem(pawn.actor, CROSSBOW, { quantity: 1 });
    return { stone, tranq, bow };
  });
  const equip = async () => {
    await c.callUFunc(pc.actor, "ServerRequestInventoryUseItem", [items.bow.inventory, items.bow.item_id]);
    await c.stepTicks({ seconds: 1 }, 30_000);
    return inHand(c, pawn.actor);
  };
  const pickSeamless = async (ammo: { item_id: unknown }) => {
    await c.callUFunc(pc.actor, "ServerRequestInventoryUseItemWithItem", [items.bow.inventory, ammo.item_id, items.bow.item_id, 0]);
    await c.stepTicks({ ticks: 3 }, 30_000);
    const immediate = await inHand(c, pawn.actor);
    await c.stepTicks({ seconds: 0.5 }, 30_000);
    const settled = await inHand(c, pawn.actor);
    return { immediate, settled };
  };

  const start = await ctx.step("equip_crossbow_with_the_hotbar_rpc", equip);
  const stoneBefore = (await itemQty(c, items.stone.item)) + start.clip;
  const tranqBefore = await itemQty(c, items.tranq.item);

  const toTranq = await ctx.step("wheel_pick_tranq_seamless", () => pickSeamless(items.tranq));
  const stoneAfterTranq = await itemQty(c, items.stone.item);
  const tranqAfterTranq = (await itemQty(c, items.tranq.item)) + toTranq.settled.clip;

  const toStone = await ctx.step("wheel_pick_stone_seamless", () => pickSeamless(items.stone));
  const stoneAfterStone = (await itemQty(c, items.stone.item)) + toStone.settled.clip;
  const tranqAfterStone = await itemQty(c, items.tranq.item);

  console.error(
    `[wheel-ammo] ${JSON.stringify({
      start,
      toTranq,
      toStone,
      counts: { stoneBefore, stoneAfterTranq, stoneAfterStone, tranqBefore, tranqAfterTranq, tranqAfterStone },
    })}`,
  );

  const checks = {
    startsOnStone: start.weapon === "WeapCrossbow_C" && start.ammo === "PrimalItemAmmo_ArrowStone_C",
    tranqNeverEquippedFists:
      toTranq.immediate.weapon === "WeapCrossbow_Tranq_C" &&
      toTranq.immediate.ammo === "PrimalItemAmmo_ArrowTranq_C",
    stoneNeverEquippedFists:
      toStone.immediate.weapon === "WeapCrossbow_C" &&
      toStone.immediate.ammo === "PrimalItemAmmo_ArrowStone_C",
    stoneAmmoConserved: stoneAfterTranq === stoneBefore && stoneAfterStone === stoneBefore,
    tranqAmmoConserved: tranqAfterTranq === tranqBefore && tranqAfterStone === tranqBefore,
  };
  return {
    name: "wheel-ammo (seamless single-RPC ammo swap: zero Fists transition, exact ammo conservation)",
    pass: Object.values(checks).every(Boolean),
    metrics: { checks, start, toTranq, toStone },
    notes: [
      checks.tranqNeverEquippedFists && checks.stoneNeverEquippedFists
        ? "single-RPC swap kept the crossbow in hand directly (zero WeapFists_C)"
        : "REGRESSION: weapon was put away to Fists during ammo switch",
    ],
  };
}
