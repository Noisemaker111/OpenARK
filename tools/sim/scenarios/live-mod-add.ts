// Scenario: a mod added live ends up exactly as if the server had started with it (Stage 89).
//   1. The testmap (supervised, sim harness, a possessed sim player on) runs without the mod, and
//      its world has no <singleton>.
//   2. The mod goes into live-mods.txt (what the website's Save writes). livemods mounts it live:
//      its items load, but the world still has no <singleton>, because ARK runs a mod's world init
//      only in a server that boots with it.
//   3. With nobody doing anything else, the map hands over (`ark serve`'s boot-mods watcher, or
//      `-- --ark <host path>` runs this checkout's `ark boot-mods <testmap> --watch` for a proof
//      before the panel ships): the new process's command line carries the mod in
//      ActiveMods/GameModIds, its world has the <singleton>, nobody was kicked and nothing was lost.
// Default mod: Shiny! Dinos (2016338122); its PrimalGameData lists `ShinyCCA` in
// `ServerExtraWorldSingletonActorClasses`, the actor its tracker reads (TheIsland, Dec 14 2026).
// Setup: `ark testmap up <name> --supervised --livemods <libmodharness.so>`, with this checkout's
// liblivemods.so as `/srv/ark/testmaps/<name>/liblivemods.real.so`.
import { shQuote, sshExec } from "../../../ark-render/tools/lib/ssh.ts";
import { SimClient, type SimScenarioContext, type SimScenarioResult } from "../rpc.ts";

const PC_CLASS = "/Game/PrimalEarth/CoreBlueprints/PlayerControllerBlueprint.PlayerControllerBlueprint_C";
const PAWN = "/Game/PrimalEarth/CoreBlueprints/PlayerPawnTest_Male.PlayerPawnTest_Male_C";
const SHINY = "2016338122";
const SHINY_ITEM = "/Game/Mods/Shiny/Items/Tracker/PrimalItem_ShinyTracker.PrimalItem_ShinyTracker_C";

function flag(args: string[], name: string): string | undefined {
  const i = args.indexOf(name);
  return i >= 0 ? args[i + 1] : undefined;
}

function sh(cmd: string): string {
  const r = sshExec(cmd, { capture: true });
  if ((r.status ?? 1) !== 0) throw new Error(`${cmd.slice(0, 80)}: ${String(r.stderr || r.stdout).trim().slice(-400)}`);
  return String(r.stdout ?? "");
}

function py(src: string, ...args: string[]): string {
  return sh(`python3 -c ${shQuote(src)} ${args.map(shQuote).join(" ")}`);
}

/** The testmap's server process as the box sees it. */
interface Probe {
  supervisor: boolean;
  pid: number | null;
  active_mods: string[];
  game_mod_ids: string[];
  wanted: string[];
  receipt: { phase?: string; mods?: string[]; freeze_ms?: number | null } | null;
  harness_pid: number | null;
  installed: boolean;
  kicks: number;
}

const PROBE_PY = `
import json, os, sys
root, mod = sys.argv[1], sys.argv[2]
st = root + "/state"
def rd(p):
    try: return open(p, errors="replace").read()
    except Exception: return None
def pid(p):
    v = (rd(p) or "").strip()
    return int(v) if v.isdigit() and os.path.exists("/proc/" + v) else None
def js(p):
    try: return json.loads(rd(p) or "null")
    except Exception: return None
cp = pid(st + "/child.pid")
cmd = open("/proc/%d/cmdline" % cp, "rb").read().decode("utf-8", "replace") if cp else ""
def ids(key):
    seg = cmd.split("?" + key + "=")
    if len(seg) < 2: return []
    v = seg[1]
    for t in ["?", "'", " ", "\\0"]: v = v.split(t)[0]
    return [x for x in v.split(",") if x]
reg = (js("/srv/ark/testmaps/registry.json") or {}).get("maps", {}).get(os.path.basename(root), {})
log = rd("/srv/ark/server/ShooterGame/Saved/Logs/" + reg.get("log_file", "")) or ""
print(json.dumps({
    "supervisor": pid(st + "/supervisor.pid") is not None,
    "pid": cp,
    "active_mods": ids("ActiveMods"),
    "game_mod_ids": ids("GameModIds"),
    "wanted": [l.strip() for l in (rd(st + "/live-mods.txt") or "").splitlines() if l.strip()],
    "receipt": js(st + "/live-mods.json"),
    "harness_pid": (js(st + "/modharness.ready") or {}).get("pid"),
    "installed": os.path.exists("/srv/ark/server/ShooterGame/Content/Mods/%s.mod" % mod),
    "kicks": sum(1 for l in log.splitlines() if "kicked" in l.lower() or "kicking" in l.lower()),
}))
`;

/** Waits on inotify events in `dir` until the Python expression `cond` (over `st`, `old`, `mod`,
 *  helpers `rd`/`js`/`alive`) is truthy; prints it as JSON. The 1 s cap re-checks /proc liveness. */
const WAIT_PY = `
import ctypes, json, os, select, sys, time
st, old, mod, cond, limit = sys.argv[1], sys.argv[2], sys.argv[3], sys.argv[4], float(sys.argv[5])
def rd(p):
    try: return open(p, errors="replace").read()
    except Exception: return None
def js(p):
    try: return json.loads(rd(p) or "null")
    except Exception: return None
def alive(p):
    v = (rd(p) or "").strip()
    return int(v) if v.isdigit() and os.path.exists("/proc/" + v) else None
libc = ctypes.CDLL("libc.so.6", use_errno=True)
ifd = libc.inotify_init1(0x800 | 0x80000)
libc.inotify_add_watch(ifd, st.encode(), 0x2 | 0x8 | 0x80 | 0x100 | 0x200)
deadline = time.time() + limit
while True:
    try: v = eval(cond)
    except Exception: v = None
    if v:
        print(json.dumps(v)); sys.exit(0)
    rem = deadline - time.time()
    if rem <= 0:
        sys.stderr.write("timed out after %d s waiting for: %s\\n" % (limit, cond)); sys.exit(1)
    r, _, _ = select.select([ifd], [], [], min(rem, 1.0))
    if r: os.read(ifd, 65536)
`;

export async function run(ctx: SimScenarioContext): Promise<SimScenarioResult> {
  const name = ctx.testmap;
  if (!name) throw new Error("live-mod-add needs --testmap <name>");
  const mod = flag(ctx.args, "--mod") ?? SHINY;
  const singleton = flag(ctx.args, "--singleton") ?? "ShinyCCA";
  const item = flag(ctx.args, "--item") ?? SHINY_ITEM;
  const arkBin = flag(ctx.args, "--ark");
  const limitS = Number(flag(ctx.args, "--timeout") ?? "900");
  const root = `/srv/ark/testmaps/${name}`;
  const st = `${root}/state`;
  const probe = (): Probe => JSON.parse(py(PROBE_PY, root, mod)) as Probe;
  const wait = <T>(old: string, cond: string, s: number): T => JSON.parse(py(WAIT_PY, st, old, mod, cond, String(s))) as T;
  const c = ctx.client;
  const notes: string[] = [];

  const before = await ctx.step("preflight", async () => {
    const p = probe();
    if (!p.supervisor || !p.pid) throw new Error(`${name} is not a running supervised testmap (ark testmap up ${name} --supervised ...)`);
    if (!p.installed) throw new Error(`mod ${mod} is not installed on the server (Content/Mods/${mod}.mod)`);
    if (p.active_mods.includes(mod) || p.wanted.includes(mod)) throw new Error(`${name} already has mod ${mod}; use a fresh testmap`);
    return p;
  });

  const at: [number, number, number] = [-8000, 3000, 22_000];
  await ctx.step("sim_player_on", async () => {
    const pc = await c.spawn(PC_CLASS, { location: at });
    const pawn = await c.spawn(PAWN, { location: at });
    await c.callUFunc(pc.actor, "Possess", [pawn.actor]);
    await c.stepTicks({ ticks: 2 });
  });
  const singletonsBefore = await ctx.step("singleton_before", async () => (await c.findActors({ class: singleton })).count);

  if (arkBin) {
    await ctx.step("start_boot_mods_watcher", async () => {
      const pid = sh(`nohup ${shQuote(arkBin)} boot-mods ${shQuote(name)} --watch --until-handover > ${shQuote(`${root}/boot-mods.log`)} 2>&1 < /dev/null & echo $!`).trim();
      ctx.cleanup(async () => void sshExec(`kill ${Number(pid)} 2>/dev/null; true`, { capture: true }));
      notes.push(`boot-mods watcher: ${arkBin} (pid ${pid}), log ${root}/boot-mods.log`);
    });
  }

  const t0 = performance.now();
  await ctx.step("add_mod_live", async () => {
    py(
      `import os, sys\np, m = sys.argv[1], sys.argv[2]\nl = [x.strip() for x in (open(p).read().splitlines() if os.path.exists(p) else []) if x.strip()]\nl += [] if m in l else [m]\nopen(p + ".tmp", "w").write("\\n".join(l) + "\\n")\nos.rename(p + ".tmp", p)`,
      `${st}/live-mods.txt`,
      mod,
    );
  });

  const mounted = await ctx.step("live_mount_done", async () =>
    wait<{ freeze_ms: number | null }>(
      "",
      `(lambda r: r if r and r.get("phase") == "done" and mod in r.get("mods", []) else None)(js(st + "/live-mods.json"))`,
      300,
    ),
  );
  const mountS = Math.round((performance.now() - t0) / 100) / 10;

  const loads = async (client: SimClient) => Boolean((await client.loadClass(item).catch(() => null))?.ptr);
  const live = await ctx.step("live_only_world", async () => {
    const singletons = (await c.findActors({ class: singleton })).count;
    return { itemLoaded: await loads(c), singletons, kicks: probe().kicks };
  });

  const t1 = performance.now();
  const swapped = await ctx.step("hands_over_by_itself", async () =>
    wait<{ pid: number }>(
      String(before.pid),
      `(lambda p: {"pid": p} if p and str(p) != old and (js(st + "/modharness.ready") or {}).get("pid") == p else None)(alive(st + "/child.pid"))`,
      limitS,
    ),
  );
  const handoverS = Math.round((performance.now() - t1) / 100) / 10;

  const after = await ctx.step("new_boot_has_the_mod", async () => {
    const p = probe();
    const last = JSON.parse(sh(`cat ${shQuote(`${root}/handover/last-handover.json`)} 2>/dev/null || echo null`)) as {
      mode?: string;
      players?: number;
      players_back?: number;
      lost?: string[];
      warm_ms?: number;
      swap_ms?: number;
    } | null;
    return { p, last };
  });

  const booted = await ctx.step("boot_world_init_ran", async () => {
    const c2 = await SimClient.connect({ testmap: name });
    try {
      const singletons = (await c2.findActors({ class: singleton })).count;
      return { singletons, itemLoaded: await loads(c2) };
    } finally {
      c2.close();
    }
  });

  const kicks = live.kicks + after.p.kicks;
  const lost = after.last?.lost ?? [];
  const bootHasMod = after.p.active_mods.includes(mod) && after.p.game_mod_ids.includes(mod);
  if (!live.itemLoaded) notes.push(`the live mount alone could not load ${item}`);
  if (live.singletons > 0) notes.push(`the live mount alone already had ${live.singletons} ${singleton}`);
  if ((after.last?.players ?? 0) === 0) notes.push("no networked player was on, so the handover took its empty-map path (players-on handover: Stage 44)");
  return {
    name: "live-mod-add",
    pass: bootHasMod && booted.singletons > 0 && booted.itemLoaded && kicks === 0 && lost.length === 0 && swapped.pid !== before.pid,
    metrics: {
      mod,
      old_pid: before.pid,
      new_pid: swapped.pid,
      booted_before: before.active_mods,
      booted_after: after.p.active_mods,
      game_mod_ids_after: after.p.game_mod_ids,
      live_mount_s: mountS,
      live_mount_freeze_ms: mounted.freeze_ms,
      handover_after_mount_s: handoverS,
      handover: after.last,
      [`${singleton}_before`]: singletonsBefore,
      [`${singleton}_live_mount_only`]: live.singletons,
      [`${singleton}_after_handover`]: booted.singletons,
      item_loads_live: live.itemLoaded,
      item_loads_after: booted.itemLoaded,
      kicks,
      lost,
    },
    notes,
  };
}
