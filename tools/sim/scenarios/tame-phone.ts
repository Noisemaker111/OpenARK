// Scenario: the tame phone's rules on the real server code (livemods map_social::tames), no game client.
// Jon, Dec 20: up arrow, pick a dino, it spawns next to you, 2 min cooldown, only with a placed,
// powered tracker: a Tracker reaches 100 m around itself, a Tek Tracker everywhere. Stand-ins (ASE
// has no tracker structure): a running Electrical Generator is the Tracker, a powered Tek
// Transmitter the Tek Tracker.
// Two possessed players of one tribe say `hello` (so the server streams them their tames and
// collects their tracker), two Raptors are tamed with ARK's own TameDino: NEAR 40 m from where the
// Tracker goes, FAR 250 m away. Each call is the client's own `ServerGlobalCommand "arkmods
// phonesummon <id>"`; the verdict is the server's journal line for it and where the tame stands after.
//   1. no tracker: refused `no_tracker` (the map's right-click `tamesummon` too: they share the rules);
//   2. Generator placed but off: `unpowered`;
//   3. Generator running: FAR refused `out_of_range`, NEAR lands next to the player;
//   4. the same player again: `cooldown:<s>` = 120 minus the seconds since the summon;
//   (before 3: another tribe's player calling our tame, and our player calling theirs: `not_yours`, phone and map;)
//   5. the second player, Generator destroyed and a powered Tek Transmitter placed: FAR (250 m) lands;
//   6. Tek Transmitter without power: `unpowered`; destroyed: `no_tracker`.
// Power is set on the structure's own flags (bContainerActivated / bIsPowered, what IsPowered reads)
// rather than by fuelling a generator and wiring cables; the client's phone and the real power
// path need a live check in a game.
// Setup: `ark testmap up <name> --livemods <libmodharness.so>` with this checkout's liblivemods.so as
// /srv/ark/testmaps/<name>/liblivemods.real.so (tools/sim/scenarios/live-mod-add.ts).
import { sshExec } from "../../../ark-render/tools/lib/ssh.ts";
import type { SimClient, SimScenarioContext, SimScenarioResult, Vec3 } from "../rpc.ts";

const PC_CLASS = "/Game/PrimalEarth/CoreBlueprints/PlayerControllerBlueprint.PlayerControllerBlueprint_C";
const PAWN = "/Game/PrimalEarth/CoreBlueprints/PlayerPawnTest_Male.PlayerPawnTest_Male_C";
const RAPTOR = "/Game/PrimalEarth/Dinos/Raptor/Raptor_Character_BP.Raptor_Character_BP_C";
const GENERATOR = "/Game/PrimalEarth/Structures/Electric/ElectricGenerator.ElectricGenerator_C";
const TEK_TRANSMITTER = "/Game/PrimalEarth/Structures/StorageBox_TekTransmitter.StorageBox_TekTransmitter_C";
const FOUNDATION = "/Game/PrimalEarth/Structures/Stone/Stone_Floor/Floor_Stone.Floor_Stone_C";
const TEAM = 50_077;
/** Another tribe: its member and its tame must never cross with ours. */
const OTHER_TEAM = 50_078;
/** Where the base (and its tracker) is; the player stands at its edge. */
const BASE: Vec3 = [-12_000, 9_000, 22_000];

type Ref = { ptr: string; class: string; name: string } | null;

function remote(cmd: string): string {
  const r = sshExec(cmd, { capture: true });
  if ((r.status ?? 1) !== 0) throw new Error(`${cmd}: ${String(r.stderr).trim()}`);
  return String(r.stdout);
}

async function location(c: SimClient, actor: string): Promise<Vec3 | null> {
  const v = await c.getProp<{ X: number; Y: number; Z: number } | Vec3 | null>(actor, "RootComponent.RelativeLocation").catch(() => null);
  if (!v) return null;
  return Array.isArray(v) ? v : [v.X, v.Y, v.Z];
}

const dist2d = (a: Vec3 | null, b: Vec3 | null) => (a && b ? Math.round(Math.hypot(a[0] - b[0], a[1] - b[1])) : null);

export async function run(ctx: SimScenarioContext): Promise<SimScenarioResult> {
  const c = ctx.client;
  if (!ctx.testmap) throw new Error("tame-phone needs --testmap (it reads the map's journal)");
  const unit = `ark-test-${ctx.testmap}`;
  const since = remote("date -u '+%Y-%m-%d %H:%M:%S'").trim();
  /** Journal lines from this run that mention `who`. */
  const journal = (who: string) =>
    remote(`journalctl --user -u ${unit} --since '${since}' --no-pager -o cat | grep -F 'map_social: ${who} ' || true`).trim().split("\n").filter(Boolean);
  const pass = () => c.stepTicks({ seconds: 2.5 }, 30_000); // the tames pass (2 s) re-reads trackers

  const ground = await ctx.step("floor_under_the_base", async () => {
    // A spawned survivor loads no terrain, so the base stands on stone floors: ground for the landing trace.
    const floors: string[] = [];
    for (let ix = -3; ix <= 3; ix++) {
      for (let iy = -3; iy <= 3; iy++) {
        const f = await c.spawn(FOUNDATION, { location: [BASE[0] + ix * 300, BASE[1] + iy * 300, BASE[2] - 200] });
        ctx.cleanup(async () => void (await c.destroy(f.actor)));
        floors.push(f.actor);
      }
    }
    return floors.length;
  });

  const player = async (name: string, at: Vec3, team = TEAM) => {
    const pc = await c.spawn(PC_CLASS, { location: at });
    ctx.cleanup(async () => void (await c.destroy(pc.actor)));
    const pawn = await c.spawn(PAWN, { location: at });
    ctx.cleanup(async () => void (await c.destroy(pawn.actor)));
    await c.callUFunc(pc.actor, "Possess", [pawn.actor]);
    const ps = (await c.getProp<Ref>(pc.actor, "PlayerState"))?.ptr;
    if (!ps) throw new Error(`${name}: no PlayerState`);
    await c.setProp(ps, "PlayerName", name);
    for (const a of [pc.actor, pawn.actor, ps]) await c.setProp(a, "TargetingTeam", team);
    await c.setProp(pawn.actor, "CharacterMovement.GravityScale", 0);
    await c.setProp(pawn.actor, "CharacterMovement.MovementMode", 5);
    await c.stepTicks({ ticks: 2 });
    // The client's hello: the server now streams this player its tribe's tames and trackers.
    await c.callUFunc(pc.actor, "ServerGlobalCommand", ["arkmods hello v1020 mods= dir=sim"]);
    return { pc, pawn };
  };
  const { p1, p2 } = await ctx.step("two_players_of_one_tribe", async () => ({
    p1: await player("SimPhoneA", [BASE[0] + 600, BASE[1], BASE[2]]),
    p2: await player("SimPhoneB", [BASE[0] + 600, BASE[1] + 400, BASE[2]]),
  }));

  const tame = async (at: Vec3, owner: { pc: { actor: string } } = p1, team = TEAM) => {
    const d = await c.spawn(RAPTOR, { location: at });
    ctx.cleanup(async () => void (await c.destroy(d.actor)));
    await c.callUFunc(d.actor, "TameDino", [owner.pc.actor, true, team]);
    await c.setProp(d.actor, "CharacterMovement.GravityScale", 0);
    await c.setProp(d.actor, "CharacterMovement.MovementMode", 5);
    await c.stepTicks({ seconds: 0.5 }, 30_000);
    const got = await c.getProp<number>(d.actor, "TargetingTeam");
    if (got !== team) throw new Error(`tame failed: TargetingTeam ${got}`);
    const ids = await c.getProps<{ DinoID1?: number; DinoID2?: number }>(d.actor, ["DinoID1", "DinoID2"]);
    const id = (BigInt(ids.DinoID1 ?? 0) << 32n) | BigInt(ids.DinoID2 ?? 0);
    if (id === 0n) throw new Error("tame has no DinoID");
    return { actor: d.actor, id: id.toString() };
  };
  const NEAR_AT: Vec3 = [BASE[0] - 4_000, BASE[1], BASE[2]];
  const FAR_AT: Vec3 = [BASE[0] - 25_000, BASE[1], BASE[2]];
  const { near, far } = await ctx.step("tame_near_40m_and_far_250m_raptors", async () => ({ near: await tame(NEAR_AT), far: await tame(FAR_AT) }));
  await pass();

  const call = async (who: { pc: { actor: string } }, verb: "phonesummon" | "tamesummon", id: string) => {
    await c.callUFunc(who.pc.actor, "ServerGlobalCommand", [`arkmods ${verb} ${id}`]);
    await c.stepTicks({ seconds: 0.5 }, 30_000);
  };
  const state = async (who: { pc: { actor: string } }) => {
    await c.callUFunc(who.pc.actor, "ServerGlobalCommand", ["arkmods phonestate"]);
    await c.stepTicks({ ticks: 2 });
  };
  const last = (who: string, needle: string) => journal(who).filter((l) => l.includes(needle)).pop() ?? null;

  const noTracker = await ctx.step("no_tracker_refuses_phone_and_map", async () => {
    await state(p1);
    await call(p1, "phonesummon", near.id);
    await call(p1, "tamesummon", near.id);
    return { state: last("SimPhoneA", "phone: phone_res state"), phone: last("SimPhoneA", "phone call"), map: last("SimPhoneA", "map call") };
  });

  const gen = await ctx.step("generator_placed_but_off", async () => {
    const g = await c.spawn(GENERATOR, { location: [BASE[0], BASE[1], BASE[2] - 100] });
    ctx.cleanup(async () => void (await c.destroy(g.actor).catch(() => undefined)));
    await c.setProp(g.actor, "TargetingTeam", TEAM);
    await c.setProp(g.actor, "bContainerActivated", false);
    await c.setProp(g.actor, "bIsPowered", false);
    await pass();
    await state(p1);
    await call(p1, "phonesummon", near.id);
    return { actor: g.actor, state: last("SimPhoneA", "phone: phone_res state"), phone: last("SimPhoneA", "phone call") };
  });

  // Ops, Dec 21: tribe members only, and only their own tribe's tames (server-side). Refused before any
  // tracker or cooldown check, and a refusal starts no cooldown.
  const outsiders = await ctx.step("other_tribes_are_refused_both_ways", async () => {
    const out = await player("SimOutsider", [BASE[0] + 600, BASE[1] - 400, BASE[2]], OTHER_TEAM);
    const foreign = await tame([BASE[0] - 2_000, BASE[1], BASE[2]], out, OTHER_TEAM);
    await pass();
    await call(out, "phonesummon", near.id);
    await call(out, "tamesummon", near.id);
    await call(p1, "phonesummon", foreign.id);
    return {
      outsiderPhone: last("SimOutsider", "phone call"),
      outsiderMap: last("SimOutsider", "map call"),
      memberCallsForeign: last("SimPhoneA", "phone call"),
    };
  });

  const radar = await ctx.step("generator_running_reaches_100m_only", async () => {
    await c.setProp(gen.actor, "bContainerActivated", true);
    await pass();
    await state(p1);
    await call(p1, "phonesummon", far.id);
    const farRefused = last("SimPhoneA", "phone call");
    const playerAt = await location(c, p1.pawn.actor);
    const summonSentMs = Date.now();
    await call(p1, "phonesummon", near.id);
    const nearAt = await location(c, near.actor);
    return { state: last("SimPhoneA", "phone: phone_res state"), farRefused, nearLanded: last("SimPhoneA", "summoned tame"), nearFromPlayerCm: dist2d(nearAt, playerAt), nearAt, playerAt, summonSentMs };
  });

  const cooldown = await ctx.step("second_call_waits_out_the_cooldown", async () => {
    await call(p1, "phonesummon", near.id);
    // The server counts down from the summon; on a loaded box seconds pass between the two calls, so
    // the refusal must name 120 s minus the measured gap (rounded either way), not a fixed 119/120.
    const gapS = (Date.now() - radar.summonSentMs) / 1000;
    const line = last("SimPhoneA", "phone call");
    const left = Number(/refused: cooldown:(\d+)$/.exec(line ?? "")?.[1] ?? NaN);
    return { line, left, gapS, inWindow: left <= 120 && left >= Math.floor(120 - gapS) - 1 };
  });

  const tek = await ctx.step("tek_transmitter_reaches_250m", async () => {
    await c.destroy(gen.actor);
    const t = await c.spawn(TEK_TRANSMITTER, { location: [BASE[0], BASE[1] - 600, BASE[2] - 100] });
    ctx.cleanup(async () => void (await c.destroy(t.actor).catch(() => undefined)));
    await c.setProp(t.actor, "TargetingTeam", TEAM);
    await c.setProp(t.actor, "bIsPowered", true);
    await pass();
    await state(p2);
    const playerAt = await location(c, p2.pawn.actor);
    const farBefore = await location(c, far.actor);
    await call(p2, "phonesummon", far.id);
    const farAt = await location(c, far.actor);
    return { actor: t.actor, state: last("SimPhoneB", "phone: phone_res state"), farLanded: last("SimPhoneB", "summoned tame"), farTravelCm: dist2d(farBefore, farAt), farFromPlayerCm: dist2d(farAt, playerAt) };
  });

  const tekOff = await ctx.step("tek_transmitter_unpowered_then_destroyed", async () => {
    await c.setProp(tek.actor, "bIsPowered", false);
    await c.setProp(tek.actor, "bContainerActivated", false);
    await pass();
    await state(p2);
    const unpoweredState = last("SimPhoneB", "phone: phone_res state");
    await c.destroy(tek.actor);
    await pass();
    await state(p2);
    return { unpoweredState, destroyedState: last("SimPhoneB", "phone: phone_res state") };
  });

  // Not gating: what freshly placed structures report before anyone touches their flags, i.e. what
  // the server reads for a Generator with no fuel and a Tek Transmitter with no Tek Generator.
  const fresh = await ctx.step("fresh_structures_power_flags", async () => {
    const out: Record<string, unknown> = {};
    for (const [name, cls] of [["generator", GENERATOR], ["tekTransmitter", TEK_TRANSMITTER]] as const) {
      const a = await c.spawn(cls, { location: [BASE[0] + 900, BASE[1] - 900, BASE[2] - 100] });
      await c.stepTicks({ seconds: 1 }, 30_000);
      out[name] = await c.getProps(a.actor, ["bIsPowered", "bContainerActivated", "bActiveRequiresPower", "bAutoActivateIfPowered"]);
      await c.destroy(a.actor);
    }
    return out;
  });

  const checks = {
    outsiderPhoneNotYours: !!outsiders.outsiderPhone?.endsWith("refused: not_yours"),
    outsiderMapNotYours: !!outsiders.outsiderMap?.endsWith("refused: not_yours"),
    memberCannotCallAnotherTribesTame: !!outsiders.memberCallsForeign?.endsWith("refused: not_yours"),
    noTrackerPhone: !!noTracker.phone?.endsWith("refused: no_tracker"),
    noTrackerMap: !!noTracker.map?.endsWith("refused: no_tracker"),
    noTrackerState: !!noTracker.state?.includes("state|none|"),
    unpoweredRefused: !!gen.phone?.endsWith("refused: unpowered"),
    unpoweredState: !!gen.state?.includes("state|unpowered|"),
    radarState: !!radar.state?.includes("state|radar|0|"),
    radarFarOutOfRange: !!radar.farRefused?.endsWith("refused: out_of_range"),
    radarNearLanded: !!radar.nearLanded && (radar.nearFromPlayerCm ?? 1e9) <= 10_000,
    cooldownCountsDownFrom120s: cooldown.inWindow,
    tekState: !!tek.state?.includes("state|tek|"),
    tekFar250mLanded: !!tek.farLanded && (tek.farTravelCm ?? 0) > 15_000 && (tek.farFromPlayerCm ?? 1e9) <= 10_000,
    tekUnpowered: !!tekOff.unpoweredState?.includes("state|unpowered|"),
    tekDestroyedNone: !!tekOff.destroyedState?.includes("state|none|"),
  };
  const all = { fresh, ground, noTracker, outsiders, gen: { state: gen.state, phone: gen.phone }, radar, cooldown, tek, tekOff };
  console.error(`[tame-phone] ${JSON.stringify(all)}`);
  return {
    name: "tame-phone (tracker tiers, power, 100 m range and the 2-minute cooldown on the real server code)",
    pass: Object.values(checks).every(Boolean),
    metrics: { checks, ...all },
    notes: [...journal("SimPhoneA"), ...journal("SimPhoneB"), ...journal("SimOutsider")],
  };
}
