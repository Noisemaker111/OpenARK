// Zero-rebuild probe added AFTER libmodharness.so was built: spawns a real Level 60 Red Supply Crate,
// reads CDO loot config via nested reflection, calls real `UPrimalInventoryComponent::GenerateCrateItems`
// via `call_ufunc`, and inspects the generated loot items on the live server with zero .so rebuilds.
import type { ObjRef } from "../rpc.ts";
import type { SimScenarioContext, SimScenarioResult } from "../runner.ts";

const RED_CRATE_CLASS = "/Game/PrimalEarth/Structures/SupplyCrate_Level60.SupplyCrate_Level60_C";

export async function run(ctx: SimScenarioContext): Promise<SimScenarioResult> {
  const pingBefore = await ctx.step("verify_running_server_pid", () => ctx.client.ping());

  const cdo = await ctx.step("inspect_crate_cdo", async () => {
    const props = await ctx.client.getProps<Record<string, unknown>>(`cdo:${RED_CRATE_CLASS}`, [
      "MinItemSets",
      "MaxItemSets",
      "MinQualityMultiplier",
      "MaxQualityMultiplier",
      "ItemSets.length",
    ]);
    return props;
  });

  const crate = await ctx.step("spawn_red_supply_crate", async () => {
    const sp = await ctx.client.spawn(RED_CRATE_CLASS, { location: [2500, 2500, 22_000] });
    ctx.cleanup(async () => {
      await ctx.client.destroy(sp.actor);
    });
    await ctx.client.stepTicks({ ticks: 2 });
    return sp;
  });

  const loot = await ctx.step("generate_crate_items_via_ufunc", async () => {
    const inv = await ctx.client.getProp<ObjRef>(crate.actor, "MyInventoryComponent");
    await ctx.client.callUFunc(inv.ptr, "GenerateCrateItems", [1.5, 1.5]);
    await ctx.client.stepTicks({ ticks: 1 });
    const count = Number(await ctx.client.getProp(inv.ptr, "InventoryItems.length"));
    const items: Array<{ class: string; quantity: number; isBlueprint: boolean; rating: number }> = [];
    for (let i = 0; i < Math.min(count, 20); i++) {
      const it = await ctx.client.getProp<ObjRef>(inv.ptr, `InventoryItems[${i}]`);
      const details = await ctx.client.getProps<{ ItemQuantity?: number; bIsBlueprint?: boolean; ItemRating?: number }>(
        it.ptr,
        ["ItemQuantity", "bIsBlueprint", "ItemRating"],
      );
      items.push({
        class: it.class,
        quantity: Number(details.ItemQuantity ?? 1),
        isBlueprint: Boolean(details.bIsBlueprint),
        rating: Math.round(Number(details.ItemRating ?? 0) * 100) / 100,
      });
    }
    return { count, items };
  });

  const pass = Number(cdo["ItemSets.length"]) >= 1 && loot.count > 0;
  return {
    name: "zero-rebuild probe (Red SupplyCrate GenerateCrateItems via sim.sock)",
    pass,
    metrics: {
      serverPid: pingBefore.pid,
      cdo,
      generatedItemCount: loot.count,
      items: loot.items,
    },
    notes: [
      `Ran on existing server pid=${pingBefore.pid} with zero .so rebuilds; generated ${loot.count} real loot item(s)`,
    ],
  };
}
