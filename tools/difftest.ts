// `openark difftest`: a Rust port of one server function against the stock function, on real calls
// in a running testmap (Stage 88, addendum 7 step 3: every module port is translate -> diff -> fix).
//   openark difftest <port> [--symbol port] [--calls 20] [--every 1] [--secs 300]
//                    [--map TheIsland] [--from-save] [--on <testmap>] [--keep] [--trigger "<admin>"] [--build-only]
//   openark difftest record <port> [--calls 20] [--every 1] [--secs 300]
//                    [--map TheIsland] [--from-save] [--on <testmap>] [--keep] [--trigger "<admin>"] [--out <file>]
//   openark difftest replay <port> [--rec <file>] [--symbol port] [--no-build] [--rebuild-runner] [--timeout-ms 2000]
// Record captures real calls (arguments, `*this` before/after, stock return) once into
// target/difftest/recordings/<crate>.bin (game data: never in Git); replay runs the compiled port
// `.so` against those captured calls on the box via `difftest_replay` in ~1 s instead of booting a
// testmap (2-4 min). Live mode forks the running server per compared call. Both produce the exact
// same `difftest.txt` format with differing bytes named by field from openark-engine/map/server.
// Exit 0 only when every compared call matched.
import { createHash } from "node:crypto";
import { existsSync, mkdirSync, readFileSync, readdirSync, statSync, writeFileSync } from "node:fs";
import { basename, dirname, join, relative, resolve } from "node:path";
import { shQuote, sshPullFile, sshRun } from "../ark-render/tools/lib/ssh.ts";
import { defaultWorkspace } from "../ark-render/tools/vps/build.ts";
import { buildServerLibs, liveWorkspace } from "../ark-render/tools/vps/live.ts";
import { testmapLineScript } from "../ark-render/tools/vps/testmap.ts";
import { engineRepo } from "./map.ts";
import { placeScript, remote } from "./net.ts";
import { hex } from "./parity/cases.ts";
import { bootScript, bootVerdict, upWithMask } from "./parity/run.ts";

const ROOT = resolve(import.meta.dir, "..");
const t0 = performance.now();
const say = (msg: string) => console.log(`  [${((performance.now() - t0) / 1000).toFixed(1)}s] ${msg}`);

/** ark_contracts::difftest */
export const DIFFTEST_REQ = "difftest.req";
export const DIFFTEST_TXT = "difftest.txt";
export const DIFFTEST_REC_BIN = "difftest-rec.bin";
export const DIFFTEST_DONE = "arkfix: difftest: ";

/** Default local path for a port's captured call recording (under target/: never in Git). */
export function recordingPath(crate: string, root = ROOT): string {
  return join(root, "target", "difftest", "recordings", `${crate}.bin`);
}

export interface PortMeta {
  crate: string;
  fn: string;
  ret: string;
  classes: string[];
}

export function portMeta(toml: string): PortMeta {
  const t = Bun.TOML.parse(toml) as { package?: { name?: string; metadata?: { difftest?: { function?: string; ret?: string; classes?: string[] } } } };
  const d = t.package?.metadata?.difftest;
  if (!t.package?.name || !d?.function || !d.ret) throw new Error("the port's Cargo.toml needs [package] name and [package.metadata.difftest] function + ret");
  return { crate: t.package.name, fn: d.function, ret: d.ret, classes: d.classes ?? [] };
}

export interface Field {
  name: string;
  off: number;
}

export interface MapFacts {
  addr: number;
  /** Linux size of the function's class (0: not a class the map has a Linux layout for). */
  thisSize: number;
  /** Linux fields of the class and its bases, by offset. */
  fields: Field[];
}

/** The function's Linux address and its class's Linux layout, from index/types.tsv + symbols.tsv. */
export function mapFacts(types: string, symbols: string, fn: string): MapFacts {
  const addrRow = symbols.split("\n").find((l) => l.startsWith(`L\t${fn}\t`));
  if (!addrRow) throw new Error(`the map has no Linux address for ${fn} (symxfer could not name it)`);
  const addr = Number(addrRow.split("\t")[2]);
  const cls = fn.split("::")[0]!;
  const bases = new Map<string, string[]>();
  const lf = new Map<string, Field[]>();
  let thisSize = 0;
  for (const l of types.split("\n")) {
    const c = l.split("\t");
    if (c[0] === "S") bases.set(c[1]!, c[3] === "-" || !c[3] ? [] : c[3].split(",").map((b) => b.split("@")[0]!));
    else if (c[0] === "LS" && c[1] === cls) thisSize = Number(c[2]);
    else if (c[0] === "LF") (lf.get(c[1]!) ?? lf.set(c[1]!, []).get(c[1]!)!).push({ name: c[2]!, off: Number(c[3]) });
  }
  const fields: Field[] = [];
  const seen = new Set<string>();
  const walk = (c: string) => {
    if (seen.has(c)) return;
    seen.add(c);
    fields.push(...(lf.get(c) ?? []));
    for (const b of bases.get(c) ?? []) walk(b);
  };
  walk(cls);
  return { addr, thisSize, fields: fields.sort((a, b) => a.off - b.off) };
}

/** `Field+0x4` for a byte offset into the object. */
export function nameOffset(fields: Field[], off: number): string {
  let best: Field | undefined;
  for (const f of fields) if (f.off <= off) best = f;
  return best ? `${best.name}${off === best.off ? "" : `+0x${(off - best.off).toString(16)}`}` : `+0x${off.toString(16)}`;
}

/** `pub mod <cls> { ... }` from a generated types file. */
export function extractModule(src: string, cls: string): string | undefined {
  const start = src.indexOf(`\npub mod ${cls} {\n`);
  if (start < 0) return undefined;
  const end = src.indexOf("\n}\n", start + 1);
  return end < 0 ? undefined : src.slice(start + 1, end + 3);
}

/** lib.rs of a slim `ase-map-server` with only `classes` (same module paths as the full crate). */
export function slimMap(typesDir: string, classes: string[]): string {
  const mods = classes.map((c) => {
    const f = join(typesDir, `${c[0]!.toLowerCase()}.rs`);
    const m = existsSync(f) ? extractModule(readFileSync(f, "utf8"), c) : undefined;
    if (!m) throw new Error(`the map has no type ${c} (${f})`);
    return m;
  });
  return `//! Slim ase-map-server for one port build (openark difftest): ${classes.join(", ")}.\n#![allow(non_snake_case, non_upper_case_globals, dead_code, clippy::all)]\npub mod types {\n${mods.join("\n")}}\n`;
}

/** Every file of the port crate (no target/), relative paths. */
function portFiles(dir: string): Record<string, string> {
  const out: Record<string, string> = {};
  const walk = (d: string) => {
    for (const n of readdirSync(d)) {
      const p = join(d, n);
      if (n === "target" || n.startsWith(".")) continue;
      if (statSync(p).isDirectory()) walk(p);
      else out[relative(dir, p).replace(/\\/g, "/")] = readFileSync(p, "utf8");
    }
  };
  walk(dir);
  return out;
}

/** Bash (fed on stdin) that writes changed workspace files under `dir` and builds the port; prints `PORT_SO <path>`. */
export function buildScript(dir: string, files: Record<string, string>, crate: string): string {
  const writes = Object.entries(files).map(([p, body]) => `_w ${shQuote(`${dir}/${p}`)} ${shQuote(Buffer.from(body).toString("base64"))}`);
  const so = `${dir}/target/release/lib${crate.replace(/-/g, "_")}.so`;
  return `set -e
. "$HOME/.cargo/env" 2>/dev/null || true
_w() { mkdir -p "$(dirname "$1")"; printf '%s' "$2" | base64 -d > "$1.new"; if cmp -s "$1.new" "$1" 2>/dev/null; then rm -f "$1.new"; else mv "$1.new" "$1"; fi; }
${writes.join("\n")}
cd ${shQuote(dir)}
if ! nice -n 5 cargo build --release -q > build.log 2>&1; then tail -30 build.log; exit 1; fi
echo "PORT_SO ${so}"
`;
}

/** Bash (fed on stdin) that optionally builds the port, checks the replay runner and recording, and runs replay. */
export function replayScript(opts: {
  dir: string;
  files?: Record<string, string>;
  crate: string;
  runner: string;
  remoteRec: string;
  recBase64?: string;
  symbol: string;
  timeoutMs: number;
}): string {
  const so = `${opts.dir}/target/release/lib${opts.crate.replace(/-/g, "_")}.so`;
  const build = opts.files
    ? `
_w() { mkdir -p "$(dirname "$1")"; printf '%s' "$2" | base64 -d > "$1.new"; if cmp -s "$1.new" "$1" 2>/dev/null; then rm -f "$1.new"; else mv "$1.new" "$1"; fi; }
${Object.entries(opts.files).map(([p, body]) => `_w ${shQuote(`${opts.dir}/${p}`)} ${shQuote(Buffer.from(body).toString("base64"))}`).join("\n")}
cd ${shQuote(opts.dir)}
if ! nice -n 5 cargo build --release -q > build.log 2>&1; then tail -30 build.log; exit 1; fi`
    : `[ -f ${shQuote(so)} ] || { echo "missing ${so} (drop --no-build)"; exit 1; }`;
  const writeRec = opts.recBase64
    ? `mkdir -p "$(dirname ${shQuote(opts.remoteRec)})" && printf '%s' ${shQuote(opts.recBase64)} | base64 -d > ${shQuote(`${opts.remoteRec}.tmp`)} && mv ${shQuote(`${opts.remoteRec}.tmp`)} ${shQuote(opts.remoteRec)}`
    : `[ -f ${shQuote(opts.remoteRec)} ] || exit 43`;
  return `set -e
. "$HOME/.cargo/env" 2>/dev/null || true
[ -x ${shQuote(opts.runner)} ] || exit 42
${writeRec}${build}
echo "REPLAY_BEGIN"
${shQuote(opts.runner)} ${shQuote(opts.remoteRec)} ${shQuote(so)} ${shQuote(opts.symbol)} --timeout-ms ${opts.timeoutMs} || true
`;
}

export interface Call {
  n: number;
  kind: "same" | "diff" | "crash" | "hang" | "lost";
  ret?: [string, string];
  ranges: { off: number; stock: string; port: string }[];
  us: Record<string, number>;
  raw: string;
}

export function parseResults(text: string): { header: string; calls: Call[] } {
  const lines = text.split("\n").filter(Boolean);
  const calls: Call[] = [];
  for (const raw of lines.filter((l) => l.startsWith("call "))) {
    const w = raw.split(" ");
    const c: Call = { n: Number(w[1]), kind: w[2] as Call["kind"], ranges: [], us: {}, raw };
    for (const t of w.slice(3)) {
      const [k, v] = t.split("=");
      if (k?.endsWith("_us")) c.us[k] = Number(v);
      else if (k === "ret" && v && v !== "same") c.ret = v.split("/") as [string, string];
      else if (k === "this" && v)
        for (const r of v.split(",")) {
          const [off, bytes] = r.split(":");
          const [stock, port] = (bytes ?? "").split("/");
          c.ranges.push({ off: Number(off), stock: stock ?? "", port: port ?? "" });
        }
    }
    calls.push(c);
  }
  return { header: lines.find((l) => l.startsWith("#")) ?? "", calls };
}

/** Little-endian hex bytes as an f64/f32 when they are 8/4 bytes. */
function asNumber(h: string): string {
  const b = Buffer.from(h, "hex");
  if (b.length === 8) return String(b.readDoubleLE(0));
  if (b.length === 4) return String(b.readFloatLE(0));
  return h;
}

export function summarize(calls: Call[], fields: Field[]): string[] {
  const count = (k: Call["kind"]) => calls.filter((c) => c.kind === k).length;
  const out = [`${calls.length} calls compared: ${count("same")} same, ${count("diff")} differ, ${count("crash")} crashed, ${count("hang")} hung, ${count("lost")} lost`];
  const med = (k: string) => {
    const v = calls.map((c) => c.us[k]).filter((x): x is number => x !== undefined).sort((a, b) => a - b);
    return v.length ? v[Math.floor(v.length / 2)] : undefined;
  };
  const m = ["fork_us", "stock_us", "port_us"].map((k) => `${k.replace("_us", "")} ${med(k) ?? "-"} µs`);
  out.push(`median per compared call: ${m.join(", ")}`);
  const byField = new Map<string, number>();
  for (const c of calls) for (const r of c.ranges) byField.set(nameOffset(fields, r.off), (byField.get(nameOffset(fields, r.off)) ?? 0) + 1);
  if (byField.size) out.push(`fields that differ: ${[...byField].map(([f, n]) => `${f} (${n} calls)`).join(", ")}`);
  for (const c of calls.filter((c) => c.kind !== "same").slice(0, 5)) {
    const parts = [`call ${c.n} ${c.kind}`];
    if (c.ret) parts.push(`returned ${asNumber(c.ret[0])} stock vs ${asNumber(c.ret[1])} port`);
    for (const r of c.ranges.slice(0, 4)) parts.push(`${nameOffset(fields, r.off)} ${r.stock} vs ${r.port}`);
    out.push(`  ${parts.join("; ")}`);
  }
  return out;
}

function flag(args: string[], name: string, dflt: string): string {
  const i = args.indexOf(name);
  return i >= 0 && args[i + 1] ? args[i + 1]! : dflt;
}

const USAGE = [
  "usage:",
  "  openark difftest <port> [--symbol port] [--calls 20] [--every 1] [--secs 300] [--map TheIsland] [--from-save] [--on <testmap>] [--keep] [--trigger <admin>] [--build-only]",
  "  openark difftest record <port> [--calls 20] [--every 1] [--secs 300] [--map TheIsland] [--from-save] [--on <testmap>] [--keep] [--trigger <admin>] [--out <file>]",
  "  openark difftest replay <port> [--rec <file>] [--symbol port] [--no-build] [--rebuild-runner] [--timeout-ms 2000]",
].join("\n");

function resolvePort(dirArg: string) {
  const engine = engineRepo();
  const portDir = existsSync(dirArg) ? resolve(dirArg) : join(engine, "ports", dirArg);
  const meta = portMeta(readFileSync(join(portDir, "Cargo.toml"), "utf8"));
  const index = join(engine, "map", "server", "index");
  const facts = mapFacts(readFileSync(join(index, "types.tsv"), "utf8"), readFileSync(join(index, "symbols.tsv"), "utf8"), meta.fn);
  return { engine, portDir, meta, facts };
}

function portWorkspaceFiles(engine: string, portDir: string, meta: PortMeta): Record<string, string> {
  const files = Object.fromEntries(Object.entries(portFiles(portDir)).map(([p, b]) => [`port/${p}`, p === "Cargo.toml" ? b.replace(/path\s*=\s*"[^"]*map\/server"/, 'path = "../map"') : b]));
  files["map/Cargo.toml"] = `[package]\nname = "ase-map-server"\nversion = "0.1.0"\nedition = "2024"\npublish = false\n`;
  files["map/src/lib.rs"] = slimMap(join(engine, "map", "server", "src", "types"), [...new Set([meta.fn.split("::")[0]!, ...meta.classes])]);
  files["Cargo.toml"] = `[workspace]\nresolver = "2"\nmembers = ["port", "map"]\n`;
  return files;
}

function readPrologue(addr: number): string {
  const pro = Bun.spawnSync([process.execPath, join(ROOT, "tools", "openark.ts"), "pdb", "server", "prologue", `0x${addr.toString(16)}`], { stdout: "pipe", stderr: "pipe" });
  const prologue = String(pro.stdout).trim().split("\n").pop() ?? "";
  if (pro.exitCode || !/^([0-9a-f]{2} ){4,}[0-9a-f]{2}$/.test(prologue)) throw new Error(`no hookable prologue: ${String(pro.stderr).trim() || prologue}`);
  return prologue;
}

async function ensureStockTestmap(args: string[]): Promise<{ name: string; keep: boolean }> {
  const on = flag(args, "--on", "");
  const name = on || `difftest-${Math.random().toString(36).slice(2, 8)}`;
  const keep = !!on || args.includes("--keep");
  if (!on) {
    const map = flag(args, "--map", "TheIsland");
    say("building arkfix + livemods (release) on the box");
    const build = await buildServerLibs();
    const mask = hex(0n);
    const fromSave = args.includes("--from-save");
    say(`starting ${name} (${map}, ${fromSave ? "the live save" : "fresh world"}, arkfix mask ${mask}: stock)`);
    const libs = `--arkfix ${shQuote(build.arkfix)} --livemods ${shQuote(build.livemods)}`;
    if ((await remote(upWithMask(name, `--owner difftest --map ${map} ${fromSave ? `--from-save ${map}` : ""} ${libs}`, mask), false)).status) throw new Error(`${name} did not start`);
    if ((await remote(`ark wait ${name} ready`, false)).status) throw new Error(`${name} never got ready`);
    const boot = bootVerdict((await remote(bootScript([name]), false)).out, [{ name, label: "stock", mask }], build.hashes);
    boot.lines.forEach(say);
    if (boot.errors.length) throw new Error(`${name} did not boot this checkout's build:\n  ${boot.errors.join("\n  ")}`);
  }
  return { name, keep };
}

async function record(args: string[]): Promise<number> {
  const dirArg = args[0];
  if (!dirArg || dirArg.startsWith("--")) {
    console.error(USAGE);
    return 2;
  }
  const { meta, facts } = resolvePort(dirArg);
  say(`${meta.fn} at Linux 0x${facts.addr.toString(16)}, this ${facts.thisSize ? `0x${facts.thisSize.toString(16)} bytes` : "not captured"}, ret ${meta.ret}`);
  const prologue = readPrologue(facts.addr);
  say(`prologue ${prologue}`);
  const stamp = new Date().toISOString().replace(/[-:]/g, "").slice(0, 15);
  const tag = `record-${meta.crate}-${stamp}`;
  const outFile = resolve(flag(args, "--out", recordingPath(meta.crate)));
  const { name, keep } = await ensureStockTestmap(args);
  try {
    const state = `/srv/ark/testmaps/${name}/state`;
    const req = [`addr 0x${facts.addr.toString(16)}`, `prologue ${prologue}`, `port ${tag}`, `this 0x${facts.thisSize.toString(16)}`, `ret ${meta.ret}`];
    req.push(`calls ${flag(args, "--calls", "20")}`, `every ${flag(args, "--every", "1")}`, `secs ${flag(args, "--secs", "300")}`, `record 1`);
    if ((await remote(`rm -f ${state}/${DIFFTEST_REC_BIN} && ${placeScript(name, DIFFTEST_REQ, req.join("\n"))}`, false)).status) throw new Error("the record request was not placed");
    say(`recording ${meta.fn} on ${name}`);
    const trigger = flag(args, "--trigger", "");
    if (trigger) {
      if ((await remote(testmapLineScript(name, `difftest started, ${tag}:`, 60), false)).status) throw new Error("the record hook never went live");
      say(`trigger: ${(await remote(`ark run ${name} ${trigger}`, false)).out.trim().split("\n").pop()}`);
    }
    const secs = Number(flag(args, "--secs", "300")) + 30;
    const done = await remote(testmapLineScript(name, `${DIFFTEST_DONE}${tag}: `, secs), false);
    if (done.status) throw new Error(`${name} never answered in ${secs} s`);
    say(done.out.trim());
    if (/: refused, /.test(done.out)) return 1;
    mkdirSync(dirname(outFile), { recursive: true });
    const n = await sshPullFile(`${state}/${DIFFTEST_REC_BIN}`, outFile);
    const sha12 = createHash("sha256").update(readFileSync(outFile)).digest("hex").slice(0, 12);
    const remoteRec = `${defaultWorkspace("")}-ports/recordings/${meta.crate}-${sha12}.bin`;
    await remote(`mkdir -p "$(dirname ${shQuote(remoteRec)})" && cp ${shQuote(`${state}/${DIFFTEST_REC_BIN}`)} ${shQuote(remoteRec)}`, false);
    console.log(`recorded ${outFile} (${n} bytes, sha ${sha12})`);
    console.log(`replay in ~1 s: openark difftest replay ${dirArg}`);
    return 0;
  } finally {
    if (keep) say(`kept ${name}: ark testmap down ${name} --purge when done`);
    else await remote(`ark testmap down ${name} --purge`, false);
  }
}

async function replay(args: string[]): Promise<number> {
  const dirArg = args[0];
  if (!dirArg || dirArg.startsWith("--")) {
    console.error(USAGE);
    return 2;
  }
  const { engine, portDir, meta, facts } = resolvePort(dirArg);
  const recFile = resolve(flag(args, "--rec", recordingPath(meta.crate)));
  if (!existsSync(recFile)) {
    console.error(`no recording at ${recFile}: run \`openark difftest record ${dirArg}\` first`);
    return 1;
  }
  const recBuf = readFileSync(recFile);
  const sha12 = createHash("sha256").update(recBuf).digest("hex").slice(0, 12);
  const symbol = flag(args, "--symbol", "port");
  const timeoutMs = Number(flag(args, "--timeout-ms", "2000"));
  const noBuild = args.includes("--no-build");
  const remoteDir = `${defaultWorkspace("")}-ports/${meta.crate}`;
  const remoteRec = `${defaultWorkspace("")}-ports/recordings/${meta.crate}-${sha12}.bin`;
  const runner = `${liveWorkspace().ws}/target/release/difftest_replay`;
  const files = noBuild ? undefined : portWorkspaceFiles(engine, portDir, meta);

  if (args.includes("--rebuild-runner")) {
    say("building difftest_replay on the box");
    await buildServerLibs();
  }
  const runOnce = (recBase64?: string) =>
    sshRun("bash -s", { input: Buffer.from(replayScript({ dir: remoteDir, files, crate: meta.crate, runner, remoteRec, recBase64, symbol, timeoutMs })), capture: true });

  let r = await runOnce();
  if (r.status === 42) {
    say("difftest_replay not built on the box yet; building arkfix (release) once");
    await buildServerLibs();
    r = await runOnce();
  }
  if (r.status === 43) {
    say(`uploading recording (${(recBuf.length / 1024).toFixed(1)} KB, sha ${sha12})`);
    r = await runOnce(recBuf.toString("base64"));
  }
  const stdout = String(r.stdout);
  const mark = stdout.indexOf("REPLAY_BEGIN\n");
  if (r.status !== 0 || mark < 0) throw new Error(`replay failed (exit ${r.status}):\n${stdout.trim()}\n${String(r.stderr).trim()}`);
  const txt = stdout.slice(mark + "REPLAY_BEGIN\n".length);
  const stamp = new Date().toISOString().replace(/[-:]/g, "").slice(0, 15);
  const out = join(ROOT, "target", "difftest", `${meta.crate}-replay-${stamp}`);
  mkdirSync(out, { recursive: true });
  writeFileSync(join(out, DIFFTEST_TXT), txt);
  const { calls } = parseResults(txt);
  const lines = summarize(calls, facts.fields);
  writeFileSync(join(out, "summary.txt"), `${lines.join("\n")}\n`);
  say(`replayed ${calls.length} calls against ${meta.crate}::${symbol}`);
  lines.forEach((l) => console.log(l));
  console.log(`kept ${out}`);
  return calls.length && calls.every((c) => c.kind === "same") ? 0 : 1;
}

async function run(args: string[]): Promise<number> {
  if (args[0] === "record") return record(args.slice(1));
  if (args[0] === "replay") return replay(args.slice(1));
  const dirArg = args[0];
  if (!dirArg || dirArg.startsWith("--")) {
    console.error(USAGE);
    return 2;
  }
  const { engine, portDir, meta, facts } = resolvePort(dirArg);
  const symbol = flag(args, "--symbol", "port");
  say(`${meta.fn} at Linux 0x${facts.addr.toString(16)}, this ${facts.thisSize ? `0x${facts.thisSize.toString(16)} bytes` : "not compared"}, ret ${meta.ret}`);
  const prologue = readPrologue(facts.addr);
  say(`prologue ${prologue}`);

  const stamp = new Date().toISOString().replace(/[-:]/g, "").slice(0, 15);
  const files = portWorkspaceFiles(engine, portDir, meta);
  const remoteDir = `${defaultWorkspace("")}-ports/${meta.crate}`;
  say(`building ${meta.crate} on the box (${remoteDir})`);
  const b = await sshRun("bash -s", { input: Buffer.from(buildScript(remoteDir, files, meta.crate)), capture: true });
  const so = String(b.stdout).match(/^PORT_SO (\S+)$/m)?.[1];
  if (b.status !== 0 || !so) throw new Error(`port build failed:\n${String(b.stdout).trim()}`);
  say(`built ${so}`);
  if (args.includes("--build-only")) return 0;

  const { name, keep } = await ensureStockTestmap(args);
  try {
    const state = `/srv/ark/testmaps/${name}/state`;
    const port = `${state}/port-${stamp}.so`;
    const req = [`addr 0x${facts.addr.toString(16)}`, `prologue ${prologue}`, `port ${port}`, `symbol ${symbol}`, `this 0x${facts.thisSize.toString(16)}`, `ret ${meta.ret}`];
    req.push(`calls ${flag(args, "--calls", "20")}`, `every ${flag(args, "--every", "1")}`, `secs ${flag(args, "--secs", "300")}`, `timeout_ms 2000`);
    if ((await remote(`cp ${shQuote(so)} ${shQuote(port)} && rm -f ${state}/${DIFFTEST_TXT} && ${placeScript(name, DIFFTEST_REQ, req.join("\n"))}`, false)).status) throw new Error("the request was not placed");
    say(`comparing ${symbol} with ${meta.fn} on ${name}`);
    const trigger = flag(args, "--trigger", "");
    if (trigger) {
      // An empty testmap rarely calls most functions; an admin command makes it (DestroyWildDinos: the
      // spawners refill the map, and every new dino ticks awake for a while).
      if ((await remote(testmapLineScript(name, `difftest started, ${port}:`, 60), false)).status) throw new Error("the hook never went live");
      say(`trigger: ${(await remote(`ark run ${name} ${trigger}`, false)).out.trim().split("\n").pop()}`);
    }
    const secs = Number(flag(args, "--secs", "300")) + 30;
    const done = await remote(testmapLineScript(name, `${DIFFTEST_DONE}${port}: `, secs), false);
    if (done.status) throw new Error(`${name} never answered in ${secs} s`);
    say(done.out.trim().replace(port, basename(port)));
    if (/: refused, /.test(done.out)) return 1;
    const out = join(ROOT, "target", "difftest", `${meta.crate}-${stamp}`);
    mkdirSync(out, { recursive: true });
    await sshPullFile(`${state}/${DIFFTEST_TXT}`, join(out, DIFFTEST_TXT));
    await remote(`rm -f ${shQuote(port)}`, false);
    const { calls } = parseResults(readFileSync(join(out, DIFFTEST_TXT), "utf8"));
    const lines = summarize(calls, facts.fields);
    writeFileSync(join(out, "summary.txt"), `${lines.join("\n")}\n`);
    lines.forEach((l) => console.log(l));
    console.log(`kept ${out}`);
    return calls.length && calls.every((c) => c.kind === "same") ? 0 : 1;
  } finally {
    if (keep) say(`kept ${name}: openark difftest <port> --on ${name}; ark testmap down ${name} --purge when done`);
    else await remote(`ark testmap down ${name} --purge`, false);
  }
}

if (import.meta.main) process.exitCode = await run(process.argv.slice(2));
