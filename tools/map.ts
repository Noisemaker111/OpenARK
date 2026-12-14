// `openark map`: the generated PDB map (native server, addendum 7 step 1): every type, field offset,
// enum, vtable slot, function and global of the client and server PDBs as Rust crates in the private
// openark-engine repo (game data: never in this public repo; `games/evolved/arkpdb/src/map.rs` is the
// generator, `pdbscan <pdb> map`).
//   openark map gen [client|server|all]   regenerate <engine>/map/<target> (default all)
//   openark map linux [--map TheIsland] [--keep]
//                                          a stock testmap (this checkout's arkfix, mask 0) writes every
//                                          native class's and struct's Linux layout (type-layout.req),
//                                          kept in the dev ARK dir for `gen server`
//   openark map check [--all]              the server ABI's hand-written offsets and addresses against
//                                          the server map (tools/map-check.ts); fails on a disagreement
//   openark map where                      the engine repo, the PDBs and the server files used
// The server side needs the Windows server PDB + exe (types, names, signatures), the Linux server and
// symxfer's map of it (Linux addresses). They live on the game host and are pulled once into the dev
// ARK dir (`ShooterGame/Binaries/{Win64,Linux}`), re-pulled when their size changes; with them there,
// `openark pdb server ...` runs on this PC too. The Linux server has no debug info and platform `#if`s
// move fields (`AActor` is 8 bytes shorter on Linux), so its offsets come from `map linux`: the
// server's own reflection data, lined up with the PDB's fields.
import { existsSync, mkdirSync, readFileSync, statSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { mainCheckout, resolveArkDir, resolvePdbscanPath } from "../ark-render/tools/lib/env.ts";
import { shQuote, sshExec, sshPullFile } from "../ark-render/tools/lib/ssh.ts";
import { buildServerLibs } from "../ark-render/tools/vps/live.ts";
import { testmapLineScript } from "../ark-render/tools/vps/testmap.ts";
import { judge, parseIndex, readAbi, report } from "./map-check.ts";
import { placeScript, remote } from "./net.ts";
import { hex } from "./parity/cases.ts";
import { bootScript, bootVerdict, upWithMask } from "./parity/run.ts";

const ROOT = resolve(import.meta.dir, "..");
const t0 = performance.now();
const say = (msg: string) => console.log(`  [${Math.round((performance.now() - t0) / 1000)}s] ${msg}`);

/** `ark_contracts::type_layout` (helpers/ark-contracts/src/type_layout.rs); a test keeps them equal. */
export const TYPE_LAYOUT_REQ = "type-layout.req";
export const TYPE_LAYOUT_TXT = "type-layout.txt";
export const TYPE_LAYOUT_DONE = "arkfix: type layout: ";
/** Where `map linux` keeps the server's layouts, under the dev ARK dir (game data: never in Git). */
export const LINUX_LAYOUT = "ShooterGame/Binaries/Linux/type-layout.txt";

/** The private engine repo: `OPENARK_ENGINE`, else `openark-engine` next to the main checkout. */
export function engineRepo(env: Record<string, string | undefined> = process.env, main = mainCheckout(ROOT)): string {
  return env.OPENARK_ENGINE || join(dirname(main), "openark-engine");
}

/** Host file -> path under the dev ARK dir. */
export const SERVER_FILES: { remote: string; local: string }[] = [
  { remote: "/srv/ark/server/ShooterGame/Binaries/Win64/ShooterGameServer.pdb", local: "ShooterGame/Binaries/Win64/ShooterGameServer.pdb" },
  { remote: "/srv/ark/server/ShooterGame/Binaries/Win64/ShooterGameServer.exe", local: "ShooterGame/Binaries/Win64/ShooterGameServer.exe" },
  { remote: "/srv/ark/server/ShooterGame/Binaries/Linux/ShooterGameServer", local: "ShooterGame/Binaries/Linux/ShooterGameServer" },
  { remote: "/srv/ark/ShooterGameServer.map", local: "ShooterGame/Binaries/Linux/ShooterGameServer.map" },
];

/** The `pdbscan map` arguments for a target; `layout`: the server's Linux layouts are kept here. */
export function mapArgs(target: "client" | "server", arkDir: string, engine: string, layout = false): string[] {
  const win64 = join(arkDir, "ShooterGame", "Binaries", "Win64");
  const out = join(engine, "map", target);
  if (target === "client") return [join(win64, "ShooterGame.pdb"), "map", "--out", out, "--crate", "ase-map-client"];
  const linuxMap = join(arkDir, "ShooterGame", "Binaries", "Linux", "ShooterGameServer.map");
  const linuxLayout = layout ? ["--linux-layout", join(arkDir, LINUX_LAYOUT)] : [];
  return [join(win64, "ShooterGameServer.pdb"), "map", "--out", out, "--crate", "ase-map-server", "--linux-map", linuxMap, ...linuxLayout];
}

/** Pulls each server file whose local copy is missing or a different size. */
async function serverFiles(arkDir: string): Promise<void> {
  const sizes = sshExec(`stat -c '%s %n' ${SERVER_FILES.map((f) => f.remote).join(" ")}`, { capture: true });
  if (sizes.status !== 0) throw new Error(`could not stat the server files on the host:\n${String(sizes.stderr)}`);
  const remote = new Map(String(sizes.stdout).trim().split("\n").map((l) => {
    const [n, ...p] = l.trim().split(" ");
    return [p.join(" "), Number(n)] as const;
  }));
  for (const f of SERVER_FILES) {
    const local = join(arkDir, f.local);
    const want = remote.get(f.remote);
    if (existsSync(local) && statSync(local).size === want) continue;
    mkdirSync(dirname(local), { recursive: true });
    const t0 = performance.now();
    const n = await sshPullFile(f.remote, local);
    console.log(`  pulled ${f.remote} (${(n / 1e6).toFixed(1)} MB) in ${((performance.now() - t0) / 1000).toFixed(1)} s`);
  }
}

async function gen(which: string): Promise<number> {
  const targets: ("client" | "server")[] | null = which === "all" ? ["client", "server"] : which === "client" || which === "server" ? [which] : null;
  if (!targets) {
    console.error("usage: openark map gen [client|server|all]");
    return 2;
  }
  const engine = engineRepo();
  if (!existsSync(join(engine, ".git"))) {
    console.error(`no engine repo at ${engine}: gh repo clone Noisemaker111/openark-engine ${engine} (or set OPENARK_ENGINE)`);
    return 1;
  }
  const build = Bun.spawnSync(["cargo.exe", "build", "-q", "--release", "-p", "arkpdb", "--bin", "pdbscan"], { cwd: ROOT, stdout: "inherit", stderr: "inherit" });
  if (build.exitCode) return build.exitCode;
  const pdbscan = resolvePdbscanPath(join(ROOT, "ark-render")).path;
  const arkDir = resolveArkDir();
  for (const t of targets) {
    if (t === "server") await serverFiles(arkDir);
    const layout = existsSync(join(arkDir, LINUX_LAYOUT));
    if (t === "server" && !layout) console.log("  no Linux layouts yet (openark map linux): the server map gets Windows offsets only");
    const p = Bun.spawnSync([pdbscan, ...mapArgs(t, arkDir, engine, layout)], { stdout: "inherit", stderr: "inherit" });
    if (p.exitCode) return p.exitCode;
  }
  console.log(`regenerated in ${engine}; build with: cd ${engine} && cargo check`);
  return 0;
}

function flag(args: string[], name: string, dflt: string): string {
  const i = args.indexOf(name);
  return i >= 0 && args[i + 1] ? args[i + 1]! : dflt;
}

/** A stock testmap writes its native layouts; they land at [LINUX_LAYOUT] here. */
async function linux(args: string[]): Promise<number> {
  const map = flag(args, "--map", "TheIsland");
  const name = `maplayout-${Math.random().toString(36).slice(2, 8)}`;
  say("building arkfix + livemods (release) on the box");
  const build = await buildServerLibs();
  const mask = hex(0n);
  try {
    say(`starting ${name} (${map}, fresh world, no mods, arkfix mask ${mask}: stock)`);
    const libs = `--arkfix ${shQuote(build.arkfix)} --livemods ${shQuote(build.livemods)}`;
    if ((await remote(upWithMask(name, `--owner map-layout --map ${map} ${libs}`, mask))).status) throw new Error(`${name} did not start`);
    if ((await remote(`ark wait ${name} ready`)).status) throw new Error(`${name} never got ready`);
    const boot = bootVerdict((await remote(bootScript([name]), false)).out, [{ name, label: "stock", mask }], build.hashes);
    boot.lines.forEach(say);
    if (boot.errors.length) throw new Error(`${name} did not boot this checkout's build at mask ${mask}:\n  ${boot.errors.join("\n  ")}`);
    if ((await remote(placeScript(name, TYPE_LAYOUT_REQ, "layout"))).status) throw new Error("the layout request was not placed");
    if ((await remote(testmapLineScript(name, TYPE_LAYOUT_DONE, 120))).status) throw new Error(`${name} never wrote its type layouts`);
    const local = join(resolveArkDir(), LINUX_LAYOUT);
    mkdirSync(dirname(local), { recursive: true });
    const n = await sshPullFile(`/srv/ark/testmaps/${name}/state/${TYPE_LAYOUT_TXT}`, local);
    say(`kept ${(n / 1e6).toFixed(1)} MB of Linux layouts at ${local}: openark map gen server uses them`);
    return 0;
  } finally {
    if (args.includes("--keep")) say(`kept ${name}: ark testmap down ${name} --purge`);
    else await remote(`ark testmap down ${name} --purge`, false);
  }
}

function check(args: string[]): number {
  const index = join(engineRepo(), "map", "server", "index");
  const files = ["types.tsv", "symbols.tsv"].map((f) => join(index, f));
  if (!files.every(existsSync)) {
    console.error(`no server map index at ${index}: openark map gen server`);
    return 1;
  }
  const t = performance.now();
  const ix = parseIndex(files.map((f) => readFileSync(f, "utf8")).join(""));
  const r = report(readAbi(join(ROOT, "games", "evolved", "ark-server-abi", "src")).map((c) => judge(ix, c)), args.includes("--all"));
  console.log(`${r.text}\n(${((performance.now() - t) / 1000).toFixed(1)} s)`);
  return r.bad ? 1 : 0;
}

function where(): number {
  const arkDir = resolveArkDir();
  console.log(`engine repo  ${engineRepo()}`);
  const layout = existsSync(join(arkDir, LINUX_LAYOUT));
  for (const t of ["client", "server"] as const) console.log(`${t.padEnd(12)} pdbscan ${mapArgs(t, arkDir, engineRepo(), layout).join(" ")}`);
  for (const f of SERVER_FILES) {
    const local = join(arkDir, f.local);
    console.log(`  ${existsSync(local) ? `${(statSync(local).size / 1e6).toFixed(1)} MB` : "missing"}  ${local}  <- ${f.remote}`);
  }
  return 0;
}

async function main(args: string[]): Promise<number> {
  const [verb, ...rest] = args;
  if (verb === "gen") return gen(rest[0] ?? "all");
  if (verb === "linux") return linux(rest);
  if (verb === "check") return check(rest);
  if (verb === "where") return where();
  console.error("usage: openark map gen [client|server|all] | linux [--map TheIsland] [--keep] | check [--all] | where");
  return 2;
}

if (import.meta.main) process.exitCode = await main(process.argv.slice(2));
