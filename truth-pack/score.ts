#!/usr/bin/env bun
// How much of ARK's own client the Blood client matches, in numbers: what it works out for the sky and the camera, beside what
// stock ARK handed its graphics card in the recording and what ARK's own functions give. No game, no window, no graphics card
// and no picture of the world. It fetches the few files it reads from ARK's free dedicated server, so it runs on
// any Linux machine: a T3 box, or GitHub's own.
//   bun truth-pack/score.ts                    this checkout's score
//   bun truth-pack/score.ts --why <word>       both values of every feature with that word in its name
//   bun truth-pack/score.ts --json             one line for a program
//   bun truth-pack/score.ts --base <commit>    refuses (exit 1) a feature that matched on <commit> and no longer does
//   bun truth-pack/score.ts --help | -h         print this usage
import { spawnSync } from "node:child_process";
import { chmodSync, closeSync, copyFileSync, existsSync, mkdirSync, mkdtempSync, openSync, readdirSync, readFileSync, renameSync, rmSync, statSync, writeFileSync } from "node:fs";
import { homedir, tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { blanked, functionFeatures } from "./functions.ts";
import { elementsOf, placeFeatures, screenFeatures, type Element, type Places } from "./screens.ts";

const ROOT = resolve(import.meta.dir, "..");
const STORE = join(homedir(), ".cache", "openark-client-score");
const sha256 = (b: string | Uint8Array): string => new Bun.CryptoHasher("sha256").update(b).digest("hex");

/** What nothing here judges yet. Said with every score, so that a full one is never taken for a finished client. */
export const NOT_JUDGED = [
  "a screen or the HUD in use: what it shows of the game, what its script moves, and how it is drawn",
  "how large a text in a plain font file is, and where a long one breaks",
  "the values of a screen that ARK leaves to the defaults of its code",
  "any hour but noon, 20:00 and 23:30, and any place but the six recorded",
  "the clouds, the stars and the fog",
  "what the open inventory does to the picture behind it",
  "the land, water, plants, structures and creatures that are drawn, and their materials",
  "render targets and passes",
  "movement, sound and what the player does",
];

type Scene = {
  name: string;
  time_of_day: number;
  cbuffers: {
    view_world_pos_ue: number[]; sun_dir_ue: number[]; sun_radiance_rgb: number[]; sky_sh_r: number[]; sky_sh_g: number[]; sky_sh_b: number[];
    tonemap_sat: number; tonemap_vignette: number; tonemap_bloom_rgb: number[]; tonemap_exposure: number; tonemap_film_cm0_cd2_cm1_ch3: number[]; tonemap_film_cm2: number;
  };
};
type Place = { sun_dir?: number[]; sun_rgb?: number[]; sky_light?: number[]; saturation?: number; vignette?: number; bloom?: number; exposure?: number; film?: number[]; film_slope?: number };
type Said = { places?: Record<string, Place>; biomes_poses?: { fov_vert_rad?: Record<string, number>; cameras?: Record<string, { dir?: number[] }> }; screens?: Record<string, Element[]>; placed?: Record<string, Places>; functions?: string };
export type Feature = { id: string; family: string; pass: boolean; ours: string; stock: string };

const near = (a: unknown, b: number, by: number): boolean => typeof a === "number" && Number.isFinite(a) && Math.abs(a - b) <= by;
const rad = (deg: number): number => (deg * Math.PI) / 180;

/** Where and when stock was recorded in the open. The open inventory blurs and greys what is behind it, so its scene says nothing of the place. */
const placesOf = (scenes: Scene[]): Scene[] => scenes.filter((s) => s.name !== "home-inventory");
/** The same, as the client is asked: `<name> <hour> <x> <y> <z>`, a line each. */
export const asked = (scenes: Scene[]): string => placesOf(scenes).map((s) => [s.name, s.time_of_day, ...s.cbuffers.view_world_pos_ue].join(" ")).join("\n");

/** The looks the client is asked about: yaw and pitch, degrees. */
const LOOKS: Record<string, [yaw: number, pitch: number]> = {
  footpaw_beach: [-35, 0], footpaw_ocean: [12, -4], redwood_forest: [90, -5], deep_cave: [180, -15], aerial_vista: [-45, -25], night_beach: [45, 10],
};

export function features(said: Said, scenes: Scene[]): Feature[] {
  const all: Feature[] = [];
  const add = (family: string, name: string, ours: unknown, stock: number | number[], by: number) => {
    const want = [stock].flat();
    const have = [ours].flat();
    all.push({ id: `${family}.${name}`, family, pass: have.length === want.length && want.every((w, i) => near(have[i], w, by)), ours: JSON.stringify(ours) ?? "nothing", stock: `${JSON.stringify(stock)} give or take ${by}` });
  };
  // The recording keeps four decimals.
  const same = 0.0002;
  const hours = new Set<number>();
  for (const { name, time_of_day: hour, cbuffers: c } of placesOf(scenes)) {
    const ours = said.places?.[name];
    // The sun and the sky's light are the same everywhere at one hour.
    if (!hours.has(hour)) {
      hours.add(hour);
      // The game's clock ran on for a second or two between setting the hour and the recorded frame: about a minute of its day,
      // in which the sun moves less than a degree and dims less than a hundredth at dusk. Ours is Y up.
      const [x, y, z] = ours?.sun_dir ?? [];
      const [sx, sy, sz] = c.sun_dir_ue as [number, number, number];
      const off = (Math.acos(Math.min(1, (x! * sx + z! * sy + y! * sz) / (Math.hypot(x!, y!, z!) * Math.hypot(sx, sy, sz)))) * 180) / Math.PI;
      all.push({ id: `sky.sun_direction_at_${hour}`, family: "sky", pass: off <= 1, ours: `${JSON.stringify(ours?.sun_dir) ?? "nothing"} (${off.toFixed(2)} degrees off)`, stock: `${JSON.stringify([sx, sz, sy])} give or take 1 degree` });
      add("sky", `sun_colour_at_${hour}`, ours?.sun_rgb, c.sun_radiance_rgb, Math.max(...c.sun_radiance_rgb) * 0.01);
      add("sky", `sky_light_at_${hour}`, ours?.sky_light, [...c.sky_sh_r, ...c.sky_sh_g, ...c.sky_sh_b], same);
    }
    add("film", `saturation_${name}`, ours?.saturation, c.tonemap_sat, same);
    add("film", `vignette_${name}`, ours?.vignette, c.tonemap_vignette, same);
    add("film", `bloom_${name}`, ours?.bloom, c.tonemap_bloom_rgb[0]!, same);
    add("film", `exposure_${name}`, ours?.exposure, c.tonemap_exposure, same);
    add("film", `curve_${name}`, ours?.film && [...ours.film, ours.film_slope!], [...c.tonemap_film_cm0_cd2_cm1_ch3, c.tonemap_film_cm2], same);
  }
  // FMinimalViewInfo keeps the horizontal angle: the vertical one follows from the screen's shape (stock at 112.5: 80.1841).
  for (const across of [70, 90, 100, 110]) {
    add("camera", `height_of_view_at_${across}`, said.biomes_poses?.fov_vert_rad?.[across], 2 * Math.atan((Math.tan(rad(across) / 2) * 1080) / 1920), 0.0001);
  }
  // FRotator::Vector, with our height in the middle.
  for (const [name, [yaw, pitch]] of Object.entries(LOOKS)) {
    add("camera", `look_${name}`, said.biomes_poses?.cameras?.[name]?.dir, [Math.cos(rad(pitch)) * Math.cos(rad(yaw)), Math.sin(rad(pitch)), Math.cos(rad(pitch)) * Math.sin(rad(yaw))], 0.0001);
  }
  return all;
}

function run(cmd: string[], cwd: string, env: Record<string, string> = {}): string {
  const r = spawnSync(cmd[0]!, cmd.slice(1), { cwd, env: { ...process.env, ...env }, encoding: "utf8", timeout: 600_000, maxBuffer: 1 << 26, windowsHide: true });
  if (r.status !== 0) throw new Error(`${cmd.slice(0, 2).join(" ")} ended with ${r.status ?? r.signal}: ${(r.stderr || r.stdout || String(r.error ?? "")).trim().slice(-1500)}`);
  return r.stdout.trim();
}

export const listed = (file: string): string[] => readFileSync(file, "utf8").split("\n").map((l) => l.trim()).filter((l) => l && !l.startsWith("#"));

/** The listed files of ARK's free dedicated server, laid out as an ARK install and spelled as the client opens them. */
export async function gameFiles(screens: string[]): Promise<string> {
  const wanted = [...new Set([...listed(join(ROOT, "tools", "client-score-files.txt")), ...screens])];
  const dir = join(STORE, "ark", sha256(wanted.join("\n")).slice(0, 16));
  if (existsSync(dir)) return dir;
  mkdirSync(dirname(dir), { recursive: true });
  const work = mkdtempSync(join(STORE, "steam-"));
  try {
    const got = new Uint8Array(await (await fetch("https://github.com/SteamRE/DepotDownloader/releases/download/DepotDownloader_3.4.0/DepotDownloader-linux-x64.zip")).arrayBuffer());
    if (sha256(got) !== "a999dec66b4850fc961bd50366696d23c2d0fad7b18790e6a5647b2f19097a53") throw new Error("DepotDownloader is not the one expected");
    writeFileSync(join(work, "tool.zip"), got);
    run(["python3", "-m", "zipfile", "-e", join(work, "tool.zip"), join(work, "tool")], work);
    const tool = join(work, "tool", "DepotDownloader");
    chmodSync(tool, 0o755);
    // The server keeps its maps with the rest of its content; a client has them in a folder of their own.
    const there = (file: string) => file.replace(/^ShooterGame\/SeekFreeContent\//i, "ShooterGame/Content/").toLowerCase();
    writeFileSync(join(work, "list"), [...new Set(wanted.map(there))].map((f) => `regex:(?i)^${f.replace(/[.+()[\]]/g, "\\$&").replaceAll("/", "[/\\\\]")}$`).join("\n"));
    run([tool, "-app", "376030", "-depot", "376031", "-os", "windows", "-filelist", join(work, "list"), "-dir", join(work, "out"), "-max-downloads", "24"], work);
    const have = new Map((readdirSync(join(work, "out"), { recursive: true }) as string[]).map((f) => [f.replaceAll("\\", "/").toLowerCase(), f]));
    for (const file of wanted) {
      const from = have.get(there(file));
      if (!from) throw new Error(`ARK's dedicated server has no ${file} (tools/client-score-files.txt)`);
      mkdirSync(dirname(join(work, "ark", file)), { recursive: true });
      copyFileSync(join(work, "out", from), join(work, "ark", file));
    }
    renameSync(join(work, "ark"), dir);
    return dir;
  } finally {
    rmSync(work, { recursive: true, force: true });
  }
}

const git = (...args: string[]): string => run(["git", ...args], ROOT);
/** The packages and files the client build reads besides its own folder (client, functions/compare/mod-host live inside it). */
export const CLIENT_INPUTS = ["blood-ark-client", "blood-ark-bpvm", "blood-ark-core", "blood-ark-frame", "workspace.blood", "package.lock"];
/** One key for every client build input in `tree`, so a cache hit never hides a change outside blood-ark-client. */
export const clientSourceKey = (tree: string): string =>
  sha256(CLIENT_INPUTS.map((path) => `${path}:${git("rev-parse", `${tree}:${path}`)}`).join("\n"));
/** The client's folder, its dependencies, and ARK's answers as they are in this checkout, uncommitted work included. */
export function treeHere(): string {
  const paths = [...CLIENT_INPUTS, "client-answers"];
  const changed = [
    ...run(["git", "diff", "--name-only", "--no-renames", "-z", "HEAD", "--", ...paths], ROOT).split("\0"),
    ...run(["git", "ls-files", "--others", "--exclude-standard", "-z", "--", ...paths], ROOT).split("\0"),
  ].filter((p) => p.length > 0);
  if (changed.length === 0) return run(["git", "rev-parse", "HEAD^{tree}"], ROOT).trim();
  const index = join(mkdtempSync(join(tmpdir(), "client-tree-")), "index");
  const env = { GIT_INDEX_FILE: index };
  try {
    run(["git", "read-tree", "HEAD"], ROOT, env);
    if (changed.length > 500) run(["git", "add", "-A", "--", ...paths], ROOT, env);
    else run(["git", "add", "-A", "--", ...changed], ROOT, env);
    return run(["git", "write-tree"], ROOT, env);
  } finally {
    rmSync(dirname(index), { recursive: true, force: true });
  }
}

/** ARK's own answers, as they are in `tree`. */
export function answersIn(tree: string, workingTree = false): Record<string, string> {
  const names = git("ls-tree", "--name-only", tree, "client-answers/answers/").split("\n").filter((f) => f.endsWith(".tsv"));
  if (workingTree && names.every((f) => existsSync(join(ROOT, f)))) {
    return Object.fromEntries(names.map((f) => [f.replace(/^.*\//, ""), readFileSync(join(ROOT, f), "utf8")]));
  }
  return Object.fromEntries(names.map((f) => [f.replace(/^.*\//, ""), git("show", `${tree}:${f}`)]));
}

const sleepBuf = new Int32Array(new SharedArrayBuffer(4));

function withBuildLock<T>(lockPath: string, fn: () => T): T {
  mkdirSync(dirname(lockPath), { recursive: true });
  const deadline = Date.now() + 600_000;
  let acquired = false;
  while (!acquired) {
    try {
      const fd = openSync(lockPath, "wx");
      try {
        writeFileSync(fd, `${process.pid}\n`);
      } finally {
        closeSync(fd);
      }
      acquired = true;
    } catch (e: unknown) {
      if ((e as NodeJS.ErrnoException)?.code !== "EEXIST") throw e;
      try {
        const pid = Number.parseInt(readFileSync(lockPath, "utf8").trim(), 10);
        if (Number.isInteger(pid) && pid > 0) {
          try {
            process.kill(pid, 0);
          } catch (ke: unknown) {
            if ((ke as NodeJS.ErrnoException)?.code === "ESRCH") {
              rmSync(lockPath, { force: true });
              continue;
            }
          }
        }
      } catch {
        // Lock disappeared or is mid-write; retry.
      }
      if (Date.now() > deadline) throw new Error(`timed out waiting for client score build lock ${lockPath}`);
      Atomics.wait(sleepBuf, 0, 0, 200);
    }
  }
  try {
    return fn();
  } finally {
    rmSync(lockPath, { force: true });
  }
}

/** The compiled client binary for a source key, kept apart from the answer-dependent run results. */
export const clientBinaryPath = (sourceKey: string): string => join(STORE, "bin", `client-${sourceKey}`);

/** Build one client binary per source key. Caller holds the build lock. */
function ensureClientBinary(tree: string, sourceKey: string): string {
  const kept = clientBinaryPath(sourceKey);
  if (existsSync(kept)) return kept;
  const source = join(STORE, "build");
  mkdirSync(source, { recursive: true });
  mkdirSync(dirname(kept), { recursive: true });
  const fresh = `${kept}.new-${process.pid}`;
  try {
    rmSync(fresh, { force: true });
    // Always the same folder: a Blood store builds only the folder it was made in, and there a change rebuilds only itself.
    run(["git", `--work-tree=${source}`, "read-tree", "--reset", "-u", tree], ROOT, { GIT_INDEX_FILE: join(STORE, "build.index") });
    const src = join(source, "blood-ark-client");
    // The comparison CLI is its own entry so the game client does not compile all lifted functions.
    // Trees older than that entry still build their default client program.
    const entry = existsSync(join(src, "stock_cli.blood")) ? ["blood_ark_client_stock.main"] : [];
    const build = () => run(["blood", "build", "--dev", ...entry, "-o", fresh], src);
    try {
      build();
    } catch {
      // Packages are a prerequisite only when the compiler cannot build without fetching them.
      run(["blood", "pkg", "fetch"], src);
      build();
    }
    renameSync(fresh, kept);
  } finally {
    rmSync(fresh, { force: true });
  }
  return kept;
}

/** What the client of one tree says of these places, screens and functions. The same client and files always say the same, so it is kept. */
export function ask(tree: string, ark: string, places: string, screens: string, answers: Record<string, string>, answerTag = sha256(JSON.stringify([places, screens, answers])).slice(0, 8), sourceKey = clientSourceKey(tree)): Said {
  const kept = join(STORE, "said", `${sourceKey}-${ark.slice(-16)}-${answerTag}.json`);
  if (!existsSync(kept)) {
    mkdirSync(dirname(kept), { recursive: true });
    // Serialize access to the shared build worktree/index so concurrent score runs cannot clobber each other.
    withBuildLock(join(STORE, "build.lock"), () => {
      if (existsSync(kept)) return;
      const client = ensureClientBinary(tree, sourceKey);
      const work = mkdtempSync(join(STORE, "run-"));
      try {
        writeFileSync(join(work, "places.txt"), places);
        writeFileSync(join(work, "screens.txt"), screens);
        run([client, "truth-probe", join(work, "said.json"), join(work, "places.txt"), join(work, "screens.txt")], work, { ARK_DIR: ark });
        const said = JSON.parse(readFileSync(join(work, "said.json"), "utf8")) as Said;
        mkdirSync(join(work, "asked", "answers"), { recursive: true });
        mkdirSync(join(work, "lists"));
        for (const [file, text] of Object.entries(answers)) writeFileSync(join(work, "asked", "answers", file), blanked(text));
        run([client, "stock-answers", join(work, "asked", "answers"), join(work, "lists")], work);
        const ours = join(work, "lists", "ours.tsv");
        writeFileSync(join(work, "said.json"), JSON.stringify({ ...said, functions: existsSync(ours) ? readFileSync(ours, "utf8") : "" }));
        renameSync(join(work, "said.json"), kept);
      } finally {
        rmSync(work, { recursive: true, force: true });
      }
    });
  }
  return JSON.parse(readFileSync(kept, "utf8")) as Said;
}

const USAGE = `usage: bun truth-pack/score.ts [options]
  --json             one line for a program
  --why <word>       both values of every feature with that word in its name
  --base <commit>    refuses (exit 1) a feature that matched on <commit> and no longer does
  -h, --help         show this help`;

type Options = { json: boolean; why?: string; base?: string };

/** Reads the whole command line before any file, cache or tool is touched. */
function parseArgs(args: string[]): Options | "help" {
  if (args.includes("--help") || args.includes("-h")) return "help";
  const options: Options = { json: false };
  for (let i = 0; i < args.length; i++) {
    const arg = args[i]!;
    if (arg === "--json") {
      options.json = true;
      continue;
    }
    if (arg === "--why" || arg === "--base") {
      const value = args[++i];
      if (value === undefined || value === "" || value.startsWith("-")) throw new Error(`${arg} needs a value`);
      if (arg === "--why") options.why = value;
      else options.base = value;
      continue;
    }
    if (arg.startsWith("-")) throw new Error(`unknown option: ${arg}`);
    throw new Error(`unexpected argument: ${arg}`);
  }
  return options;
}

async function main(args: string[]): Promise<number> {
  const parsed = parseArgs(args);
  if (parsed === "help") {
    console.log(USAGE);
    return 0;
  }
  const { json, why, base } = parsed;
  const { scenes } = JSON.parse(readFileSync(join(import.meta.dir, "recordings", "stock_ark_client.json"), "utf8")) as { scenes: Scene[] };
  const placed = JSON.parse(readFileSync(join(import.meta.dir, "recordings", "placed.json"), "utf8")) as Record<string, Places>;
  mkdirSync(STORE, { recursive: true });
  const files = listed(join(import.meta.dir, "screens.txt"));
  const ark = await gameFiles(files);
  const currentTree = treeHere();
  const currentSource = clientSourceKey(currentTree);
  const baseTree = base === undefined ? undefined : git("rev-parse", `${base}^{tree}`);
  // A change is judged by the answers it found, so that dropping one hides no loss.
  const answers = answersIn(base === undefined ? currentTree : baseTree!, base === undefined);
  const places = asked(scenes);
  const screensText = files.join("\n");
  const answerTag = sha256(JSON.stringify([places, screensText, answers])).slice(0, 8);
  // Features depend only on these locked inputs and the exact said/answer content above. The comparing client of this
  // checkout is kept too: `functionFeatures` runs it even when judging another tree's said output.
  const scoringKey = sha256([
    ...[
      join(import.meta.dir, "score.ts"),
      join(import.meta.dir, "functions.ts"),
      join(import.meta.dir, "screens.ts"),
      join(import.meta.dir, "recordings", "stock_ark_client.json"),
      join(import.meta.dir, "recordings", "placed.json"),
      join(import.meta.dir, "screens.txt"),
      join(ROOT, "tools", "client-score-files.txt"),
    ].map((f) => sha256(readFileSync(f))),
    currentSource,
  ].join("\n"));
  const screenStamp = files.map((f) => {
    const s = statSync(join(ark, f));
    return `${f}:${s.size}:${s.mtimeMs}`;
  }).join("\n");
  let screens: Record<string, Element[]> | undefined;
  const judge = (tree: string, sourceKey = clientSourceKey(tree)): Feature[] => {
    const saidKey = `${sourceKey}-${ark.slice(-16)}-${answerTag}`;
    const featureKey = sha256(`${saidKey}\n${scoringKey}\n${screenStamp}`).slice(0, 24);
    const keptFeatures = join(STORE, "features", `${featureKey}.json`);
    if (existsSync(keptFeatures)) return JSON.parse(readFileSync(keptFeatures, "utf8")) as Feature[];
    const said = ask(tree, ark, places, screensText, answers, answerTag, sourceKey);
    screens ??= Object.fromEntries(files.map((f) => [f, elementsOf(readFileSync(join(ark, f)))]));
    const all = [...features(said, scenes), ...screenFeatures(said.screens ?? {}, screens), ...placeFeatures(said.placed ?? {}, placed, screens), ...functionFeatures(said.functions ?? "", answers)];
    mkdirSync(dirname(keptFeatures), { recursive: true });
    const fresh = `${keptFeatures}.new-${process.pid}`;
    try {
      writeFileSync(fresh, JSON.stringify(all));
      renameSync(fresh, keptFeatures);
    } finally {
      rmSync(fresh, { force: true });
    }
    return all;
  };
  const now = judge(currentTree, currentSource);
  const matched = now.filter((f) => f.pass).length;
  if (json) {
    console.log(JSON.stringify({ product: "OpenARK client", matched, total: now.length, features: now, not_judged: NOT_JUDGED }));
    return 0;
  }
  if (why !== undefined) for (const f of now.filter((x) => x.id.includes(why))) console.log(`${f.pass ? "match " : "DIFFER"} ${f.id}: ours ${f.ours}, stock ${f.stock}`);
  const was = base === undefined ? [] : judge(baseTree!).filter((f) => f.pass);
  const lost = now.filter((f) => !f.pass && was.some((w) => w.id === f.id));
  console.log(`OpenARK client: ${matched} of ${now.length} features match${lost.length ? ` (REFUSED: ${lost.length} that matched no longer do)` : base === undefined ? "" : ` (trunk: ${was.length})`}`);
  for (const [family, of] of Object.entries(Object.groupBy(now, (f) => f.family))) console.log(`  ${family.padEnd(18)} ${of!.filter((f) => f.pass).length}/${of!.length}`);
  for (const f of lost) console.log(`  LOST ${f.id}: ours ${f.ours}, stock ${f.stock}`);
  console.log(`Not judged yet: ${NOT_JUDGED.join("; ")}.`);
  return lost.length ? 1 : 0;
}

if (import.meta.main) {
  process.exit(await main(process.argv.slice(2)).catch((e: Error) => {
    console.error(`truth-pack: ${e.message}`);
    return 2;
  }));
}
