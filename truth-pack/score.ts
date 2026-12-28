#!/usr/bin/env bun
// How much of ARK's own client the Blood client matches, in numbers: what it works out for the sky and the camera, beside what
// stock ARK handed its graphics card in the recording and what ARK's own functions give. No game, no window, no graphics card
// and no picture of the world. It fetches the few files it reads from ARK's free dedicated server, so it runs on
// any Linux machine: a T3 box, or GitHub's own.
//   bun truth-pack/score.ts                    this checkout's score
//   bun truth-pack/score.ts --why <word>       both values of every feature with that word in its name
//   bun truth-pack/score.ts --json             one line for a program
//   bun truth-pack/score.ts --base <commit>    refuses (exit 1) a feature that matched on <commit> and no longer does
import { spawnSync } from "node:child_process";
import { chmodSync, copyFileSync, existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, renameSync, rmSync, writeFileSync } from "node:fs";
import { homedir, tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";

const ROOT = resolve(import.meta.dir, "..");
const STORE = join(homedir(), ".cache", "openark-client-score");
const sha256 = (b: string | Uint8Array): string => new Bun.CryptoHasher("sha256").update(b).digest("hex");

/** What nothing here judges yet. Said with every score, so that a full one is never taken for a finished client. */
export const NOT_JUDGED = [
  "every screen and the HUD",
  "the sun's full direction and colour, and any hour but noon and 20:00",
  "the sky's ambient light, the clouds and the stars",
  "the film curve, saturation and vignette of each place",
  "the land, water, plants, structures and creatures that are drawn, and their materials",
  "render targets and passes",
  "movement, sound and what the player does",
];

type Scene = { name: string; time_of_day: number; cbuffers: { sun_radiance_rgb: number[]; sun_dir_ue: number[]; tonemap_bloom_rgb: number[] } };
type Said = {
  day_cycle?: Record<string, { sun_elev_sin?: number; dir_intensity?: number; bloom_intensity?: number }>;
  biomes_poses?: { fov_vert_rad?: Record<string, number>; cameras?: Record<string, { dir?: number[] }> };
};
export type Feature = { id: string; family: string; pass: boolean; ours: string; stock: string };

const near = (a: unknown, b: number, by: number): boolean => typeof a === "number" && Number.isFinite(a) && Math.abs(a - b) <= by;
const rad = (deg: number): number => (deg * Math.PI) / 180;

/** The hours stock was recorded at that the client is asked about, and what it calls them. */
const HOURS: [name: string, hour: number][] = [["noon_12", 12], ["dusk_20", 20]];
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
  for (const [name, hour] of HOURS) {
    // The open inventory blurs what is behind it and takes the bloom away.
    const scene = scenes.find((s) => s.time_of_day === hour && s.name !== "home-inventory");
    if (!scene) throw new Error(`the recording has no scene at ${hour}:00`);
    const { sun_dir_ue: sun, sun_radiance_rgb: [r, g, b], tonemap_bloom_rgb: bloom } = scene.cbuffers;
    const ours = said.day_cycle?.[name];
    const light = 0.2126 * r! + 0.7152 * g! + 0.0722 * b!;
    // The game's clock ran on for a second or two between setting the hour and the recorded frame: about a minute of its day.
    add("sky", `sun_height_at_${hour}`, ours?.sun_elev_sin, sun[2]!, 0.003);
    add("sky", `sun_brightness_at_${hour}`, ours?.dir_intensity, light, light * 0.01);
    add("sky", `bloom_at_${hour}`, ours?.bloom_intensity, bloom[0]!, 0.01);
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
  const r = spawnSync(cmd[0]!, cmd.slice(1), { cwd, env: { ...process.env, ...env }, encoding: "utf8", timeout: 240_000, maxBuffer: 1 << 26, windowsHide: true });
  if (r.status !== 0) throw new Error(`${cmd.slice(0, 2).join(" ")} ended with ${r.status ?? r.signal}: ${(r.stderr || r.stdout || String(r.error ?? "")).trim().slice(-1500)}`);
  return r.stdout.trim();
}

/** The listed files of ARK's free dedicated server, laid out as an ARK install and spelled as the client opens them. */
async function gameFiles(): Promise<string> {
  const wanted = readFileSync(join(ROOT, "tools", "client-score-files.txt"), "utf8").split("\n").map((l) => l.trim()).filter((l) => l && !l.startsWith("#"));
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
/** The client's folder as it is in this checkout, uncommitted work included. */
function treeHere(): string {
  const index = join(mkdtempSync(join(tmpdir(), "client-tree-")), "index");
  const env = { GIT_INDEX_FILE: index };
  try {
    run(["git", "read-tree", "HEAD"], ROOT, env);
    run(["git", "add", "-A", "--", "blood-ark-client"], ROOT, env);
    return run(["git", "write-tree"], ROOT, env);
  } finally {
    rmSync(dirname(index), { recursive: true, force: true });
  }
}

/** What the client of one tree says. The same client and files always say the same, so it is kept. */
function ask(tree: string, ark: string): Said {
  const kept = join(STORE, "said", `${git("rev-parse", `${tree}:blood-ark-client`)}-${ark.slice(-16)}.json`);
  if (!existsSync(kept)) {
    mkdirSync(dirname(kept), { recursive: true });
    const work = mkdtempSync(join(STORE, "build-"));
    try {
      run(["git", `--work-tree=${work}`, "read-tree", "--reset", "-u", tree], ROOT, { GIT_INDEX_FILE: join(work, "..", `${work.split("/").pop()}.index`) });
      const src = join(work, "blood-ark-client");
      run(["blood", "pkg", "fetch"], src);
      run(["blood", "build", "-o", join(work, "client")], src);
      run([join(work, "client"), "truth-probe", join(work, "said.json")], work, { ARK_DIR: ark });
      JSON.parse(readFileSync(join(work, "said.json"), "utf8"));
      renameSync(join(work, "said.json"), kept);
    } finally {
      rmSync(work, { recursive: true, force: true });
      rmSync(`${work}.index`, { force: true });
    }
  }
  return JSON.parse(readFileSync(kept, "utf8")) as Said;
}

async function main(args: string[]): Promise<number> {
  const flag = (n: string) => (args.includes(n) ? args[args.indexOf(n) + 1] : undefined);
  const { scenes } = JSON.parse(readFileSync(join(import.meta.dir, "recordings", "stock_ark_client.json"), "utf8")) as { scenes: Scene[] };
  mkdirSync(STORE, { recursive: true });
  const ark = await gameFiles();
  const now = features(ask(treeHere(), ark), scenes);
  const matched = now.filter((f) => f.pass).length;
  if (args.includes("--json")) {
    console.log(JSON.stringify({ product: "OpenARK client", matched, total: now.length, features: now, not_judged: NOT_JUDGED }));
    return 0;
  }
  const why = flag("--why");
  if (why !== undefined) for (const f of now.filter((x) => x.id.includes(why))) console.log(`${f.pass ? "match " : "DIFFER"} ${f.id}: ours ${f.ours}, stock ${f.stock}`);
  const base = flag("--base");
  const was = base === undefined ? [] : features(ask(git("rev-parse", `${base}^{tree}`), ark), scenes).filter((f) => f.pass);
  const lost = now.filter((f) => !f.pass && was.some((w) => w.id === f.id));
  console.log(`OpenARK client: ${matched} of ${now.length} recorded features match${lost.length ? ` (REFUSED: ${lost.length} that matched no longer do)` : base === undefined ? "" : ` (trunk: ${was.length})`}`);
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
