// Scenario: a wild dino a player is fighting stays in the world (Stage 87: an Alpha Carnotaurus and a
// Therizino vanished mid-fight on the live Island). On a testmap booted from the live save with the
// live arkfix + livemods, a possessed, invulnerable player hovers next to a wild alpha (Alpha
// Carnotaurus first, as on the live Island) and hits it every 2 s with stock
// `UGameplayStatics::ApplyDamage`, never below half health, while the world runs. Every wild dino
// removal the livemods witness logs meanwhile (state/witness.jsonl: cause, native callers and the
// Blueprint calls) is collected. Passes when the alpha is still in the world and the witness logged no
// living wild dino within 300 m of the fight removed for any reason but dying.
// Run: openark sim run wild-removal --testmap <name> --json [-- --seconds 240 --class MegaCarno_Character_BP_C]
import { spawnSync } from "node:child_process";
import path from "node:path";
import type { SimClient, SimScenarioContext, SimScenarioResult, Vec3 } from "../rpc.ts";

const PC_CLASS = "/Game/PrimalEarth/CoreBlueprints/PlayerControllerBlueprint.PlayerControllerBlueprint_C";
const PAWN = "/Game/PrimalEarth/CoreBlueprints/PlayerPawnTest_Male.PlayerPawnTest_Male_C";
const ALPHAS = ["MegaCarno_Character_BP_C", "MegaRaptor_Character_BP_C", "MegaRex_Character_BP_C"];
const WILD_TEAM_MAX = 50_000;
const NEAR_CM = 30_000;
const HIT_EVERY_S = 2;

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
  script?: string[];
  callers: Array<[string, string]>;
}

function flag(args: string[], name: string): string | undefined {
  const i = args.indexOf(name);
  return i >= 0 ? args[i + 1] : undefined;
}

/** Runs a shell line on the game host (`openark vps sh`), returning stdout. */
function host(cmd: string): string {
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
      world += (await c.stepTicks({ seconds: HIT_EVERY_S }, 60_000)).elapsed_world_s;
    }
    return { hits, world_s: Math.round(world), lowest_hp_pct: Math.round(lowest * 100), alpha_gone: gone };
  });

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
      witness_rows: rows.length,
    },
    notes: [
      `world ran ${fight.world_s} s with ${fight.hits} hits; ${rows.length} witness rows on the testmap meanwhile`,
      ...(witnessFile ? [] : ["no --testmap: witness rows not read"]),
    ],
  };
}
