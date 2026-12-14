// Scenario: a mod added live ends up exactly as if the server had started with it (Stage 89).
//   setup: the testmap (supervised, sim harness) runs without the mod: one left in live-mods.txt by an
//      earlier run is removed live, and a process that booted with it hands over to one without it,
//      so a rerun is one command (it used to need `testmap down --purge` + up, Dec 14).
//   add: with a possessed sim player on and no <singleton> in the world, the mod goes into
//      live-mods.txt (what the website's Save writes). livemods mounts it live: its items load, but
//      the world still has no <singleton>, because ARK runs a mod's world init only in a server that
//      boots with it. With nobody doing anything else, the map hands over (`ark serve`'s boot-mods
//      watcher, or `-- --ark <host path>` runs this checkout's `ark boot-mods <testmap> --watch` for
//      a proof before the panel ships): the new process's command line carries the mod in
//      ActiveMods/GameModIds, its world has the <singleton>, nobody was kicked and nothing was lost.
// Default mod: Shiny! Dinos (2016338122); its PrimalGameData lists `ShinyCCA` in
// `ServerExtraWorldSingletonActorClasses`, the actor its tracker reads (TheIsland, Dec 14 2026).
// Needs a supervised testmap (`ark testmap up <name> --supervised`); `sim run` stages the harness.
import { shQuote, sshRun } from "../../../ark-render/tools/lib/ssh.ts";
import { PAWN_CLASS, PC_CLASS } from "../player.ts";
import { SimClient } from "../rpc.ts";
import { type SimScenarioContext, defineScenario } from "../runner.ts";

const SHINY = "2016338122";
const SHINY_ITEM = "/Game/Mods/Shiny/Items/Tracker/PrimalItem_ShinyTracker.PrimalItem_ShinyTracker_C";

function flag(args: string[], name: string): string | undefined {
  const i = args.indexOf(name);
  return i >= 0 ? args[i + 1] : undefined;
}

/** Runs on the box without blocking the event loop, so step timeouts can fire. */
async function sh(cmd: string): Promise<string> {
  const r = await sshRun(cmd, { capture: true });
  if ((r.status ?? 1) !== 0) throw new Error(`${cmd.slice(0, 80)}: ${String(r.stderr || r.stdout).trim().slice(-400)}`);
  return String(r.stdout ?? "");
}

function py(src: string, ...args: string[]): Promise<string> {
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

/** live-mods.txt rewritten with `mod` added or removed (atomic). */
const EDIT_WANTED_PY = `import os, sys
p, m, add = sys.argv[1], sys.argv[2], sys.argv[3] == "1"
l = [x.strip() for x in (open(p).read().splitlines() if os.path.exists(p) else []) if x.strip() and x.strip() != m]
l += [m] if add else []
open(p + ".tmp", "w").write("\\n".join(l) + ("\\n" if l else ""))
os.rename(p + ".tmp", p)`;

/** A new server process (not `old`) whose harness is up: what a handover ends in. */
const NEW_PROCESS = `(lambda p: {"pid": p} if p and str(p) != old and (js(st + "/modharness.ready") or {}).get("pid") == p else None)(alive(st + "/child.pid"))`;

interface Opts {
  name: string;
  mod: string;
  singleton: string;
  item: string;
  arkBin: string | undefined;
  root: string;
  st: string;
}

function opts(ctx: SimScenarioContext): Opts {
  const name = ctx.testmap;
  if (!name) throw new Error("live-mod-add needs --testmap <name>");
  const root = `/srv/ark/testmaps/${name}`;
  return {
    name,
    mod: flag(ctx.args, "--mod") ?? SHINY,
    singleton: flag(ctx.args, "--singleton") ?? "ShinyCCA",
    item: flag(ctx.args, "--item") ?? SHINY_ITEM,
    arkBin: flag(ctx.args, "--ark"),
    root,
    st: `${root}/state`,
  };
}

async function probe(o: Opts): Promise<Probe> {
  return JSON.parse(await py(PROBE_PY, o.root, o.mod)) as Probe;
}

async function wait<T>(o: Opts, old: string, cond: string, s: number): Promise<T> {
  return JSON.parse(await py(WAIT_PY, o.st, old, o.mod, cond, String(s))) as T;
}

/** Starts this checkout's boot-mods watcher for one handover when `--ark` was given (else `ark serve` hands over). */
async function watcher(ctx: SimScenarioContext, o: Opts, notes: string[]) {
  if (!o.arkBin) return;
  const pid = (await sh(`nohup ${shQuote(o.arkBin)} boot-mods ${shQuote(o.name)} --watch --until-handover > ${shQuote(`${o.root}/boot-mods.log`)} 2>&1 < /dev/null & echo $!`)).trim();
  ctx.cleanup(async () => void (await sshRun(`kill ${Number(pid)} 2>/dev/null; true`, { capture: true })));
  notes.push(`boot-mods watcher: ${o.arkBin} (pid ${pid}), log ${o.root}/boot-mods.log`);
}

const loads = async (client: SimClient, item: string) => Boolean((await client.loadClass(item).catch(() => null))?.ptr);

export const scenario = defineScenario({
  name: "live-mod-add",
  setupTimeoutS: 570,
  async setup(ctx) {
    const o = opts(ctx);
    const notes: string[] = [];
    let p = await ctx.step("preflight", () => probe(o));
    if (!p.supervisor || !p.pid) throw new Error(`${o.name} is not a running supervised testmap (ark testmap up ${o.name} --supervised ...)`);
    if (!p.installed) throw new Error(`mod ${o.mod} is not installed on the server (Content/Mods/${o.mod}.mod)`);
    if (p.wanted.includes(o.mod)) {
      await ctx.step("remove_left_over_mod", async () => {
        await py(EDIT_WANTED_PY, `${o.st}/live-mods.txt`, o.mod, "0");
        // A live mount of it is undone live first; one that only booted with it has nothing to undo.
        if (p.receipt?.mods?.includes(o.mod)) {
          await wait(o, "", `(lambda r: r if r and r.get("phase") == "done" and mod not in r.get("mods", []) else None)(js(st + "/live-mods.json"))`, 200);
        }
      }, { timeoutS: 210 });
    }
    if (p.active_mods.includes(o.mod)) {
      await ctx.step("hand_over_to_a_boot_without_it", async () => {
        await watcher(ctx, o, notes);
        await wait(o, String(p.pid), NEW_PROCESS, 330);
      }, { timeoutS: 340 });
      p = await probe(o);
      if (p.active_mods.includes(o.mod)) throw new Error(`${o.name} handed over but still boots with ${o.mod}`);
      await ctx.reopen();
    }
    return { before: p, notes };
  },
  steps: [
    {
      name: "add",
      timeoutS: 570,
      async run(ctx, { before, notes: setupNotes }) {
        const o = opts(ctx);
        const c = ctx.client;
        const notes = [...setupNotes];
        const at: [number, number, number] = [-8000, 3000, 22_000];
        // No cleanup: the handover ends this process, and its pointers mean nothing in the next one.
        await ctx.step("sim_player_on", async () => {
          const pc = await c.spawn(PC_CLASS, { location: at });
          const pawn = await c.spawn(PAWN_CLASS, { location: at });
          await c.callUFunc(pc.actor, "Possess", [pawn.actor]);
          await c.stepTicks({ ticks: 2 });
        });
        const singletonsBefore = await ctx.step("singleton_before", async () => (await c.findActors({ class: o.singleton })).count);
        await ctx.step("start_boot_mods_watcher", () => watcher(ctx, o, notes));

        const t0 = performance.now();
        await ctx.step("add_mod_live", () => py(EDIT_WANTED_PY, `${o.st}/live-mods.txt`, o.mod, "1"));
        const mounted = await ctx.step(
          "live_mount_done",
          () => wait<{ freeze_ms: number | null }>(o, "", `(lambda r: r if r and r.get("phase") == "done" and mod in r.get("mods", []) else None)(js(st + "/live-mods.json"))`, 230),
          { timeoutS: 240 },
        );
        const mountS = Math.round((performance.now() - t0) / 100) / 10;
        const live = await ctx.step("live_only_world", async () => {
          const singletons = (await c.findActors({ class: o.singleton })).count;
          return { itemLoaded: await loads(c, o.item), singletons, kicks: (await probe(o)).kicks };
        });

        const t1 = performance.now();
        const swapped = await ctx.step("hands_over_by_itself", () => wait<{ pid: number }>(o, String(before.pid), NEW_PROCESS, 280), { timeoutS: 290 });
        const handoverS = Math.round((performance.now() - t1) / 100) / 10;
        c.close();

        const after = await ctx.step("new_boot_has_the_mod", async () => {
          const p = await probe(o);
          const last = JSON.parse(await sh(`cat ${shQuote(`${o.root}/handover/last-handover.json`)} 2>/dev/null || echo null`)) as {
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
          const c2 = await SimClient.connect({ testmap: o.name });
          try {
            return { singletons: (await c2.findActors({ class: o.singleton })).count, itemLoaded: await loads(c2, o.item) };
          } finally {
            c2.close();
          }
        });

        const kicks = live.kicks + after.p.kicks;
        const lost = after.last?.lost ?? [];
        const bootHasMod = after.p.active_mods.includes(o.mod) && after.p.game_mod_ids.includes(o.mod);
        if (!live.itemLoaded) notes.push(`the live mount alone could not load ${o.item}`);
        if (live.singletons > 0) notes.push(`the live mount alone already had ${live.singletons} ${o.singleton}`);
        if ((after.last?.players ?? 0) === 0) notes.push("no networked player was on, so the handover took its empty-map path (players-on handover: Stage 44)");
        return {
          pass: bootHasMod && booted.singletons > 0 && booted.itemLoaded && kicks === 0 && lost.length === 0 && swapped.pid !== before.pid,
          metrics: {
            mod: o.mod,
            old_pid: before.pid,
            new_pid: swapped.pid,
            booted_before: before.active_mods,
            booted_after: after.p.active_mods,
            game_mod_ids_after: after.p.game_mod_ids,
            live_mount_s: mountS,
            live_mount_freeze_ms: mounted.freeze_ms,
            handover_after_mount_s: handoverS,
            handover: after.last,
            [`${o.singleton}_before`]: singletonsBefore,
            [`${o.singleton}_live_mount_only`]: live.singletons,
            [`${o.singleton}_after_handover`]: booted.singletons,
            item_loads_live: live.itemLoaded,
            item_loads_after: booted.itemLoaded,
            kicks,
            lost,
          },
          notes,
        };
      },
    },
  ],
});
