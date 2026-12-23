#!/usr/bin/env bun
// compute: here (it records and samples ARK on this PC; `machineIsFree` stops it the moment Jon needs the PC)
// `openark perf-loop`: see and test client performance work without launching ARK.
//
//   bun tools/perf-loop.ts record [--only clean|frames|stock] [--scenes a,b]   one hidden rig session per kind (see below)
//   bun tools/perf-loop.ts record --ab <opt id> [--build] [--scenes a,b]       one of our own changes off and on, over and over, in the same
//     stopped view: frame times and pictures of both. --build installs this checkout's client in the rig first; --own-client keeps the one there
//     --ab limit: no change of ours; each of ARK's threads held back in turn, which gives the shortest frame each of them allows
//     --crowd N: the game and N busy programs of our own share eight processor threads, the way builds crowd the game. Eight,
//     because compute holds everything one agent session starts to about eleven: past that the whole game is paused, not crowded
//     --world <file.ark>: another save than the pinned one; --spot x,y,z: one place looked at from all sides instead of the scenes
//   bun tools/perf-loop.ts cpu <file.stacks> [--fps N] [--thread N] [--under <function>] [--min <ms>] [--waits]
//                                                                        where every thread's time went, per frame, or (--waits)
//                                                                        where it stood still
//   bun tools/perf-loop.ts gpu <session> [--scenes a,b] [--try <changes>]   recorded frames replayed: cost by pass and
//                                                                        shader, or what each change saves
//   bun tools/perf-loop.ts play [minutes]                                 how the player's own last hour ran: FPS and
//                                                                        freezes per five minutes, from their log
//   bun tools/perf-loop.ts load [minutes] [--wait]                        while the player plays (--wait: from when they next do): FPS and the
//                                                                        graphics card's real work per frame, beside what else the PC and the card run
//   bun tools/perf-loop.ts switches <session>                             what each setting flipped during `record` saved
//   bun tools/perf-loop.ts starts <n> [--secs 25] [--kinds off,moviefix] [--build] [--into <name>]
//                                                                        starts the hidden game n times per kind and counts start-up
//                                                                        crashes: our client on (ours), every switchable part off (off), the
//                                                                        same from the main menu (menu) or with only the movie fix on
//                                                                        (moviefix), or not loaded at all (bare)
//   bun tools/perf-loop.ts prune [--dry-run] [--keep-captures N] [--capture-age-hours H] [--unpack-age-hours H]
//                                                                        delete stale unpacked .zip/.zip.xml and old inactive .rdc captures
//   bun tools/perf-loop.ts scenes                                        the scenes, and which are set aside
//
// `record` is the only step that needs the real game, and only once per game build. It runs a copy of the cluster's
// Island in the rig at the pinned settings (never joins a server, never runs next to the player's own ARK), three times:
//   clean   no recorder: true frame times, a screenshot, every thread's call stacks, one whole-memory snapshot
//   frames  with the recorder: one whole D3D11 frame per scene, for `frame-replay`
//   stock   no recorder and every OpenARK speed-up off, on a few scenes: what our own client costs or saves
// Everything it writes holds game content and stays in ~/.openark/perf-loop, never in the repo.
import { appendFileSync, copyFileSync, existsSync, lstatSync, mkdirSync, readFileSync, readdirSync, renameSync, rmSync, statSync, writeFileSync } from "node:fs";
import { dlopen, ptr } from "bun:ffi";
import { cpus, homedir } from "node:os";
import { isAbsolute, join, relative, resolve } from "node:path";
import { acquire, down, install, jonPids, jonTiny, openark, rigLog, root, say, setIni, sh, slotCrashFiles, slotExe, up, type RigLease } from "./accept/rig.ts";
import { updateReceiptFile } from "./accept/stage.ts";
import type { HiddenProcess } from "./kit/hidden-launch-core.ts";
import { spawnHidden } from "./kit/hidden-launch-win32.ts";
import { GpuBrokerError, withGpuBrokerLease } from "./kit/gpu-broker.ts";
import { parseSymLines } from "./load-profile.ts";

export const HOME = join(homedir(), ".openark", "perf-loop");
const BIN = join(root, "tools", "frame-replay", "bin");
const RECORDER = join(HOME, "quiet", "renderdoc.dll");
let world = join(HOME, "world", "SavedArks", "TheIsland.ark");

/** Jon's settings (ask 96 screenshot): the one benchmark profile. Audio is off because the rig must stay silent. */
export const PROFILE: Record<string, string> = {
  ResolutionSizeX: "1920",
  ResolutionSizeY: "1080",
  LastUserConfirmedResolutionSizeX: "1920",
  LastUserConfirmedResolutionSizeY: "1080",
  FullscreenMode: "1",
  LastConfirmedFullscreenMode: "1",
  bUseDesktopResolutionForFullscreen: "False",
  bUseVSync: "False",
  FrameRateLimit: "0.000000",
  TrueSkyQuality: "1.000000",
  FOVMultiplier: "1.250000",
  GroundClutterDensity: "1.000000",
  LODScalar: "1.000000",
  GraphicsQuality: "4",
  ActiveLingeringWorldTiles: "7",
  ClientNetQuality: "3",
  bFilmGrain: "False",
  bMotionBlur: "True",
  bUseDistanceFieldAmbientOcclusion: "False",
  bUseSSAO: "True",
  bForceDisableSuperDetailMode: "True",
  bDistanceFieldShadowing: "True",
  HighQualityMaterials: "True",
  HighQualitySurfaces: "True",
  bLowQualityVFX: "False",
  bUseSimpleDistanceMovement: "False",
  bHighQualityAnisotropicFiltering: "True",
  bUseLowQualityLevelStreaming: "False",
  bHighQualityLODs: "True",
  bExtraLevelStreamingDistance: "True",
  bEnableColorGrading: "True",
  bDisableBloom: "False",
  bDisableLightShafts: "False",
  bLowQualityAnimations: "False",
  bAllowAnimationStaggering: "False",
  "sg.ResolutionQuality": "100",
  "sg.ViewDistanceQuality": "3",
  "sg.AntiAliasingQuality": "3",
  "sg.ShadowQuality": "3",
  "sg.PostProcessQuality": "3",
  "sg.TextureQuality": "3",
  "sg.EffectsQuality": "3",
  "sg.TrueSkyQuality": "3",
  "sg.GroundClutterQuality": "3",
  "sg.IBLQuality": "1",
  "sg.HeightFieldShadowQuality": "3",
  "sg.GroundClutterRadius": "20000",
  MasterAudioVolume: "0.000000",
};

interface Scene {
  name: string;
  what: string;
  /** Never tuned on; only used to check a win holds elsewhere. */
  aside?: true;
  at: [x: number, y: number, z: number];
  /** `fall`: dropped from `z` onto the ground; `fly`: stays there. */
  land: "fall" | "fly";
  look: [yaw: number, pitch: number];
  hour?: string;
  /** Console lines once there. */
  setup?: string[];
  /** Right before each measurement or recording. */
  before?: string[];
  /** Forward input held while it is measured. */
  moving?: true;
  /** Rig verbs undone afterwards. */
  inventory?: true;
  settle?: number;
}

const bp = (p: string) => `"Blueprint'${p}.${p.split("/").pop()}'"`;
const FLOOR = bp("/Game/PrimalEarth/Structures/Metal/Floor_Metal"), WALL = bp("/Game/PrimalEarth/Structures/Metal/Wall_Metal");
const REX = bp("/Game/PrimalEarth/Dinos/Rex/Rex_Character_BP"), DODO = bp("/Game/PrimalEarth/Dinos/Dodo/Dodo_Character_BP");
const GRENADE = bp("/Game/PrimalEarth/CoreBlueprints/Weapons/ProjGrenade");
/** The spawn command puts everything at one height off the player's own line of sight, so each storey is its own command and the player must be looking level. */
const storeys = (n: number, each: number) => Array.from({ length: n }, (_, i) => [FLOOR, WALL].map((piece) => `cheat SpawnActorSpread ${piece} 4500 0 ${i * 300} ${each} 2250`)).flat();
const lat = (v: number) => (v - 50) * 8000, lon = lat;

/** Order matters: the scenes that spawn things come last, so nothing they leave behind is in another scene. */
export const SCENES: Scene[] = [
  { name: "home", what: "the player's own base and beach (the settings screenshot's spot)", at: [65500, 249200, -13500], land: "fall", look: [50, -8], settle: 45 },
  { name: "home-inventory", what: "the same spot with the inventory open", at: [65500, 249200, -13500], land: "fall", look: [50, -8], inventory: true },
  { name: "home-night", what: "the same base at night with its torches", at: [65500, 249200, -13500], land: "fall", look: [50, -8], hour: "23:30" },
  { name: "underwater", what: "under the sea off the beach", at: [60000, 285000, -17500], land: "fly", look: [90, -10] },
  { name: "jungle", what: "dense jungle", at: [lon(42), lat(66), 12000], land: "fall", look: [20, 0], settle: 40 },
  { name: "fast-flight", what: "flying over the jungle", at: [lon(45), lat(60), 6000], land: "fly", look: [-90, -15], moving: true },
  { name: "mountain", what: "facing a rock wall with the whole jungle behind it", at: [-40000, 62000, 1250], land: "fly", look: [-90, -15], settle: 30 },
  { name: "creatures", what: "the most crowded wild spot in the save (about 100 creatures)", at: [-78000, 100000, 12000], land: "fall", look: [60, -5], settle: 40 },
  { name: "redwood", what: "redwood forest", aside: true, at: [lon(47), lat(50), 14000], land: "fall", look: [140, 5], settle: 40 },
  { name: "swamp", what: "swamp", aside: true, at: [lon(33), lat(63), 12000], land: "fall", look: [200, 0], settle: 40 },
  { name: "snow", what: "snow biome at sunset", aside: true, at: [lon(35), lat(22), 14000], land: "fall", look: [30, -3], hour: "20:00", settle: 40 },
  { name: "big-base", what: "six storeys of 3,000 metal floors and walls, filling the view", at: [-113927, 234913, -14342], land: "fall", look: [0, 0], settle: 40, setup: storeys(6, 250) },
  { name: "big-base-back", what: "the same base from above and behind", aside: true, at: [-102000, 234913, -12000], land: "fly", look: [180, -12] },
  { name: "tames", what: "about 200 tamed creatures on the beach", at: [-113927, 226000, -13800], land: "fall", look: [0, -10], setup: ["cheat DestroyStructures", `cheat SpawnActorSpreadTamed ${DODO} 2500 0 0 150 4000`, `cheat SpawnActorSpreadTamed ${REX} 2500 0 0 50 5500`] },
  { name: "combat", what: "explosions among those creatures", at: [-113927, 226000, -13800], land: "fall", look: [0, -10], before: Array(4).fill(`cheat SpawnActorSpread ${GRENADE} 1500 0 200 10 1500`) },
];

/** One place the player stood, seen in four directions by day, and in one by night. */
export const lookAround = (at: Scene["at"]): Scene[] => [0, 90, 180, 270, 0].map((yaw, i) => ({
  name: i < 4 ? `spot-${yaw}` : "spot-night",
  what: "a place the player stood",
  at,
  land: "fall",
  look: [yaw, -5],
  settle: i ? 12 : 45,
  ...(i < 4 ? {} : { hour: "23:30" }),
}));

/**
 * One engine setting changed and put back in the running rig, so a guess about cost is settled in seconds.
 * `same`: the picture should not change, so this could ship if it is faster. `cost`: something is turned off only to see
 * what it costs; never a change to make.
 */
interface Switch {
  name: string;
  kind: "same" | "cost";
  cvar: string;
  on: number;
  /** The pinned profile's value (BaseScalability @3, or the engine's own default). */
  off: number;
}
/** Not an engine setting: the processor mask of the rig's own ARK. */
const AFFINITY = "affinity";
const flip = (kind: Switch["kind"], name: string, cvar: string, on: number, off: number): Switch => ({ name, kind, cvar, on, off });
export const SWITCHES: Switch[] = [
  flip("same", "hidden-object test on the graphics card", "r.HZBOcclusion", 1, 0),
  flip("same", "early depth for smaller objects", "r.MinScreenRadiusForDepthPrepass", 0.01, 0.03),
  flip("same", "early depth for large objects only", "r.MinScreenRadiusForDepthPrepass", 0.1, 0.03),
  flip("same", "early depth for plants further out", "r.MinRadiusInstancedMeshPrepass", 12000, 4000),
  flip("same", "early depth for near plants only", "r.MinRadiusInstancedMeshPrepass", 1000, 4000),
  // Where Windows may run the game's threads, on a processor made of separate halves with their own cache (Ryzen 3900X).
  flip("same", "all threads on one half of the processor", AFFINITY, 0xfff, 0xffffff),
  flip("same", "one thread per core", AFFINITY, 0x555555, 0xffffff),
  // A quarter of the pixels, the same geometry: what is left is geometry and fixed cost.
  flip("cost", "three quarters of the pixels", "r.ScreenPercentage", 50, 100),
  flip("cost", "all dynamic shadows", "r.ShadowQuality", 0, 5),
  flip("cost", "sun shadow cascades 2 to 5", "r.Shadow.CSM.MaxCascades", 1, 5),
  flip("cost", "distance-field shadows", "r.DistanceFieldShadowing", 0, 1),
  flip("cost", "screen-space reflections", "r.SSR.Quality", 0, 3),
  flip("cost", "ambient occlusion", "r.AmbientOcclusionLevels", 0, 1),
  flip("cost", "motion blur", "r.MotionBlurQuality", 0, 4),
  flip("cost", "bloom", "r.BloomQuality", 0, 5),
  flip("cost", "lens flares", "r.LensFlareQuality", 0, 2),
  flip("cost", "light shafts", "r.LightShaftQuality", 0, 1),
  flip("cost", "temporal anti-aliasing", "r.PostProcessAAQuality", 0, 4),
  flip("cost", "skin light scattering", "r.SSS.Scale", 0, 1),
  flip("cost", "16x texture filtering", "r.MaxAnisotropy", 1, 16),
  flip("cost", "view distance beyond 1x", "r.ViewDistanceScale", 1, 2.48),
];
/** Where the switches are tried; none is a set-aside scene. */
export const SWITCH_SCENES = ["home", "jungle", "creatures"];

export interface Timing {
  fps: number;
  gt: number;
  rt: number;
  gpu: number;
  /** The slowest 1% of frames take at least this many ms. */
  p99: number;
}
/** The numbers in one of the client's `LIVE_FRAMES` log lines. */
export function parseFrames(line: string | null | undefined): Timing | null {
  const n = (k: string) => Number(new RegExp(`\\b${k}=([\\d.]+)`).exec(line ?? "")?.[1] ?? NaN);
  const t = { fps: n("fps"), gt: n("gt"), rt: n("rt"), gpu: n("gpu"), p99: n("p99") };
  return Object.values(t).every(Number.isFinite) && t.fps > 0 ? t : null;
}

export interface SwitchRow {
  scene: string;
  name: string;
  kind: Switch["kind"];
  before: Timing;
  on: Timing;
  after: Timing;
}
/** What a switch saved per frame (positive = faster) against the runs on both sides of it, and how far those two disagree. */
export function saved(r: SwitchRow): { frame: number; gpu: number; noise: number } {
  const ms = (t: Timing) => 1000 / t.fps;
  return { frame: (ms(r.before) + ms(r.after)) / 2 - ms(r.on), gpu: (r.before.gpu + r.after.gpu) / 2 - r.on.gpu, noise: Math.abs(ms(r.before) - ms(r.after)) };
}

const wait = (s: number) => Bun.sleep(s * 1000);

/** Ends a run whose picture isn't the profile's size: with the monitor asleep the game once drew at 1024x768 for hours. */
export function checkSize(png: Uint8Array): void {
  const at = (i: number) => new DataView(png.buffer, png.byteOffset).getUint32(i);
  const got = `${at(16)}x${at(20)}`;
  const want = `${PROFILE.ResolutionSizeX}x${PROFILE.ResolutionSizeY}`;
  if (got !== want) throw new Error(`the game draws at ${got}, not the profile's ${want}: these numbers would not count`);
}

/**
 * Windows' own counters over a few seconds: how busy one program kept the graphics card (percent), and how many processor
 * threads the whole PC had busy. The card's share divided by the FPS is its real work per frame; the client's `gpu=`
 * mostly repeats the whole frame time, waiting included.
 */
async function counters(pid: number, secs: number): Promise<{ card: number; busy: number }> {
  const ps = `$c = (Get-Counter '\\GPU Engine(pid_${pid}_*engtype_3D)\\Utilization Percentage','\\Processor(_Total)\\% Processor Time' -SampleInterval ${secs} -MaxSamples 1).CounterSamples; $g = 0; $p = 0; foreach ($s in $c) { if ($s.InstanceName -eq '_total') { $p = $s.CookedValue } else { $g += $s.CookedValue } }; [string]::Format([cultureinfo]::InvariantCulture, '{0} {1}', $g, $p)`;
  const p = Bun.spawn(["powershell.exe", "-NoProfile", "-NonInteractive", "-Command", ps], { stdout: "pipe", stderr: "pipe", windowsHide: true });
  const [card, busy] = (await new Response(p.stdout).text()).trim().split(" ").map(Number);
  if (!Number.isFinite(card) || !Number.isFinite(busy)) throw new Error(`no counters for pid ${pid}: ${(await new Response(p.stderr).text()).trim().slice(0, 200)}`);
  return { card: card!, busy: (busy! / 100) * cpus().length };
}

/** Every program's share of the graphics card's 3D engine, the biggest first, and how fast the card is clocked. */
async function cardUsers(secs: number): Promise<{ users: [string, number][]; clock: string }> {
  const ps = `$n = @{}; Get-Process | % { $n[[string]$_.Id] = $_.ProcessName }; foreach ($s in (Get-Counter '\\GPU Engine(*engtype_3D)\\Utilization Percentage' -SampleInterval ${secs} -MaxSamples 1).CounterSamples) { if ($s.CookedValue -gt 0.2 -and $s.InstanceName -match 'pid_(\\d+)_') { [string]::Format([cultureinfo]::InvariantCulture, '{0} {1}', $s.CookedValue, $n[$matches[1]]) } }`;
  const read = async (cmd: string[]) => (await new Response(Bun.spawn(cmd, { stdout: "pipe", stderr: "ignore", windowsHide: true }).stdout).text()).trim();
  const [rows, clock] = await Promise.all([read(["powershell.exe", "-NoProfile", "-NonInteractive", "-Command", ps]), read(["nvidia-smi", "--query-gpu=clocks.gr,utilization.gpu,power.draw", "--format=csv,noheader,nounits"])]);
  return { users: addUp(rows.split("\n")), clock };
}

/** `12.5 dwm` lines, one per program and engine, added up by program. */
export function addUp(rows: string[]): [string, number][] {
  const sum = new Map<string, number>();
  for (const [share, name] of rows.map((r) => r.trim().split(" "))) if (name && Number.isFinite(Number(share))) sum.set(name, (sum.get(name) ?? 0) + Number(share));
  return [...sum].sort((a, b) => b[1] - a[1]);
}

/** The player's current payload, loader and app next to the rig's own; only ever read from the player's side. */
function stagePlayersClient(lease: RigLease): void {
  const from = join(jonTiny(), "ShooterGame", "Binaries", "Win64");
  const to = lease.paths.win64;
  for (const f of ["d3d11.dll", "ark_symbols.bin"]) {
    copyFileSync(join(from, f), join(to, f));
    updateReceiptFile(to, f, readFileSync(join(to, f)));
  }
  const state = JSON.parse(readFileSync(join(from, "ark-payload", "state.json"), "utf8")) as { active_version: number };
  for (const f of readdirSync(join(from, "ark-payload"))) {
    if (f.startsWith(`payload-v${state.active_version}.`) || f.startsWith("ark_symbols-")) copyFileSync(join(from, "ark-payload", f), join(to, "ark-payload", f));
  }
  writeFileSync(join(to, "ark-payload", "state.json"), JSON.stringify({ highest_version: state.active_version, active_version: state.active_version, prev_version: 0, pending_probe: 0, failed_versions: [], probe_crash: 0, probe_strikes: 0 }));
}

/** The rig's own settings and world, swapped for the pinned ones; `own` keeps the client build already in the rig instead of the player's. */
function stage(lease: RigLease, own = false): () => void {
  if (!own) stagePlayersClient(lease);
  // Left by the last on/off run, and stronger than this run's own switches.
  rmSync(join(lease.paths.win64, "ark_opt_override.env"), { force: true });
  // The rig's own settings and world are put back afterwards.
  const saved = join(lease.paths.dir, "ShooterGame", "Saved");
  const ini = join(saved, "Config", "WindowsNoEditor", "GameUserSettings.ini");
  const arks = join(saved, "SavedArksLocal");
  const [iniKeep, arksKeep] = [`${ini}.before-perf-loop`, `${arks}.before-perf-loop`];
  const restore = () => {
    if (existsSync(iniKeep)) {
      rmSync(ini, { force: true });
      renameSync(iniKeep, ini);
    }
    if (existsSync(arksKeep)) {
      rmSync(arks, { recursive: true, force: true });
      renameSync(arksKeep, arks);
    }
  };
  restore(); // a run that died left these behind
  copyFileSync(ini, iniKeep);
  writeFileSync(ini, setIni(readFileSync(ini, "utf8"), PROFILE));
  renameSync(arks, arksKeep);
  mkdirSync(arks, { recursive: true });
  copyFileSync(world, join(arks, "TheIsland.ark"));
  for (const f of readdirSync(arksKeep)) if (/\.(arkprofile|arktribe)$/i.test(f)) copyFileSync(join(arksKeep, f), join(arks, f));
  say(`rig has ${own ? "its own client build" : "the player's client"}, the pinned settings and the cluster's Island`);
  return restore;
}

/** An on/off run with a client that doesn't have the change would compare it with itself. */
function clientKnows(lease: RigLease, name: string): boolean {
  const dir = join(lease.paths.win64, "ark-payload");
  const { active_version } = JSON.parse(readFileSync(join(dir, "state.json"), "utf8")) as { active_version: number };
  return readdirSync(dir).some((f) => f.startsWith(`payload-v${active_version}.`) && readFileSync(join(dir, f)).includes(name));
}

type Kind = "clean" | "frames" | "stock" | "ab";
/** What OpenARK itself costs or saves shows on a few scenes; the rest of the time goes to the other two launches. */
const STOCK_SCENES = ["home", "jungle", "creatures", "redwood"];

/** The machine is the player's again: no retry, no second launch. */
class StoodDown extends Error {}

/** What a build does to the processor: calculates, walks memory, never waits. Each ends by itself if this script dies. */
const BUSY = "const end = Date.now() + 900000, m = new Uint32Array(4e6); let i = 1; while (Date.now() < end) for (let n = 0; n < 1e6; n++) { i = (Math.imul(i, 1664525) + 1013904223) >>> 0; m[i % 4e6] += n; }";
const crowd = (n: number) => Array.from({ length: n }, () => Bun.spawn([process.execPath, "-e", BUSY], { stdout: "ignore", stderr: "ignore", windowsHide: true }));

async function session(lease: RigLease, kind: Kind, scenes: Scene[], out: string, env: Record<string, string> = {}, first: string[] = [], launch = ""): Promise<void> {
  const frames = kind === "frames";
  const log = rigLog(lease.slot);
  const started = () => (existsSync(log) ? readFileSync(log, "utf8").split("ark_symbols.bin loaded").length : 0);
  const before = started();
  const pid = up(lease, 60, ["--map", "TheIsland", ...(launch ? ["--switches", launch] : [])], lease.paths.desktop, false, { env: { ARK_1080P_SCREEN: "1", ...env, ...(kind === "stock" ? { ARK_ALL_OPTS: "0" } : {}) } });
  lease.bindPid(pid);
  // Ends the rig's ARK within a second of the player opening theirs or anything else heavy, whatever this script is doing.
  const guard = Bun.spawn([join(BIN, "stand-down.exe"), String(pid)], { stdout: "pipe", stderr: "pipe", windowsHide: true });
  const stoodDown = async () => (guard.exitCode === null ? null : guard.exitCode === 0 ? "the rig's ARK ended by itself" : (await new Response(guard.stdout).text()).trim() || `the watchdog failed: ${(await new Response(guard.stderr).text()).trim()}`);
  const tool = (exe: string, ...args: string[]) => sh([join(BIN, `${exe}.exe`), ...args], { timeoutS: 200 }).trim();
  // The recorder changes the program's name in memory, and our client installs nothing in a program it doesn't know as ARK.
  for (let i = 0; frames && started() === before && i < 600; i++) await wait(0.05);
  if (frames) say(tool("recorder", "attach", String(pid), RECORDER, join(out, "frame")));
  const game = (...args: string[]) => openark(["game", ...args, "--pid", String(pid)], [0], undefined, lease);
  const cmd = (line: string) => game("console", line);
  try {
    game("wait", "world", "--timeout", "340");
  } catch (e) {
    await wait(1);
    const why = await stoodDown();
    throw why ? new StoodDown(why) : e;
  }
  game("spawn", "--timeout", "120");
  for (const c of ["cheat God", "cheat InfiniteStats", "cheat gcm", "t.MaxFPS 0", ...first]) cmd(c);
  writeFileSync(join(out, `settings-${kind}.json`), game("settings", "--json"));
  await wait(3);
  game("screenshot", join(out, "size.png"));
  checkSize(readFileSync(join(out, "size.png")));
  const answers = async () => {
    for (let i = 0; ; i++)
      try {
        return void game("state", "--json");
      } catch (e) {
        if (i >= 20) throw e;
        await wait(1);
      }
  };
  const framesLine = (label: string) => readFileSync(log, "utf8").split("\n").findLast((l) => l.includes(`LIVE_FRAMES`) && l.includes(label));
  const time = async (what: string): Promise<Timing> => {
    // The client records slow stretches by itself for ten seconds, and drops our request meanwhile.
    for (let tries = 0; tries < 3; tries++) {
      const got = await timeOnce(what);
      if (got) return got;
    }
    throw new Error(`no frame times for ${what}`);
  };
  const timeOnce = async (what: string) => {
    const l = `switch-${what}-${Date.now()}`;
    await wait(1.5);
    cmd(`arkprofile frames ${l} 5`);
    const [{ card }] = await Promise.all([counters(pid, 5), wait(5.6)]);
    // A stall in the game holds its log line back too.
    let got = parseFrames(framesLine(l));
    for (let i = 0; !got && i < 16; i++) {
      await wait(0.5);
      got = parseFrames(framesLine(l));
    }
    return got && { ...got, gpu: (card * 10) / got.fps };
  };
  // One of our own changes off, on, off, on… in a stopped world: the same view, so the pictures can be compared too.
  const compare = async (scene: string) => {
    const set = (on: boolean) => writeFileSync(join(lease.paths.win64, "ark_opt_override.env"), `${on ? "ARK_OPT_ENABLE" : "ARK_OPT_DISABLE"}=${env.AB}\n`);
    cmd("cheat slomo 0.0001");
    const sides: Record<"off" | "on", Timing[]> = { off: [], on: [] };
    const others = crowd(Number(env.CROWD ?? 0));
    if (env.CROWD) sh(["powershell.exe", "-NoProfile", "-NonInteractive", "-Command", `Get-Process -Id ${[pid, ...others.map((p) => p.pid)].join(",")} | ForEach-Object { $_.ProcessorAffinity = 0xff }`]);
    try {
      for (let i = 0; i < 4; i++)
        for (const side of ["off", "on"] as const) {
          set(side === "on");
          await wait(2.5);
          sides[side].push(await time(`${scene}-${side}`));
          game("screenshot", join(out, `${scene}-${side}-${i}.png`));
        }
    } finally {
      for (const p of others) p.kill();
      set(false);
      cmd("cheat slomo 1");
    }
    const mid = (side: "off" | "on", k: keyof Timing | "ms") => {
      const v = sides[side].map((t) => (k === "ms" ? 1000 / t.fps : t[k])).sort((a, b) => a - b);
      return Number(((v[1]! + v[2]!) / 2).toFixed(2));
    };
    const table = Object.fromEntries((["off", "on"] as const).map((side) => [side, { ms: mid(side, "ms"), fps: mid(side, "fps"), game: mid(side, "gt"), draw: mid(side, "rt"), card: mid(side, "gpu"), slowest: mid(side, "p99") }]));
    say(`${env.AB} ${scene}: ${JSON.stringify(table)}`);
    return { ...table, runs: sides };
  };
  // Each thread held back by 6 ms in turn, enough to make it the one the frame waits for: the frame time less those 6 ms is
  // the shortest frame that thread allows, waits it can't avoid included. The longest is the limit, the rest is what a fix can win.
  // For the card the other way round: with a quarter of the pixels to draw, what is left of the frame is what the processor needs.
  const limits = async (scene: string) => {
    const HELD = ["none", "main", "draw", "submit", "easy-card", "no-sky"] as const, MORE = 6;
    const file = join(lease.paths.win64, "ark_opt_override.env");
    cmd("cheat slomo 0.0001");
    const runs: Record<string, Timing[]> = Object.fromEntries(HELD.map((h) => [h, []]));
    try {
      for (let i = 0; i < 3; i++)
        for (const held of HELD) {
          writeFileSync(file, held === "none" || held === "easy-card" ? "" : `ARK_SPIN=${held}:${MORE}\n`);
          cmd(`r.ScreenPercentage ${held === "easy-card" ? 50 : 100}`);
          await wait(1);
          runs[held]!.push(await time(`${scene}-${held}`));
        }
    } finally {
      rmSync(file, { force: true });
      cmd("r.ScreenPercentage 100");
      cmd("cheat slomo 1");
    }
    const mid = (h: string, of: (t: Timing) => number) => Number(runs[h]!.map(of).sort((x, y) => x - y)[1]!.toFixed(2));
    const ms = (t: Timing) => 1000 / t.fps;
    const least = Object.fromEntries(HELD.slice(1, 4).map((h) => [h, Number((mid(h, ms) - MORE).toFixed(2))]));
    const row = { frame: mid("none", ms), least, easyCard: mid("easy-card", ms), noSky: mid("no-sky", ms), card: mid("none", (t) => t.gpu), cardThen: mid("easy-card", (t) => t.gpu) };
    say(`limit ${scene}: ${JSON.stringify(row)}`);
    return { ...row, runs };
  };
  const trySwitches = async (scene: string) => {
    const set = (w: Switch, v: number) => (w.cvar === AFFINITY ? sh(["powershell.exe", "-NoProfile", "-NonInteractive", "-Command", `(Get-Process -Id ${pid}).ProcessorAffinity = ${v}`]) : cmd(`${w.cvar} ${v}`));
    let before = await time(`${scene}-base`);
    for (const [i, w] of SWITCHES.entries()) {
      if (w.cvar === AFFINITY && cpus().length !== 24) continue;
      let on: Timing;
      try {
        set(w, w.on);
        on = await time(`${scene}-${i}`);
        if (w.kind === "same") game("screenshot", join(out, `${scene}-switch-${i}.png`));
      } finally {
        set(w, w.off);
      }
      const after = await time(`${scene}-base`);
      appendFileSync(join(out, "switches.jsonl"), `${JSON.stringify({ scene, name: w.name, kind: w.kind, before, on, after } satisfies SwitchRow)}\n`);
      before = after;
    }
  };

  for (const s of scenes) {
    const t = Date.now();
    try {
      cmd("cheat Fly");
      cmd(`cheat SetTimeOfDay ${s.hour ?? "12:00"}`);
      cmd(`cheat SetPlayerPos ${s.at.join(" ")}`);
      game("look", "--yaw", String(s.look[0]), "--pitch", String(s.look[1]));
      await wait(4);
      if (s.land === "fall") cmd("cheat Walk");
      for (const c of s.setup ?? []) {
        // Thousands of spawned things hold the game longer than one command may take.
        try {
          cmd(c);
        } catch (e) {
          say(`${s.name}: ${(e as Error).message.split("\n").at(-1)!.slice(0, 90)}; waiting for the game`);
        }
        await answers();
      }
      await wait(s.settle ?? 20);
      cmd(`cheat SetTimeOfDay ${s.hour ?? "12:00"}`);
      game("look", "--yaw", String(s.look[0]), "--pitch", String(s.look[1]));
      if (s.inventory) game("action", "inventory");
      await wait(3);
      const state = JSON.parse(game("state", "--json"));
      const during = async (secs: number) => {
        for (const c of s.before ?? []) {
          cmd(c);
          await wait(0.6);
        }
        if (s.moving) void Bun.spawn(openarkCmd(lease, ["game", "move", "--forward", "1", "--ms", String(secs * 1000), "--pid", String(pid)]).cmd, { env: { ...process.env, LOCALAPPDATA: lease.paths.appData }, stdout: "ignore", stderr: "ignore", windowsHide: true });
      };
      if (kind === "ab") {
        appendFileSync(join(out, "scenes.jsonl"), `${JSON.stringify({ kind, scene: s.name, id: env.AB, at: new Date(t).toISOString(), state, ...(await (env.AB === "limit" ? limits : compare)(s.name)) })}\n`);
        if (s.inventory) game("close");
        continue;
      }
      const label = `${kind}-${s.name}-${t}`;
      await during(11);
      cmd(`arkprofile frames ${label} 10`);
      const [{ card, busy }] = await Promise.all([counters(pid, 10), wait(11)]);
      const row: Record<string, unknown> = { kind, scene: s.name, aside: !!s.aside, at: new Date(t).toISOString(), state, frames: framesLine(label)?.replace(/^.*LIVE_FRAMES \S+ /, "") ?? null };
      row.card_ms = Number(((card * 10) / (parseFrames(framesLine(label))?.fps ?? Number.NaN)).toFixed(1));
      row.pc_threads_busy = Number(busy.toFixed(1));
      if (frames) {
        const count = () => Number(tool("recorder", "count", String(pid), RECORDER));
        const had = count();
        await during(3);
        if (s.before) await wait(1.5);
        tool("recorder", "trigger", String(pid), RECORDER);
        for (let i = 0; i < 120 && count() === had; i++) await wait(1);
        if (count() === had) throw new Error("the frame was not recorded in 120 s");
        const newest = readdirSync(out).filter((f) => f.endsWith(".rdc")).map((f) => ({ f, t: statSync(join(out, f)).mtimeMs })).sort((a, b) => b.t - a.t)[0]!;
        renameSync(join(out, newest.f), join(out, `${s.name}.rdc`));
        row.mb = Math.round(statSync(join(out, `${s.name}.rdc`)).size / 2 ** 20);
      } else {
        row.gpu = sh(["nvidia-smi", "--query-gpu=utilization.gpu,memory.used,clocks.gr,power.draw", "--format=csv,noheader"]).trim();
        await during(11);
        row.stacks = tool("cpu-record", "stacks", String(pid), "10", join(out, `${s.name}${kind === "stock" ? "-stock" : ""}.stacks`));
        if (kind === "clean" && s.name === "home" && !launch) row.snapshot = tool("cpu-record", "snapshot", String(pid), join(out, `${s.name}.dmp`));
      }
      game("screenshot", join(out, `${s.name}-${kind}.png`));
      if (s.inventory) game("close");
      appendFileSync(join(out, "scenes.jsonl"), `${JSON.stringify(row)}\n`);
      say(`${kind} ${s.name}: ${row.frames ?? "no frame times"}${row.mb ? `, recorded ${row.mb} MB` : ""} (${((Date.now() - t) / 1000).toFixed(0)} s)`);
      // Last: a setting that ends the game must not cost the scene its row.
      if (kind === "clean" && !launch && SWITCH_SCENES.includes(s.name)) await trySwitches(s.name);
    } catch (e) {
      // One bad scene must not cost another game launch; a dead game ends the session.
      say(`${kind} ${s.name} FAILED: ${(e as Error).message.split("\n").slice(0, 3).join(" ")}`);
      appendFileSync(join(out, "scenes.jsonl"), `${JSON.stringify({ kind, scene: s.name, error: (e as Error).message.slice(0, 600) })}\n`);
      // A frozen game: what every thread is stuck in is the only way to learn why, and the next scenes can't run.
      if ((e as Error).message.includes("waiting for the game thread")) {
        say(`frozen; stacks: ${tool("cpu-record", "stacks", String(pid), "3", join(out, "frozen.stacks"))}`);
        break;
      }
      await wait(0.5);
      const why = await stoodDown();
      if (why) throw new StoodDown(why);
    }
    const why = await stoodDown();
    if (why) throw new StoodDown(why);
  }
}

function openarkCmd(lease: RigLease, args: string[]) {
  return { cmd: [slotExe(lease.slot), "--stream-dir", lease.paths.dir, ...args] };
}

/** Refuses to start while the player is using the machine for something heavy. */
function machineIsFree(): void {
  const jon = jonPids();
  if (jon.length) throw new StoodDown(`the player's own ARK is open (pid ${jon.join(", ")}): not starting a second one`);
  const busy = Math.min(...Array.from({ length: 5 }, () => (Bun.sleepSync(600), Number(sh(["nvidia-smi", "--query-gpu=utilization.gpu", "--format=csv,noheader,nounits"]))))); // watch-run: ok (five readings of how busy the card is)
  if (busy > 35) throw new StoodDown(`something else keeps the graphics card ${busy}% busy (another game?): not starting`);
}

/** Scenes of one kind that this session doesn't have yet, from its `scenes.jsonl`. */
export function missing(rows: string, kind: string, scenes: Scene[]): Scene[] {
  const have = new Set(rows.split("\n").filter(Boolean).map((l) => JSON.parse(l) as { kind: string; scene: string; error?: string }).filter((r) => r.kind === kind && !r.error).map((r) => r.scene));
  return scenes.filter((s) => !have.has(s.name));
}

export interface PerfLoopGpuDeps {
  brokerUrl?: string;
  inheritedJobId?: string | null;
  log?: (msg: string) => void;
  jonPids?: () => number[];
  waitForOtherArk?: () => Promise<void>;
  acquireRig?: typeof acquire;
  downRig?: typeof down;
  installRig?: typeof install;
  stageRig?: (lease: RigLease, own?: boolean) => () => void;
  runSession?: typeof session;
  checkMachineFree?: () => void;
  home?: string;
  bin?: string;
  recorder?: string;
  world?: string;
  slotExe?: (slot: "rig-1") => string;
  runCmd?: (cmd: string[], opts?: { timeoutS?: number }) => string;
  now?: () => number;
  retention?: Partial<RetentionOptions>;
}

export const ACTIVE_GUARD_HOURS = 6;
export const DEFAULT_KEEP_CAPTURES = 3;
export const DEFAULT_CAPTURE_AGE_HOURS = 48;
export const DEFAULT_UNPACK_AGE_HOURS = 2;

export interface RetentionOptions {
  keepCaptures: number;
  captureAgeHours: number;
  unpackAgeHours: number;
  activeGuardHours: number;
  dryRun?: boolean;
  currentSession?: string;
  now?: number;
}

export interface PruneCandidate {
  path: string;
  kind: "unpacked" | "capture";
  session: string;
  bytes: number;
  mtimeMs: number;
  reason: string;
}

export interface PruneSessionSummary {
  name: string;
  path: string;
  newestMs: number;
  rdcCount: number;
  keepReasons: string[];
}

export interface PruneResult {
  dryRun: boolean;
  keep: PruneSessionSummary[];
  candidates: PruneCandidate[];
  removed: PruneCandidate[];
  failed: Array<PruneCandidate & { error: string }>;
  reclaimableBytes: number;
  removedBytes: number;
  rules: { keepCaptures: number; captureAgeHours: number; unpackAgeHours: number; activeGuardHours: number };
}

function parseNumberSetting(raw: string, name: string, min: number, integer = false): number {
  const n = Number(raw);
  if (!raw.trim() || !Number.isFinite(n) || (integer && !Number.isInteger(n)) || n < min) {
    throw new Error(`${name} needs a ${integer ? "whole " : ""}number >= ${min} (got ${raw})`);
  }
  return n;
}

/** Parses retention settings from CLI flags and `OPENARK_PERF_*` env vars, enforcing the 6 h active-session floor. */
export function resolveRetentionOptions(argv: string[] = [], env: Record<string, string | undefined> = process.env): RetentionOptions {
  const flag = (name: string) => {
    const eq = argv.find((a) => a.startsWith(`${name}=`));
    if (eq !== undefined) return eq.slice(name.length + 1);
    const i = argv.indexOf(name);
    if (i < 0) return undefined;
    const val = argv[i + 1];
    if (val === undefined) throw new Error(`${name} requires a value`);
    return val;
  };
  const guardRaw = flag("--active-guard-hours");
  const envGuard = env.OPENARK_PERF_ACTIVE_GUARD_HOURS;
  const activeGuardHours = guardRaw !== undefined
    ? parseNumberSetting(guardRaw, "--active-guard-hours", ACTIVE_GUARD_HOURS)
    : envGuard !== undefined
      ? Math.max(ACTIVE_GUARD_HOURS, parseNumberSetting(envGuard, "OPENARK_PERF_ACTIVE_GUARD_HOURS", 0))
      : ACTIVE_GUARD_HOURS;
  const keepRaw = flag("--keep-captures");
  const envKeep = env.OPENARK_PERF_KEEP_CAPTURES;
  const keepCaptures = keepRaw !== undefined
    ? parseNumberSetting(keepRaw, "--keep-captures", 1, true)
    : envKeep !== undefined
      ? parseNumberSetting(envKeep, "OPENARK_PERF_KEEP_CAPTURES", 1, true)
      : DEFAULT_KEEP_CAPTURES;
  const capRaw = flag("--capture-age-hours");
  const envCap = env.OPENARK_PERF_CAPTURE_AGE_HOURS;
  const captureAgeHours = capRaw !== undefined
    ? parseNumberSetting(capRaw, "--capture-age-hours", activeGuardHours)
    : envCap !== undefined
      ? Math.max(activeGuardHours, parseNumberSetting(envCap, "OPENARK_PERF_CAPTURE_AGE_HOURS", 0))
      : Math.max(activeGuardHours, DEFAULT_CAPTURE_AGE_HOURS);
  const unpackRaw = flag("--unpack-age-hours");
  const envUnpack = env.OPENARK_PERF_UNPACK_AGE_HOURS;
  const unpackAgeHours = unpackRaw !== undefined
    ? parseNumberSetting(unpackRaw, "--unpack-age-hours", 0)
    : envUnpack !== undefined
      ? parseNumberSetting(envUnpack, "OPENARK_PERF_UNPACK_AGE_HOURS", 0)
      : DEFAULT_UNPACK_AGE_HOURS;
  return {
    keepCaptures,
    captureAgeHours,
    unpackAgeHours,
    activeGuardHours,
    dryRun: argv.includes("--dry-run"),
  };
}

interface ScannedPerfSession {
  name: string;
  path: string;
  newestMs: number;
  rdcFiles: Array<{ path: string; bytes: number; mtimeMs: number }>;
  unpackedFiles: Array<{ path: string; bytes: number; mtimeMs: number; rdcPath: string }>;
}

function isProtectedSession(sessionName: string, sessionPath: string, currentSession: string | undefined): boolean {
  if (!currentSession) return false;
  if (sessionName === currentSession) return true;
  const target = resolve(currentSession);
  const base = resolve(sessionPath);
  if (target === base) return true;
  const rel = relative(base, target);
  return rel !== "" && !rel.startsWith("..") && !isAbsolute(rel);
}

function scanPerfSessions(sessionsRoot: string): ScannedPerfSession[] {
  if (!existsSync(sessionsRoot)) return [];
  let entries;
  try {
    entries = readdirSync(sessionsRoot, { withFileTypes: true });
  } catch {
    return [];
  }
  const sessions: ScannedPerfSession[] = [];
  for (const entry of entries) {
    if (!entry.isDirectory() || entry.isSymbolicLink()) continue;
    const sessionPath = join(sessionsRoot, entry.name);
    const rdcFiles: ScannedPerfSession["rdcFiles"] = [];
    const unpackedFiles: ScannedPerfSession["unpackedFiles"] = [];
    let newestFile = 0;
    let dirMtime = 0;
    const stack = [sessionPath];
    while (stack.length) {
      const dir = stack.pop()!;
      try {
        const dst = lstatSync(dir);
        if (dst.isSymbolicLink()) continue;
        if (dst.mtimeMs > dirMtime) dirMtime = dst.mtimeMs;
      } catch {
        continue;
      }
      let children;
      try {
        children = readdirSync(dir, { withFileTypes: true });
      } catch {
        continue;
      }
      for (const child of children) {
        const full = join(dir, child.name);
        let st;
        try {
          st = lstatSync(full);
        } catch {
          continue;
        }
        if (st.isSymbolicLink()) continue;
        if (st.isDirectory()) {
          stack.push(full);
          continue;
        }
        if (!st.isFile()) continue;
        if (st.mtimeMs > newestFile) newestFile = st.mtimeMs;
        if (/\.rdc$/i.test(child.name)) {
          rdcFiles.push({ path: full, bytes: st.size, mtimeMs: st.mtimeMs });
        } else if (/\.zip(\.xml)?$/i.test(child.name)) {
          const rdcPath = join(dir, child.name.replace(/\.zip(\.xml)?$/i, ".rdc"));
          if (existsSync(rdcPath)) unpackedFiles.push({ path: full, bytes: st.size, mtimeMs: st.mtimeMs, rdcPath });
        }
      }
    }
    sessions.push({ name: entry.name, path: sessionPath, newestMs: newestFile > 0 ? newestFile : dirMtime, rdcFiles, unpackedFiles });
  }
  return sessions.sort((a, b) => b.newestMs - a.newestMs || b.name.localeCompare(a.name));
}

/**
 * Safely prunes stale unpacked `.zip`/`.zip.xml` intermediates (with sibling `.rdc`) and old raw `.rdc` captures from
 * inactive perf-loop sessions. Never touches the current session, anything touched within the 6 h active guard, the
 * newest `keepCaptures` capture-bearing sessions' `.rdc` files, logs, summaries, screenshots, or orphan archives.
 */
export function pruneSessions(sessionsRoot = join(HOME, "sessions"), opts: Partial<RetentionOptions> = {}): PruneResult {
  const now = opts.now ?? Date.now();
  const activeGuardHours = Math.max(ACTIVE_GUARD_HOURS, opts.activeGuardHours ?? ACTIVE_GUARD_HOURS);
  const keepCaptures = Math.max(1, Math.floor(opts.keepCaptures ?? DEFAULT_KEEP_CAPTURES));
  const captureAgeHours = Math.max(activeGuardHours, opts.captureAgeHours ?? DEFAULT_CAPTURE_AGE_HOURS);
  const unpackAgeHours = Math.max(0, opts.unpackAgeHours ?? DEFAULT_UNPACK_AGE_HOURS);
  const dryRun = Boolean(opts.dryRun);
  const guardCutoff = now - activeGuardHours * 3_600_000;
  const captureCutoff = now - captureAgeHours * 3_600_000;
  const unpackCutoff = now - unpackAgeHours * 3_600_000;

  const sessions = scanPerfSessions(sessionsRoot);
  const keep: PruneSessionSummary[] = [];
  const candidates: PruneCandidate[] = [];
  let captureRank = 0;

  for (const s of sessions) {
    const isCapture = s.rdcFiles.length > 0;
    const rank = isCapture ? captureRank++ : -1;
    const hardKeep: string[] = [];
    if (isProtectedSession(s.name, s.path, opts.currentSession)) hardKeep.push("current session");
    if (s.newestMs > guardCutoff) hardKeep.push(`active <${activeGuardHours} h guard`);

    if (hardKeep.length) {
      keep.push({ name: s.name, path: s.path, newestMs: s.newestMs, rdcCount: s.rdcFiles.length, keepReasons: hardKeep });
      continue;
    }

    for (const u of s.unpackedFiles) {
      if (u.mtimeMs > unpackCutoff) continue;
      candidates.push({
        path: u.path,
        kind: "unpacked",
        session: s.name,
        bytes: u.bytes,
        mtimeMs: u.mtimeMs,
        reason: `stale unpacked intermediate (>${unpackAgeHours} h, inactive >=${activeGuardHours} h, sibling .rdc present)`,
      });
    }

    if (!isCapture) continue;
    const captureKeep: string[] = [];
    if (s.newestMs > captureCutoff) captureKeep.push(`within ${captureAgeHours} h`);
    if (rank < keepCaptures) captureKeep.push(`newest ${keepCaptures} capture session(s)`);

    if (captureKeep.length) {
      keep.push({ name: s.name, path: s.path, newestMs: s.newestMs, rdcCount: s.rdcFiles.length, keepReasons: captureKeep });
    } else {
      for (const f of s.rdcFiles) {
        candidates.push({
          path: f.path,
          kind: "capture",
          session: s.name,
          bytes: f.bytes,
          mtimeMs: f.mtimeMs,
          reason: `inactive >${captureAgeHours} h and outside newest ${keepCaptures} capture session(s)`,
        });
      }
    }
  }

  // Delete unpacked intermediates before their sibling .rdc files so each sibling check holds at delete time.
  candidates.sort((a, b) => (a.kind === b.kind ? b.bytes - a.bytes : a.kind === "unpacked" ? -1 : 1));
  const reclaimableBytes = candidates.reduce((sum, c) => sum + c.bytes, 0);
  const removed: PruneCandidate[] = [];
  const failed: Array<PruneCandidate & { error: string }> = [];
  let removedBytes = 0;

  if (!dryRun) {
    for (const c of candidates) {
      try {
        const st = lstatSync(c.path);
        if (st.isSymbolicLink() || !st.isFile()) continue;
        if (st.mtimeMs > guardCutoff) {
          failed.push({ ...c, error: "modified within active guard since scan" });
          continue;
        }
        if (c.kind === "unpacked") {
          if (st.mtimeMs > unpackCutoff) {
            failed.push({ ...c, error: "modified since scan" });
            continue;
          }
          const rdcPath = c.path.replace(/\.zip(\.xml)?$/i, ".rdc");
          if (!existsSync(rdcPath)) {
            failed.push({ ...c, error: "sibling .rdc disappeared" });
            continue;
          }
        }
        rmSync(c.path, { force: true });
        removed.push(c);
        removedBytes += st.size;
      } catch (e) {
        failed.push({ ...c, error: (e as Error).message });
      }
    }
  }

  return {
    dryRun,
    keep,
    candidates,
    removed,
    failed,
    reclaimableBytes,
    removedBytes,
    rules: { keepCaptures, captureAgeHours, unpackAgeHours, activeGuardHours },
  };
}

function fmtSize(bytes: number): string {
  if (bytes >= 2 ** 30) return `${(bytes / 2 ** 30).toFixed(2)} GB`;
  if (bytes >= 2 ** 20) return `${(bytes / 2 ** 20).toFixed(1)} MB`;
  return `${bytes} B`;
}

export function formatPruneSummary(res: PruneResult): string {
  const unpacked = (res.dryRun ? res.candidates : res.removed).filter((c) => c.kind === "unpacked").length;
  const captures = (res.dryRun ? res.candidates : res.removed).filter((c) => c.kind === "capture").length;
  const verb = res.dryRun ? "would prune" : "pruned";
  const bytes = res.dryRun ? res.reclaimableBytes : res.removedBytes;
  const r = res.rules;
  const extra = res.failed.length ? `, ${res.failed.length} skipped` : "";
  return `prune${res.dryRun ? " (dry run)" : ""}: ${verb} ${unpacked} unpacked + ${captures} .rdc (${fmtSize(bytes)})${extra}; kept ${res.keep.length} session(s) [guard ${r.activeGuardHours} h, keep newest ${r.keepCaptures}, .rdc >${r.captureAgeHours} h, unpacked >${r.unpackAgeHours} h]`;
}

function maybeAutoPrune(sessionsRoot: string, currentSession: string, deps: PerfLoopGpuDeps, argv: string[], log: (msg: string) => void): void {
  if (argv.includes("--no-prune") || process.env.OPENARK_PERF_NO_PRUNE === "1") return;
  try {
    const base = resolveRetentionOptions([], process.env);
    const result = pruneSessions(sessionsRoot, {
      ...base,
      ...deps.retention,
      currentSession,
      now: deps.now?.() ?? Date.now(),
    });
    if (result.removed.length || result.failed.length) log(formatPruneSummary(result));
  } catch (e) {
    log(`prune skipped: ${(e as Error).message}`);
  }
}

function prune(argv: string[]): void {
  const opts = resolveRetentionOptions(argv, process.env);
  const sessionsRoot = join(HOME, "sessions");
  const res = pruneSessions(sessionsRoot, opts);
  console.log(formatPruneSummary(res));
  for (const c of res.candidates) console.log(`  ${res.dryRun ? "would remove" : "remove"} [${c.kind}] ${fmtSize(c.bytes).padStart(9)}  ${relative(sessionsRoot, c.path)}  (${c.reason})`);
  for (const f of res.failed) console.log(`  skipped [${f.kind}] ${f.session}: ${f.error}`);
}

async function waitForOtherArk(): Promise<void> {
  // Any other ARK, the player's or another agent's, goes first.
  await Bun.spawn(["powershell.exe", "-NoProfile", "-NonInteractive", "-Command", "Wait-Process -Name ShooterGame -ErrorAction SilentlyContinue"], { windowsHide: true, stdout: "ignore", stderr: "ignore" }).exited;
}

/** Records what the session is still missing. When the player takes the machine back it waits for them and carries on. */
export async function record(argv: string[], deps: PerfLoopGpuDeps = {}): Promise<void> {
  const opt = (f: string) => (argv.includes(f) ? argv[argv.indexOf(f) + 1] : undefined);
  const only = opt("--only"), names = opt("--scenes")?.split(",");
  const worldFile = opt("--world") ?? deps.world ?? world;
  if (!deps.stageRig) world = worldFile;
  const home = deps.home ?? HOME;
  const bin = deps.bin ?? BIN;
  const recorder = deps.recorder ?? RECORDER;
  const slotExeFn = deps.slotExe ?? slotExe;
  const jonPidsFn = deps.jonPids ?? jonPids;
  const waitOther = deps.waitForOtherArk ?? waitForOtherArk;
  const acquireRig = deps.acquireRig ?? acquire;
  const downRig = deps.downRig ?? down;
  const installRig = deps.installRig ?? install;
  const stageRig = deps.stageRig ?? stage;
  const runSession = deps.runSession ?? session;
  const checkMachineFree = deps.checkMachineFree ?? machineIsFree;
  const log = deps.log ?? say;
  const spot = opt("--spot")?.split(",").map(Number) as Scene["at"] | undefined;
  const chosen = spot ? lookAround(spot) : SCENES;
  for (const f of [recorder, worldFile, join(bin, "recorder.exe"), join(bin, "cpu-record.exe"), join(bin, "stand-down.exe"), slotExeFn("rig-1")]) if (!existsSync(f)) throw new Error(`missing ${f}`);
  const out = join(home, "sessions", opt("--into") ?? new Date().toISOString().slice(0, 16).replace(/[:T]/g, "-"));
  mkdirSync(out, { recursive: true });
  const rows = join(out, "scenes.jsonl");
  const left = (kind: Kind) => missing(existsSync(rows) ? readFileSync(rows, "utf8") : "", kind, chosen.filter((s) => (!names || names.includes(s.name)) && (kind !== "stock" || spot || STOCK_SCENES.includes(s.name))));
  // Switches for the client, such as ARK_OPT_ENABLE=<id>: record into another session with one on to compare the two.
  const env = Object.fromEntries((opt("--env")?.split(/,(?=[A-Z_]+=)/) ?? []).map((kv) => [kv.slice(0, kv.indexOf("=")), kv.slice(kv.indexOf("=") + 1)]));
  let stops = 0, build = argv.includes("--build");
  const ab = opt("--ab");
  if (ab) env.AB = ab;
  if (ab === "limit") env.ARK_SPIN = "1";
  const others = opt("--crowd");
  if (others) env.CROWD = others;
  for (const kind of ab ? (["ab"] as const) : (["frames", "clean", "stock"] as const)) {
    if (only && only !== kind) continue;
    for (let fresh = true; left(kind).length && fresh; ) {
      while (jonPidsFn().length) await waitOther();
      try {
        await withGpuBrokerLease(
          {
            label: "openark-perf-loop-record",
            pid: process.pid,
            summary: `perf-loop record ${kind}${ab ? ` --ab ${ab}` : ""}`,
            wait: true,
            url: deps.brokerUrl,
            inheritedJobId: deps.inheritedJobId,
            log,
          },
          async (brokerLease) => {
            if (brokerLease.state === "absent") await waitOther();
            // Global lock order matches rig.ts: gpu-broker -> rig-1 lease.json.
            const lease = acquireRig("perf-loop", 7200, { slot: "rig-1", only: true });
            let restore = () => {};
            try {
              checkMachineFree();
              downRig(lease);
              if (build) installRig(lease);
              build = false;
              restore = stageRig(lease, argv.includes("--own-client") || argv.includes("--build"));
              if (ab && !clientKnows(lease, ab === "limit" ? "ARK_SPIN" : ab)) throw new Error(`the client in the rig has no ${ab}: add --build, or --own-client to use the rig's last build`);
              await runSession(lease, kind, left(kind), out, env, opt("--console")?.split(";"), opt("--launch"));
              fresh = false; // a scene that failed in a whole launch is reported, not tried again
            } finally {
              downRig(lease);
              restore();
              lease.release();
            }
          },
        );
      } catch (e) {
        if (!(e instanceof StoodDown) || ++stops > 12) throw e;
        log(`${kind}: ${e.message}; ${left(kind).length} scenes to go when the machine is free again`);
        await wait(60);
      }
    }
  }
  maybeAutoPrune(join(home, "sessions"), out, deps, argv, log);
  log(`done: ${out}`);
}

const START_KINDS: Record<string, Record<string, string>> = { ours: {}, off: { ARK_ALL_OPTS: "0" }, menu: { ARK_ALL_OPTS: "0" }, moviefix: { ARK_ALL_OPTS: "0", ARK_OPT_ENABLE: "loadfix.missing_movie" }, bare: {} };

/** ARK as it ships, without our loader or launcher (which refuses to start it that way), on the rig's hidden desktop. */
function startBare(lease: RigLease): HiddenProcess {
  const p = spawnHidden([join(lease.paths.win64, "ShooterGame.exe"), "TheIsland?listen", "-unattended", "-NoBattlEye", "-nosplash"], { cwd: lease.paths.win64, desktopName: lease.paths.desktop });
  if (p.mode === "hidden-desktop") return p;
  process.kill(p.pid);
  throw new Error("no hidden desktop: not running where the player could see it");
}

export interface Start {
  kind: string;
  at: string;
  secs: number;
  /** The dump, or how it ended, when it did not live through its time. */
  crash?: string;
}

/** Starts and crashes per kind. */
export function countStarts(rows: Start[]): Record<string, { starts: number; crashes: number }> {
  const by: Record<string, { starts: number; crashes: number }> = {};
  for (const r of rows) {
    const k = (by[r.kind] ??= { starts: 0, crashes: 0 });
    k.starts++;
    if (r.crash) k.crashes++;
  }
  return by;
}

/** The kinds take turns, so whatever else the PC does falls on all of them. Stands down for the player like `record`. */
export async function starts(argv: string[], deps: PerfLoopGpuDeps = {}): Promise<void> {
  const opt = (f: string) => (argv.includes(f) ? argv[argv.indexOf(f) + 1] : undefined);
  const each = Number(argv[0]), secs = Number(opt("--secs") ?? 25), kinds = (opt("--kinds") ?? "off,moviefix").split(",");
  if (!(each > 0) || !(secs > 0) || kinds.some((k) => !START_KINDS[k])) throw new Error(`starts <n> [--secs N] [--kinds ${Object.keys(START_KINDS).join(",")}]`);
  const home = deps.home ?? HOME;
  const bin = deps.bin ?? BIN;
  const jonPidsFn = deps.jonPids ?? jonPids;
  const waitOther = deps.waitForOtherArk ?? waitForOtherArk;
  const acquireRig = deps.acquireRig ?? acquire;
  const downRig = deps.downRig ?? down;
  const installRig = deps.installRig ?? install;
  const stageRig = deps.stageRig ?? stage;
  const checkMachineFree = deps.checkMachineFree ?? machineIsFree;
  const log = deps.log ?? say;
  const out = join(home, "sessions", opt("--into") ?? `starts-${new Date().toISOString().slice(0, 16).replace(/[:T]/g, "-")}`);
  mkdirSync(out, { recursive: true });
  const file = join(out, "starts.jsonl");
  const rows = () => (existsSync(file) ? readFileSync(file, "utf8").split("\n").filter(Boolean).map((l) => JSON.parse(l) as Start) : []);
  const left = () => kinds.map((k) => ({ k, n: rows().filter((r) => r.kind === k).length })).filter((x) => x.n < each).sort((a, b) => a.n - b.n)[0]?.k;
  let build = argv.includes("--build"), broken = 0;
  while (left()) {
    while (jonPidsFn().length) await waitOther();
    try {
      await withGpuBrokerLease(
        {
          label: "openark-perf-loop-starts",
          pid: process.pid,
          summary: "perf-loop starts",
          wait: true,
          url: deps.brokerUrl,
          inheritedJobId: deps.inheritedJobId,
          log,
        },
        async (brokerLease) => {
          if (brokerLease.state === "absent") await waitOther();
          // Global lock order matches rig.ts: gpu-broker -> rig-1 lease.json.
          const lease = acquireRig("perf-loop", 7200, { slot: "rig-1", only: true });
          let restore = () => {};
          try {
            checkMachineFree();
            downRig(lease);
            if (build) installRig(lease);
            build = false;
            restore = stageRig(lease, true);
            const left0 = join(lease.paths.win64, "d3d11.dll.aside"); // a run that died in a bare start
            if (existsSync(left0)) renameSync(left0, join(lease.paths.win64, "d3d11.dll"));
            for (let kind = left(); kind && lease.remainingS() > 300; kind = left()) {
              // The last crash's dump can be finished as this start begins.
              const t = Date.now(), old = new Set(slotCrashFiles(lease.slot, 0));
              const [loader, aside] = [join(lease.paths.win64, "d3d11.dll"), join(lease.paths.win64, "d3d11.dll.aside")];
              if (kind === "bare") renameSync(loader, aside);
              const bare = kind === "bare" ? startBare(lease) : null;
              const pid = bare?.pid ?? up(lease, 60, kind === "menu" ? [] : ["--map", "TheIsland"], lease.paths.desktop, false, { env: { ARK_1080P_SCREEN: "1", ...START_KINDS[kind] } });
              lease.bindPid(pid);
              const guard = Bun.spawn([join(bin, "stand-down.exe"), String(pid)], { stdout: "pipe", stderr: "pipe", windowsHide: true });
              const dumps = () => slotCrashFiles(lease.slot, t).filter((f) => !old.has(f) && f.endsWith(".dmp") && statSync(f).size > 0);
              while (Date.now() - t < secs * 1000 && guard.exitCode === null && !dumps().length) await wait(0.25);
              const lived = (Date.now() - t) / 1000;
              const crash = dumps()[0] ?? (guard.exitCode === 0 ? "ended by itself" : undefined);
              if (guard.exitCode !== null && !crash) throw new StoodDown((await new Response(guard.stdout).text()).trim() || "the watchdog stopped");
              if (crash) await wait(2);
              // Nothing to save, and a polite close takes half a minute.
              else process.kill(pid);
              downRig(lease);
              bare?.dispose();
              if (existsSync(aside)) renameSync(aside, loader);
              const row: Start = { kind, at: new Date(t).toISOString(), secs: Number(lived.toFixed(1)), ...(crash ? { crash } : {}) };
              appendFileSync(file, `${JSON.stringify(row)}\n`);
              log(`starts ${JSON.stringify(countStarts(rows()))}${crash ? ` CRASH ${kind} at ${row.secs} s: ${crash}` : ""}`);
            }
          } finally {
            downRig(lease);
            if (existsSync(join(lease.paths.win64, "d3d11.dll.aside"))) renameSync(join(lease.paths.win64, "d3d11.dll.aside"), join(lease.paths.win64, "d3d11.dll"));
            restore();
            lease.release();
          }
        },
      );
    } catch (e) {
      if (e instanceof GpuBrokerError) throw e;
      if (!(e instanceof StoodDown) && ++broken > 3) throw e;
      log(`starts: ${(e as Error).message.split("\n")[0]}; carrying on when the machine is free`);
      await wait(60);
    }
  }
  maybeAutoPrune(join(home, "sessions"), out, deps, argv, log);
  log(`done: ${out}`);
}

export interface PlayEvent {
  kind: string;
  t_ms: number;
  ts: number;
  frames: number;
  frame_ms: number;
  gt_ms: number;
  rt_ms: number;
  gpu_ms: number;
  /** Heartbeats of clients from Dec 22 2026 on: how much of the card ARK and everything else really used, and what else was going on. */
  card_ark_pct?: number | null;
  card_others_pct?: number | null;
  screen_hz?: number;
  pc_busy_pct?: number | null;
  /** `Caller > Callee > Leaf (48%)`: what each thread did during a freeze, by share of its samples. */
  gt_chains?: string[];
  rt_chains?: string[];
}

/** What the freezes were spent on, worst first: the time each call chain held a thread, over all of them. */
export function freezeCauses(freezes: Pick<PlayEvent, "frame_ms" | "gt_chains" | "rt_chains">[]): { what: string; ms: number; freezes: number }[] {
  const by = new Map<string, { what: string; ms: number; freezes: number }>();
  for (const f of freezes)
    for (const [thread, chains] of [["game", f.gt_chains], ["draw", f.rt_chains]] as const)
      for (const c of chains ?? []) {
        const m = /^(.*) \((\d+)%\)$/.exec(c);
        if (!m) continue;
        const what = `${thread}: ${m[1]}`, row = by.get(what) ?? { what, ms: 0, freezes: 0 };
        row.ms += (f.frame_ms * Number(m[2])) / 100;
        row.freezes++;
        by.set(what, row);
      }
  return [...by.values()].sort((a, b) => b.ms - a.ms);
}

/**
 * The whole number of frames most freezes are apart, when at least half of them share one: a freeze on a fixed frame
 * count is some code's own timer (Dec 21: 275 of 289 fell on multiples of 60, a sweep in our own client), never the scene.
 */
export function freezeBeat(frames: number[]): { every: number; share: number } | null {
  const gaps = frames.slice(1).map((f, i) => f - frames[i]!).filter((g) => g > 1);
  if (gaps.length < 8) return null;
  let best = { every: 0, share: 0 };
  // The longest beat wins a tie: every multiple of 60 is also one of 30.
  for (let every = 600; every >= 10; every--) {
    const share = gaps.filter((g) => g % every === 0).length / gaps.length;
    if (share > best.share) best = { every, share };
  }
  return best.share >= 0.5 ? best : null;
}

/** Reads joined play events from a diagnostic JSONL file; returns `[]` when the log does not exist yet. */
export function readPlayEvents(file: string): PlayEvent[] {
  let raw: string;
  try {
    raw = readFileSync(file, "utf8");
  } catch (e) {
    if ((e as NodeJS.ErrnoException)?.code === "ENOENT") return [];
    throw e;
  }
  return raw.split("\n").flatMap((l) => {
    if (!l.includes('"kind":"heartbeat"') && !l.includes('"kind":"hitch"')) return [];
    try {
      const e = JSON.parse(l) as PlayEvent & { mode?: string; loading?: boolean };
      return e.mode === "joined" && !e.loading && e.ts ? [e] : [];
    } catch {
      return [];
    }
  });
}

/** The player's own frame times and freezes while in a world, from their client's log (only read). */
function playEvents(): PlayEvent[] {
  return readPlayEvents(join(jonTiny(), "ShooterGame", "Binaries", "Win64", "ark-render-diag.jsonl"));
}

/** Frames per second between two of the client's heartbeats. */
const fpsBetween = (a: PlayEvent, b: PlayEvent) => ((b.frames - a.frames) * 1000) / (b.t_ms - a.t_ms);

/** How the player's game runs beside everything else on the PC, every 15 s. Reads Windows' counters and the client's log only. */
async function load(argv: string[]): Promise<void> {
  // watch-run: ok (waits for a person to open their game, which announces itself nowhere)
  while (argv.includes("--wait") && !jonPids().length) await wait(20);
  const [pid] = jonPids();
  if (!pid) throw new Error("the player's ARK is not running");
  const minutes = Number(argv.find((a) => !a.startsWith("--")) ?? 5);
  const user32 = dlopen("user32.dll", { GetForegroundWindow: { returns: "ptr" }, GetWindowThreadProcessId: { args: ["ptr", "ptr"], returns: "u32" }, EnumDisplaySettingsW: { args: ["ptr", "i32", "ptr"], returns: "i32" } }).symbols;
  // The main screen's refresh rate: a game held to it looks exactly like one held back by the card.
  const hz = () => {
    const mode = Buffer.alloc(220);
    mode.writeUInt16LE(220, 68);
    return user32.EnumDisplaySettingsW(null, -1, ptr(mode)) ? mode.readUInt32LE(184) : 0;
  };
  const inFront = () => {
    const id = new Uint32Array(1);
    user32.GetWindowThreadProcessId(user32.GetForegroundWindow(), ptr(id));
    return id[0] === pid;
  };
  // A game behind another window runs slower whatever the PC does, so those rows are marked and not compared.
  console.log("time      fps   game ms  draw ms  card ms  PC threads busy  ARK in front  screen Hz  card MHz, % busy, W  others on the card (%)");
  for (let i = 0; i < minutes * 4 && jonPids().includes(pid); i++) {
    const front = inFront(), [{ card, busy }, { users, clock }] = await Promise.all([counters(pid, 13), cardUsers(13)]), still = inFront();
    const others = users.filter(([n]) => n !== "ShooterGame").slice(0, 5).map(([n, v]) => `${n} ${v.toFixed(1)}`).join(", ");
    const beats = playEvents().filter((e) => e.kind === "heartbeat").slice(-3), [a, b] = [beats[0], beats.at(-1)];
    if (!a || !b || b.frames <= a.frames || Date.now() / 1000 - b.ts > 30) { console.log(`not in a world  ${others}`); continue; }
    const fps = fpsBetween(a, b);
    console.log(`${new Date().toTimeString().slice(0, 8)} ${fps.toFixed(1).padStart(5)} ${b.gt_ms.toFixed(1).padStart(8)} ${b.rt_ms.toFixed(1).padStart(8)} ${((card * 10) / fps).toFixed(1).padStart(8)} ${`${busy.toFixed(1)} of ${cpus().length}`.padStart(16)}  ${(front && still ? "yes" : front || still ? "part" : "no").padEnd(12)}  ${String(hz()).padStart(9)}  ${clock}  ${others}`);
  }
}

/** `GFrameCounter` (`FEngineLoop::Tick+0x41c` writes it): the number of the game's current frame. */
const FRAME_COUNTER = "4b70e08";

/** One 10 s look at what every thread of the player's own game does, once they have been playing for a minute.
 * Each run needs its own yes from them; it only reads, and lets go at the first frame that feels it (`pace.rs`). */
async function playerStacks(argv: string[]): Promise<void> {
  const out = argv.find((a) => !a.startsWith("--"));
  if (!out || !argv.includes("--approved")) throw new Error("usage: player-stacks <out.stacks> --approved   (the player's yes to this one run)");
  if (existsSync(out)) throw new Error(`${out} is there already: a yes is for one run`);
  for (let settled = 0; settled < 4; await wait(15)) {
    const beats = playEvents().filter((e) => e.kind === "heartbeat").slice(-3), [a, b] = [beats[0], beats.at(-1)];
    settled = jonPids().length === 1 && a && b && b.frames > a.frames && Date.now() / 1000 - b.ts < 30 ? settled + 1 : 0;
  }
  const [pid] = jonPids();
  if (!pid) throw new Error("the player's ARK closed again");
  say(sh([join(BIN, "cpu-record.exe"), "player", String(pid), out, FRAME_COUNTER], { timeoutS: 60 }).trim());
}

/** Formats five-minute play slots and freeze causes, printing `-` whenever a slot lacks enough samples. */
export function formatPlay(all: PlayEvent[], minutes = 60, resolveNames: (rvas: string[]) => Map<string, string> = () => new Map()): string[] {
  const last = all.at(-1)?.ts ?? 0, events = all.filter((e) => e.ts > last - minutes * 60);
  if (!events.length) return ["no data to show"];
  const fmt = (v: number[], w: number) => {
    const nums = v.filter(Number.isFinite).sort((a, b) => a - b);
    const n = nums[nums.length >> 1];
    return (n !== undefined ? n.toFixed(1) : "-").padStart(w);
  };
  const lines = ["from   fps    game ms  draw ms  card ms  card % ARK  others  screen Hz  PC busy %  freezes over 100 ms (longest)"];
  for (const slot of new Set(events.map((e) => Math.floor(e.ts / 300)))) {
    const here = events.filter((e) => Math.floor(e.ts / 300) === slot);
    const beats = here.filter((e) => e.kind === "heartbeat"), freezes = here.filter((e) => e.kind === "hitch");
    const fps = beats.slice(1).map((b, i) => fpsBetween(beats[i]!, b)).filter((f) => Number.isFinite(f) && f > 0);
    const beat = freezeBeat(freezes.map((f) => f.frames));
    lines.push(`${new Date(slot * 300_000).toTimeString().slice(0, 5)}  ${fmt(fps, 5)} ${fmt(beats.map((b) => b.gt_ms), 8)} ${fmt(beats.map((b) => b.rt_ms), 8)} ${fmt(beats.map((b) => b.gpu_ms), 8)} ${fmt(beats.map((b) => b.card_ark_pct ?? Number.NaN), 11)} ${fmt(beats.map((b) => b.card_others_pct ?? Number.NaN), 7)} ${fmt(beats.map((b) => b.screen_hz ?? Number.NaN), 10)} ${fmt(beats.map((b) => b.pc_busy_pct ?? Number.NaN), 9)}  ${freezes.length}${freezes.length ? ` (${Math.max(...freezes.map((f) => f.frame_ms))} ms)` : ""}${beat ? `  <- ${Math.round(beat.share * 100)}% are a multiple of ${beat.every} frames apart: some code's own timer` : ""}`);
  }
  const causes = freezeCauses(events.filter((e) => e.kind === "hitch")).slice(0, 15);
  const rvas = [...new Set(causes.flatMap((c) => c.what.match(/0x[0-9a-f]+/g) ?? []))];
  const names = rvas.length ? resolveNames(rvas) : new Map<string, string>();
  if (causes.length) lines.push("\ntotal ms  freezes  what the freezes were spent on");
  for (const c of causes) lines.push(`${c.ms.toFixed(0).padStart(8)} ${String(c.freezes).padStart(8)}  ${c.what.replace(/0x[0-9a-f]+/g, (a) => names.get(a) ?? a)}`);
  return lines;
}

/** How the player's own last minutes ran: FPS and freezes per five minutes. */
function play(argv: string[]): void {
  for (const line of formatPlay(playEvents(), Number(argv[0] ?? 60), symNames)) console.log(line);
}

/** What every switch saved, per scene, biggest first. */
function switches(argv: string[]): void {
  const rows = readFileSync(join(HOME, "sessions", argv[0] ?? "", "switches.jsonl"), "utf8").trim().split("\n").map((l) => JSON.parse(l) as SwitchRow);
  for (const scene of new Set(rows.map((r) => r.scene))) {
    console.log(`\n#### ${scene}\n frame ms   gpu ms    noise  (saved per frame; a saving smaller than its noise is not one)`);
    for (const r of rows.filter((x) => x.scene === scene).sort((a, b) => saved(b).frame - saved(a).frame)) {
      const v = saved(r);
      console.log(`${[v.frame, v.gpu, v.noise].map((x) => x.toFixed(2).padStart(9)).join("")}  ${r.kind === "same" ? "same picture?" : "cost of      "}  ${r.name}`);
    }
  }
}

/** The engine's own shaders by the hash of their code (FNV-1a, as `frame-replay` prints it), from the game's shader cache. */
function shaderNames(): string {
  const b = readFileSync(join(jonTiny(), "Engine", "GlobalShaderCache-PCD3D_SM5.bin"));
  const names = new Map<string, Set<string>>();
  for (let at = b.indexOf("DXBC"); at >= 0; at = b.indexOf("DXBC", at + 4)) {
    const code = b.subarray(at, at + b.readUInt32LE(at + 24));
    let h = 0xcbf29ce484222325n;
    for (const x of code) h = ((h ^ BigInt(x)) * 0x100000001b3n) & 0xffffffffffffffffn;
    // The type's name is the last string written before the code.
    const name = b.subarray(Math.max(0, at - 300), at).toString("latin1").match(/[A-Za-z_][A-Za-z0-9_<>,: ]{4,}(?=\0)/g)?.findLast((n) => !/(Parameters|Struct|SampleData2)$/.test(n)) ?? "?";
    const k = h.toString(16).padStart(16, "0");
    names.set(k, (names.get(k) ?? new Set()).add(name));
  }
  const out = join(HOME, "shader-names.tsv");
  writeFileSync(out, [...names].map(([h, n]) => `${h}\t${[...n].join("|")}\n`).join(""));
  console.log(`${names.size} shaders named in ${out}`);
  return out;
}

/** Every recorded frame of a session replayed without the game: passes, shaders, memory and each idea in `tries`. */
export async function gpu(argv: string[], deps: PerfLoopGpuDeps = {}): Promise<void> {
  const home = deps.home ?? HOME;
  const bin = deps.bin ?? BIN;
  const jonPidsFn = deps.jonPids ?? jonPids;
  const runCmd = deps.runCmd ?? sh;
  const log = deps.log ?? say;
  const software = argv.includes("--software");
  const dir = join(home, "sessions", argv[0]!);
  const all = (f: string) => argv.flatMap((a, i) => (a === f ? [argv[i + 1]!] : []));
  const names = all("--scenes")[0]?.split(",");
  if (!software && jonPidsFn().length) throw new Error("the player's own ARK is open: not taking its graphics card (--software replays on the processor)");
  const cmd = join(home, "renderdoc", "RenderDoc_1.47_64", "renderdoccmd.exe");
  const replayAll = () => {
    for (const f of readdirSync(dir).filter((f) => f.endsWith(".rdc"))) {
      const scene = f.slice(0, -4);
      if (names && !names.includes(scene)) continue;
      const xml = join(dir, `${scene}.zip.xml`);
      if (!existsSync(xml)) runCmd([cmd, "convert", "-f", join(dir, f), "-o", xml, "-c", "zip.xml"], { timeoutS: 600 });
      const tries = [...all("--try").flatMap((t) => ["--try", t]), ...all("--swap").flatMap((t) => ["--swap", t])];
      const waste = argv.includes("--waste");
      const report = runCmd([join(bin, "frame-replay.exe"), xml, "--names", join(home, "shader-names.tsv"), ...(waste ? ["--waste", join(dir, `${scene}-waste.tsv`)] : tries.length ? tries : ["--passes", "--shaders", "--memory", "--png", join(dir, `${scene}-replay.png`)]), "--runs", all("--runs")[0] ?? "20", ...(software ? ["--software"] : [])], { timeoutS: 900 });
      console.log(`\n#### ${scene}${SCENES.find((s) => s.name === scene)?.aside ? " (set aside)" : ""}\n${report}`);
      appendFileSync(join(dir, waste ? "waste.txt" : tries.length ? "tries.txt" : "gpu.txt"), `\n#### ${scene}\n${report}`);
      // An unpacked frame is about as big again as the recording it came from.
      if (argv.includes("--drop")) for (const x of [xml, xml.slice(0, -4)]) rmSync(x, { force: true });
    }
  };
  if (software) {
    replayAll();
  } else {
    await withGpuBrokerLease(
      {
        label: "openark-perf-loop-gpu",
        pid: process.pid,
        summary: `perf-loop gpu ${argv[0]}`,
        wait: true,
        url: deps.brokerUrl,
        inheritedJobId: deps.inheritedJobId,
        log,
      },
      replayAll,
    );
  }
  maybeAutoPrune(join(home, "sessions"), dir, deps, argv, log);
}

interface Stack { thread: string; ms: number; frames: string[] }

/** The game function at each `0x` address. */
export function symNames(rvas: string[]): Map<string, string> {
  const names = new Map<string, string>();
  for (let i = 0; i < rvas.length; i += 600)
    for (const [rva, name] of parseSymLines(sh(["bun", "tools/openark.ts", "pdb", "client", "sym", ...rvas.slice(i, i + 600)]))) names.set(rva, name.replace(/\+0x[0-9a-f]+$/, ""));
  return names;
}

/** `cpu-record stacks` output with the game's functions named; other programs' frames stay `<module>`. */
function readStacks(file: string, waits = false): { secs: number; stacks: Stack[] } {
  const lines = readFileSync(file, "utf8").split("\n").filter(Boolean);
  const secs = Number(/^# ([\d.]+) s/.exec(lines[0]!)![1]);
  const mhz = cpus()[0]!.speed;
  const rows = lines.slice(1).map((l) => l.split(" "));
  const rvas = [...new Set(rows.flatMap((r) => r[3]!.match(/ShooterGame\.exe\+[0-9a-f]+/g) ?? []))].map((f) => `0x${f.split("+")[1]}`);
  const names = symNames(rvas);
  const nameOf = (f: string) => {
    const [mod, rva] = f.split("+") as [string, string | undefined];
    return mod === "ShooterGame.exe" ? (names.get(`0x${rva}`) ?? f) : `<${mod}>`;
  };
  // Neighbouring frames of one other program are one step: only the game's own functions matter here.
  const stacks = rows.map(([thread, , cycles, path, us]) => ({ thread: thread!, ms: Number(cycles) / mhz / 1000 * (waits ? -1 : 1) + (waits ? Number(us ?? 0) / 1000 : 0), frames: path!.split(";").map(nameOf).filter((f, i, a) => !(f.startsWith("<") && f === a[i - 1])) }));
  return { secs, stacks };
}

function cpu(argv: string[]): void {
  const opt = (f: string) => (argv.includes(f) ? argv[argv.indexOf(f) + 1] : undefined);
  const { secs, stacks } = readStacks(argv[0]!, argv.includes("--waits"));
  const frames = secs * Number(opt("--fps") ?? 1); // without --fps: milliseconds per second
  const unit = opt("--fps") ? "ms/frame" : "ms/s";
  const min = Number(opt("--min") ?? (opt("--fps") ? 0.1 : 5)), under = opt("--under");
  const by = <K>(items: Iterable<[K, number]>) => {
    const m = new Map<K, number>();
    for (const [k, v] of items) m.set(k, (m.get(k) ?? 0) + v / frames);
    return [...m].sort((a, b) => b[1] - a[1]);
  };
  const threads = by(stacks.map((s) => [s.thread, s.ms]));
  console.log(`${threads.reduce((a, t) => a + t[1], 0).toFixed(2)} ${unit} over ${threads.length} threads`);
  for (const [i, [thread, ms]] of threads.entries()) {
    if (ms < min || (opt("--thread") && Number(opt("--thread")) !== i)) continue;
    const mine = stacks.filter((s) => s.thread === thread && (!under || s.frames.some((f) => f.includes(under))));
    console.log(`\n== thread ${i}: ${ms.toFixed(2)} ${unit}, mostly under ${by(mine.map((s) => [s.frames.find((f) => /::(Run|Tick|Main|DoWork|Exec)/i.test(f)) ?? s.frames.find((f) => !f.startsWith("<")) ?? s.frames[0]!, s.ms]))[0]?.[0]}`);
    console.log("  own time (time in other programs is charged to the game function that called them):");
    const own = (s: Stack) => { const last = s.frames.at(-1)!; return last.startsWith("<") ? `${s.frames.findLast((f) => !f.startsWith("<")) ?? "?"} -> ${last}` : last; };
    for (const [f, v] of by(mine.map((s) => [own(s), s.ms])).filter((x) => x[1] >= min / 2).slice(0, 25)) console.log(`  ${v.toFixed(2).padStart(7)}  ${f}`);
    console.log("  with everything they call:");
    const print = (list: Stack[], depth: number, indent: string) => {
      for (const [f, v] of by(list.filter((s) => s.frames[depth]).map((s) => [s.frames[depth]!, s.ms]))) {
        if (v < min) continue;
        console.log(`  ${v.toFixed(2).padStart(7)}  ${indent}${f}`);
        print(list.filter((s) => s.frames[depth] === f), depth + 1, `${indent} `);
      }
    };
    const root = under ? mine.map((s) => ({ ...s, frames: s.frames.slice(s.frames.findIndex((f) => f.includes(under))) })) : mine;
    print(root, 0, "");
  }
}

if (import.meta.main) {
  const [verb, ...rest] = process.argv.slice(2);
  if (verb === "record") await record(rest);
  else if (verb === "starts" && rest[0]) await starts(rest);
  else if (verb === "shader-names") shaderNames();
  else if (verb === "gpu" && rest[0]) await gpu(rest);
  else if (verb === "cpu" && rest[0]) cpu(rest);
  else if (verb === "play") play(rest);
  else if (verb === "load") await load(rest);
  else if (verb === "player-stacks") await playerStacks(rest);
  else if (verb === "switches" && rest[0]) switches(rest);
  else if (verb === "prune") prune(rest);
  else if (verb === "scenes") for (const s of SCENES) console.log(`${s.name.padEnd(16)} ${s.aside ? "set aside" : "tuned on "}  ${s.what}`);
  else {
    console.error("usage: bun tools/perf-loop.ts record [--only clean|frames|stock | --ab <opt id>|limit [--build | --own-client]] [--scenes a,b] [--crowd <busy programs>] [--into <name>] [--env NAME=value,...] [--console '<command>;<command>'] [--launch '<game switches>'] [--no-prune] | starts <n> [--secs N] [--kinds off,moviefix] [--build] | gpu <session> [--scenes a,b] [--try <changes>]... [--swap <shader hash>=<rewrite.hlsl>]... [--waste] [--drop] [--runs N] [--software] [--no-prune] | prune [--dry-run] [--keep-captures N] [--capture-age-hours H] [--unpack-age-hours H] [--active-guard-hours H] | cpu <file.stacks> [--fps N] [--thread N] [--under <function>] [--min <ms>] | switches <session> | play [minutes] | load [minutes] | player-stacks <out.stacks> --approved | shader-names | scenes");
    process.exit(2);
  }
}
