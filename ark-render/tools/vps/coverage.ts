// `openark vps coverage`: which stock server functions a session runs (Stage 88: the native Rust
// server's work list, and its progress measure: stock functions a session still executes).
//   openark vps coverage [--map TheIsland] [--empty 30] [--route 120] [--seed 1] [--keep]
//   openark vps coverage show <target/server-coverage/run-<id>.json>
//   openark vps coverage pdb <funcs.tsv>   the same module table over every function in a PDB
//                                          (`pdbscan <pdb> modules --funcs <tsv>`)
// Boots one stock testmap (arkfix mask 0, this checkout's build) from the live save with coverage
// armed (games/evolved/ark-server-abi/src/coverage.rs), reads which functions ran by the time the map
// answered RCON (boot), then drives the parity probe's empty phase and route and reads again (play).
// Every exe function (from .eh_frame_hdr) is named from the symxfer map and the exe's exports and
// put in a native-server module (server-modules.ts); unnamed ones go with their named neighbours.
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { resolve } from "node:path";
import { parseMeasure, peekScript, planStart, PROGRESS_LINE, requestText, upWithMask } from "../../../tools/parity/run.ts";
import { shQuote, sshRun } from "../lib/ssh.ts";
import { buildServerLibs } from "./live.ts";
import { loadSyms, lookup } from "./profile-classify.ts";
import { assignModules, moduleLabel, moduleOf, SERVER_MODULES } from "./server-modules.ts";

const ROOT = resolve(import.meta.dir, "../../..");
const OUT = resolve(ROOT, "target/server-coverage");
const EXE = "/srv/ark/server/ShooterGame/Binaries/Linux/ShooterGameServer";
const MAP_FILE = "/srv/ark/ShooterGameServer.map";

export interface CoverageHeader { funcs: number; bytes: number; patched: number; hit: number; hit_bytes: number; now_ms: number; load_world_ms: number; first_tick_ms: number }

/** `coverage.txt` (ark-server-abi coverage::format_report): header and `start size ms` lines. */
export function parseCoverage(text: string): { header: CoverageHeader | null; hits: Map<number, number> } {
  const h = /^coverage funcs=(\d+) bytes=(\d+) patched=(\d+) hit=(\d+) hit_bytes=(\d+) now_ms=(\d+) load_world_ms=(\d+) first_tick_ms=(\d+)/m.exec(text);
  const header = h ? { funcs: +h[1]!, bytes: +h[2]!, patched: +h[3]!, hit: +h[4]!, hit_bytes: +h[5]!, now_ms: +h[6]!, load_world_ms: +h[7]!, first_tick_ms: +h[8]! } : null;
  const hits = new Map<number, number>();
  for (const x of text.matchAll(/^([0-9a-f]+) ([0-9a-f]+) (\d+)$/gm)) hits.set(parseInt(x[1]!, 16), Number(x[3]));
  return { header, hits };
}

/** `start size` hex lines: every function in the exe (the .eh_frame_hdr table). */
export function parseFuncList(text: string): { start: number; size: number }[] {
  return [...text.matchAll(/^([0-9a-f]+) ([0-9a-f]+)$/gm)].map((x) => ({ start: parseInt(x[1]!, 16), size: parseInt(x[2]!, 16) }));
}

export interface ModuleRow { id: string; label: string; funcs: number; kb: number; boot: number; play: number; ran: number; ran_kb: number }

/** Per native-server module: functions and KiB in the exe, and how many ran by boot, only during
 *  play, and in all. */
export function moduleTable(funcs: { start: number; size: number }[], names: (string | undefined)[], boot: Map<number, number>, all: Map<number, number>): ModuleRow[] {
  const mods = assignModules(funcs.map((f) => f.start), names);
  const rows = new Map<string, ModuleRow>();
  funcs.forEach((f, i) => {
    const id = mods[i]!;
    const r = rows.get(id) ?? { id, label: moduleLabel(id), funcs: 0, kb: 0, boot: 0, play: 0, ran: 0, ran_kb: 0 };
    r.funcs += 1;
    r.kb += f.size / 1024;
    if (boot.has(f.start)) r.boot += 1;
    if (all.has(f.start)) {
      r.ran += 1;
      r.ran_kb += f.size / 1024;
      if (!boot.has(f.start)) r.play += 1;
    }
    rows.set(id, r);
  });
  return [...rows.values()].sort((a, b) => b.ran - a.ran || b.funcs - a.funcs);
}

export function formatTable(rows: ModuleRow[]): string {
  const t = rows.reduce((a, r) => ({ funcs: a.funcs + r.funcs, kb: a.kb + r.kb, boot: a.boot + r.boot, play: a.play + r.play, ran: a.ran + r.ran, ran_kb: a.ran_kb + r.ran_kb }), { funcs: 0, kb: 0, boot: 0, play: 0, ran: 0, ran_kb: 0 });
  const line = (id: string, r: Omit<ModuleRow, "id" | "label">, label = "") =>
    `  ${id.padEnd(16)} ${String(r.funcs).padStart(7)} ${Math.round(r.kb).toString().padStart(7)} KiB | ran ${String(r.ran).padStart(6)} (${String(r.boot).padStart(6)} boot +${String(r.play).padStart(5)} play) ${Math.round(r.ran_kb).toString().padStart(6)} KiB ${r.funcs ? ((r.ran / r.funcs) * 100).toFixed(0).padStart(3) : "  0"}%  ${label}`;
  return [`  ${"module".padEnd(16)} ${"in exe".padStart(7)} ${"code".padStart(11)} | functions that ran`, ...rows.map((r) => line(r.id, r, r.label)), line("total", t)].join("\n");
}

/** The PDB view: every function of the game (Windows build of the same source) by module. */
export function pdbTable(tsv: string): string {
  const rows = new Map<string, { funcs: number; kb: number; byPdb: Map<string, number> }>();
  for (const l of tsv.split(/\r?\n/)) {
    const [pdbModule, bytes, ...rest] = l.split("\t");
    if (!pdbModule || rest.length === 0) continue;
    const name = rest.join("\t");
    const id = moduleOf(name)?.id ?? (pdbModule === "ShooterGame" ? "game-other" : /PhysX|Px/.test(pdbModule) ? "physics" : /\.lib$/i.test(pdbModule) ? "thirdparty" : "ue4-other");
    const r = rows.get(id) ?? { funcs: 0, kb: 0, byPdb: new Map() };
    r.funcs += 1;
    r.kb += Number(bytes) / 1024;
    r.byPdb.set(pdbModule, (r.byPdb.get(pdbModule) ?? 0) + 1);
    rows.set(id, r);
  }
  const sorted = [...rows.entries()].sort((a, b) => b[1].kb - a[1].kb);
  return sorted
    .map(([id, r]) => {
      const top = [...r.byPdb.entries()].sort((a, b) => b[1] - a[1]).slice(0, 3).map(([k, v]) => `${k} ${v}`).join(", ");
      return `  ${id.padEnd(16)} ${String(r.funcs).padStart(7)} ${Math.round(r.kb).toString().padStart(7)} KiB  ${moduleLabel(id)} [${top}]`;
    })
    .join("\n");
}

async function ssh(cmd: string, show?: RegExp): Promise<string> {
  let partial = "";
  const onOutput = show
    ? (chunk: Buffer) => {
        const lines = (partial + chunk.toString("utf8")).split("\n");
        partial = lines.pop() ?? "";
        for (const l of lines) if (show.test(l)) console.log(`  ${l.trim()}`);
      }
    : undefined;
  const r = await sshRun(`bash -c ${shQuote(cmd)} 2>&1`, { capture: true, onOutput });
  const out = String(r.stdout);
  if (r.status !== 0) throw new Error(`remote step failed (exit ${r.status}):\n${out.trim().split("\n").slice(-20).join("\n")}`);
  return out;
}

/** Python on the box: every .eh_frame_hdr function of the exe as `start size` hex lines. */
const FUNC_LIST_PY = String.raw`
import struct, sys
d = open(sys.argv[1], 'rb').read()
shoff = struct.unpack_from('<Q', d, 0x28)[0]; shentsize, shnum, shstrndx = struct.unpack_from('<HHH', d, 0x3A)
secs = [struct.unpack_from('<IIQQQQ', d, shoff + i * shentsize) for i in range(shnum)]
stro = secs[shstrndx][4]
name = lambda n: d[stro + n:d.index(b'\0', stro + n)].decode()
S = {name(s[0]): s for s in secs}
_, _, _, haddr, hoff, _ = S['.eh_frame_hdr']; _, _, _, eaddr, eoff, _ = S['.eh_frame']
cnt = struct.unpack_from('<I', d, hoff + 8)[0]
out = []
for i in range(cnt):
    loc, fde = struct.unpack_from('<ii', d, hoff + 12 + i * 8)
    rng = struct.unpack_from('<i', d, eoff + (haddr + fde - eaddr) + 12)[0]
    if rng > 0: out.append('%x %x' % (haddr + loc, rng))
print('\n'.join(sorted(out, key=lambda l: int(l.split()[0], 16))))
`;

/** Every exe function plus the symbol tables, cached per exe hash. */
export async function exeTables(): Promise<{ funcs: string; map: string; nm: string }> {
  const h = (await ssh(`sha256sum ${EXE} | cut -c1-16`)).trim();
  const file = resolve(OUT, `exe-${h}.json`);
  if (existsSync(file)) return JSON.parse(readFileSync(file, "utf8"));
  const funcs = await ssh(`python3 - ${EXE} <<'PY'\n${FUNC_LIST_PY}\nPY`);
  const map = await ssh(`cat ${MAP_FILE}`);
  const nm = await ssh(`nm -D -C -S --defined-only ${EXE}`);
  const t = { funcs, map, nm };
  writeFileSync(file, JSON.stringify(t));
  return t;
}

/** Bash: ask the armed testmap for coverage.txt and print it. */
function readCoverage(name: string): string {
  const s = `/srv/ark/testmaps/${name}/state`;
  return `rm -f ${s}/coverage.txt; touch ${s}/coverage.req
timeout 120 tail -n +1 -F ${s}/coverage.txt 2>/dev/null | grep -q -m1 '^coverage ' || { echo NOCOVERAGE; exit 1; }
cat ${s}/coverage.txt`;
}

export function analyse(t: { funcs: string; map: string; nm: string }, bootText: string, playText: string) {
  const funcs = parseFuncList(t.funcs);
  const syms = loadSyms(t.map, t.nm);
  const names = funcs.map((f) => {
    const s = lookup(syms, f.start);
    return s && s.start === f.start ? s.name : undefined;
  });
  const boot = parseCoverage(bootText);
  const play = parseCoverage(playText);
  return { boot: boot.header, play: play.header, named: names.filter(Boolean).length, rows: moduleTable(funcs, names, boot.hits, play.hits) };
}

function summary(a: ReturnType<typeof analyse>, o: { map: string; empty: number; route: number }): string {
  const mb = (b: number) => (b / 1048576).toFixed(1);
  const b = a.boot!;
  const p = a.play!;
  return [
    `coverage ${o.map}, stock (arkfix mask 0): exe ${b.funcs} functions, ${mb(b.bytes)} MB of code (${a.named} named); ${b.patched} carried an INT3`,
    `  ran by ready (boot; LoadWorld at ${(b.load_world_ms / 1000).toFixed(1)} s, first tick ${(b.first_tick_ms / 1000).toFixed(1)} s): ${b.hit} functions, ${mb(b.hit_bytes)} MB`,
    `  ran by the end of ${o.empty} s empty + ${o.route} s route (play): ${p.hit} functions, ${mb(p.hit_bytes)} MB (+${p.hit - b.hit} after boot)`,
    formatTable(a.rows),
  ].join("\n");
}

async function run(args: string[]) {
  const v = (k: string, d: string) => {
    const i = args.indexOf(k);
    return i >= 0 && args[i + 1] ? args[i + 1]! : d;
  };
  const o = { map: v("--map", "TheIsland"), empty: Number(v("--empty", "30")), route: Number(v("--route", "120")), seed: Number(v("--seed", "1")) };
  const id = Date.now().toString(36).slice(-6);
  const name = `cov-${id}`;
  mkdirSync(OUT, { recursive: true });
  const build = await buildServerLibs();
  console.log(`coverage ${o.map}: built ${build.compiled}: arkfix ${build.hashes.arkfix!.slice(0, 12)}`);
  try {
    // The arm file names this testmap only; it is removed once the server has read it.
    await ssh(`echo ${name} > /tmp/arkfix-coverage.arm && ${upWithMask(name, `--owner server-coverage --map ${o.map} --from-save ${o.map} --arkfix ${shQuote(build.arkfix)} --livemods ${shQuote(build.livemods)}`, "0")}`, PROGRESS_LINE);
    await ssh(`ark wait ${name} ready; rc=$?; rm -f /tmp/arkfix-coverage.arm; exit $rc`, PROGRESS_LINE);
    const bootText = await ssh(readCoverage(name));
    console.log(`  boot: ${bootText.split("\n")[0]}`);
    const peeks = parseMeasure(await ssh(peekScript([name], o.seed), PROGRESS_LINE)).files;
    const plan = planStart([JSON.parse(peeks.A?.trim() || "{}")]);
    const req = requestText(`coverage-${id}`, { mask: 0n, idle: 1 }, o, plan);
    const s = `/srv/ark/testmaps/${name}/state`;
    console.log(`  running ${o.empty + o.route} s of world time`);
    await ssh(`rm -f ${s}/parity.jsonl; printf %s ${shQuote(req)} > ${s}/.parity.req && mv ${s}/.parity.req ${s}/parity.req
timeout ${o.empty + o.route + 240} tail -n +1 -F ${s}/parity.jsonl 2>/dev/null | grep -q -m1 '"kind":"end"' || { echo NOEND; exit 1; }`);
    const playText = await ssh(readCoverage(name));
    writeFileSync(resolve(OUT, `run-${id}-boot.txt`), bootText);
    writeFileSync(resolve(OUT, `run-${id}-play.txt`), playText);
    const t = await exeTables();
    const a = analyse(t, bootText, playText);
    writeFileSync(resolve(OUT, `run-${id}.json`), JSON.stringify({ at: new Date().toISOString(), opts: o, build: build.hashes, ...a }, null, 1));
    console.log(summary(a, o));
    console.log(`\n  saved target/server-coverage/run-${id}.json`);
  } finally {
    await ssh(`rm -f /tmp/arkfix-coverage.arm`).catch(() => undefined);
    if (!args.includes("--keep")) await ssh(`ark testmap down ${name} --purge`).catch((e) => console.error(`testmap down: ${e}`));
  }
}

export async function cmdCoverage(args: string[]) {
  if (args[0] === "show") {
    const j = JSON.parse(readFileSync(args[1]!, "utf8"));
    console.log(summary(j, j.opts));
    return;
  }
  if (args[0] === "pdb") {
    console.log(`every function in the PDB by native-server module (${SERVER_MODULES.length} rules):`);
    console.log(pdbTable(readFileSync(args[1]!, "utf8")));
    return;
  }
  await run(args);
}

if (import.meta.main) {
  cmdCoverage(process.argv.slice(2)).catch((e) => {
    console.error(e instanceof Error ? e.message : e);
    process.exit(1);
  });
}
