// Scenario: world collision answers the same on two testmaps booted from one save (Stage 87: with
// arkfix RAM CAS on, NPC spawns landed inside foliage rocks and stock ResolvePenetrationImpl
// destroyed them as stuck-in-floor). Around each point (`--at "x,y,z;x,y,z"`, or the `bad_floor`
// rows the livemods witness logged on `--witness <testmap>`), a 5x5 grid of columns 100 cm apart
// runs the shapes stock code uses on the world: line traces down (simple and complex), box sweeps
// (NPC spawn placement), capsule sweeps (character floor checks) and sphere sweeps, plus contact
// probes that start at the point itself (a 2.4 cm floor sweep and 50 cm moves for three capsule
// sizes, as a walking dino sweeps from where it stands), each against
// WorldStatic + WorldDynamic objects, on this testmap and on `--vs <testmap>`. Object-type queries
// report every hit along the path as a touch, so an answer is the whole column: each hit's component,
// item, start-penetrating, time and impact z (and, for a start-penetrating hit, its depth and normal),
// sorted; pawns are left out (they move).
// Passes when every probe answers the same on both maps.
// Run: openark sim run query-parity --testmap <changed> --json -- --vs <stock> [--witness <changed>] [--at "x,y,z"]
import { spawnSync } from "node:child_process";
import path from "node:path";
import { SimClient, type Vec3 } from "../rpc.ts";
import type { SimScenarioContext, SimScenarioResult } from "../runner.ts";

const KSL = "cdo:/Script/Engine.KismetSystemLibrary";
/** `EObjectTypeQuery`: ObjectTypeQuery1 = WorldStatic, ObjectTypeQuery2 = WorldDynamic. */
const WORLD_OBJECTS = [0, 1];
const GRID = [-200, -100, 0, 100, 200];
const SPAN_CM = 800;
const MOVING = new Set(["CapsuleComponent", "SkeletalMeshComponent", "PrimalSkeletalMeshComponent"]);
/** Capsules a raptor, a carno and a rex-sized dino sweep with (radius, half height). */
const CAPSULES: Array<[number, number]> = [
  [30, 60],
  [60, 120],
  [110, 200],
];
/** `UCharacterMovementComponent` floor checks sweep 2.4 cm down from where the capsule stands. */
const FLOOR_SWEEP_CM = 2.4;
const MOVES: Array<[string, Vec3]> = [
  ["floor", [0, 0, -FLOOR_SWEEP_CM]],
  ["+x", [50, 0, 0]],
  ["-x", [-50, 0, 0]],
  ["+y", [0, 50, 0]],
];

interface Hit {
  Component?: { class: string; name: string } | null;
  Item: number;
  bBlockingHit: boolean;
  bStartPenetrating: boolean;
  Time: number;
  PenetrationDepth: number;
  ImpactPoint: { Z: number };
  ImpactNormal?: { X: number; Y: number; Z: number };
}

/** One probe's answer, rounded so float noise between processes does not count. */
export function answer(hits: Hit[]): string {
  return hits
    .filter((h) => !MOVING.has(h.Component?.class ?? ""))
    .map((h) => {
      const c = h.Component ? `${h.Component.class}:${h.Component.name}` : "none";
      const flags = `${h.bBlockingHit ? "B" : "-"}${h.bStartPenetrating ? "S" : "-"}`;
      const n = h.ImpactNormal;
      const inside = h.bStartPenetrating && n ? ` d=${h.PenetrationDepth.toFixed(1)} n=${[n.X, n.Y, n.Z].map((x) => x.toFixed(2)).join(",")}` : ` d=${h.PenetrationDepth.toFixed(0)}`;
      return `${c}#${h.Item} ${flags} t=${h.Time.toFixed(3)} z=${h.ImpactPoint.Z.toFixed(0)}${inside}`;
    })
    .sort()
    .join(" | ") || "miss";
}

export interface Probe {
  key: string;
  fn: string;
  args: Record<string, unknown>;
}

/** The probe set for one point: every shape down a 5x5 grid of columns around it, and capsule
 *  sweeps that start at the point (multi and single). */
export function probes(at: Vec3): Probe[] {
  const out: Probe[] = [];
  const here = `${Math.round(at[0])},${Math.round(at[1])},${Math.round(at[2])}`;
  for (const [r, hh] of CAPSULES) {
    for (const [name, d] of MOVES) {
      const End: Vec3 = [at[0] + d[0], at[1] + d[1], at[2] + d[2]];
      // Single sweeps return OutHit, multi sweeps OutHits; both take the same arguments.
      const args = { Start: at, End, Radius: r, HalfHeight: hh, ObjectTypes: WORLD_OBJECTS, ActorsToIgnore: [], DrawDebugType: 0, bIgnoreSelf: false, bTraceComplex: false };
      out.push({ key: `${here} contact r${r} ${name}`, fn: "CapsuleTraceMultiForObjects", args });
      out.push({ key: `${here} contact r${r} ${name} single`, fn: "CapsuleTraceSingleForObjects", args });
    }
  }
  for (const dx of GRID) {
    for (const dy of GRID) {
      const Start: Vec3 = [at[0] + dx, at[1] + dy, at[2] + SPAN_CM];
      const End: Vec3 = [at[0] + dx, at[1] + dy, at[2] - SPAN_CM];
      const col = `${Math.round(at[0])},${Math.round(at[1])},${Math.round(at[2])} ${dx},${dy}`;
      const base = { Start, End, ObjectTypes: WORLD_OBJECTS, ActorsToIgnore: [], DrawDebugType: 0, bIgnoreSelf: false };
      out.push({ key: `${col} line`, fn: "LineTraceMultiForObjects", args: { ...base, bTraceComplex: false } });
      out.push({ key: `${col} line-complex`, fn: "LineTraceMultiForObjects", args: { ...base, bTraceComplex: true } });
      out.push({ key: `${col} box`, fn: "BoxTraceMultiForObjects", args: { ...base, HalfSize: [60, 60, 60], Orientation: [0, 0, 0], bTraceComplex: false } });
      out.push({ key: `${col} capsule`, fn: "CapsuleTraceMultiForObjects", args: { ...base, Radius: 60, HalfHeight: 120, bTraceComplex: false } });
      // Single queries take PhysX's block-only path (`sweepSingle`, no touch buffer), as character movement does.
      out.push({ key: `${col} capsule single`, fn: "CapsuleTraceSingleForObjects", args: { ...base, Radius: 60, HalfHeight: 120, bTraceComplex: false } });
      out.push({ key: `${col} line single`, fn: "LineTraceSingleForObjects", args: { ...base, bTraceComplex: false } });
      out.push({ key: `${col} sphere`, fn: "SphereTraceMultiForObjects", args: { ...base, Radius: 40, bTraceComplex: false } });
    }
  }
  return out;
}

function flag(args: string[], name: string): string | undefined {
  const i = args.indexOf(name);
  return i >= 0 ? args[i + 1] : undefined;
}

/** Points from `--at "x,y,z;x,y,z"`. */
export function parsePoints(s: string | undefined): Vec3[] {
  if (!s) return [];
  return s
    .split(";")
    .map((p) => p.split(",").map(Number))
    .filter((v) => v.length === 3 && v.every(Number.isFinite))
    .map((v) => v as Vec3);
}

/** Distinct `bad_floor` positions (one per dino) from a witness.jsonl. */
export function badFloorPoints(text: string): Vec3[] {
  const seen = new Map<string, Vec3>();
  for (const l of text.split("\n")) {
    if (!l.startsWith("{") || !l.includes('"bad_floor"')) continue;
    const r = JSON.parse(l) as { ids: string; x: number; y: number; z: number };
    if (!seen.has(r.ids)) seen.set(r.ids, [r.x, r.y, r.z]);
  }
  return [...seen.values()];
}

function host(cmd: string): string {
  const repo = path.resolve(import.meta.dir, "..", "..", "..");
  const r = spawnSync(process.execPath, [path.join(repo, "tools", "openark.ts"), "vps", "sh", "--cmd", cmd], { encoding: "utf8", maxBuffer: 64 << 20 });
  if (r.status !== 0) throw new Error(`vps sh failed (${r.status}): ${r.stderr.slice(-400)}`);
  return r.stdout;
}

async function worldContext(c: SimClient): Promise<string> {
  const a = (await c.findActors({ class: "InstancedFoliageActor", limit: 1 })).actors[0];
  if (!a) throw new Error("no InstancedFoliageActor to use as world context");
  return a.actor;
}

async function run1(c: SimClient, ctxObj: string, p: Probe): Promise<string> {
  const r = (await c.callUFunc(KSL, p.fn, { WorldContextObject: ctxObj, ...p.args })) as { out: { OutHits?: Hit[]; OutHit?: Hit } };
  return answer(r.out.OutHits ?? (r.out.OutHit && r.out.OutHit.Component ? [r.out.OutHit] : []));
}

export async function run(ctx: SimScenarioContext): Promise<SimScenarioResult> {
  const vs = flag(ctx.args, "--vs");
  if (!vs) throw new Error("pass -- --vs <testmap> (the stock side)");
  const witness = flag(ctx.args, "--witness");
  const points = [
    ...parsePoints(flag(ctx.args, "--at")),
    ...(witness ? badFloorPoints(host(`cat /srv/ark/testmaps/${witness}/state/witness.jsonl 2>/dev/null || true`)) : []),
  ];
  if (!points.length) throw new Error("no points: pass --at \"x,y,z\" or --witness <testmap> with bad_floor rows");
  const other = await SimClient.connect({ testmap: vs });
  ctx.cleanup(async () => other.close());
  const [mine, theirs] = await Promise.all([worldContext(ctx.client), worldContext(other)]);
  const diffs: Array<{ probe: string; here: string; vs: string }> = [];
  const sample: Record<string, string> = {};
  let n = 0;
  await ctx.step("probe", async () => {
    for (const at of points) {
      for (const p of probes(at)) {
        const [a, b] = await Promise.all([run1(ctx.client, mine, p), run1(other, theirs, p)]);
        n++;
        if (p.key.includes(" 0,0 ")) sample[p.key] = a;
        if (a !== b) diffs.push({ probe: `${p.key}`, here: a, vs: b });
      }
    }
  });
  const byShape: Record<string, number> = {};
  for (const d of diffs) {
    const shape = d.probe.split(" ").pop()!;
    byShape[shape] = (byShape[shape] ?? 0) + 1;
  }
  return {
    name: "query-parity (line, box, capsule and sphere queries around each point answer the same on both testmaps)",
    pass: diffs.length === 0,
    metrics: { points: points.length, probes: n, differing: diffs.length, by_shape: byShape, diffs: diffs.slice(0, 40), sample },
    notes: [`${n} probes at ${points.length} points vs ${vs}; ${diffs.length} differ`],
  };
}
