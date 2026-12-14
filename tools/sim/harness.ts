// harness.ts — Puts the sim harness on a testmap: this checkout's `libmodharness.so` where the testmap
// loads livemods (arkfix hot-swaps it), with this checkout's `liblivemods.so` chained behind it as
// `liblivemods.real.so`. `sim run|eval|place|craft|use` call it when the testmap has no `sim.sock`
// (a worker grepped six times and staged it by hand three times, Dec 14).
import path from "node:path";
import { shQuote, sshRun } from "../../ark-render/tools/lib/ssh.ts";
import { SimClient, SimRpcError, testmapSocketPath } from "./rpc.ts";

const OPENARK = path.resolve(import.meta.dir, "..", "openark.ts");

/** What the box says about a testmap's sim harness. */
export interface HarnessState {
  /** The testmap is in the registry. */
  known: boolean;
  dir: string;
  /** Where arkfix loads livemods from (`ARKFIX_LIVEMODS`). */
  livemodsSo: string;
  /** `sim.sock` exists. */
  sock: boolean;
  /** The server process is up. */
  running: boolean;
}

const STATE_PY = `
import json, os, sys
name = sys.argv[1]
reg = {}
try: reg = json.load(open("/srv/ark/testmaps/registry.json")).get("maps", {}).get(name) or {}
except Exception: pass
d = reg.get("dir") or "/srv/ark/testmaps/" + name
st = reg.get("state_dir") or d + "/state"
def alive(p):
    try: v = open(p).read().strip()
    except Exception: return False
    return v.isdigit() and os.path.exists("/proc/" + v)
print(json.dumps({
    "known": bool(reg), "dir": d, "livemodsSo": reg.get("livemods_so") or d + "/liblivemods.so",
    "sock": os.path.exists(st + "/sim.sock"),
    "running": alive(st + "/child.pid") or bool(os.popen("systemctl --user is-active " + (reg.get("unit") or "none") + " 2>/dev/null").read().strip() == "active"),
}))
`.trim();

export async function harnessState(testmap: string): Promise<HarnessState> {
  const r = await sshRun(`python3 -c ${shQuote(STATE_PY)} ${shQuote(testmap)}`, { capture: true });
  if ((r.status ?? 1) !== 0) throw new SimRpcError("harness", "state", String(r.stderr || r.stdout).trim().slice(-300));
  return JSON.parse(String(r.stdout)) as HarnessState;
}

/** Waits (inotify on the box, no polling) up to `timeoutS` for the testmap's `sim.sock`. */
export async function waitForRemoteSimSock(testmap: string, timeoutS = 30): Promise<boolean> {
  const sockPath = testmapSocketPath(testmap);
  const stateDir = path.posix.dirname(sockPath);
  const py = `
import ctypes, os, select, sys, time
sock, d, deadline = sys.argv[1], sys.argv[2], time.time() + float(sys.argv[3])
if os.path.exists(sock): sys.exit(0)
if not os.path.isdir(d): sys.exit(1)
libc = ctypes.CDLL("libc.so.6", use_errno=True)
ifd = libc.inotify_init1(0x800 | 0x80000)
libc.inotify_add_watch(ifd, d.encode(), 0x100 | 0x80 | 0x08)
while time.time() < deadline:
    if os.path.exists(sock): sys.exit(0)
    r, _, _ = select.select([ifd], [], [], max(0.05, min(1.0, deadline - time.time())))
    if r:
        try: os.read(ifd, 4096)
        except OSError: pass
sys.exit(1)
`.trim();
  const r = await sshRun(`python3 -c ${shQuote(py)} ${shQuote(sockPath)} ${shQuote(stateDir)} ${Math.max(1, timeoutS)}`, { capture: true });
  return (r.status ?? 1) === 0;
}

async function openark(args: string[]): Promise<void> {
  // Build output goes to stderr: `--json` stdout stays clean.
  const p = Bun.spawn([process.execPath, OPENARK, ...args], { stdout: "pipe", stderr: "pipe" });
  const pump = async (s: ReadableStream<Uint8Array>) => {
    for await (const chunk of s) process.stderr.write(chunk);
  };
  await Promise.all([pump(p.stdout), pump(p.stderr)]);
  const code = await p.exited;
  if (code !== 0) throw new SimRpcError("harness", "build", `openark ${args.join(" ")} exited ${code}`);
}

/** Builds and installs this checkout's livemods + modharness onto the testmap, then waits for `sim.sock`. */
export async function stageHarness(testmap: string, st?: HarnessState): Promise<void> {
  const s = st ?? (await harnessState(testmap));
  if (!s.known) throw new SimRpcError("harness", "testmap", `testmap '${testmap}' is not in the registry: openark vps testmap up ${testmap} --owner <you>`);
  if (!s.running) throw new SimRpcError("harness", "testmap", `testmap '${testmap}' is not running: openark vps testmap up ${testmap} --owner <you>`);
  const t0 = performance.now();
  process.stderr.write(`[sim] ${testmap} has no sim.sock: staging this checkout's modharness (+ livemods chained behind it)\n`);
  await openark(["vps", "build", "livemods", "--release", "--install-to", `${s.dir}/liblivemods.real.so`]);
  await openark(["vps", "build", "modharness", "--release", "--install-to", s.livemodsSo]);
  if (!(await waitForRemoteSimSock(testmap, 90))) {
    throw new SimRpcError("harness", "wait_sim_sock", `staged ${s.livemodsSo}, but arkfix did not load it within 90 s (see the testmap log for 'modharness')`);
  }
  process.stderr.write(`[sim] sim harness up on ${testmap} in ${Math.round((performance.now() - t0) / 1000)} s\n`);
}

/** A client for a testmap's `sim.sock`, staging the harness first when the testmap has none. */
export async function connectTestmap(opts: { testmap?: string | null; socket?: string | null; stage?: boolean }): Promise<SimClient> {
  const { testmap, socket } = opts;
  if (!testmap && !socket) throw new SimRpcError("connect", "args", "pass --testmap <name> or --socket <path>");
  if (testmap && !socket && process.platform === "win32" && !(await waitForRemoteSimSock(testmap, 5))) {
    const st = await harnessState(testmap);
    if (opts.stage === false) {
      throw new SimRpcError("connect", "wait_sim_sock", `${testmap} has no sim.sock (${st.running ? "running" : "not running"}); drop --no-stage to stage the harness`);
    }
    await stageHarness(testmap, st);
  }
  return SimClient.connect({ testmap: testmap ?? undefined, socket: socket ?? undefined });
}
