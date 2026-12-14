// `openark floor`: what a stock ASE server holds, measured, as the baseline the native Rust server
// is estimated against (Stage 88, addendum 6).
//   openark floor ram [--map TheIsland] [--from-save] [--settle 240] [--keep]
//       boots a stock testmap (fresh world without mods, or --from-save the live map's save and mods;
//       this checkout's arkfix + livemods at mask 0, so every OpenARK change is off), turns on
//       jemalloc heap profiling (MALLOC_CONF prof, 512 KiB sampling) and boots it again, waits until it
//       is ready and its RSS has settled, then keeps under target/floor/<map>-<stamp>/ (game data:
//       never in Git): rss.txt (RSS and swap samples while settling), smaps.txt (resident memory by
//       mapping), audit.txt + audit.json (`openark ram`: jemalloc, UObjects by class, the heap by
//       subsystem from the jemalloc profile). Swap must stay 0: cold reclaim is off, and the numbers
//       are real RSS.
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { shQuote, sshPullFile } from "../ark-render/tools/lib/ssh.ts";
import { buildServerLibs } from "../ark-render/tools/vps/live.ts";
import { remote } from "./net.ts";
import { hex } from "./parity/cases.ts";
import { bootScript, bootVerdict, upWithMask } from "./parity/run.ts";

const ROOT = resolve(import.meta.dir, "..");
const t0 = performance.now();
const say = (msg: string) => console.log(`  [${Math.round((performance.now() - t0) / 1000)}s] ${msg}`);

/** jemalloc heap profiling: one sample per 512 KiB allocated (`lg_prof_sample:19`). */
export const PROF = "prof:true,prof_active:true,lg_prof_sample:19";

function flag(args: string[], name: string, dflt: string): string {
  const i = args.indexOf(name);
  return i >= 0 && args[i + 1] ? args[i + 1]! : dflt;
}

/** Bash on the box: adds [PROF] to the testmap's MALLOC_CONF in every script that execs the
 * server, refuses unless each now has it, and restarts the testmap. */
export function profScript(name: string): string {
  const dir = `/srv/ark/testmaps/${name}`;
  return `for f in ${dir}/run.sh ${dir}/run-inner.sh; do [ -f $f ] && grep -q 'ShooterGameServer' $f || continue; grep -q '^ *export MALLOC_CONF=' $f || continue; sed -i 's/^\\( *export MALLOC_CONF="[^"]*\\)"/\\1,${PROF}"/' $f && grep -q '${PROF}' $f || exit 1; done && grep -lq '${PROF}' ${dir}/run*.sh && systemctl --user restart ark-test-${name}.service`;
}

/** Bash on the box: samples the server's RSS and swap every 10 s until 6 samples in a row lie within
 * 1% of each other or `secs` pass; prints `rss_kb swap_kb` lines and `settled <yes|no>`. */
export function settleScript(name: string, secs: number): string {
  return `pid=$(systemctl --user show -p MainPID --value ark-test-${name}.service); [ "$pid" -gt 0 ] || { echo "no server pid"; exit 1; }
n=0; end=$(( $(date +%s) + ${secs} )); w=""
while [ $(date +%s) -lt $end ]; do
  r=$(awk '/^VmRSS/{print $2}' /proc/$pid/status); s=$(awk '/^VmSwap/{print $2}' /proc/$pid/status)
  echo "$(date +%s) $r $s"; w="$w $r"; w=$(echo $w | awk '{for(i=NF-5;i<=NF;i++) if(i>0) printf "%s ", $i}')
  if [ $(echo $w | wc -w) -ge 6 ] && echo $w | awk '{mn=$1;mx=$1;for(i=2;i<=NF;i++){if($i<mn)mn=$i;if($i>mx)mx=$i} exit !((mx-mn)*100 <= mx)}'; then echo "settled yes"; exit 0; fi
  sleep 10
done
echo "settled no"`;
}

/** Bash on the box: resident memory of the server by mapping kind, from /proc/<pid>/smaps. */
export function smapsScript(name: string): string {
  return `pid=$(systemctl --user show -p MainPID --value ark-test-${name}.service)
awk '/^[0-9a-f]+-[0-9a-f]+ /{p=$6; if(p=="") p="[anon]"; k=p; if(p ~ /ShooterGameServer$/) k="exe"; else if(p ~ /\\.so/) k="lib " p; else if(p !~ /^\\[/) k="file " p} /^Rss:/{r[k]+=$2} /^Swap:/{s[k]+=$2} END{for(k in r) if(r[k]>0||s[k]>0) printf "%d %d %s\\n", r[k], s[k], k}' /proc/$pid/smaps | sort -rn`;
}

async function ram(args: string[]): Promise<number> {
  const map = flag(args, "--map", "TheIsland");
  const fromSave = args.includes("--from-save");
  const settle = Number(flag(args, "--settle", "240"));
  const stamp = new Date().toISOString().replace(/[-:]/g, "").slice(0, 15);
  const name = `floor-${Math.random().toString(36).slice(2, 8)}`;
  const out = join(ROOT, "target", "floor", `${map}-${fromSave ? "save" : "fresh"}-${stamp}`);
  mkdirSync(out, { recursive: true });
  say("building arkfix + livemods (release) on the box");
  const build = await buildServerLibs();
  const mask = hex(0n);
  try {
    say(`starting ${name} (${map}, ${fromSave ? "the live save and its mods" : "fresh world, no mods"}, arkfix mask ${mask}: stock)`);
    const libs = `--arkfix ${shQuote(build.arkfix)} --livemods ${shQuote(build.livemods)}`;
    if ((await remote(upWithMask(name, `--owner floor --map ${map} ${fromSave ? `--from-save ${map}` : ""} ${libs}`, mask))).status) throw new Error(`${name} did not start`);
    say(`turning on jemalloc heap profiling (${PROF}) and booting again`);
    if ((await remote(profScript(name))).status) throw new Error("heap profiling was not turned on");
    if ((await remote(`ark wait ${name} ready`)).status) throw new Error(`${name} never got ready`);
    const boot = bootVerdict((await remote(bootScript([name]), false)).out, [{ name, label: "stock", mask }], build.hashes);
    boot.lines.forEach(say);
    if (boot.errors.length) throw new Error(`${name} did not boot this checkout's build at mask ${mask}:\n  ${boot.errors.join("\n  ")}`);
    say(`ready; sampling RSS until it settles (at most ${settle} s)`);
    const rss = await remote(settleScript(name, settle), false);
    writeFileSync(join(out, "rss.txt"), rss.out);
    say(rss.out.trim().split("\n").slice(-2).join(" | "));
    writeFileSync(join(out, "smaps.txt"), (await remote(smapsScript(name), false)).out);
    say("RAM audit and heap profile (openark ram)");
    const audit = Bun.spawnSync(["bun", join(ROOT, "ark-render", "tools", "ram-audit.ts"), name, "--top", "40", "--save", join(out, "audit.json")], { cwd: join(ROOT, "ark-render"), stdout: "pipe", stderr: "pipe" });
    writeFileSync(join(out, "audit.txt"), String(audit.stdout) + String(audit.stderr));
    if (audit.exitCode) throw new Error(`the RAM audit failed (exit ${audit.exitCode}); see ${join(out, "audit.txt")}`);
    // The raw profile, so any bucket can be split again later (`bun ark-render/tools/ram-audit.ts
    // parse-jeprof <file> --map <ShooterGameServer.map>`).
    const n = await sshPullFile(`/srv/ark/testmaps/${name}/state/ram-audit.jeprof`, join(out, "ram-audit.jeprof"));
    say(`kept the heap profile (${(n / 1e6).toFixed(1)} MB)`);
    say(`kept ${out}`);
    return 0;
  } finally {
    if (args.includes("--keep")) say(`kept ${name}: ark testmap down ${name} --purge`);
    else await remote(`ark testmap down ${name} --purge`, false);
  }
}

/** One heap owner from the audit's profile: scaled MB, sampled object count, owner + stack text. */
export interface Owner {
  mb: number;
  objs: number;
  text: string;
}

/** What `floor ram` kept, read back from audit.txt + smaps.txt. */
export interface Measured {
  rssMb: number;
  anonMb: number;
  codeMb: number;
  residentMb: number;
  profileMb: number;
  owners: Owner[];
  characters: number;
  instances: number;
  bodies: number;
  staticActors: number;
  scriptMb: number;
}

export function parseMeasured(audit: string, smaps: string): Measured {
  const num = (re: RegExp, s = audit) => Number(s.match(re)?.[1] ?? 0);
  const owners: Owner[] = [];
  const lines = audit.split("\n");
  for (let i = 0; i < lines.length; i++) {
    const m = lines[i]!.match(/^\s+([\d.]+) MB \(\s*[\d.]+%, ~\s*(\d+) objs\)\s+(\S.*)$/);
    if (m) owners.push({ mb: Number(m[1]), objs: Number(m[2]), text: `${m[3]} ${lines[i + 1]?.trim() ?? ""}` });
  }
  let anon = 0;
  let code = 0;
  for (const l of smaps.split("\n")) {
    const m = l.match(/^(\d+) \d+ (.*)$/);
    if (!m) continue;
    if (m[2] === "[anon]") anon += Number(m[1]) / 1024;
    else if (m[2] === "exe" || m[2]!.startsWith("lib ")) code += Number(m[1]) / 1024;
  }
  return {
    rssMb: num(/smaps_rollup: Rss=([\d.]+) MB/),
    anonMb: anon,
    codeMb: code,
    residentMb: num(/jemalloc: .*resident=([\d.]+) MB/),
    profileMb: num(/live heap profile \(period=\d+\): ([\d.]+) MB/),
    owners,
    characters: num(/live_inspect\(skel=(\d+)/),
    instances: num(/ism\(comps=\d+ inst=(\d+)/),
    bodies: num(/ism\(comps=\d+ inst=\d+ bodies=(\d+)/),
    staticActors: num(/px_scene\(static=(\d+)/),
    scriptMb: num(/Script=\d+ \(([\d.]+) MB\)/),
  };
}

/** How each kind of memory is carried into the native server's floor. Order matters: first match wins. */
export const RULES: { kind: string; re: RegExp; how: "keep" | "rebuild" | "drop"; shared: boolean; why: string }[] = [
  { kind: "navmesh", re: /ARecastNavMesh/, how: "keep", shared: true, why: "Recast tiles the AI paths on; kept as cooked data, mappable from one file" },
  { kind: "animation", re: /UAnimSequence::Serialize/, how: "keep", shared: true, why: "compressed tracks the server samples for montages, notifies and root motion; same file on every map" },
  { kind: "collision geometry", re: /HeightField::load|createTriangleMesh|ConvexMesh::load|RTree::load/, how: "keep", shared: true, why: "landscape heightfields and cooked meshes, read-only" },
  { kind: "instance transforms", re: /UInstancedStaticMeshComponent::Serialize/, how: "rebuild", shared: false, why: "per instance 28 B (position 12, quantized rotation 8, half scale 6, mesh 2) instead of an 80 B matrix + lightmap UVs" },
  { kind: "static collision scene", re: /physx::|IncrementalRegisterComponents|ExecuteRegisterEvents|UpdateOverlaps/, how: "rebuild", shared: false, why: "one static BVH, 64 B per collidable body or actor, instead of PhysX actors, shapes, pruners, broadphase and per-component body state" },
  { kind: "objects", re: /StaticAllocateObject|FPostConstructInitializeProperties|HashObject|SpawnActor|RouteActorInitialize|FUObjectArray|UStruct::Serialize/, how: "rebuild", shared: false, why: "UObjects, components and their hash tables -> tight entity state: 1.5 KB per character + 2x the save for everything persistent" },
  { kind: "loader", re: /ULinkerLoad::|UObject::SetLinker/, how: "drop", shared: false, why: "package linker tables, only needed while loading" },
];

export interface FloorLine {
  kind: string;
  stockMb: number;
  floorMb: number;
  shared: boolean;
  why: string;
}

/** The native server's floor from a stock measurement; `saveMb`: the map's save file. */
export function floorModel(m: Measured, saveMb: number): FloorLine[] {
  const by = new Map<string, number>();
  let unclassified = 0;
  for (const o of m.owners) {
    const r = RULES.find((r) => r.re.test(o.text));
    if (r) by.set(r.kind, (by.get(r.kind) ?? 0) + o.mb);
    else unclassified += o.mb;
  }
  const rest = m.profileMb - m.owners.reduce((s, o) => s + o.mb, 0);
  const built: Record<string, number> = {
    "instance transforms": (m.instances * 28) / 1048576,
    "static collision scene": ((m.bodies + m.staticActors) * 64) / 1048576,
    objects: (m.characters * 1536) / 1048576 + 2 * saveMb,
  };
  const out: FloorLine[] = RULES.map((r) => {
    const stock = by.get(r.kind) ?? 0;
    const floor = r.how === "keep" ? stock : r.how === "drop" ? 0 : Math.min(stock, built[r.kind] ?? stock);
    return { kind: r.kind, stockMb: stock, floorMb: floor, shared: r.shared, why: r.why };
  });
  out.push({ kind: "unclassified owners + the profile's long tail", stockMb: unclassified + rest, floorMb: unclassified + rest, shared: false, why: "kept as is (not attributed, so not assumed smaller)" });
  // Stock counts it inside the UObject bytes above, so it adds only to the floor.
  out.push({ kind: "Blueprint bytecode", stockMb: 0, floorMb: m.scriptMb, shared: true, why: "kept until ported (counted in objects on the stock side)" });
  const privateHeap = out.reduce((s, l) => s + (l.shared ? 0 : l.floorMb), 0);
  const heapRss = Math.min(m.residentMb, m.anonMb);
  out.push({ kind: "allocator overhead", stockMb: Math.max(0, heapRss - m.profileMb), floorMb: privateHeap * 0.05, shared: false, why: "jemalloc fragmentation + metadata + sampling error; 5% of the private floor heap" });
  out.push({ kind: "other anonymous memory", stockMb: Math.max(0, m.anonMb - heapRss), floorMb: Math.max(0, m.anonMb - heapRss), shared: false, why: "thread stacks and non-jemalloc maps, kept" });
  out.push({ kind: "code + libraries", stockMb: m.codeMb, floorMb: m.codeMb, shared: true, why: "exe + Steam/EOS libraries, kept (file-backed)" });
  return out;
}

/** Saves of the live maps (MB, Dec 14 2026), the persistent state a native server holds. */
export const SAVE_MB: Record<string, number> = { TheIsland: 39.4, Gen2: 77.9, Aberration_P: 30.3, Extinction: 21.9, Genesis: 39.4, Ragnarok: 37.9 };

function report(args: string[]): number {
  const dir = args[0];
  if (!dir) {
    console.error("usage: openark floor report <target/floor/<map>-...> [--save-mb <n>]");
    return 2;
  }
  const map = dir.replace(/\\/g, "/").split("/").pop()!.split("-")[0]!;
  const saveMb = Number(flag(args, "--save-mb", String(SAVE_MB[map] ?? 0)));
  const m = parseMeasured(readFileSync(join(dir, "audit.txt"), "utf8"), readFileSync(join(dir, "smaps.txt"), "utf8"));
  const lines = floorModel(m, saveMb);
  const w = Math.max(...lines.map((l) => l.kind.length));
  console.log(`${map}: stock RSS ${m.rssMb.toFixed(0)} MB (${m.characters} characters, ${m.instances} instances, ${m.bodies + m.staticActors} static bodies, save ${saveMb} MB)`);
  console.log(`${"".padEnd(w)}  stock MB  floor MB`);
  for (const l of lines) console.log(`${l.kind.padEnd(w)}  ${l.stockMb.toFixed(0).padStart(8)}  ${l.floorMb.toFixed(0).padStart(8)}  ${l.shared ? "shared " : "private"}  ${l.why}`);
  const sum = (f: (l: FloorLine) => number) => lines.reduce((s, l) => s + f(l), 0);
  const floor = sum((l) => l.floorMb);
  const priv = sum((l) => (l.shared ? 0 : l.floorMb));
  console.log(`total ${sum((l) => l.stockMb).toFixed(0)} MB stock -> ${floor.toFixed(0)} MB floor (${priv.toFixed(0)} MB private, ${(floor - priv).toFixed(0)} MB read-only data a host can share)`);
  const top = m.owners.filter((o) => !RULES.some((r) => r.re.test(o.text))).slice(0, 6);
  if (top.length) console.log(`largest unclassified owners:\n${top.map((o) => `  ${o.mb.toFixed(1)} MB  ${o.text.slice(0, 160)}`).join("\n")}`);
  return 0;
}

async function main(args: string[]): Promise<number> {
  const [verb, ...rest] = args;
  if (verb === "ram") return ram(rest);
  if (verb === "report") return report(rest);
  console.error("usage: openark floor ram [--map TheIsland] [--from-save] [--settle 240] [--keep] | report <dir> [--save-mb <n>]");
  return 2;
}

if (import.meta.main) process.exitCode = await main(process.argv.slice(2));
