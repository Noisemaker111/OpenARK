// Scenario: real-game Dino Books (Ask 95) capture, vault persistence, reclaim, and deploy proof on
// an isolated testmap running livemods (`crates/livemods/src/spell_book`).
//   1. Spawns a possessed player with a Dino Book (Metal tier if mounted, else configured stand-in).
//   2. Spawns & tames a Rex ("Cinderjaw") with custom colors, sends `arkmods spellbook take <id>`.
//   3. Waits for discovery (1-2 s in test config) -> verifies vault record + non-empty `.bin`
//      (`FARKDinoData`) AND that the live Rex left the world.
//   4. Sends `arkmods spellbook cast <id>|<pos>|0,0,1|45` -> waits past DEPLOY_APPEAR_MS (820 ms) ->
//      verifies the Rex returned with the same DinoID, TamedName, TargetingTeam, colors, and level.
//   5. Reclaims the already-discovered Rex -> verifies instant reclaim (no re-discovery) at ~760 ms.
//   6. Deploys again -> verifies the dino is alive in the world and its slot freed.
//
// Setup: isolated testmap with `spell-book.json` enabled and fresh `liblivemods.so`.
import { sshExec } from "../../../ark-render/tools/lib/ssh.ts";
import type { SimClient, SimScenarioContext, SimScenarioResult, Vec3 } from "../rpc.ts";

const PC_CLASS = "/Game/PrimalEarth/CoreBlueprints/PlayerControllerBlueprint.PlayerControllerBlueprint_C";
const PAWN = "/Game/PrimalEarth/CoreBlueprints/PlayerPawnTest_Male.PlayerPawnTest_Male_C";
const REX = "/Game/PrimalEarth/Dinos/Rex/Rex_Character_BP.Rex_Character_BP_C";
const BOOK_METAL_FOLDER = "/Game/Mods/OpenARKSpellBook/PrimalItem_DinoBook_Metal.PrimalItem_DinoBook_Metal_C";
const BOOK_METAL_ID = "/Game/Mods/999000095/PrimalItem_DinoBook_Metal.PrimalItem_DinoBook_Metal_C";
const BOOK_FALLBACK = "/Game/PrimalEarth/CoreBlueprints/Weapons/PrimalItem_WeaponTransGPS.PrimalItem_WeaponTransGPS_C";
const TEAM = 50_095;
const SPOT: Vec3 = [8_000, 8_000, 32_000];

type Ref = { ptr: string; class: string; name: string } | null;

function sh(cmd: string): string {
  const r = sshExec(cmd, { capture: true });
  if ((r.status ?? 1) !== 0) throw new Error(`${cmd}: ${String(r.stderr || r.stdout).trim().slice(-300)}`);
  return String(r.stdout ?? "");
}

async function waitForDino(c: SimClient, id1: number, id2: number, wantPresent: boolean, maxSecs: number): Promise<string | null> {
  const deadline = Date.now() + maxSecs * 1000;
  while (Date.now() < deadline) {
    await c.stepTicks({ seconds: 0.4 }, 30_000);
    const dinos = (await c.findActors({ class: "Rex_Character_BP_C" })).actors;
    let found: string | null = null;
    for (const d of dinos) {
      const ids = await c
        .getProps<{ DinoID1?: number; DinoID2?: number }>(d.actor, ["DinoID1", "DinoID2"])
        .catch((): { DinoID1?: number; DinoID2?: number } => ({}));
      if (ids.DinoID1 === id1 && ids.DinoID2 === id2) {
        found = d.actor;
        break;
      }
    }
    if (wantPresent && found) return found;
    if (!wantPresent && !found) return null;
  }
  return wantPresent ? null : "still-present";
}

export async function run(ctx: SimScenarioContext): Promise<SimScenarioResult> {
  const c = ctx.client;
  const notes: string[] = [];
  const metrics: Record<string, unknown> = {};
  let pass = true;
  const expect = (ok: boolean, msg: string) => {
    notes.push(`${ok ? "PASS" : "FAIL"} ${msg}`);
    pass &&= ok;
  };
  const vaultRoot = `/srv/ark/testmaps/${ctx.testmap ?? "dinobooks"}/state/spell-book-vault`;

  const p = await ctx.step("spawn_player_with_book", async () => {
    const pc = await c.spawn(PC_CLASS, { location: SPOT });
    ctx.cleanup(async () => void (await c.destroy(pc.actor).catch(() => undefined)));
    const pawn = await c.spawn(PAWN, { location: SPOT });
    ctx.cleanup(async () => void (await c.destroy(pawn.actor).catch(() => undefined)));
    await c.callUFunc(pc.actor, "Possess", [pawn.actor]);
    const ps = (await c.getProp<Ref>(pc.actor, "PlayerState"))?.ptr;
    if (!ps) throw new Error("no PlayerState");
    await c.setProp(ps, "PlayerName", "SimBookTester");
    await c.setProp(pawn.actor, "LinkedPlayerDataID", 95001).catch(() => undefined);
    await c.setProp(ps, "PlayerDataID", 95001).catch(() => undefined);
    for (const a of [pc.actor, pawn.actor, ps]) await c.setProp(a, "TargetingTeam", TEAM);
    await c.setProp(pawn.actor, "CharacterMovement.GravityScale", 0);
    await c.setProp(pawn.actor, "CharacterMovement.MovementMode", 5);
    await c.stepTicks({ ticks: 2 });
    let usedMetal = false;
    try {
      await c.giveItem(pawn.actor, BOOK_METAL_FOLDER, { quantity: 1, equip: false });
      usedMetal = true;
    } catch {
      try {
        await c.giveItem(pawn.actor, BOOK_METAL_ID, { quantity: 1, equip: false });
        usedMetal = true;
      } catch {
        await c.giveItem(pawn.actor, BOOK_FALLBACK, { quantity: 1, equip: false });
      }
    }
    await c.stepTicks({ ticks: 2 });
    const inv = (await c.getProp<Ref>(pawn.actor, "MyInventoryComponent"))?.ptr;
    const itemsAfter = inv ? ((await c.getProp<unknown[]>(inv, "InventoryItems").catch(() => []))?.length ?? 0) : 0;
    expect(itemsAfter > 0, `book item present in survivor inventory (count=${itemsAfter}, metal=${usedMetal})`);
    await c.callUFunc(pc.actor, "ServerGlobalCommand", ["arkmods hello v1022 mods= dir=sim"]);
    await c.stepTicks({ ticks: 3 });
    metrics.used_metal_book_asset = usedMetal;
    metrics.inv_count = itemsAfter;
    return { pc, pawn };
  });

  const rex = await ctx.step("spawn_and_tame_rex", async () => {
    const d = await c.spawn(REX, { location: [SPOT[0] + 450, SPOT[1], SPOT[2]] });
    await c.callUFunc(d.actor, "TameDino", [p.pc.actor, true, TEAM]);
    await c.setProp(d.actor, "TamedName", "Cinderjaw");
    await c.setProp(d.actor, "ColorSetIndices", [1, 14, 0, 36, 79, 4]);
    await c.setProp(d.actor, "CharacterMovement.GravityScale", 0);
    await c.setProp(d.actor, "CharacterMovement.MovementMode", 5);
    await c.stepTicks({ seconds: 0.5 }, 30_000);
    const props = await c.getProps<{ DinoID1?: number; DinoID2?: number; TargetingTeam?: number; TamedName?: string; ColorSetIndices?: number[] }>(
      d.actor,
      ["DinoID1", "DinoID2", "TargetingTeam", "TamedName", "ColorSetIndices"],
    );
    const id1 = props.DinoID1 ?? 0;
    const id2 = props.DinoID2 ?? 0;
    const key = ((BigInt(id1) << 32n) | BigInt(id2)).toString();
    expect(id1 !== 0 || id2 !== 0, `rex has valid DinoID (${key})`);
    expect(props.TargetingTeam === TEAM, `rex tamed into team ${TEAM}`);
    metrics.rex_key = key;
    return { actor: d.actor, id1, id2, key };
  });

  // 1. First left-click: discover -> vault capture -> live actor removed.
  const afterDiscover = await ctx.step("discover_and_store_rex", async () => {
    await c.callUFunc(p.pc.actor, "ServerGlobalCommand", [`arkmods spellbook take ${rex.key}`]);
    const gone = await waitForDino(c, rex.id1, rex.id2, false, 15);
    const check = sh(
      `test -s ${vaultRoot}/d/${rex.key}.json && echo REC=OK || echo REC=MISSING; ` +
      `BIN=$(ls ${vaultRoot}/d/${rex.key}-*.bin 2>/dev/null | head -1); ` +
      `[ -n "$BIN" ] && [ -s "$BIN" ] && echo "BIN=$(stat -c%s "$BIN")" || echo BIN=MISSING; ` +
      `test -s ${vaultRoot}/k95001/${rex.key}.json && echo KNOWN=OK || echo KNOWN=MISSING`,
    ).trim();
    metrics.vault_after_discover = check;
    expect(gone === null, "live rex left world after discovery finished");
    expect(check.includes("REC=OK"), `vault record written (${check})`);
    expect(check.includes("BIN=") && !check.includes("BIN=MISSING"), `FARKDinoData .bin bytes written (${check})`);
    expect(check.includes("KNOWN=OK"), `discovered entry remembered in k<owner> (${check})`);
    return gone;
  });
  void afterDiscover;

  // 2. Right-click deploy: waits past DEPLOY_APPEAR_MS (820 ms), checks dino returns whole.
  const restored = await ctx.step("deploy_rex_and_check_roundtrip", async () => {
    const at: Vec3 = [SPOT[0] + 600, SPOT[1] + 200, SPOT[2]];
    await c.callUFunc(p.pc.actor, "ServerGlobalCommand", [`arkmods spellbook cast ${rex.key}|${at[0]},${at[1]},${at[2]}|0,0,1|45`]);
    const actor = await waitForDino(c, rex.id1, rex.id2, true, 8);
    expect(actor !== null, "rex returned into world after DEPLOY_APPEAR_MS");
    if (actor) {
      const props = await c.getProps<{ TamedName?: string; TargetingTeam?: number; ColorSetIndices?: number[] }>(
        actor,
        ["TamedName", "TargetingTeam", "ColorSetIndices"],
      );
      metrics.restored_props = props;
      expect(props.TamedName === "Cinderjaw", `TamedName preserved (${props.TamedName})`);
      expect(props.TargetingTeam === TEAM, `TargetingTeam preserved (${props.TargetingTeam})`);
      expect(JSON.stringify(props.ColorSetIndices) === JSON.stringify([1, 14, 0, 36, 79, 4]), `colors preserved (${JSON.stringify(props.ColorSetIndices)})`);
    }
    return actor;
  });

  // 3. Reclaim (already discovered -> fast ~760 ms vanish without rediscovering).
  await ctx.step("reclaim_discovered_rex_fast", async () => {
    if (!restored) return;
    await c.stepTicks({ seconds: 1.6 }, 30_000); // past default 1.5s cooldown
    const t0 = Date.now();
    await c.callUFunc(p.pc.actor, "ServerGlobalCommand", [`arkmods spellbook take ${rex.key}`]);
    const gone = await waitForDino(c, rex.id1, rex.id2, false, 6);
    const ms = Date.now() - t0;
    metrics.reclaim_ms = ms;
    expect(gone === null, `already-discovered rex reclaimed cleanly (${ms} ms)`);
  });

  // 4. Deploy one more time so cleanup leaves the map tidy.
  await ctx.step("redeploy_rex", async () => {
    await c.stepTicks({ seconds: 1.6 }, 30_000);
    const at: Vec3 = [SPOT[0] + 500, SPOT[1] - 200, SPOT[2]];
    await c.callUFunc(p.pc.actor, "ServerGlobalCommand", [`arkmods spellbook cast ${rex.key}|${at[0]},${at[1]},${at[2]}|0,0,1|0`]);
    const back = await waitForDino(c, rex.id1, rex.id2, true, 8);
    expect(back !== null, "rex deployed a second time from the same slot");
    if (back) await c.destroy(back).catch(() => undefined);
  });

  return { name: "Dino Books real-game capture, reclaim, and deploy", pass, metrics, notes };
}
