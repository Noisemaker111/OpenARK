// Scenario: fresh wild spawns placed inside rocks (Stage 87). The stock spawner sometimes puts a new
// dino inside a rock (live save, Dec 14: a stock Carno 2.4 s old 81 cm inside SM_Rock_01; Scorpions
// 0.4-0.9 s old inside UltimateRock_04/05/06 foliage). It cannot depenetrate, and the stuck-in-floor
// rule (BadFloorPenetrationCount > 10) destroys it within a second. One wild-removal fight sees 0-2
// of those, too few to compare builds. Here an invulnerable player hovers over a fixed spot and every
// `--every` seconds kills each living wild dino within `--radius` with stock ApplyDamage, so the zone
// managers refill the area over and over. Counted: dinos created in the radius during the run, how
// many of them the stuck-in-floor rule destroyed, and every bad_floor row (what a floor sweep started
// inside) from the livemods witness. Compare `stuck_per_100_spawns` between stock and a change.
// `--tick-hz N` runs the map at NetServerMaxTickRate N meanwhile (stock ARK 30, live maps 120): stock's zone
// refill and stuck-in-floor rule count frames, so spawns per world minute follow the tick rate unless
// arkfix's stock cadence (BIT_STOCK_CADENCE) keeps them at stock-30 pace (Stage 96).
// Run: openark sim run spawn-in-rock --testmap <name> --json [-- --seconds 600 --every 30 --radius 30000 --at x,y,z --tick-hz 30]
import type { SimClient, SimScenarioContext, SimScenarioResult, Vec3 } from "../rpc.ts";
import { badFloors, flag, host, parseWitness, type WitnessRow } from "./wild-removal.ts";

const PC_CLASS = "/Game/PrimalEarth/CoreBlueprints/PlayerControllerBlueprint.PlayerControllerBlueprint_C";
const PAWN = "/Game/PrimalEarth/CoreBlueprints/PlayerPawnTest_Male.PlayerPawnTest_Male_C";
/** The Alpha Carnotaurus fight spot of wild-removal on the TheIsland live save: rocky ground with
 *  UltimateRock foliage and SM_Rock_01 meshes where the Dec 14 stuck spawns happened. */
const AT: Vec3 = [270739, -291933, -14186];
const WILD_TEAM_MAX = 50_000;
const STUCK = "stuck-in-floor";

export interface Spawned {
  name: string;
  class: string;
  at: Vec3;
}

/** Stuck-in-floor destroys among `rows`, with what the dino's last floor sweep started inside. */
export function stuckDestroys(rows: WitnessRow[]) {
  const lastHit = new Map<string, WitnessRow>();
  for (const r of rows) if (r.kind === "bad_floor") lastHit.set(r.ids, r);
  return rows
    .filter((r) => r.kind === "destroy" && r.cause.startsWith(STUCK))
    .map((r) => {
      const h = lastHit.get(r.ids)?.hit;
      return { ids: r.ids, class: r.class, age_s: r.age_s ?? null, at: [r.x, r.y, r.z] as Vec3, inside: h?.key ?? null, depth: h?.depth ?? null };
    });
}

/** Stuck destroys per 100 dinos created in the radius (null when none were created). */
export function per100(stuck: number, spawned: number): number | null {
  return spawned > 0 ? Math.round((stuck / spawned) * 10_000) / 100 : null;
}

const dist2d = (a: Vec3, b: Vec3) => Math.hypot(a[0] - b[0], a[1] - b[1]);

/** Living wild dinos within `radius` of `at`: one `find_actors` per class the census names. */
async function wildNear(c: SimClient, classes: string[], at: Vec3, radius: number) {
  const out: Array<{ actor: string; name: string; class: string; at: Vec3; created: number }> = [];
  for (const cls of classes) {
    const actors = (await c.findActors({ class: cls, limit: 1000 })).actors.filter(
      (a) => a.class === cls && a.location && dist2d(a.location as Vec3, at) <= radius,
    );
    for (const a of actors) {
      const v = await c
        .getProps<{ TargetingTeam: number; bIsDead: boolean; OriginalCreationTime: number }>(a.actor, ["TargetingTeam", "bIsDead", "OriginalCreationTime"])
        .catch(() => null);
      if (v && v.TargetingTeam < WILD_TEAM_MAX && !v.bIsDead) out.push({ actor: a.actor, name: a.name, class: cls, at: a.location as Vec3, created: v.OriginalCreationTime });
    }
  }
  return out;
}

export async function run(ctx: SimScenarioContext): Promise<SimScenarioResult> {
  const c = ctx.client;
  const seconds = Number(flag(ctx.args, "--seconds") ?? 600);
  const every = Number(flag(ctx.args, "--every") ?? 30);
  const radius = Number(flag(ctx.args, "--radius") ?? 30_000);
  const at = (flag(ctx.args, "--at")?.split(",").map(Number) as Vec3 | undefined) ?? AT;
  const witnessFile = ctx.testmap ? `/srv/ark/testmaps/${ctx.testmap}/state/witness.jsonl` : null;
  const linesAtStart = witnessFile ? Number(host(`wc -l < ${witnessFile} 2>/dev/null || echo 0`).trim().split("\n").pop()) || 0 : 0;
  const classes = Object.keys((await c.census()).dinos).filter((k) => !k.startsWith("Mega"));
  const tickHz = flag(ctx.args, "--tick-hz");
  if (tickHz) {
    const RATE = "NetDriver.NetServerMaxTickRate";
    const before = (await c.getProps<Record<string, number>>("world", [RATE]))[RATE];
    await c.setProp("world", RATE, Number(tickHz));
    ctx.cleanup(async () => void (await c.setProp("world", RATE, before)));
  }

  const { pc, pawn } = await ctx.step("spawn_player_above_the_spot", async () => {
    const above: Vec3 = [at[0], at[1], at[2] + 3000];
    const pc = await c.spawn(PC_CLASS, { location: above });
    ctx.cleanup(async () => void (await c.destroy(pc.actor)));
    const pawn = await c.spawn(PAWN, { location: above });
    ctx.cleanup(async () => void (await c.destroy(pawn.actor)));
    await c.callUFunc(pc.actor, "Possess", [pawn.actor]);
    await c.setProp(pawn.actor, "CharacterMovement.GravityScale", 0);
    await c.setProp(pawn.actor, "CharacterMovement.MovementMode", 5);
    await c.setProp(pawn.actor, "bCanBeDamaged", false);
    await c.stepTicks({ ticks: 2 });
    return { pc, pawn };
  });

  const churn = await ctx.step("kill_and_refill", async () => {
    const seen = new Set<string>();
    const spawned: Spawned[] = [];
    let kills = 0;
    let world = 0;
    let ticks = 0;
    let runStart = Number.NaN;
    let runEnd = Number.NaN;
    while (world < seconds) {
      const near = await wildNear(c, classes, at, radius);
      for (const d of near) {
        if (!seen.has(d.name) && Number.isFinite(runStart) && d.created >= runStart) spawned.push({ name: d.name, class: d.class, at: d.at });
        seen.add(d.name);
        await c.callUFunc("cdo:/Script/Engine.GameplayStatics", "ApplyDamage", {
          DamagedActor: d.actor,
          BaseDamage: 1_000_000,
          EventInstigator: pc.actor,
          DamageCauser: pawn.actor,
        });
        kills++;
      }
      const step = await c.stepTicks({ seconds: every }, 120_000);
      if (!Number.isFinite(runStart)) runStart = step.start_world_time_s;
      world += step.elapsed_world_s;
      ticks += step.ticks_elapsed;
      runEnd = step.end_world_time_s;
    }
    // Dinos created during the last wait: counted, not killed.
    for (const d of await wildNear(c, classes, at, radius)) if (!seen.has(d.name) && d.created >= runStart) spawned.push({ name: d.name, class: d.class, at: d.at });
    // World time from the first wait to the last, kill waves included (the refill runs through them).
    const span = runEnd - runStart;
    return { kills, spawned, world_s: Math.round(span), tick_hz: world > 0 ? Math.round((ticks / world) * 10) / 10 : 0 };
  });

  // The witness writes stuck rows as they happen; give the last kill wave's refill time to land.
  await c.stepTicks({ seconds: 11 }, 60_000);
  const rows = witnessFile ? parseWitness(host(`tail -n +${linesAtStart + 1} ${witnessFile} 2>/dev/null`)) : [];
  const near = (r: WitnessRow) => dist2d([r.x, r.y, r.z], at) <= radius + 5_000;
  const stuck = stuckDestroys(rows).filter((s) => dist2d(s.at, at) <= radius + 5_000);
  const byClass: Record<string, number> = {};
  for (const s of churn.spawned) byClass[s.class] = (byClass[s.class] ?? 0) + 1;
  return {
    name: "spawn-in-rock (zone managers refill a culled area; how many fresh spawns the stuck-in-floor rule destroys)",
    pass: true,
    metrics: {
      at,
      radius,
      world_s: churn.world_s,
      tick_hz: churn.tick_hz,
      kills: churn.kills,
      spawned: churn.spawned.length,
      spawned_per_world_min: churn.world_s > 0 ? Math.round((churn.spawned.length / churn.world_s) * 600) / 10 : null,
      spawned_by_class: Object.fromEntries(Object.entries(byClass).sort((a, b) => b[1] - a[1])),
      stuck_in_floor: stuck.length,
      stuck_per_100_spawns: per100(stuck.length, churn.spawned.length),
      stuck,
      bad_floor: badFloors(rows.filter(near)),
      witness_rows: rows.length,
    },
    notes: [`${churn.kills} kills, ${churn.spawned.length} dinos created in ${radius / 100} m over ${churn.world_s} s at ${churn.tick_hz} ticks/s; ${stuck.length} stuck-in-floor destroys`],
  };
}
