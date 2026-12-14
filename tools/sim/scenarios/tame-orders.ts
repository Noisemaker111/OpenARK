// Scenario: the wheel's dino commands, obeyed by the real server.
// A possessed player tames a Raptor with ARK's own TameDino (player, PlayerState and tame on one
// team), then reads the dino's state back on the server after each command:
//   per-dino orders, ARK's `APrimalCharacter::ServerDinoOrder(dino, order, target)`, which the
//   dino's own TryMultiUse issues for the tame radial's entries: 0 passive, 1 neutral,
//   2 aggressive, 3 attack your target, 5 follow me, 6 stop following;
//   DINOS-side whistles, the pawn RPCs the wheel's TriggerPlayerAction / TryCallMoveTo send:
//   ServerCallFollow, ServerCallStay, ServerCallAggressive, ServerCallPassive and
//   ServerCallMoveTo(location) (move here: the tame must end up near the spot).
// (The Aggressive whistle sets stance 3 in this build, the same value as the Attack Your Target order.)
// Also measured, not gating: the radial pick itself, `ServerMultiUse(dino, UseIndex)` with the
// indices from APrimalDinoCharacter::GetMultiUseEntries (Passive 88832, Neutral 88831, Aggressive
// 88830, Attack YOUR Target 88833, Order: Enable Following 111, Order: Disable Following 110).
// For this spawned player ARK accepts those picks (TryMultiUse returns true) but issues no order;
// a real player's picks need a live check.
import type { SimClient, Vec3 } from "../rpc.ts";
import type { SimScenarioContext, SimScenarioResult } from "../runner.ts";

const PC_CLASS = "/Game/PrimalEarth/CoreBlueprints/PlayerControllerBlueprint.PlayerControllerBlueprint_C";
const PAWN = "/Game/PrimalEarth/CoreBlueprints/PlayerPawnTest_Male.PlayerPawnTest_Male_C";
const RAPTOR = "/Game/PrimalEarth/Dinos/Raptor/Raptor_Character_BP.Raptor_Character_BP_C";
const TEAM = 50_001;

/** `EDinoTamedOrder` values ServerDinoOrder takes (read back from TamedAggressionLevel / TamedFollowTarget). */
export const ORDER = { passive: 0, neutral: 1, aggressive: 2, attackTarget: 3, followMe: 5, stopFollowing: 6 } as const;
/** Tame radial UseIndex values (GetMultiUseEntries in the server build). */
export const USE = { aggressive: 88830, neutral: 88831, passive: 88832, attackTarget: 88833, stopFollowing: 110, followMe: 111 } as const;

type Ref = { ptr: string; class: string; name: string } | null;
interface DinoState {
  aggression: number | null;
  followTarget: string | null;
  location: Vec3 | null;
}

/** An actor's world location (its root component's), as `[x, y, z]`. */
async function location(c: SimClient, actor: string): Promise<Vec3 | null> {
  const v = await c.getProp<{ X: number; Y: number; Z: number } | Vec3 | null>(actor, "RootComponent.RelativeLocation").catch(() => null);
  if (!v) return null;
  return Array.isArray(v) ? v : [v.X, v.Y, v.Z];
}

async function dinoState(c: SimClient, dino: string): Promise<DinoState> {
  const p = await c.getProps<{ TamedAggressionLevel?: number; TamedFollowTarget?: Ref }>(dino, ["TamedAggressionLevel", "TamedFollowTarget"]);
  return { aggression: p.TamedAggressionLevel ?? null, followTarget: p.TamedFollowTarget?.name ?? null, location: await location(c, dino) };
}

const dist = (a: Vec3 | null, b: Vec3 | null) => (a && b ? Math.round(Math.hypot(a[0] - b[0], a[1] - b[1])) : null);

export async function run(ctx: SimScenarioContext): Promise<SimScenarioResult> {
  const c = ctx.client;
  const at: Vec3 = [-12_000, 6_000, 22_000];
  const { pc, pawn } = await ctx.step("spawn_possessed_player_on_a_team", async () => {
    const pc = await c.spawn(PC_CLASS, { location: at });
    ctx.cleanup(async () => void (await c.destroy(pc.actor)));
    const pawn = await c.spawn(PAWN, { location: at });
    ctx.cleanup(async () => void (await c.destroy(pawn.actor)));
    await c.callUFunc(pc.actor, "Possess", [pawn.actor]);
    // A real player's team lives on the controller, the character and the PlayerState alike.
    const ps = (await c.getProp<Ref>(pc.actor, "PlayerState"))?.ptr;
    for (const a of [pc.actor, pawn.actor, ps]) if (a) await c.setProp(a, "TargetingTeam", TEAM);
    await c.stepTicks({ ticks: 2 });
    return { pc, pawn };
  });
  const dino = await ctx.step("spawn_and_tame_raptor", async () => {
    const d = await c.spawn(RAPTOR, { location: [at[0] + 400, at[1], at[2]] });
    ctx.cleanup(async () => void (await c.destroy(d.actor)));
    await c.callUFunc(d.actor, "TameDino", [pc.actor, true, TEAM]);
    // No terrain is loaded without a real player nearby, so player and tame hover side by side
    // (as the collision scenario does), well inside ARK's use range.
    for (const a of [d.actor, pawn.actor]) {
      await c.setProp(a, "CharacterMovement.GravityScale", 0);
      await c.setProp(a, "CharacterMovement.MovementMode", 5);
    }
    await c.teleport(pawn.actor, [at[0] + 150, at[1], at[2]]);
    await c.stepTicks({ seconds: 1 }, 30_000);
    // `bIsTamed` isn't reflected; a tame carries the tamer's team (wild dinos are below 10000).
    const team = await c.getProp<number>(d.actor, "TargetingTeam");
    if (team !== TEAM) throw new Error(`tame failed: TargetingTeam ${team}`);
    return d;
  });
  const settle = () => c.stepTicks({ seconds: 0.5 }, 30_000);

  const whistles = await ctx.step("dino_side_whistles", async () => {
    // ARK ignores a whistle while the previous one's call animation still plays
    // (`AShooterCharacter::IsPlayingUpperBodyCallAnimation`), as a player can't whistle faster.
    const whistleGap = () => c.stepTicks({ seconds: 3 }, 30_000);
    const whistle = async (fn: string) => {
      await whistleGap();
      await c.callUFunc(pawn.actor, fn, []);
      await settle();
      return dinoState(c, dino.actor);
    };
    const follow = await whistle("ServerCallFollow");
    const stay = await whistle("ServerCallStay");
    const passive = await whistle("ServerCallPassive");
    const aggressive = await whistle("ServerCallAggressive");
    // Back to Passive before moving it (as in play: a tame set to attack goes after targets instead).
    const passiveAgain = await whistle("ServerCallPassive");
    // Move here: the player walks 21 m off and whistles the tame to where they stand.
    const here = (await location(c, pawn.actor)) ?? at;
    const target: Vec3 = [here[0] - 1500, here[1] + 1500, here[2]];
    await c.teleport(pawn.actor, target);
    await whistleGap();
    const before = await dinoState(c, dino.actor);
    await c.callUFunc(pawn.actor, "ServerCallMoveTo", [target]);
    await c.stepTicks({ seconds: 8 }, 30_000);
    const after = await dinoState(c, dino.actor);
    return { follow, stay, aggressive, passive, passiveAgain, moveTo: { beforeCm: dist(before.location, target), afterCm: dist(after.location, target) } };
  });
  console.error(`[tame-orders] whistles: ${JSON.stringify(whistles)}`);
  const orders = await ctx.step("per_dino_orders", async () => {
    await c.teleport(pawn.actor, [at[0] + 150, at[1], at[2]]);
    await c.teleport(dino.actor, [at[0] + 400, at[1], at[2]]);
    await settle();
    const out: Record<string, DinoState> = { start: await dinoState(c, dino.actor) };
    for (const [name, order] of Object.entries(ORDER)) {
      await c.callUFunc(pawn.actor, "ServerDinoOrder", [dino.actor, order, null]);
      await settle();
      out[name] = await dinoState(c, dino.actor);
    }
    return out;
  });
  console.error(`[tame-orders] orders: ${JSON.stringify(orders)}`);


  const radialPick = await ctx.step("radial_pick_measured", async () => {
    await c.teleport(pawn.actor, [at[0] + 150, at[1], at[2]]);
    await c.teleport(dino.actor, [at[0] + 400, at[1], at[2]]);
    await c.callUFunc(pawn.actor, "ServerDinoOrder", [dino.actor, ORDER.aggressive, null]);
    await settle();
    const before = await dinoState(c, dino.actor);
    await c.callUFunc(pc.actor, "ServerMultiUse", [dino.actor, USE.passive]);
    await settle();
    const after = await dinoState(c, dino.actor);
    return { before: before.aggression, afterPassivePick: after.aggression };
  });

  const me = pawn.name;
  const checks = {
    orderPassive: orders.passive?.aggression === 0,
    orderNeutral: orders.neutral?.aggression === 1,
    orderAggressive: orders.aggressive?.aggression === 2,
    orderAttackYourTarget: orders.attackTarget?.aggression === 3,
    orderFollowMe: orders.followMe?.followTarget === me,
    orderStopFollowing: orders.stopFollowing?.followTarget === null,
    whistleFollowMe: whistles.follow.followTarget === me,
    whistleStayStopsFollowing: whistles.stay.followTarget === null,
    // ARK's Aggressive whistle sets the stance it calls aggressive (3 in this build); it must leave Passive.
    whistleAggressive: whistles.passive.aggression === 0 && (whistles.aggressive.aggression ?? 0) >= 2,
    whistlePassive: whistles.passive.aggression === 0 && whistles.passiveAgain.aggression === 0,
    whistleMoveHereComes:
      whistles.moveTo.beforeCm !== null && whistles.moveTo.afterCm !== null && whistles.moveTo.afterCm < 500 && whistles.moveTo.afterCm < whistles.moveTo.beforeCm,
  };
  return {
    name: "tame-orders (per-dino ServerDinoOrder + DINOS-side whistles, read back on the server)",
    pass: Object.values(checks).every(Boolean),
    metrics: { checks, orders, whistles, radialPick },
    notes: [
      radialPick.afterPassivePick === 0
        ? "radial pick (ServerMultiUse Passive) applied for the spawned player"
        : `radial pick (ServerMultiUse Passive) not applied for the spawned player (stance ${radialPick.before} -> ${radialPick.afterPassivePick}); needs a real player`,
    ],
  };
}
