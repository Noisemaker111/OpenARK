// mod.ts — `openark mod`: the seconds-long loop for building an ARK mod without launching ARK.
//
//   openark mod ui [scene] [--backdrop <png>] [--out <dir>] [--json]
//       Render the ark-ui preview scenes to PNG: ARK's own cooked UI textures (decoded once from
//       the local game files into a shared cache), the exact triangles the game submits
//       (ark_ui::lower), a system TTF for text. Prints each PNG's absolute path and the timings.
//   openark mod ui --dump <file.json> [--out <png>] [--backdrop <png>]
//       Render a frame a running game wrote (a bench script's `ui-dump <name>`, ark_ui::dump) the
//       same way: every panel the payload drew that frame, at its viewport size. PNG next to the
//       dump unless --out names one.
//   openark mod check [filter] [--crate ark-ui|livemods|all] [--api] [--json]
//       1. The mod's source against the real game API (mod-api.ts): every UPROPERTY the server
//          reads by name, every engine symbol and field binding the client uses, and the
//          client/server `arkmods` verbs, checked against ShooterGame(Server).pdb.
//       2. The pure Rust tests a mod's logic lives in: client UI (ark-ui) and server-side mod
//          logic (livemods' pure halves). Incremental, unoptimized, no game. `--api`: step 1 only.
//   openark mod
//       Print the loop: what each step proves and what still needs the real game.
//
// The game is never started or touched. During work this is the whole check; landing
// (`openark land`) queues the one reload into Jon's game.
import { existsSync, mkdirSync, readFileSync, statSync, writeFileSync } from "node:fs";
import { homedir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { testBinaries } from "./check.ts";
import { apiCheck, type ApiReport } from "./mod-api.ts";
import { commandError, flagValue, wantsJson } from "./openark-shared.ts";

const root = fileURLToPath(new URL("../", import.meta.url));
const ARK_RENDER = path.join(root, "ark-render");
const TEX_CATALOG = path.join(ARK_RENDER, "crates/ark-ui/src/tex.rs");

export const modUsage = `openark mod — build an ARK mod without launching ARK

  openark mod ui [scene] [--backdrop <png>] [--out <dir>]   render UI scenes to PNG (ARK textures, game geometry)
  openark mod ui --dump <file.json> [--out <png>]           render a frame the game dumped (bench script \`ui-dump\`) to PNG
  openark mod check [filter] [--crate ark-ui|livemods|all]   the mod vs the real game API (PDBs), then its pure Rust tests
  openark mod check --api                                     the game-API check alone

Where mod code goes so this loop covers it:
  client UI (menu, popup, wheel, HUD)  ark-render/crates/ark-ui: a pure draw(&Model, &mut DrawList) + a Scene in preview/scenes.rs;
                                       the payload (ark-render) only reads the game into the Model and calls it
  server logic (summon, shrink, gate)  ark-render/crates/livemods/src/<feature>/mod.rs: pure rules + tests; game calls in live.rs
  cooked data (engram, item, structure subclass)  ark-render/tools/mod/uasset.ts (data-only Blueprints) + bun test ark-render/tools/mod

During work this loop is the whole check: never reload into Jon's game or The Island mid-work.
  real actors (scale, collision, net) on a test server   openark sim run <scenario> --testmap <map>
  into Jon's game                                        landing: openark land queues the one in-game reload`;

export interface ModArgs {
  sub: "ui" | "check" | "help";
  filter: string;
  crate: "ark-ui" | "livemods" | "all";
  backdrop?: string;
  out?: string;
  /** `mod ui --dump <file.json>`: a frame the game wrote, instead of the scenes. */
  dump?: string;
  api: boolean;
  json: boolean;
}

export function parseModArgs(args: string[]): ModArgs {
  const json = wantsJson(args);
  const sub = args[0] === "ui" || args[0] === "check" ? args[0] : "help";
  const valueFlags = new Set(["--backdrop", "--out", "--crate", "--dump"]);
  const positional = args.slice(1).filter((a, i, all) => !a.startsWith("--") && !valueFlags.has(all[i - 1] ?? ""));
  const crate = flagValue(args, "--crate") ?? (sub === "ui" ? "ark-ui" : "all");
  if (crate !== "ark-ui" && crate !== "livemods" && crate !== "all") throw new Error(`mod: --crate must be ark-ui, livemods or all (got ${crate})`);
  const dump = flagValue(args, "--dump");
  if (args.includes("--dump") && !dump) throw new Error("mod ui --dump takes a dump file (ui/<name>.json from a run)");
  return { sub, filter: positional[0] ?? "", crate, backdrop: flagValue(args, "--backdrop"), out: flagValue(args, "--out"), dump, api: args.includes("--api"), json };
}

/** Where `mod ui --dump` writes: `--out` as given, else the dump's own path as .png. */
export function dumpPngPath(dump: string, out?: string): string {
  return out ?? (dump.toLowerCase().endsWith(".json") ? dump.slice(0, -5) : dump) + ".png";
}

/** A path argument as the caller typed it (openark runs this script from ark-render/). */
function callerPath(p: string): string {
  return path.resolve(process.env.OPENARK_CALLER_CWD ?? process.cwd(), p);
}

/** Every `/Game/...` texture the ark-ui catalog draws, read from its source (one list, no copy). */
export function catalogTexturePaths(src: string): string[] {
  return [...new Set(Array.from(src.matchAll(/"(\/Game\/[^"]+)"/g), (m) => m[1]))];
}

/** `/Game/A/B/Name.Name` -> `A/B/Name.uasset` under ShooterGame/Content, and the PNG name the preview loads. */
export function textureFiles(unrealPath: string): { rel: string; png: string } {
  const [pkg, obj] = unrealPath.replace(/^\/Game\//, "").split(".");
  return { rel: `${pkg}.uasset`, png: `${obj ?? path.posix.basename(pkg)}.png` };
}

/** Shared across worktrees: decoded once per PC from the local game files, never committed. */
export function textureCacheDir(): string {
  return process.env.OPENARK_UI_TEXTURES || path.join(homedir(), ".cache", "openark", "ui-textures");
}

interface TextureExport {
  dir: string;
  contentDir: string;
  total: number;
  cached: number;
  decoded: number;
  missing: string[];
  ms: number;
}

async function exportTextures(): Promise<TextureExport> {
  const t0 = performance.now();
  const { extractTextureFromUasset, resolveContentDir } = await import("../ark-render/tools/ark-assets.ts");
  const { encodePngRgba } = await import("../ark-render/tools/ark-assets-render.ts");
  const contentDir = resolveContentDir();
  const dir = textureCacheDir();
  mkdirSync(dir, { recursive: true });
  const paths = catalogTexturePaths(readFileSync(TEX_CATALOG, "utf8"));
  let cached = 0;
  let decoded = 0;
  const missing: string[] = [];
  for (const p of paths) {
    const { rel, png } = textureFiles(p);
    const src = path.join(contentDir, rel);
    const dst = path.join(dir, png);
    if (!existsSync(src)) {
      if (existsSync(dst)) cached++;
      else missing.push(p);
      continue;
    }
    if (existsSync(dst) && statSync(dst).mtimeMs >= statSync(src).mtimeMs) {
      cached++;
      continue;
    }
    try {
      const tex = extractTextureFromUasset(readFileSync(src));
      writeFileSync(dst, encodePngRgba(tex.rgba, tex.width, tex.height));
      decoded++;
    } catch {
      missing.push(p);
    }
  }
  return { dir, contentDir, total: paths.length, cached, decoded, missing, ms: Math.round(performance.now() - t0) };
}

interface Built {
  exes: { name: string; exe: string }[];
  ms: number;
  ok: boolean;
  log: string;
}

const PACKAGES = { "ark-ui": "ark-ui", livemods: "livemods" } as const;

/** `cargo test --no-run` for the crates (dev profile: unoptimized, incremental), test binaries out. */
async function build(crates: string[], features: string[]): Promise<Built> {
  const t0 = performance.now();
  const cargo = Bun.which("cargo.exe") ?? Bun.which("cargo") ?? "cargo";
  const args = ["test", "--manifest-path", path.join(ARK_RENDER, "Cargo.toml"), "--lib", "--no-run", "--message-format=json-render-diagnostics"];
  for (const c of crates) args.push("-p", c);
  if (features.length) args.push("--features", features.join(","));
  const p = Bun.spawn([cargo, ...args], { cwd: root, stdout: "pipe", stderr: "pipe" });
  const [out, err] = await Promise.all([new Response(p.stdout).text(), new Response(p.stderr).text()]);
  const r = { exitCode: await p.exited };
  const exes = testBinaries(root, out).map((b) => ({ name: b.name.split(" ").pop() ?? b.name, exe: b.exe }));
  return { exes, ms: Math.round(performance.now() - t0), ok: r.exitCode === 0, log: err.split("\n").filter((l) => /^(error|warning)|-->|^\s+\|/.test(l)).slice(0, 60).join("\n") };
}

function run(exe: string, testArgs: string[], env: Record<string, string> = {}): { ok: boolean; out: string; ms: number } {
  const t0 = performance.now();
  const r = Bun.spawnSync([exe, ...testArgs], { cwd: root, stdout: "pipe", stderr: "pipe", env: { ...process.env, ...env } });
  return { ok: r.exitCode === 0, out: new TextDecoder().decode(r.stdout) + new TextDecoder().decode(r.stderr), ms: Math.round(performance.now() - t0) };
}

export interface PreviewLine {
  scene: string;
  png: string;
  ms: number;
  textures: string;
  text: string;
}

/** `PREVIEW <scene> <abs png path> ms=<n> textures=<a>/<b> text=<kind>` lines from the render test. */
export function parsePreviewLines(out: string): PreviewLine[] {
  // Not anchored: libtest prints "test <name> ... " on the same line before the first one.
  return Array.from(out.matchAll(/PREVIEW (\S+) (.+?) ms=(\d+) textures=(\S+) text=(\S+)\r?$/gm), (m) => ({ scene: m[1], png: m[2], ms: Number(m[3]), textures: m[4], text: m[5] }));
}

async function ui(a: ModArgs): Promise<number> {
  const t0 = performance.now();
  const tex = await exportTextures();
  const b = await build(["ark-ui"], ["ark-ui/preview"]);
  const exe = b.exes.find((e) => e.name === "ark_ui")?.exe;
  if (!b.ok || !exe) {
    console.error(b.log || "cargo test --no-run failed for ark-ui");
    return commandError("mod ui: ark-ui did not build", a.json, 1);
  }
  const env: Record<string, string> = { OPENARK_UI_TEXTURES: tex.dir };
  if (a.backdrop) env.OPENARK_PREVIEW_BACKDROP = callerPath(a.backdrop);
  let test = "preview::scenes::tests::render_scenes";
  if (a.dump) {
    const dump = callerPath(a.dump);
    if (!existsSync(dump)) return commandError(`mod ui --dump: no file ${dump}`, a.json, 1);
    Object.assign(env, { OPENARK_PREVIEW_DUMP: dump, OPENARK_PREVIEW_DUMP_PNG: dumpPngPath(dump, a.out ? callerPath(a.out) : undefined) });
    test = "preview::tests::render_dump_from_env";
  } else {
    Object.assign(env, { OPENARK_PREVIEW_OUT: a.out ? callerPath(a.out) : path.join(root, "target", "ui-preview"), OPENARK_PREVIEW_SCENE: a.filter });
  }
  const r = run(exe, [test, "--exact", "--nocapture", "--test-threads=1"], env);
  const shots = parsePreviewLines(r.out);
  const totalMs = Math.round(performance.now() - t0);
  const report = { ok: r.ok, scenes: shots, timings: { textures_ms: tex.ms, build_ms: b.ms, render_ms: r.ms, total_ms: totalMs }, textures: { dir: tex.dir, from: tex.contentDir, loaded: tex.total - tex.missing.length, total: tex.total, missing: tex.missing } };
  if (a.json) console.log(JSON.stringify(report, null, 2));
  else {
    if (!r.ok) console.error(r.out.split("\n").filter((l) => /panicked|assert|error|no scene|not a ui-dump|schema/.test(l)).join("\n"));
    for (const s of shots) console.log(`${s.scene.padEnd(18)} ${s.png}  (${s.ms} ms)`);
    console.log(`textures ${tex.total - tex.missing.length}/${tex.total} from ${tex.contentDir}${tex.decoded ? ` (${tex.decoded} decoded now)` : ""}; text ${shots[0]?.text ?? "?"} (ARK's cooked fonts are not decoded: glyph widths differ slightly)`);
    console.log(`time: textures ${tex.ms} ms, build ${b.ms} ms, render ${r.ms} ms, total ${totalMs} ms — ARK not launched`);
  }
  return r.ok && shots.length > 0 ? 0 : 1;
}

function printApi(r: ApiReport): void {
  for (const f of r.findings) console.log(`${f.level === "error" ? "FAIL" : "warn"} ${f.check.padEnd(8)} ${f.at}  ${f.msg}`);
  for (const s of r.steps) console.log(`${s.skipped ? "SKIP" : "api "} ${s.name.padEnd(8)} ${s.note}${s.skipped ? "" : ` (${s.ms} ms)`}`);
}

async function check(a: ModArgs): Promise<number> {
  const t0 = performance.now();
  // The game-API pass and the test build run side by side.
  const api = apiCheck(root);
  if (a.api) {
    const r = await api;
    if (a.json) console.log(JSON.stringify(r, null, 2));
    else {
      printApi(r);
      console.log(`time: ${r.ms} ms — ARK not launched`);
    }
    return r.ok ? 0 : 1;
  }
  const crates = a.crate === "all" ? ["ark-ui", "livemods"] : [PACKAGES[a.crate]];
  const b = await build(crates, crates.includes("ark-ui") ? ["ark-ui/preview"] : []);
  const results = b.ok
    ? b.exes.map((e) => {
        const r = run(e.exe, a.filter ? [a.filter] : []);
        const m = r.out.match(/test result: \w+\. (\d+) passed; (\d+) failed/);
        return { crate: e.name, ok: r.ok, passed: Number(m?.[1] ?? 0), failed: Number(m?.[2] ?? 0), ms: r.ms, failures: r.ok ? "" : r.out.split("\n").filter((l) => /FAILED|panicked|assert/.test(l)).slice(0, 20).join("\n") };
      })
    : [];
  const apiReport = await api;
  const ok = b.ok && results.every((r) => r.ok) && apiReport.ok;
  const totalMs = Math.round(performance.now() - t0);
  if (a.json) console.log(JSON.stringify({ ok, api: apiReport, build_ms: b.ms, total_ms: totalMs, results }, null, 2));
  else {
    printApi(apiReport);
    if (!b.ok) console.error(b.log || "cargo test --no-run failed");
    for (const r of results) {
      console.log(`${r.ok ? "ok  " : "FAIL"} ${r.crate.padEnd(10)} ${r.passed} passed, ${r.failed} failed (${r.ms} ms)`);
      if (r.failures) console.log(r.failures);
    }
    console.log(`time: api ${apiReport.ms} ms, tests build ${b.ms} ms, total ${totalMs} ms${a.filter ? ` (filter "${a.filter}")` : ""} — ARK not launched`);
  }
  return ok ? 0 : 1;
}

export async function main(args: string[]): Promise<number> {
  let a: ModArgs;
  try {
    a = parseModArgs(args);
  } catch (e) {
    return commandError(e instanceof Error ? e.message : String(e), wantsJson(args));
  }
  if (a.sub === "ui") return ui(a);
  if (a.sub === "check") return check(a);
  console.log(modUsage);
  return 0;
}

if (import.meta.main) process.exit(await main(process.argv.slice(2)));
