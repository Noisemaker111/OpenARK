// Scenario (b): Ammo switch — spawn a possessed player pawn, give Crossbow + Stone Arrows + Tranq Arrows,
// equip Crossbow, invoke the exact stock server RPC behind the ammo wheel
// (`AShooterPlayerController::ServerRequestInventoryUseItemWithItem` -> `UPrimalItem::UseItemOntoItem`),
// and read equipped weapon / ammo template / clip ammo server-side.
import type { ObjRef } from "../rpc.ts";
import type { SimScenarioContext, SimScenarioResult } from "../runner.ts";

const PC_CLASS = "/Game/PrimalEarth/CoreBlueprints/PlayerControllerBlueprint.PlayerControllerBlueprint_C";
const PLAYER_PAWN_CLASS = "/Game/PrimalEarth/CoreBlueprints/PlayerPawnTest_Male.PlayerPawnTest_Male_C";
const CROSSBOW_CLASS = "/Game/PrimalEarth/CoreBlueprints/Weapons/PrimalItem_WeaponCrossbow.PrimalItem_WeaponCrossbow_C";
const STONE_ARROW_CLASS = "/Game/PrimalEarth/CoreBlueprints/Weapons/PrimalItemAmmo_ArrowStone.PrimalItemAmmo_ArrowStone_C";
const TRANQ_ARROW_CLASS = "/Game/PrimalEarth/CoreBlueprints/Weapons/PrimalItemAmmo_ArrowTranq.PrimalItemAmmo_ArrowTranq_C";

interface WeaponSnapshot {
  currentWeapon: ObjRef | null;
  weaponAmmoTemplate: ObjRef | null;
  weaponClipAmmo: number | null;
  itemWeaponTemplate: ObjRef | null;
  itemClipAmmo: number | null;
}

async function readWeaponState(ctx: SimScenarioContext, pawnPtr: string, weaponItemPtr: string): Promise<WeaponSnapshot> {
  const curWep = await ctx.client.getProp<ObjRef | null>(pawnPtr, "CurrentWeapon");
  let weaponAmmoTemplate: ObjRef | null = null;
  let weaponClipAmmo: number | null = null;
  if (curWep && curWep.ptr) {
    const wProps = await ctx.client.getProps<{ WeaponAmmoItemTemplate?: ObjRef | null; CurrentAmmoInClip?: number }>(curWep.ptr, [
      "WeaponAmmoItemTemplate",
      "CurrentAmmoInClip",
    ]);
    weaponAmmoTemplate = wProps.WeaponAmmoItemTemplate ?? null;
    weaponClipAmmo = typeof wProps.CurrentAmmoInClip === "number" ? wProps.CurrentAmmoInClip : null;
  }
  const iProps = await ctx.client.getProps<{ WeaponTemplate?: ObjRef | null; WeaponClipAmmo?: number }>(weaponItemPtr, [
    "WeaponTemplate",
    "WeaponClipAmmo",
  ]);
  return {
    currentWeapon: curWep,
    weaponAmmoTemplate,
    weaponClipAmmo,
    itemWeaponTemplate: iProps.WeaponTemplate ?? null,
    itemClipAmmo: typeof iProps.WeaponClipAmmo === "number" ? iProps.WeaponClipAmmo : null,
  };
}

async function equipCrossbow(ctx: SimScenarioContext, pawnPtr: string, crossbowItemPtr: string) {
  let cur = await ctx.client.getProp<ObjRef | null>(pawnPtr, "CurrentWeapon");
  if (!cur || /WeapFists/i.test(cur.class)) {
    await ctx.client.callUFunc(crossbowItemPtr, "Use", [false]);
    await ctx.client.stepTicks({ ticks: 3 });
    cur = await ctx.client.getProp<ObjRef | null>(pawnPtr, "CurrentWeapon");
  }
  if (!cur || /WeapFists/i.test(cur.class)) {
    await ctx.client.callUFunc(pawnPtr, "GivePrimalItemWeapon", [crossbowItemPtr]);
    await ctx.client.stepTicks({ ticks: 3 });
  }
}

export async function run(ctx: SimScenarioContext): Promise<SimScenarioResult> {
  const { pc, pawn } = await ctx.step("spawn_possessed_player_pawn", async () => {
    const pcSp = await ctx.client.spawn(PC_CLASS, { location: [5000, 0, 22_000] });
    ctx.cleanup(async () => {
      await ctx.client.destroy(pcSp.actor);
    });
    const sp = await ctx.client.spawn(PLAYER_PAWN_CLASS, { location: [5000, 0, 22_000] });
    ctx.cleanup(async () => {
      await ctx.client.destroy(sp.actor);
    });
    await ctx.client.callUFunc(pcSp.actor, "Possess", [sp.actor]);
    await ctx.client.setProp(sp.actor, "CharacterMovement.GravityScale", 0);
    await ctx.client.setProp(sp.actor, "CharacterMovement.MovementMode", 5);
    await ctx.client.stepTicks({ ticks: 2 });
    return { pc: pcSp, pawn: sp };
  });

  const items = await ctx.step("give_crossbow_and_two_arrow_types", async () => {
    const stone = await ctx.client.giveItem(pawn.actor, STONE_ARROW_CLASS, { quantity: 25 });
    const tranq = await ctx.client.giveItem(pawn.actor, TRANQ_ARROW_CLASS, { quantity: 25 });
    const crossbow = await ctx.client.giveItem(pawn.actor, CROSSBOW_CLASS, { quantity: 1, equip: false });
    await ctx.client.stepTicks({ ticks: 2 });
    return { stone, tranq, crossbow };
  });

  await ctx.step("equip_crossbow", () => equipCrossbow(ctx, pawn.actor, items.crossbow.item));
  const before = await ctx.step("read_state_before_switch", () => readWeaponState(ctx, pawn.actor, items.crossbow.item));

  // Call the exact stock RPC the client ammo wheel invokes (`LocalUseItemOntoItem` ->
  // `AShooterPlayerController::ServerRequestInventoryUseItemWithItem` -> `UPrimalItem::UseItemOntoItem`).
  await ctx.step("switch_to_tranq_via_server_rpc", async () => {
    await ctx.client.callUFunc(pc.actor, "ServerRequestInventoryUseItemWithItem", [
      items.crossbow.inventory,
      items.tranq.item_id,
      items.crossbow.item_id,
      0,
    ]);
    await ctx.client.stepTicks({ ticks: 3 });
  });

  const afterTranqSwitch = await ctx.step("read_state_after_tranq_switch", () =>
    readWeaponState(ctx, pawn.actor, items.crossbow.item),
  );

  // Stock ASE unequips the crossbow when swapping its WeaponTemplate; re-equip to verify the server spawns WeapCrossbow_Tranq_C + Tranq ammo.
  const stayedEquipped = Boolean(afterTranqSwitch.currentWeapon && !/WeapFists/i.test(afterTranqSwitch.currentWeapon.class));
  if (!stayedEquipped) {
    await ctx.step("reequip_after_tranq_switch", () => equipCrossbow(ctx, pawn.actor, items.crossbow.item));
  }
  const afterTranqEquipped = await ctx.step("read_equipped_tranq_state", () =>
    readWeaponState(ctx, pawn.actor, items.crossbow.item),
  );

  // Switch back to Stone Arrows via the same stock RPC and verify.
  await ctx.step("switch_back_to_stone_via_server_rpc", async () => {
    await ctx.client.callUFunc(pc.actor, "ServerRequestInventoryUseItemWithItem", [
      items.crossbow.inventory,
      items.stone.item_id,
      items.crossbow.item_id,
      0,
    ]);
    await ctx.client.stepTicks({ ticks: 3 });
  });
  await ctx.step("reequip_after_stone_switch", () => equipCrossbow(ctx, pawn.actor, items.crossbow.item));
  const afterStoneEquipped = await ctx.step("read_equipped_stone_state", () =>
    readWeaponState(ctx, pawn.actor, items.crossbow.item),
  );

  const stoneBeforeOk =
    before.currentWeapon?.class === "WeapCrossbow_C" &&
    before.weaponAmmoTemplate?.name === "PrimalItemAmmo_ArrowStone_C";
  const tranqAfterOk =
    afterTranqSwitch.itemWeaponTemplate?.name === "WeapCrossbow_Tranq_C" &&
    afterTranqEquipped.currentWeapon?.class === "WeapCrossbow_Tranq_C" &&
    afterTranqEquipped.weaponAmmoTemplate?.name === "PrimalItemAmmo_ArrowTranq_C";
  const stoneBackOk =
    afterStoneEquipped.currentWeapon?.class === "WeapCrossbow_C" &&
    afterStoneEquipped.weaponAmmoTemplate?.name === "PrimalItemAmmo_ArrowStone_C";

  const pass = stoneBeforeOk && tranqAfterOk && stoneBackOk;
  return {
    name: "ammo (Crossbow Stone -> Tranq -> Stone via stock ServerRequestInventoryUseItemWithItem)",
    pass,
    metrics: {
      stayedEquippedAfterSwitch: stayedEquipped,
      before: {
        weapon: before.currentWeapon?.class ?? null,
        ammo: before.weaponAmmoTemplate?.name ?? null,
        clip: before.weaponClipAmmo,
        itemClip: before.itemClipAmmo,
        itemWeaponTemplate: before.itemWeaponTemplate?.name ?? null,
      },
      immediatelyAfterTranqRpc: {
        weapon: afterTranqSwitch.currentWeapon?.class ?? null,
        ammo: afterTranqSwitch.weaponAmmoTemplate?.name ?? null,
        itemWeaponTemplate: afterTranqSwitch.itemWeaponTemplate?.name ?? null,
      },
      afterTranqReequip: {
        weapon: afterTranqEquipped.currentWeapon?.class ?? null,
        ammo: afterTranqEquipped.weaponAmmoTemplate?.name ?? null,
        clip: afterTranqEquipped.weaponClipAmmo,
        itemClip: afterTranqEquipped.itemClipAmmo,
      },
      afterStoneSwitchBack: {
        weapon: afterStoneEquipped.currentWeapon?.class ?? null,
        ammo: afterStoneEquipped.weaponAmmoTemplate?.name ?? null,
        clip: afterStoneEquipped.weaponClipAmmo,
        itemClip: afterStoneEquipped.itemClipAmmo,
      },
    },
    notes: [
      stayedEquipped
        ? "Crossbow stayed equipped through stock ammo switch RPC"
        : "Confirmed stock ServerRequestInventoryUseItemWithItem unequips Crossbow to WeapFists_C while swapping WeaponTemplate to WeapCrossbow_Tranq_C; re-equip loads PrimalItemAmmo_ArrowTranq_C",
    ],
  };
}
