// One stock recording for the server's score: the real game plays a scene on the real server, on a clone of the pack's world.
// Four commands, because the server and the game are processes of their own with leases that run out:
//
//   bun truth/record.ts stock open <name>        boots the clone and starts recording its port
//   bun truth/record.ts stock join               the hidden rig game joins it
//   bun truth/record.ts stock play [<step>...]   plays these steps (rig.ts drive's), or truth/scenes/<name>.txt with none given
//   bun truth/record.ts stock again              the player leaves and a second recording starts; then `join`, and `play` with
//                                                truth/scenes/<name>-after.txt. The server saves and starts again from its own save
//                                                in between, unless that script says `# same server`
//   bun truth/record.ts stock close              keeps the recording and removes the clone (also after a failure)
//   bun truth/record.ts stock quit               closes the game after the last scene
//   bun truth/record.ts stock take <name>...     all of the above for each scene in turn, one server starting while another plays; a scene
//                                                that goes wrong is said at the end and the rest go on
//   bun truth/record.ts stock keep <world>       leaves the open clone and saves it as another world to start scenes from
//
// A scene starts from the pack's world, or from worlds/<w> when its script says `# world: <w>`. Only a scene called prepare-<w>
// may use `cheat:<command>`, with a password its clone alone has; it is for making a world, never for a recording.
//
// Each one refuses while Jon has a game open.
import { existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { basename, dirname, join, resolve } from "node:path";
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

type Scene = { name: string; world?: string; testmap: string; dir: string; game: number; asked?: boolean; hashes: Parameters<typeof bootVerdict>[2]; joined?: boolean; after?: string };

/** Every open scene, first opened first. */
const all = (): Scene[] => (existsSync(OPEN) ? filesUnder(OPEN) : []).map((f) => JSON.parse(readFileSync(join(OPEN, f), "utf8")) as Scene)
  .sort((a, b) => basename(a.dir).slice(-15).localeCompare(basename(b.dir).slice(-15)));
/** The scene the game is in, else the one whose server is starting again, else the next in line. */
const now = (): Scene => {
  const s = all().find((x) => x.asked) ?? all().find((x) => x.after) ?? all()[0];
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

/** arkfix takes the packets down and, at `--arkfix-mask 0x0`, passes everything else to the game. Our add-ons (livemods) must not be
 *  there at all: what they change is what players are told. Every test map is given a livemods file, so this one is given a line of text,
 *  which arkfix refuses; `join` goes on only when the server says so. Any arkfix will do, so the last one built is kept. */
async function libs(): Promise<Libs> {
  const file = join(STORE, "raw", "libs.json");
  const none = Buffer.from("a stock recording runs without livemods\n");
  let kept = existsSync(file) ? JSON.parse(readFileSync(file, "utf8")) as Libs : null;
  if (!kept || !(await box(`sha256sum ${kept.arkfix} 2>/dev/null || true`)).includes(kept.hashes.arkfix!)) {
    const { arkfix, livemods, hashes } = await buildServerLibs();
    kept = { arkfix, livemods, hashes };
    mkdirSync(join(STORE, "raw"), { recursive: true });
    writeFileSync(file, JSON.stringify(kept, null, 2));
  }
  const livemods = `${dirname(kept.arkfix)}/no-livemods.txt`;
  const put = await sshRun(`cat > ${livemods}`, { input: none, capture: true });
  if (put.status) throw new Error("could not place the file that stands in for livemods");
  return { arkfix: kept.arkfix, livemods, hashes: { ...kept.hashes, livemods: sha256(none) } };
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
  await box(testmapLineScript(s.testmap, RECORDING_LINE, 200, s.after ? 2 : 1));
  await box(`ark wait ${s.testmap} ready`);
  const boot = bootVerdict(await box(bootScript([s.testmap])), [{ name: s.testmap, label: "stock", mask: "0x0" }], s.hashes);
  boot.lines.forEach((l) => console.log(l));
  if (boot.errors.length) throw new Error(`not a stock boot: ${boot.errors.join("; ")}`);
  const addons = JSON.parse(await box(`cat /srv/ark/testmaps/${s.testmap}/state/livemods-loaded.json`)) as { ok: boolean; gen: number };
  if (addons.ok || addons.gen !== 0) throw new Error("not a stock boot: livemods is loaded");
  console.log("no livemods in this server");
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
  let was = NaN;
  for (let n = 0; n < 60; n++) {
    let said = "";
    if (await drive(["act", `look-at:${what}`], pid, (l) => { said += l; })) throw new Error(`no ${what} is in sight`);
    const far = Number(/ (\d+) cm away/.exec(said)?.[1] ?? NaN);
    if (!(far >= 0)) throw new Error(`how far ${what} is was not said: ${said}`);
    was = far;
    if (far <= near) return console.log(`${far} cm from ${what}`);
    const run = far - near > 800;
    await drive(["act", ...(run ? ["key:LeftShift:press"] : []), "key:W:press", `sleep:${Math.max(150, Math.min(1500, (far - near) * (run ? 0.8 : 3)))}`, "key:W:release", ...(run ? ["key:LeftShift:release"] : [])], pid, () => {});
  }
  throw new Error(`never got within ${near} cm of ${what}, ${was} cm at the last look`);
}

/**
 * Fires once at a creature (`shoot:<what>`) while it stands still. The server has it a moment further on than the player sees,
 * so a shot at one that walks goes where it was; and from two or three metres the dart goes past it, so it backs off first.
 */
async function shoot(what: string, pid: number): Promise<void> {
  const look = async (...first: string[]): Promise<[number, number, number]> => {
    let said = "";
    if (await drive(["act", ...first, `look-at:${what}`], pid, (l) => { said += l; })) throw new Error(`no ${what} is in sight`);
    const m = / (\d+) cm away \(yaw (-?[\d.]+), pitch (-?[\d.]+)\)/.exec(said);
    if (!m) throw new Error(`where ${what} is was not said: ${said}`);
    return [Number(m[1]), Number(m[2]), Number(m[3])];
  };
  let was = await look();
  for (let n = 0, still = 0; n < 200; n++) {
    const is = await look("sleep:250");
    if (is[0] < 550) {
      await drive(["act", "key:S:press", `sleep:${(700 - is[0]) * 4}`, "key:S:release", "sleep:200"], pid, () => {});
      was = await look();
      still = 0;
      continue;
    }
    const turned = Math.abs(((is[1] - was[1] + 540) % 360) - 180) * Math.PI / 180;
    still = Math.hypot(is[0] - was[0], is[0] * turned) < 4 ? still + 1 : 0;
    was = is;
    if (still < 2) continue;
    await drive(["act", "sleep:60", ...CLICK], pid);
    return console.log(`shot at ${what}, ${is[0]} cm away and standing still`);
  }
  throw new Error(`${what} never stood still`);
}

/** Uses a thing (`use:<what>,<step>`): looks at it and presses the key; when something is in the way, a step to the side and again. */
async function use(what: string, step: string, pid: number): Promise<void> {
  for (let n = 0; n < 8; n++) {
    let said = "";
    if (await drive(["act", `look-at:${what}`, "sleep:600"], pid, (l) => { said += l; })) throw new Error(`no ${what} is in sight`);
    // Out of arm's reach, or hidden behind an edge: a step up to it.
    if (Number(/ (\d+) cm away/.exec(said)?.[1] ?? 0) > 220) await drive(["act", "key:W:press", "sleep:300", "key:W:release", "sleep:300", `look-at:${what}`, "sleep:600"], pid, () => {});
    if (!(await drive(["act", step], pid))) return;
    if (n % 2) await drive(["act", `key:${n % 4 === 1 ? "A" : "D"}:press`, `sleep:${150 * n}`, `key:${n % 4 === 1 ? "A" : "D"}:release`, "sleep:400"], pid);
  }
  throw new Error(`could not ${step} ${what}`);
}

const CLICK = ["key:LeftMouseButton:press", "sleep:150", "key:LeftMouseButton:release"];

/** Places a piece (`build:<item>`) where the player looks; while the game will not have it there, a little higher or lower and again. */
async function build(item: string, looking: string, pid: number): Promise<void> {
  const [yaw = "0", pitch = "-30"] = looking.split(":");
  const status = async (...steps: string[]) => {
    let said = "";
    await drive(["act", ...steps, "place:status"], pid, (l) => { said += `${l}\n`; });
    if (!said.includes("placer_active=")) throw new Error(`the game does not say what is in hand: ${said}`);
    const held = said.split("\n").filter((l) => l.includes(` name=${item} class=`)).reduce((n, l) => n + Number(/ qty=(\d+)/.exec(l)?.[1] ?? 0), 0);
    return { held, inHand: said.includes("placer_active=true") };
  };
  const first = await status(`hotbar-assign:item=${item},slot=9`, "sleep:500");
  const before = first.held;
  let inHand = first.inHand;
  if (!before) throw new Error(`the player has no ${item}`);
  const heights = [pitch, "-25", "-20", "-15", "-10", "-40", "-50"];
  for (let n = 0; n < heights.length * 3; n++) {
    const p = heights[n % heights.length];
    // Nowhere from here: a step closer.
    if (n && n % heights.length === 0) await drive(["act", `look:${yaw}:0`, "key:W:press", "sleep:350", "key:W:release", "sleep:400"], pid, () => {});
    // The key puts a piece already in hand away again.
    if (!inHand) await drive(["act", "hotbar:9", "sleep:1700"], pid);
    // The first click fixes the spot and the second the rotation; a piece with no rotation to choose is placed by the first.
    const after = await status(`look:${yaw}:${p}`, "sleep:500", ...CLICK, "sleep:700", ...CLICK, "sleep:900");
    // An empty hand is no proof: only the bag having one fewer is.
    if (after.held < before) return console.log(`placed ${item} looking ${p}`);
    inHand = after.inHand;
  }
  throw new Error(`the game would not have ${item} anywhere near`);
}

/** Shorthand for what a player's hands do, spelled out in the rig's steps. */
function spelled(step: string): string[] {
  const [verb, a = "", b = ""] = step.split(":");
  if (step === "click") return CLICK;
  if (verb === "walk") return [`look:${a}:0`, "key:LeftShift:press", "key:W:press", `sleep:${b}`, "key:W:release", "key:LeftShift:release"];
  if (verb === "cheat") return [`console:cheat ${step.slice(6)}`];
  return [step];
}

async function play(given: string[]): Promise<void> {
  const s = now();
  const pid = rigPid(SLOT);
  if (!s.joined || !pid) throw new Error("the game is not in the world: bun truth/record.ts stock join");
  const script = join(import.meta.dir, "scenes", `${s.name}${s.after ? "-after" : ""}.txt`);
  const lines = given.length ? given : readFileSync(script, "utf8").split(/\r?\n/).map((l) => l.trim()).filter((l) => l && !l.startsWith("#"));
  const steps = lines.flatMap(spelled);
  if (steps.some((l) => l.startsWith("console:"))) {
    if (!s.name.startsWith("prepare-")) throw new Error("only a prepare-<world> scene may cheat");
    const own = (await box(`sed -n 's/^ServerAdminPassword=//p' ${SAVED}/TestMap_${s.testmap}/Config/LinuxServer/GameUserSettings.ini`)).trim();
    rig(["openark", "game", "console", `enablecheats ${own}`, "--timeout", "90"]);
  }
  let checked = performance.now();
  let looking = "0:-30";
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
    if (step.startsWith("shoot:")) {
      await shoot(step.slice(6), pid);
      continue;
    }
    if (step.startsWith("look:")) looking = step.slice(5);
    if (step.startsWith("build:")) {
      await build(step.slice(6), looking, pid);
      continue;
    }
    if (step.startsWith("use:")) {
      const [what, what2] = step.slice(4).split(",");
      await use(what!, what2!, pid);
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
  rig(["openark", "game", "disconnect", "--timeout", "30"]);
  await box("sleep 5");
  await save(s);
  const to = join(MAKING, "worlds", name);
  rmSync(to, { recursive: true, force: true });
  mkdirSync(to, { recursive: true });
  for (const f of ["TheIsland.ark", `${goldbergSteamId(slotPaths(SLOT).dir)}.arkprofile`]) {
    await sshPullFile(`${saved}/${f}`, join(to, f));
    if (!(await box(`sha256sum ${saved}/${f}`)).startsWith(sha256(readFileSync(join(to, f))))) throw new Error(`${f} did not arrive whole`);
  }
  console.log(`kept ${to}`);
}

/** Ends the recording and brings it here with what the server ran with. */
async function take(s: Scene): Promise<void> {
  const state = `/srv/ark/testmaps/${s.testmap}/state`;
  const n = s.after ? 2 : 1;
  await box(placeScript(s.testmap, NET_LAYOUT_REQ, "layout"));
  await box(testmapLineScript(s.testmap, NET_LAYOUT_DONE, 60, n));
  await box(placeScript(s.testmap, NET_RECORD_STOP, "stop"));
  await box(testmapLineScript(s.testmap, NET_RECORD_DONE, 60, n));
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

/** Runs a command at the server's own console. The password stays on the box. */
const consoleScript = (testmap: string, command: string): string => `python3 - <<'E'
import re, socket, struct
at = "/srv/ark/testmaps/${testmap}/url.txt"
url = open(at).read()
port, word = (re.search(k + r"=([^?\\s]*)", url).group(1) for k in ("RCONPort", "ServerAdminPassword"))
c = socket.create_connection(("127.0.0.1", int(port)), 10); c.settimeout(60)
def ask(kind, text):
    b = struct.pack("<ii", 7, kind) + text.encode() + b"\\0\\0"
    c.sendall(struct.pack("<i", len(b)) + b)
    n = struct.unpack("<i", c.recv(4, socket.MSG_WAITALL))[0]
    got = c.recv(n, socket.MSG_WAITALL)
    return struct.unpack("<i", got[:4])[0], got[8:-2].decode(errors="replace").strip()
if ask(3, word)[0] != 7: raise SystemExit("the console refused the password")
print(ask(2, ${JSON.stringify(command)})[1])
E`;

/** Saves the clone's world, and waits for the file: it is written beside the old one and moved over it, so a new time means a whole one. */
async function save(s: Scene): Promise<void> {
  const file = `${SAVED}/TestMap_${s.testmap}/TheIsland.ark`;
  const before = (await box(`stat -c %Y ${file}`)).trim();
  console.log(await box(consoleScript(s.testmap, "SaveWorld")));
  await box(`for i in $(seq 60); do [ "$(stat -c %Y ${file})" != "${before}" ] && exit 0; sleep 1; done; echo no save; exit 1`);
}

/**
 * The player leaves, to come back in a second recording. In between the server does what an owner has it do overnight: it saves, stops,
 * and starts again from what it saved. Or it just goes on, when the second script says `# same server`.
 */
async function again(): Promise<void> {
  const s = now();
  if (!s.joined || s.after) throw new Error("only a joined scene is left and joined again, and only once");
  const same = /^# same server$/m.test(readFileSync(join(import.meta.dir, "scenes", `${s.name}-after.txt`), "utf8").replaceAll("\r", ""));
  rig(["openark", "game", "disconnect", "--timeout", "30"]);
  await take(s);
  if (!same) {
    await save(s);
    await box(`systemctl --user restart ark-test-${s.testmap}.service`);
  }
  const dir = join(STORE, "raw", `${s.name}-after-${new Date().toISOString().replace(/[-:]/g, "").slice(0, 15)}`);
  mkdirSync(dir, { recursive: true });
  writeFileSync(join(dir, "after.txt"), `${basename(s.dir)}\n${same ? "same server\n" : ""}`);
  await box(placeScript(s.testmap, NET_RECORD_REQ, String(s.game)));
  keep({ ...s, dir, after: s.dir, asked: false, joined: false });
  console.log(`recorded ${s.dir}; ${same ? "the server goes on" : "the server is starting again"}; next: bun truth/record.ts stock join`);
}

/** Never throws before the clone and the game are gone. */
async function close(): Promise<void> {
  const s = now();
  let wrong: unknown;
  try {
    if (s.joined) await take(s);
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

/** Records the scenes in turn. Each step is a command of its own, so one that dies takes nothing else with it. */
async function takes(names: string[]): Promise<void> {
  if (all().length) throw new Error(`${now().name} is still open: bun truth/record.ts stock close`);
  const step = async (...args: string[]) => {
    const p = Bun.spawn(["bun", join(import.meta.dir, "record.ts"), "stock", ...args], { cwd: ROOT, stdin: "ignore", stdout: "inherit", stderr: "inherit", windowsHide: true });
    if (await p.exited) throw new Error(`${args.join(" ")} failed`);
  };
  const said: string[] = [];
  let next = step("open", names[0]!);
  for (const [i, name] of names.entries()) {
    const up = await next.then(() => null, (e: Error) => e);
    // Never two opening at once: this one is up before the one after it starts.
    next = names[i + 1] ? step("open", names[i + 1]!) : Promise.resolve();
    next.catch(() => {});
    let wrong = up;
    try {
      if (wrong) throw wrong;
      await step("join");
      await step("play");
      if (existsSync(join(import.meta.dir, "scenes", `${name}-after.txt`))) {
        await step("again");
        await step("join");
        await step("play");
      }
    } catch (e) {
      wrong = e as Error;
    }
    // `close` takes the oldest one open or the one the game is in: this one, unless it never opened.
    if (!up) await step("close").catch((e: Error) => { wrong ??= e; });
    said.push(wrong ? `WENT WRONG ${name}: ${wrong.message}` : `recorded ${name}`);
  }
  console.log(said.join("\n"));
  if (said.some((l) => l.startsWith("WENT"))) process.exitCode = 1;
}

/** Closes the game and gives the slot back: the last thing after the last scene. */
function quit(): void {
  if (all().length) throw new Error(`${now().name} is still open: bun truth/record.ts stock close`);
  rig(["down"]);
}

export async function stock([verb, ...rest]: string[]): Promise<void> {
  if (verb === "close" && !rest.length) return close();
  if (verb === "quit" && !rest.length) return quit();
  if (verb === "again" && !rest.length) return again();
  if (verb === "keep" && rest.length === 1) return keepWorld(rest[0]!);
  const go = verb === "open" && rest.length === 1 ? () => open(rest[0]!) : verb === "join" && !rest.length ? join_ : verb === "play" ? () => play(rest) : verb === "take" && rest.length ? () => takes(rest) : null;
  if (!go || rest.some((a) => a.startsWith("-"))) throw new Error("usage: bun truth/record.ts stock open <name> | join | play [<step>...] | again | close | quit | take <name>...");
  refuseWhilePlaying();
  await go();
}
