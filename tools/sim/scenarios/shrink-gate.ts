// Shrink Gate proof on a testmap running livemods (crates/livemods/src/shrink_gate.rs): the engram is
// shown at its level, and a tame raptor and a survivor that pass through a Metal Dinosaur Gate placed
// after the feature started come out at 1/10 of their scale, grow back walking back, and are put back
// to 1/10 when something resets their scale. `--leave-shrunk` ends with both shrunk (for a restart
// check); `--after-restart` only checks that the ones a previous run left shrunk still are.
//
//   openark sim run tools/sim/scenarios/shrink-gate.ts --testmap <name> [--leave-shrunk | --after-restart]
//
// The pawns are teleported through the gate in 1 m steps (one server tick each), which crosses the
// gate's plane the way walking does; teleporting skips collision, so the gate doesn't have to be open.
import type { SimScenarioContext, SimScenarioResult, Vec3 } from "../rpc.ts";

const GATE = "/Game/PrimalEarth/Structures/Metal/Gate_Metal.Gate_Metal_C";
const ITEM = "/Game/PrimalEarth/CoreBlueprints/Items/Structures/Metal/PrimalItemStructure_MetalGate.PrimalItemStructure_MetalGate_C";
const RAPTOR = "/Game/PrimalEarth/Dinos/Raptor/Raptor_Character_BP.Raptor_Character_BP_C";
const SURVIVOR = "/Game/PrimalEarth/CoreBlueprints/PlayerPawnTest_Male.PlayerPawnTest_Male_C";
const TRIBE = 60_000;
const PLAYER_ID = 4242;
/// The opening's centre in the gate's frame (`GATE_CENTER_LOCAL` in shrink_gate.rs); local Y is the way through.
const OPENING: Vec3 = [-180, 0, 74];
const SPOT: Vec3 = [8000, 8000, 40_000];

type Pawn = { label: string; actor: string };

export async function run(ctx: SimScenarioContext): Promise<SimScenarioResult> {
  const c = ctx.client;
  const afterRestart = ctx.args.includes("--after-restart");
  const leaveShrunk = ctx.args.includes("--leave-shrunk");
  const metrics: Record<string, unknown> = {};
  const notes: string[] = [];
  let pass = true;
  const expect = (ok: boolean, what: string) => {
    notes.push(`${ok ? "PASS" : "FAIL"} ${what}`);
    pass &&= ok;
  };
  const scaleOf = async (a: string) => Number(((await c.getProp<{ Z: number }>(a, "RootComponent.RelativeScale3D")) ?? { Z: NaN }).Z);
  const near = (a: number, b: number) => Math.abs(a - b) <= Math.abs(b) * 0.01 + 1e-4;

  if (afterRestart) {
    const found = await ctx.step("find_left_pawns", async () => {
      const dinos = (await c.findActors({ class: "Raptor_Character_BP_C" })).actors;
      const out: Array<{ label: string; scale: number }> = [];
      for (const d of dinos) {
        if (Number(await c.getProp(d.actor, "TargetingTeam")) === TRIBE) out.push({ label: "raptor", scale: await scaleOf(d.actor) });
      }
      for (const s of (await c.findActors({ is_a: "ShooterCharacter" })).actors) {
        if (Number(await c.getProp(s.actor, "LinkedPlayerDataID")) === PLAYER_ID) out.push({ label: "survivor", scale: await scaleOf(s.actor) });
      }
      return out;
    });
    metrics.after_restart = found;
    expect(found.some((f) => f.label === "raptor"), "the tame raptor is back after the restart");
    for (const f of found) expect(near(f.scale, 0.1), `${f.label} still at 1/10 after the restart (scale ${f.scale.toFixed(4)})`);
    return { name: "Shrink Gate after a server restart", pass, metrics, notes };
  }

  await ctx.step("engram_and_names", async () => {
    const item = await c.getProps<{ DescriptiveNameBase: string }>(`cdo:${ITEM}`, ["DescriptiveNameBase"]);
    metrics.item_name = item.DescriptiveNameBase;
    expect(item.DescriptiveNameBase === "Shrink Gate", `server names the item "${item.DescriptiveNameBase}"`);
    for (const owner of ["gamemode", "gamestate"]) {
      const n = Number(await c.getProp(owner, "OverrideEngramEntries.length"));
      const paths: string[] = [];
      for (let i = 0; i < n; i++) paths.push(`OverrideEngramEntries[${i}].EngramLevelRequirement`, `OverrideEngramEntries[${i}].EngramPointsCost`, `OverrideEngramEntries[${i}].EngramHidden`);
      const v = await c.getProps<Record<string, unknown>>(owner, paths);
      const shown = [];
      for (let i = 0; i < n; i++) {
        if (Number(v[`OverrideEngramEntries[${i}].EngramLevelRequirement`]) === 75 && v[`OverrideEngramEntries[${i}].EngramHidden`] === false) {
          shown.push({ i, points: Number(v[`OverrideEngramEntries[${i}].EngramPointsCost`]) });
        }
      }
      metrics[`${owner}_overrides`] = n;
      expect(shown.length === 1 && shown[0]!.points === 35, `${owner} shows one engram at level 75 / 35 points (${JSON.stringify(shown)})`);
    }
  });

  const gate = await ctx.step("place_gate", async () => {
    const g = await c.spawn(GATE, { location: SPOT });
    ctx.cleanup(async () => void (await c.destroy(g.actor)));
    await c.stepTicks({ seconds: 1.5 }); // the next livemods scan finds it
    return g;
  });
  const center: Vec3 = [SPOT[0] + OPENING[0], SPOT[1] + OPENING[1], SPOT[2] + OPENING[2]];
  const at = (y: number, x = 0): Vec3 => [center[0] + x, center[1] + y, center[2]];

  const pawns: Pawn[] = await ctx.step("spawn_pawns", async () => {
    const r = await c.spawn(RAPTOR, { location: at(-500) });
    await c.setProp(r.actor, "TargetingTeam", TRIBE);
    const s = await c.spawn(SURVIVOR, { location: at(-500, 60) });
    await c.setProp(s.actor, "LinkedPlayerDataID", PLAYER_ID);
    await c.setProp(s.actor, "TargetingTeam", TRIBE);
    if (!leaveShrunk) {
      ctx.cleanup(async () => void (await c.destroy(r.actor)));
      ctx.cleanup(async () => void (await c.destroy(s.actor)));
    }
    metrics.raptor_ids = await c.getProps(r.actor, ["DinoID1", "DinoID2"]);
    return [
      { label: "raptor", actor: r.actor },
      { label: "survivor", actor: s.actor },
    ];
  });

  const walk = async (p: Pawn, from: number, to: number, x: number) => {
    const step = from < to ? 100 : -100;
    for (let y = from; step > 0 ? y <= to : y >= to; y += step) {
      await c.teleport(p.actor, at(y, x));
      await c.stepTicks({ ticks: 1 });
    }
    await c.stepTicks({ seconds: 0.3 });
    return scaleOf(p.actor);
  };

  for (const p of pawns) {
    const x = p.label === "survivor" ? 60 : 0;
    const before = await scaleOf(p.actor);
    const through = await ctx.step(`${p.label}_through`, () => walk(p, -500, 500, x));
    expect(near(through, before * 0.1), `${p.label} walked through: ${before.toFixed(4)} -> ${through.toFixed(4)}`);
    const back = await ctx.step(`${p.label}_back`, () => walk(p, 500, -500, x));
    expect(near(back, before), `${p.label} walked back: ${through.toFixed(4)} -> ${back.toFixed(4)}`);
    const around = await ctx.step(`${p.label}_around_the_frame`, () => walk(p, -500, 500, x + 700));
    expect(near(around, before), `${p.label} passing beside the gate stays ${around.toFixed(4)}`);
    await walk(p, 500, -500, x + 700);
    const again = await ctx.step(`${p.label}_through_again`, () => walk(p, -500, 500, x));
    expect(near(again, before * 0.1), `${p.label} through again: ${again.toFixed(4)}`);
    const kept = await ctx.step(`${p.label}_scale_reset_is_undone`, async () => {
      await c.callUFunc(p.actor, "SetActorScale3D", [[before, before, before]]);
      await c.stepTicks({ seconds: 1.5 });
      return scaleOf(p.actor);
    });
    expect(near(kept, before * 0.1), `${p.label} put back to 1/10 after its scale was reset (${kept.toFixed(4)})`);
    metrics[p.label] = { before, through, back, around, again, kept };
    if (!leaveShrunk) await walk(p, 500, -500, x);
  }
  if (leaveShrunk) notes.push("left the raptor and survivor shrunk for --after-restart");
  void gate;
  return { name: "Shrink Gate: engram, survivor and tame through the gate", pass, metrics, notes };
}
