// Scenario: a wild dino a player is fighting stays in the world (Stage 87: an Alpha Carnotaurus and a
// Therizino vanished mid-fight on the live Island). On a testmap booted from the live save with the
// live arkfix + livemods, a possessed, invulnerable player hovers next to a wild alpha (Alpha
// Carnotaurus first, as on the live Island) and hits it every 2 s with stock
// `UGameplayStatics::ApplyDamage`, never below half health, while the world runs. Every wild dino
// removal the livemods witness logs meanwhile (state/witness.jsonl: cause, native callers and the
// Blueprint calls) is collected, with the witness's count of wild dinos' failed floor depenetrations
// (the stuck-in-floor rule's precursor) over the fight, so stock and default testmaps compare.
// Passes when the alpha is still in the world and the witness logged no living wild dino within
// 300 m of the fight removed for any reason but dying.
// Run: openark sim run wild-removal --testmap <name> --json [-- --seconds 240 --class MegaCarno_Character_BP_C]
import { spawnSync } from "node:child_process";
import path from "node:path";
import type { SimClient, Vec3 } from "../rpc.ts";
import type { SimScenarioContext, SimScenarioResult } from "../runner.ts";

const PC_CLASS = "/Game/PrimalEarth/CoreBlueprints/PlayerControllerBlueprint.PlayerControllerBlueprint_C";
const PAWN = "/Game/PrimalEarth/CoreBlueprints/PlayerPawnTest_Male.PlayerPawnTest_Male_C";
const ALPHAS = ["MegaCarno_Character_BP_C", "MegaRaptor_Character_BP_C", "MegaRex_Character_BP_C"];
const WILD_TEAM_MAX = 50_000;
const NEAR_CM = 30_000;
const HIT_EVERY_S = 2;

/** `witness-summary.json` `penetration`: wild dinos entering `ResolvePenetrationImpl`. */
export interface Penetration {
  wild_calls: number;
  half_limit: number;
  past_limit: number;
  max: number;
}

/** What the fight added to the summary's counters (the summary is cumulative since boot). */
export function penetrationDelta(before: Penetration | null, after: Penetration | null): Penetration | null {
  if (!after) return null;
  const b = before ?? { wild_calls: 0, half_limit: 0, past_limit: 0, max: 0 };
  return { wild_calls: after.wild_calls - b.wild_calls, half_limit: after.half_limit - b.half_limit, past_limit: after.past_limit - b.past_limit, max: after.max };
}

/** What the fight added to a cumulative per-key counter, largest first, zeros dropped. */
export function countDelta(before: Record<string, number>, after: Record<string, number>): Record<string, number> {
  return Object.fromEntries(
    Object.entries(after)
      .map(([k, v]) => [k, v - (before[k] ?? 0)] as const)
      .filter(([, v]) => v > 0)
      .sort((a, b) => b[1] - a[1]),
  );
}

export interface WitnessRow {
  t: number;
  kind: string;
  ids: string;
  class: string;
  name: string;
  level: number;
  dead: boolean;
  stasised: boolean;
  x: number;
  y: number;
  z: number;
  cause: string;
  /** `destroy` rows: seconds since the dino was created (null when unknown). */
  age_s?: number | null;
  script?: string[];
  callers: Array<[string, string]>;
  /** `bad_floor` rows: the dino's failed floor depenetrations so far and what its sweep started inside. */
  count?: number;
  hit?: { start_penetrating: boolean; depth: number; key: string; component: string; actor: string; item: number };
}

/** `bad_floor` rows grouped by what the sweeps started inside: rows, distinct dinos, worst count. */
export function badFloors(rows: WitnessRow[]): Record<string, { rows: number; dinos: number; max: number }> {
  const out: Record<string, { rows: number; dinos: Set<string>; max: number }> = {};
  for (const r of rows) {
    if (r.kind !== "bad_floor" || !r.hit) continue;
    const g = (out[r.hit.key] ??= { rows: 0, dinos: new Set(), max: 0 });
    g.rows++;
    g.dinos.add(r.ids);
    g.max = Math.max(g.max, r.count ?? 0);
  }
  return Object.fromEntries(Object.entries(out).map(([k, g]) => [k, { rows: g.rows, dinos: g.dinos.size, max: g.max }]));
}

export function flag(args: string[], name: string): string | undefined {
  const i = args.indexOf(name);
  return i >= 0 ? args[i + 1] : undefined;
}

/** Runs a shell line on the game host (`openark vps sh`), returning stdout. */
export function host(cmd: string): string {
  const repo = path.resolve(import.meta.dir, "..", "..", "..");
  const r = spawnSync(process.execPath, [path.join(repo, "tools", "openark.ts"), "vps", "sh", "--cmd", cmd], {
    encoding: "utf8",
    maxBuffer: 64 << 20,
  });
  if (r.status !== 0) throw new Error(`vps sh failed (${r.status}): ${r.stderr.slice(-400)}`);
  return r.stdout;
}

/** Witness rows past line `from` of the testmap's witness.jsonl. */
export function parseWitness(text: string): WitnessRow[] {
  return text
    .split("\n")
    .filter((l) => l.startsWith("{"))
    .map((l) => JSON.parse(l) as WitnessRow);
}

const dist = (a: Vec3, b: Vec3) => Math.hypot(a[0] - b[0], a[1] - b[1], a[2] - b[2]);

/** The removals a player at `at` could have noticed: living wild dinos within 300 m (or the fought
 *  dino `ids`) destroyed for any reason but dying. */
export function unexplained(rows: WitnessRow[], at: Vec3, ids: string): WitnessRow[] {
  return rows.filter(
    (r) => r.kind === "destroy" && !r.dead && !r.cause.startsWith("corpse") && (r.ids === ids || dist([r.x, r.y, r.z], at) <= NEAR_CM),
  );
}

async function ids(c: SimClient, actor: string): Promise<{ ids: string; team: number; dead: boolean } | null> {
  const v = await c
    .getProps<{ DinoID1: number; DinoID2: number; TargetingTeam: number; bIsDead: boolean }>(actor, ["DinoID1", "DinoID2", "TargetingTeam", "bIsDead"])
    .catch(() => null);
  return v ? { ids: `${v.DinoID1 >>> 0}:${v.DinoID2 >>> 0}`, team: v.TargetingTeam, dead: v.bIsDead } : null;
}

/** Every actor of one class (`find_actors` returns at most 1000, so ask per class). */
async function ofClass(c: SimClient, cls: string) {
  return (await c.findActors({ class: cls, limit: 1000 })).actors.filter((a) => a.class === cls && a.location);
}

export async function run(ctx: SimScenarioContext): Promise<SimScenarioResult> {
  const c = ctx.client;
  const seconds = Number(flag(ctx.args, "--seconds") ?? 240);
  const want = flag(ctx.args, "--class");
  const witnessFile = ctx.testmap ? `/srv/ark/testmaps/${ctx.testmap}/state/witness.jsonl` : null;
  const linesAtStart = witnessFile ? Number(host(`wc -l < ${witnessFile} 2>/dev/null || echo 0`).trim().split("\n").pop()) || 0 : 0;
  const summary = (): { since_ms?: number; penetration?: Penetration; penetration_by?: Record<string, number> } | null => {
    if (!ctx.testmap) return null;
    const line = host(`cat /srv/ark/testmaps/${ctx.testmap}/state/witness-summary.json 2>/dev/null || true`)
      .split("\n")
      .find((l) => l.startsWith("{"));
    return line ? JSON.parse(line) : null;
  };
  const first = summary();

  const alpha = await ctx.step("find_wild_alpha", async () => {
    for (const cls of want ? [want] : ALPHAS) {
      for (const a of await ofClass(c, cls)) {
        const id = await ids(c, a.actor);
        if (id && id.team < WILD_TEAM_MAX && !id.dead) return { name: a.name, ptr: a.actor, class: a.class, ids: id.ids, at: a.location! };
      }
    }
    throw new Error(`no living wild ${want ?? ALPHAS.join("/")} in the world`);
  });

  const { pc, pawn } = await ctx.step("spawn_player_next_to_it", async () => {
    const at: Vec3 = [alpha.at[0] + 1500, alpha.at[1], alpha.at[2] + 600];
    const pc = await c.spawn(PC_CLASS, { location: at });
    ctx.cleanup(async () => void (await c.destroy(pc.actor)));
    const pawn = await c.spawn(PAWN, { location: at });
    ctx.cleanup(async () => void (await c.destroy(pawn.actor)));
    await c.callUFunc(pc.actor, "Possess", [pawn.actor]);
    await c.setProp(pawn.actor, "CharacterMovement.GravityScale", 0);
    await c.setProp(pawn.actor, "CharacterMovement.MovementMode", 5);
    await c.setProp(pawn.actor, "bCanBeDamaged", false);
    await c.stepTicks({ ticks: 2 });
    return { pc, pawn };
  });

  const fight = await ctx.step("fight", async () => {
    let hits = 0;
    let world = 0;
    let ticks = 0;
    let lowest = 1;
    let gone = false;
    while (world < seconds) {
      const hp = await c
        .getProps<Record<string, number>>(alpha.ptr, ["MyCharacterStatusComponent.CurrentStatusValues[0]", "MyCharacterStatusComponent.MaxStatusValues[0]"])
        .catch(() => null);
      const present = (await ofClass(c, alpha.class)).some((a) => a.name === alpha.name);
      if (!present || !hp) {
        gone = true;
        break;
      }
      const [cur, max] = Object.values(hp) as [number, number];
      lowest = Math.min(lowest, cur / max);
      if (cur > max / 2) {
        await c.callUFunc("cdo:/Script/Engine.GameplayStatics", "ApplyDamage", {
          DamagedActor: alpha.ptr,
          BaseDamage: Math.max(1, max * 0.01),
          EventInstigator: pc.actor,
          DamageCauser: pawn.actor,
        });
        hits++;
      }
      const step = await c.stepTicks({ seconds: HIT_EVERY_S }, 60_000);
      world += step.elapsed_world_s;
      ticks += step.ticks_elapsed;
    }
    // Server frames per world second: the stuck-in-floor rule counts frames, so compare it across builds.
    const tick_hz = world > 0 ? Math.round((ticks / world) * 10) / 10 : 0;
    return { hits, world_s: Math.round(world), ticks, tick_hz, lowest_hp_pct: Math.round(lowest * 100), alpha_gone: gone };
  });

  // The summary is rewritten at most every 10 s: run past that so it holds the whole fight.
  await c.stepTicks({ seconds: 11 }, 60_000);
  // A livemods reload starts the witness counters over (new `since_ms`): then the fight is all of `after`.
  const after = summary();
  const before = after?.since_ms === first?.since_ms ? first : null;
  const penetrationFight = penetrationDelta(before?.penetration ?? null, after?.penetration ?? null);
  const penetrationBy = countDelta(before?.penetration_by ?? {}, after?.penetration_by ?? {});
  const rows = witnessFile ? parseWitness(host(`tail -n +${linesAtStart + 1} ${witnessFile} 2>/dev/null`)) : [];
  const noticed = unexplained(rows, alpha.at, alpha.ids);
  const byCause: Record<string, number> = {};
  for (const r of rows.filter((r) => r.kind === "destroy")) byCause[r.cause] = (byCause[r.cause] ?? 0) + 1;
  const checks = {
    alphaStillThere: !fight.alpha_gone,
    nothingNearbyRemovedAlive: noticed.length === 0,
  };
  return {
    name: "wild-removal (a wild alpha under fire and the wild dinos around it stay in the world; the witness names every removal)",
    pass: Object.values(checks).every(Boolean),
    metrics: {
      checks,
      alpha: { class: alpha.class, ids: alpha.ids, at: alpha.at },
      fight,
      removals_near_player: noticed.map((r) => ({ ids: r.ids, class: r.class, cause: r.cause, script: r.script ?? [], via: r.callers.slice(0, 4).map((x) => x[1]) })),
      removals_by_cause: byCause,
      stuck_in_floor: rows.filter((r) => r.kind === "destroy" && r.cause.startsWith("stuck-in-floor")).length,
      penetration: penetrationFight,
      penetration_by: penetrationBy,
      bad_floor: badFloors(rows),
      witness_rows: rows.length,
    },
    notes: [
      `world ran ${fight.world_s} s at ${fight.tick_hz} ticks/s with ${fight.hits} hits; ${rows.length} witness rows on the testmap meanwhile`,
      ...(witnessFile ? [] : ["no --testmap: witness rows not read"]),
    ],
  };
}
