// One stock recording for the server's score: the real game plays a scene on the real server, on a clone of the pack's world.
// Four commands, because the server and the game are processes of their own with leases that run out:
//
//   bun truth/record.ts stock open <name>        boots the clone and starts recording its port
//   bun truth/record.ts stock join               the hidden rig game joins it
//   bun truth/record.ts stock play [<step>...]   plays these steps (rig.ts drive's), or truth/scenes/<name>.txt with none given
//   bun truth/record.ts stock close              keeps the recording and removes the clone (also after a failure)
//   bun truth/record.ts stock quit               closes the game after the last scene
//   bun truth/record.ts stock keep <world>       leaves the open clone and saves it as another world to start scenes from
//
// A scene starts from the pack's world, or from worlds/<w> when its script says `# world: <w>`. Only a scene called prepare-<w>
// may use `cheat:<command>`, with a password its clone alone has; it is for making a world, never for a recording.
//
// Each one refuses while Jon has a game open.
import { existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { basename, join, resolve } from "node:path";
import { sshPullFile, sshRun } from "../ark-render/tools/lib/ssh.ts";
import { buildServerLibs } from "../ark-render/tools/vps/live.ts";
import { testmapLineScript } from "../ark-render/tools/vps/testmap.ts";
import { drive } from "../tools/accept/drive.ts";
import { goldbergSteamId } from "../tools/accept/identity.ts";
import { slotPaths } from "../tools/accept/lease.ts";
import { rigPid } from "../tools/accept/rig.ts";
import {
  convertRecording, NET_LAYOUT_DONE, NET_LAYOUT_REQ, NET_LAYOUT_TXT, NET_RECORD_BIN, NET_RECORD_DONE, NET_RECORD_REQ, NET_RECORD_STOP,
  placeScript, RECORDING_LINE, refuseWhilePlaying, remote, testmapAccess,
} from "../tools/net.ts";
import { bootScript, bootVerdict } from "../tools/parity/steps.ts";
import { filesUnder, MAKING, sha256, STORE } from "./score.ts";

const ROOT = resolve(import.meta.dir, "..");
const SLOT = "rig-1";
const OWNER = "recorder";
/** One file for each clone that is up. A server takes three minutes to start, so the next one can start while this one plays. */
const OPEN = join(STORE, "raw", "open");
const AT_ONCE = 2;
const SAVED = "/srv/ark/server/ShooterGame/Saved";

type Scene = { name: string; world?: string; testmap: string; dir: string; game: number; asked?: boolean; hashes: Parameters<typeof bootVerdict>[2]; joined?: boolean };

/** Every open scene, first opened first. */
const all = (): Scene[] => (existsSync(OPEN) ? filesUnder(OPEN) : []).map((f) => JSON.parse(readFileSync(join(OPEN, f), "utf8")) as Scene)
  .sort((a, b) => basename(a.dir).slice(-15).localeCompare(basename(b.dir).slice(-15)));
/** The scene the game is in, or the next in line. */
const now = (): Scene => {
  const s = all().find((x) => x.asked) ?? all()[0];
  if (!s) throw new Error("no scene is open: bun truth/record.ts stock open <name>");
  return s;
};
const keep = (s: Scene) => { mkdirSync(OPEN, { recursive: true }); writeFileSync(join(OPEN, `${s.testmap}.json`), JSON.stringify(s, null, 2)); };

async function box(cmd: string): Promise<string> {
  const r = await remote(cmd, false);
  if (r.status) throw new Error(`the server box said no (exit ${r.status}): ${r.out.trim().slice(-300)}`);
  return r.out;
}

function tool(args: string[], must = true): void {
  const r = Bun.spawnSync(["bun", ...args], { cwd: ROOT, stdio: ["ignore", "inherit", "inherit"], windowsHide: true });
  if (must && r.exitCode !== 0) throw new Error(`${args.slice(0, 4).join(" ")} failed (exit ${r.exitCode})`);
}
const rig = (args: string[], must = true) => tool(["tools/accept/rig.ts", args[0]!, "--owner", OWNER, ...args.slice(1)], must);

type Libs = Pick<Awaited<ReturnType<typeof buildServerLibs>>, "arkfix" | "livemods" | "hashes">;

/** Our two server libraries, which every test map loads and `--arkfix-mask 0x0` switches off. Any build of them will do, so the last one is kept. */
async function libs(): Promise<Libs> {
  const file = join(STORE, "raw", "libs.json");
  if (existsSync(file)) {
    const kept = JSON.parse(readFileSync(file, "utf8")) as Libs;
    const there = await box(`sha256sum ${kept.arkfix} ${kept.livemods} 2>/dev/null || true`);
    if (there.includes(kept.hashes.arkfix!) && there.includes(kept.hashes.livemods!)) return kept;
  }
  const { arkfix, livemods, hashes } = await buildServerLibs();
  mkdirSync(join(STORE, "raw"), { recursive: true });
  writeFileSync(file, JSON.stringify({ arkfix, livemods, hashes }, null, 2));
  return { arkfix, livemods, hashes };
}

async function open(name: string): Promise<void> {
  if (!/^[a-z0-9-]+$/.test(name)) throw new Error(`${name}: a scene name in lower case`);
  if (all().length >= AT_ONCE) throw new Error(`${all().map((s) => s.name).join(" and ")} are still open: bun truth/record.ts stock close`);
  const script = join(import.meta.dir, "scenes", `${name}.txt`);
  const from = existsSync(script) ? /^# world: ([a-z0-9-]+)$/m.exec(readFileSync(script, "utf8").replaceAll("\r", ""))?.[1] : undefined;
  const world = from ? join(MAKING, "worlds", from) : join(MAKING, "world");
  const identity = goldbergSteamId(slotPaths(SLOT).dir);
  const player = filesUnder(world).find((f) => f.endsWith(".arkprofile"));
  if (!identity || !player || basename(player, ".arkprofile") !== identity) throw new Error(`${SLOT} is not the survivor of the pack's world`);
  const build = await libs();
  const testmap = `netrec-${crypto.randomUUID().replaceAll("-", "").slice(0, 12)}`;
  const dir = join(STORE, "raw", `${name}-${new Date().toISOString().replace(/[-:]/g, "").slice(0, 15)}`);
  mkdirSync(dir, { recursive: true });
  const saved = `${SAVED}/TestMap_${testmap}`;
  await box(`umask 077; test ! -e /srv/ark/testmaps/${testmap} && mkdir ${saved}`);
  // From here `close` has something to remove.
  const scene: Scene = { name, testmap, dir, game: 0, hashes: build.hashes, ...(from ? { world: from } : {}) };
  keep(scene);
  if (from) writeFileSync(join(dir, "world.txt"), `${from}\n`);
  for (const [from, to] of [["TheIsland.ark", "TheIsland.ark"], [player, player]] as const) {
    const bytes = readFileSync(join(world, from));
    const r = await sshRun(`umask 077; cat > ${saved}/${to} && sha256sum ${saved}/${to}`, { input: bytes, capture: true });
    if (r.status || String(r.stdout).trim().split(/\s/)[0] !== sha256(bytes)) throw new Error("the clone's world did not arrive whole");
  }
  const mods = readFileSync(join(MAKING, "mods.txt"), "utf8").trim();
  // Held until its time runs out: this command ends long before the scene does.
  tool(["tools/openark.ts", "vps", "testmap", "up", testmap, "--owner", OWNER, "--ttl", "5400", "--map", "TheIsland", "--offpc-client",
    "--mods", mods, "--arkfix-mask", "0x0", "--arkfix", build.arkfix, "--livemods", build.livemods]);
  scene.game = testmapAccess(await box(`ark testmap status ${testmap} --json`)).game;
  // The rig plays this checkout's client, which can be older than the one players are asked for.
  await box(placeScript(testmap, "wanted-payload.txt", "1"));
  await box(placeScript(testmap, NET_RECORD_REQ, String(scene.game)));
  keep(scene);
  console.log(`${testmap} is starting; next: bun truth/record.ts stock join`);
}

async function join_(): Promise<void> {
  const s = now();
  rig(["session", SLOT, "--only", "--ttl", "5400"]);
  // The game is staged while the server is still loading.
  if (!rigPid(SLOT)) rig(["install"]);
  await box(testmapLineScript(s.testmap, RECORDING_LINE, 200));
  await box(`ark wait ${s.testmap} ready`);
  const boot = bootVerdict(await box(bootScript([s.testmap])), [{ name: s.testmap, label: "stock", mask: "0x0" }], s.hashes);
  boot.lines.forEach((l) => console.log(l));
  if (boot.errors.length) throw new Error(`not a stock boot: ${boot.errors.join("; ")}`);
  refuseWhilePlaying();
  // A cold game loads 40,000 assets on its first join; when that outlasts this command, the next `join` waits for the rest.
  if (s.asked && rigPid(SLOT)) {
    rig(["openark", "game", "wait", "world", "--timeout", "240"]);
  } else {
    if (!rigPid(SLOT)) rig(["up"]);
    // The PC is in use: its own 30 in the settings does not hold in a world (105 a second were seen).
    rig(["openark", "game", "console", "t.MaxFPS 30"]);
    keep({ ...s, asked: true });
    rig(["openark", "game", "join", "--testmap", s.testmap, "--wait", "--timeout", "240"]);
  }
  rig(["openark", "game", "spawn", "--timeout", "60"]);
  keep({ ...s, joined: true });
  console.log("in the world; next: bun truth/record.ts stock play");
}

/** Walks to a place on the map as a player does: look at it, hold W, look again. How far a held key carries depends on the frame rate. */
async function goto(x: number, y: number, pid: number): Promise<void> {
  const hands = async (...steps: string[]) => { if (await drive(["act", ...steps], pid, () => {})) throw new Error(`stopped walking to ${x},${y}`); };
  for (let n = 0, last = Infinity, stuck = 0; n < 80; n++) {
    let said = "";
    if (await drive(["state", "--json"], pid, (l) => { said = l; })) throw new Error("the game does not say where the player is");
    const [px, py] = (JSON.parse(said) as { location: [number, number, number] }).location;
    const far = Math.hypot(x - px, y - py);
    if (far < 40) return console.log(`at ${px.toFixed(0)},${py.toFixed(0)}`);
    stuck = last - far < 5 ? stuck + 1 : 0;
    if (stuck > 6) throw new Error(`something is in the way, ${far.toFixed(0)} cm short of ${x},${y}`);
    last = far;
    await hands(`look:${(Math.atan2(y - py, x - px) * 180 / Math.PI).toFixed(1)}:0`);
    const run = far > 800;
    await hands(...(run ? ["key:LeftShift:press"] : []), "key:W:press", `sleep:${run ? Math.min(1500, far * 0.8) : Math.max(40, far * 1.2)}`, "key:W:release", ...(run ? ["key:LeftShift:release"] : []), "sleep:250");
  }
  throw new Error(`never reached ${x},${y}`);
}

/** Walks up to a creature, which may walk off meanwhile: look at it, a few steps, look again. */
async function approach(what: string, near: number, pid: number): Promise<void> {
  for (let n = 0; n < 60; n++) {
    let said = "";
    if (await drive(["act", `look-at:${what}`], pid, (l) => { said += l; })) throw new Error(`no ${what} is in sight`);
    const far = Number(/ (\d+) cm away/.exec(said)?.[1] ?? NaN);
    if (!(far >= 0)) throw new Error(`how far ${what} is was not said: ${said}`);
    if (far <= near) return console.log(`${far} cm from ${what}`);
    const run = far - near > 800;
    await drive(["act", ...(run ? ["key:LeftShift:press"] : []), "key:W:press", `sleep:${Math.max(60, Math.min(1500, (far - near) * (run ? 0.8 : 1.6)))}`, "key:W:release", ...(run ? ["key:LeftShift:release"] : [])], pid, () => {});
  }
  throw new Error(`never got within ${near} cm of ${what}`);
}

/** Shorthand for what a player's hands do, spelled out in the rig's steps. */
function spelled(step: string): string[] {
  const [verb, a = "", b = ""] = step.split(":");
  const click = ["key:LeftMouseButton:press", "sleep:150", "key:LeftMouseButton:release"];
  if (step === "click") return click;
  if (verb === "walk") return [`look:${a}:0`, "key:LeftShift:press", "key:W:press", `sleep:${b}`, "key:W:release", "key:LeftShift:release"];
  // The first click fixes the spot and the second the rotation; a piece with no rotation to choose is placed by the first.
  if (verb === "build") return [`hotbar-assign:item=${a},slot=9`, "sleep:500", "hotbar:9", "sleep:1700", ...click, "sleep:700", ...click, "sleep:900"];
  if (verb === "cheat") return [`console:cheat ${step.slice(6)}`];
  return [step];
}

async function play(given: string[]): Promise<void> {
  const s = now();
  const pid = rigPid(SLOT);
  if (!s.joined || !pid) throw new Error("the game is not in the world: bun truth/record.ts stock join");
  const script = join(import.meta.dir, "scenes", `${s.name}.txt`);
  const lines = given.length ? given : readFileSync(script, "utf8").split(/\r?\n/).map((l) => l.trim()).filter((l) => l && !l.startsWith("#"));
  const steps = lines.flatMap(spelled);
  if (steps.some((l) => l.startsWith("console:"))) {
    if (!s.name.startsWith("prepare-")) throw new Error("only a prepare-<world> scene may cheat");
    const own = (await box(`sed -n 's/^ServerAdminPassword=//p' ${SAVED}/TestMap_${s.testmap}/Config/LinuxServer/GameUserSettings.ini`)).trim();
    rig(["openark", "game", "console", `enablecheats ${own}`, "--timeout", "90"]);
  }
  let checked = performance.now();
  for (const step of steps) {
    if (performance.now() - checked > 10_000) {
      refuseWhilePlaying();
      checked = performance.now();
    }
    if (step.startsWith("goto:")) {
      const [x, y] = step.slice(5).split(",").map(Number);
      await goto(x!, y!, pid);
      continue;
    }
    if (step.startsWith("approach:")) {
      const [what, near] = step.slice(9).split(",");
      await approach(what!, Number(near), pid);
      continue;
    }
    if (["tree", "state", "ui"].includes(step) ? await drive([step, "--json"], pid) : await drive(["act", step], pid)) throw new Error(`stopped at: ${step}`);
  }
}

/**
 * Saves the clone's world and survivor as `worlds/<name>` in the pack being made. The player leaves first, so the survivor is saved
 * asleep as anyone who left is: one saved on their feet is dropped as a ragdoll on load, and faces wherever it had fallen to by the join.
 */
async function keepWorld(name: string): Promise<void> {
  const s = now();
  if (!s.name.startsWith("prepare-") || !s.joined) throw new Error("only a joined prepare-<world> scene makes a world");
  if (!/^[a-z0-9-]+$/.test(name)) throw new Error(`${name}: a world name in lower case`);
  const saved = `${SAVED}/TestMap_${s.testmap}`;
  const before = (await box(`stat -c %Y ${saved}/TheIsland.ark`)).trim();
  rig(["openark", "game", "disconnect", "--timeout", "30"]);
  await box("sleep 5");
  await box(`ark run ${s.testmap} saveworld`);
  // The save is written beside the old one and moved over it, so a new time means a whole file.
  await box(`for i in $(seq 60); do [ "$(stat -c %Y ${saved}/TheIsland.ark)" != "${before}" ] && exit 0; sleep 1; done; echo no save; exit 1`);
  const to = join(MAKING, "worlds", name);
  rmSync(to, { recursive: true, force: true });
  mkdirSync(to, { recursive: true });
  for (const f of ["TheIsland.ark", `${goldbergSteamId(slotPaths(SLOT).dir)}.arkprofile`]) {
    await sshPullFile(`${saved}/${f}`, join(to, f));
    if (!(await box(`sha256sum ${saved}/${f}`)).startsWith(sha256(readFileSync(join(to, f))))) throw new Error(`${f} did not arrive whole`);
  }
  console.log(`kept ${to}`);
}

/** Never throws before the clone and the game are gone. */
async function close(): Promise<void> {
  const s = now();
  const state = `/srv/ark/testmaps/${s.testmap}/state`;
  let wrong: unknown;
  try {
    if (s.joined) {
      await box(placeScript(s.testmap, NET_LAYOUT_REQ, "layout"));
      await box(testmapLineScript(s.testmap, NET_LAYOUT_DONE, 60));
      await box(placeScript(s.testmap, NET_RECORD_STOP, "stop"));
      await box(testmapLineScript(s.testmap, NET_RECORD_DONE, 60));
      for (const f of [NET_RECORD_BIN, NET_LAYOUT_TXT]) {
        await sshPullFile(`${state}/${f}`, join(s.dir, f));
        if (!(await box(`sha256sum ${state}/${f}`)).startsWith(sha256(readFileSync(join(s.dir, f))))) throw new Error(`${f} did not arrive whole`);
      }
      // What this server ran with, not what we think it did: the clone starts with its own settings, not the live map's.
      mkdirSync(join(s.dir, "settings"), { recursive: true });
      for (const f of ["Game.ini", "GameUserSettings.ini"]) {
        const all = (await box(`cat ${SAVED}/TestMap_${s.testmap}/Config/LinuxServer/${f}`)).replaceAll("\r", "");
        const game = all.split(/^(?=\[)/m).filter((part) => !part.startsWith("[/Script/ShooterGame.ShooterGameUserSettings]")).join("");
        writeFileSync(join(s.dir, "settings", f), game.split("\n").filter((l) => !/^[^=(]*(pass|token|secret|webhook|rcon|admin|session)[^=]*=/i.test(l)).join("\n"));
      }
      if (await convertRecording([join(s.dir, NET_RECORD_BIN), join(s.dir, "stock.jsonl"), "--peer", "last"])) throw new Error("the recording did not convert");
    }
  } catch (e) {
    wrong = e;
  }
  // The game stays at its menu for the next scene: starting it takes three minutes, joining from there twenty seconds.
  if (rigPid(SLOT)) rig(["openark", "game", "disconnect", "--timeout", "30"], false);
  if (await box(`test -d /srv/ark/testmaps/${s.testmap} && echo yes || true`)) {
    tool(["tools/openark.ts", "vps", "testmap", "down", s.testmap, "--owner", OWNER, "--purge"]);
  }
  await box(`rm -rf ${SAVED}/TestMap_${s.testmap}; test ! -e /srv/ark/testmaps/${s.testmap}`);
  rmSync(join(OPEN, `${s.testmap}.json`));
  if (wrong) throw wrong;
  console.log(s.joined ? `recorded ${s.dir}` : "nothing was recorded; the clone is gone");
}

/** Closes the game and gives the slot back: the last thing after the last scene. */
function quit(): void {
  if (all().length) throw new Error(`${now().name} is still open: bun truth/record.ts stock close`);
  rig(["down"]);
}

export async function stock([verb, ...rest]: string[]): Promise<void> {
  if (verb === "close" && !rest.length) return close();
  if (verb === "quit" && !rest.length) return quit();
  if (verb === "keep" && rest.length === 1) return keepWorld(rest[0]!);
  const go = verb === "open" && rest.length === 1 ? () => open(rest[0]!) : verb === "join" && !rest.length ? join_ : verb === "play" ? () => play(rest) : null;
  if (!go || rest.some((a) => a.startsWith("-"))) throw new Error("usage: bun truth/record.ts stock open <name> | join | play [<step>...] | close | quit");
  refuseWhilePlaying();
  await go();
}
