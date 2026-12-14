// Jon's own ARK, seen from the accept rig: is it running, and the moments it starts and exits.
//
// The rig logs in with Jon's Steam account. Its joins fail while his ARK runs: password and mods accepted,
// then ConnectionTimeout "PC: NoPC" (Ragnarok and Aberration, Dec 13 2026, Jon in the world on The Island).
// So join scenarios defer while any ShooterGame.exe outside the rig runs, and the watcher (watch.ts) runs
// them when his game closes. Presence (foreground + last input, rig path excluded) says whether he is at it;
// only a process existing never does — on Dec 13 the open pid was the rig's own stuck ARK. Everything here
// only reads his process; nothing starts, stops or drives it.
//
// Events, no polling: exit is a process-handle wait (`Wait-Process`), starts are a WMI
// __InstanceCreationEvent subscription on ShooterGame.exe (no admin needed; WMI checks once a second).
import { join } from "node:path";
import * as rig from "./rig.ts";

export type JonArk = { pids: number[]; map: string | null; presence?: "active" | "idle-open" | "closed" };

/**
 * Jon's ARK presence via the 4th Wall `presence` tool (foreground + last input), excluding the rig's own tree.
 * On 2026-12-13 the pid agents waited on (15960) was the rig's stuck ARK itself; `presence` alone would have
 * called it idle-open, so the rig path is excluded and only Jon's instance counts. Null when presence is absent.
 */
export function jonPresence(): { state: "active" | "idle-open" | "closed"; pids: number[] } | null {
  try {
    const rigHome = rig.rigHome.toLowerCase();
    const out = Bun.spawnSync(["presence", "ark", "--json", "--exclude-path", rigHome], { stdout: "pipe", stderr: "pipe" });
    if (out.exitCode !== 0) return null;
    const r = JSON.parse(out.stdout.toString()) as { state: "active" | "idle-open" | "closed"; pids: number[] };
    return { state: r.state, pids: r.pids ?? [] };
  } catch {
    return null;
  }
}

/** Jon's ARK when it runs (every ShooterGame.exe not started from the rig), with the map his agent pipe reports. */
export function jonArk(): JonArk | null {
  const pids = rig.jonPids();
  if (!pids.length) return null;
  let map: string | null = null;
  try {
    const st = JSON.parse(rig.openark(["game", "state", "--pid", String(pids[0]), "--timeout", "5", "--json"])) as { state?: { map?: string; server?: string } };
    map = st.state?.map ?? st.state?.server ?? null;
  } catch {}
  const p = jonPresence();
  return { pids, map, presence: p?.state };
}

/** The one-line reason a Steam scenario cannot run now, or null when the account is free. */
export function steamInUse(jon: JonArk | null): string | null {
  if (!jon) return null;
  const where = jon.presence === "active" ? `Jon is at it (pid ${jon.pids.join(", ")})` : `Jon's ARK open but not foreground (pid ${jon.pids.join(", ")})`;
  return `deferred: Steam account in use (${where}${jon.map ? ` on ${jon.map}` : ""}); it runs when his game closes (bun tools/accept/watch.ts start)`;
}

/** Parse one `pid|path` line from the start watcher: Jon's start, any rig slot's start (ignored), or noise. */
export function parseStart(line: string, rigExe: string | string[]): { pid: number; jon: boolean } | null {
  const m = line.trim().match(/^(\d+)\|(.*)$/);
  if (!m) return null;
  const path = m[2]!.trim().toLowerCase();
  if (path === "<exited>") return { pid: Number(m[1]), jon: false };
  const rigPaths = (Array.isArray(rigExe) ? rigExe : [rigExe]).map((p) => p.toLowerCase());
  // An unreadable path (elevated process) counts as Jon's: stopping the rig for nothing is the safe mistake.
  const isRig = Boolean(path) && rigPaths.some((rp) => path === rp || path.startsWith(`${rp}\\`));
  return { pid: Number(m[1]), jon: !isRig };
}

const START_PS = `
$q = "SELECT * FROM __InstanceCreationEvent WITHIN 1 WHERE TargetInstance ISA 'Win32_Process' AND TargetInstance.Name = 'ShooterGame.exe'"
Register-CimIndicationEvent -Query $q -SourceIdentifier openark-ark-start | Out-Null
[Console]::Out.WriteLine('ready'); [Console]::Out.Flush()
while ($true) {
  $e = Wait-Event -SourceIdentifier openark-ark-start
  Remove-Event -EventIdentifier $e.EventIdentifier
  $p = $e.SourceEventArgs.NewEvent.TargetInstance
  $path = $p.ExecutablePath
  # At process birth the path can be unreadable for a beat (the rig launch's second
  # ShooterGame pid read as Jon's, Dec 13: rig 23744 vs false "Jon" 38092); retry briefly.
  for ($i = 0; $i -lt 10 -and -not $path; $i++) {
    Start-Sleep -Milliseconds 200 # watch-run: ok - bounded retry until the OS publishes the new process path
    $path = (Get-Process -Id $p.ProcessId -ErrorAction SilentlyContinue).Path
  }
  # The rig game spawns a child ShooterGame whose own path never resolves (Dec 13 birth
  # probe: child of the rig exe, path empty after 3 s). Classify it by its parent's path:
  # a rig parent means ours, a Jon parent would still read as Jon's.
  if (-not $path) {
    $path = (Get-CimInstance Win32_Process -Filter "ProcessId=$($p.ParentProcessId)" -ErrorAction SilentlyContinue).ExecutablePath
  }
  # A start that already exited holds no Steam login. A rig ARK crashing at birth (Dec 14 night: every 1-3 min)
  # left no readable path and read as "Jon started ARK", which stopped and relaunched the rig in a loop.
  if (-not $path -and -not (Get-Process -Id $p.ProcessId -ErrorAction SilentlyContinue)) { $path = '<exited>' }
  [Console]::Out.WriteLine("$($p.ProcessId)|$path"); [Console]::Out.Flush()
}`;

export type ArkStarts = {
  /** Resolves once the subscription is live: a start after this is never missed. */
  ready: Promise<void>;
  /** The pid of the next ARK Jon starts after this call. */
  nextJon: () => Promise<number>;
  stop: () => void;
};

/** Subscribe to ShooterGame.exe starts. Any rig slot's starts (under rigHome) are dropped. */
export function arkStarts(): ArkStarts {
  const rigExes = [rig.rigHome, ...rig.allSlotPaths().map((sp) => join(sp.win64, "ShooterGame.exe"))];
  const p = Bun.spawn(["powershell", "-NoProfile", "-NonInteractive", "-Command", START_PS], { stdin: "ignore", stdout: "pipe", stderr: "pipe" });
  let waiters: ((pid: number) => void)[] = [];
  let isReady: () => void = () => {};
  let failReady: (e: Error) => void = () => {};
  const ready = new Promise<void>((res, rej) => ((isReady = res), (failReady = rej)));
  void (async () => {
    const dec = new TextDecoder();
    let buf = "";
    for await (const chunk of p.stdout as unknown as AsyncIterable<Uint8Array>) {
      buf += dec.decode(chunk, { stream: true });
      let i;
      while ((i = buf.indexOf("\n")) >= 0) {
        const line = buf.slice(0, i);
        buf = buf.slice(i + 1);
        if (line.trim() === "ready") isReady();
        const s = parseStart(line, rigExes);
        if (!s?.jon) continue;
        const w = waiters;
        waiters = [];
        for (const f of w) f(s.pid);
      }
    }
    failReady(new Error(`the ShooterGame start watcher exited (${await p.exited}): ${(await new Response(p.stderr).text()).trim().slice(-400)}`));
  })();
  return {
    ready,
    nextJon: () => new Promise<number>((res) => waiters.push(res)),
    stop: () => p.kill(),
  };
}

/** Resolves when every pid has exited (a handle wait in PowerShell, not a poll). */
export async function waitExit(pids: number[]): Promise<void> {
  if (!pids.length) return;
  const p = Bun.spawn(["powershell", "-NoProfile", "-NonInteractive", "-Command", `Wait-Process -Id ${pids.join(",")} -ErrorAction SilentlyContinue`], {
    stdin: "ignore",
    stdout: "ignore",
    stderr: "ignore",
  });
  await p.exited;
}
