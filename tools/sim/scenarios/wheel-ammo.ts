// Scenario: an ammo wheel pick ends with the weapon back in hand on the new ammo, on the real server.
// The wheel (ark-render/src/wheel/reequip.rs) sends exactly two stock RPCs:
//   1. drop the picked ammo onto the weapon: `ServerRequestInventoryUseItemWithItem(inv, ammo, weapon, 0)`
//      (`LocalUseItemOntoItem`); stock ARK swaps the weapon template and unequips the weapon;
//   2. equip the weapon item again: `ServerRequestInventoryUseItem(inv, weapon)` (`UPrimalItem::LocalUse`,
//      the hotbar path), once the unequip has reached the client.
// Both run on a spawned, possessed player: Crossbow on Stone -> Tranq -> Stone.
import type { ObjRef, SimClient } from "../rpc.ts";
import type { SimScenarioContext, SimScenarioResult } from "../runner.ts";

const PC_CLASS = "/Game/PrimalEarth/CoreBlueprints/PlayerControllerBlueprint.PlayerControllerBlueprint_C";
const PAWN = "/Game/PrimalEarth/CoreBlueprints/PlayerPawnTest_Male.PlayerPawnTest_Male_C";
const W = "/Game/PrimalEarth/CoreBlueprints/Weapons";
const CROSSBOW = `${W}/PrimalItem_WeaponCrossbow.PrimalItem_WeaponCrossbow_C`;
const STONE = `${W}/PrimalItemAmmo_ArrowStone.PrimalItemAmmo_ArrowStone_C`;
const TRANQ = `${W}/PrimalItemAmmo_ArrowTranq.PrimalItemAmmo_ArrowTranq_C`;

interface InHand {
  weapon: string | null;
  ammo: string | null;
}

async function inHand(c: SimClient, pawn: string): Promise<InHand> {
  const w = await c.getProp<ObjRef | null>(pawn, "CurrentWeapon");
  if (!w?.ptr) return { weapon: null, ammo: null };
  const ammo = await c.getProp<ObjRef | null>(w.ptr, "WeaponAmmoItemTemplate").catch(() => null);
  return { weapon: w.class, ammo: ammo?.name ?? null };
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
  const pick = async (ammo: { item_id: unknown }) => {
    await c.callUFunc(pc.actor, "ServerRequestInventoryUseItemWithItem", [items.bow.inventory, ammo.item_id, items.bow.item_id, 0]);
    await c.stepTicks({ seconds: 0.5 }, 30_000);
    const dropped = await inHand(c, pawn.actor);
    return { afterDrop: dropped, afterReequip: await equip() };
  };

  const start = await ctx.step("equip_crossbow_with_the_hotbar_rpc", equip);
  const toTranq = await ctx.step("wheel_pick_tranq", () => pick(items.tranq));
  const toStone = await ctx.step("wheel_pick_stone", () => pick(items.stone));
  console.error(`[wheel-ammo] ${JSON.stringify({ start, toTranq, toStone })}`);

  const checks = {
    startsOnStone: start.weapon === "WeapCrossbow_C" && start.ammo === "PrimalItemAmmo_ArrowStone_C",
    tranqPickBackInHand: toTranq.afterReequip.weapon === "WeapCrossbow_Tranq_C" && toTranq.afterReequip.ammo === "PrimalItemAmmo_ArrowTranq_C",
    stonePickBackInHand: toStone.afterReequip.weapon === "WeapCrossbow_C" && toStone.afterReequip.ammo === "PrimalItemAmmo_ArrowStone_C",
  };
  return {
    name: "wheel-ammo (ammo pick = stock drop-onto-weapon + hotbar re-equip; weapon back in hand on the new ammo)",
    pass: Object.values(checks).every(Boolean),
    metrics: { checks, start, toTranq, toStone },
    notes: [
      toTranq.afterDrop.weapon && !/Fists/i.test(toTranq.afterDrop.weapon)
        ? "the drop alone kept the weapon in hand"
        : "the stock drop unequips the weapon (why the wheel re-equips)",
    ],
  };
}
