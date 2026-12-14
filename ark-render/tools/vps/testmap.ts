// VPS testmap leases, auto-reaping of expired/owner-dead testmaps, host systemd timer, and enriched listing.
//
// Invariants (Stage 73):
// - `openark vps testmap up <name>` REQUIRES `--owner <who>` and enforces `--ttl <sec>` (default 2 h, max 2 h).
// - Every `up` writes both a host lease (`/srv/ark/testmaps/<name>/lease.json`) and a local lease
//   (`%LOCALAPPDATA%\OpenARK-accept\testmaps\<name>.json`), and arms a host systemd `--user` timer
//   (`ark-test-expire-<name>.timer`) so the VPS stops the testmap automatically even if this PC disconnects.
// - Every `testmap list` and `testmap up` reaps any expired or owner-dead testmaps automatically before acting.
// - `openark vps testmap list [--json]` prints owner, branch, age and expiry for every testmap.
import { ARK_BIN, shQuote, sshExec, sshRun } from "../lib/ssh.ts";
import { runBuild } from "./build.ts";
import { cmdTestmapDev } from "./testmap-dev.ts";
import {
  defaultRigHome,
  findReapableTestmaps,
  formatDuration,
  formatHeldMessage,
  isPidAlive,
  LeaseHeldError,
  listTestmapLeases,
  planTestmapUp,
  readTestmapLease,
  recordTestmapLease,
  releaseTestmapLease,
  TESTMAP_MAX_TTL_S,
  testmapLeaseState,
  type TestmapLeaseRecord,
} from "../../../tools/accept/lease.ts";

const VALID_NAME_RE = /^[A-Za-z0-9_-]{1,32}$/;
export const HOST_REAPER_UNIT = "ark-testmap-reaper";
/** Estimated RAM footprint per isolated ASE testmap on the VPS (~4 GiB each). */
export const VPS_TESTMAP_EST_RAM_GIB = 4;
/** Hard floor for VPS available RAM after starting a new testmap (protects live maps Jon plays on). */
export const VPS_MIN_FREE_RAM_AFTER_GIB = 8;
/** Minimum available RAM required before starting a new testmap (8 + 4 = 12 GiB). */
export const VPS_MIN_AVAIL_RAM_BEFORE_GIB = VPS_MIN_FREE_RAM_AFTER_GIB + VPS_TESTMAP_EST_RAM_GIB;

export class VpsRamLowError extends Error {
  constructor(message: string) {
    super(message);
    this.name = "VpsRamLowError";
  }
}

export interface VpsMemInfo {
  availableMiB: number;
  totalMiB: number;
  swapUsedMiB: number;
}

export function assertTestmapName(name: string): string {
  if (!VALID_NAME_RE.test(name)) {
    throw new Error(`invalid testmap name '${name}' (1..32 ASCII letters, digits, '-' or '_')`);
  }
  return name;
}

/** Remote Python reaper body shared by `list`/`up` on-demand reaps and the host systemd periodic timer. */
export function buildReaperPythonSource(): string {
  return `import json, os, subprocess, sys, time
from datetime import datetime, timezone

ARK_BIN = ${JSON.stringify(ARK_BIN)}
ROOT = "/srv/ark/testmaps"
REG_PATH = os.path.join(ROOT, "registry.json")
MAX_UNLEASED_AGE_S = ${TESTMAP_MAX_TTL_S}
NOW = time.time()

def parse_iso(s):
    if not s:
        return None
    try:
        return datetime.fromisoformat(s.replace("Z", "+00:00")).timestamp()
    except Exception:
        return None

def load_json(p):
    try:
        with open(p, "r", encoding="utf-8") as f:
            return json.load(f)
    except Exception:
        return None

def stop_testmap(name, reason="reaped"):
    subprocess.run([ARK_BIN, "testmap", "down", name, "--force", "--reason", f"reaper: {reason}"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    for suffix in (".timer", ".service"):
        subprocess.run(["systemctl", "--user", "stop", f"ark-test-expire-{name}{suffix}"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        subprocess.run(["systemctl", "--user", "reset-failed", f"ark-test-expire-{name}{suffix}"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    lp = os.path.join(ROOT, name, "lease.json")
    try:
        os.remove(lp)
    except FileNotFoundError:
        pass

def reap(extra_names):
    reg = load_json(REG_PATH) or {"maps": {}}
    maps = reg.get("maps") or {}
    reaped = []
    seen = set()
    for name in extra_names:
        if name in seen:
            continue
        seen.add(name)
        if name in maps or os.path.exists(os.path.join(ROOT, name, "lease.json")):
            stop_testmap(name, "owner process gone or local lease expired")
            reaped.append({"name": name, "reason": "owner_dead_or_expired_local"})
    for name, entry in list(maps.items()):
        if name in seen:
            continue
        lp = os.path.join(ROOT, name, "lease.json")
        lease = load_json(lp)
        reason = None
        if lease:
            exp = parse_iso(lease.get("expires"))
            if exp is not None and exp <= NOW:
                reason = f"expired at {lease.get('expires')} (owner={lease.get('owner')})"
        else:
            created = entry.get("created_unix") or 0
            if created and (NOW - float(created)) >= MAX_UNLEASED_AGE_S:
                reason = f"unleased age {int(NOW - float(created))}s >= {MAX_UNLEASED_AGE_S}s"
        if reason:
            stop_testmap(name, reason)
            reaped.append({"name": name, "reason": reason})
    return reaped
`;
}

/** Remote shell command that writes `/srv/ark/testmaps/<name>/lease.json` and arms `ark-test-expire-<name>.timer`. */
export function buildRemoteLeaseArmScript(lease: TestmapLeaseRecord, ttlS: number): string {
  const name = assertTestmapName(lease.name);
  const leaseDir = `/srv/ark/testmaps/${name}`;
  const leasePath = `${leaseDir}/lease.json`;
  const timerUnit = `ark-test-expire-${name}`;
  const jsonB64 = Buffer.from(`${JSON.stringify(lease, null, 2)}\n`, "utf8").toString("base64");
  const expireCmd = `${shQuote(ARK_BIN)} testmap down ${shQuote(name)} --force --reason ${shQuote(`lease of ${lease.owner} expired (host timer)`)}; rm -f ${shQuote(leasePath)}`;
  return [
    `set -euo pipefail`,
    `mkdir -p ${shQuote(leaseDir)}`,
    `printf '%s' ${shQuote(jsonB64)} | base64 -d > ${shQuote(`${leasePath}.tmp`)}`,
    `mv -f ${shQuote(`${leasePath}.tmp`)} ${shQuote(leasePath)}`,
    `systemctl --user stop ${shQuote(`${timerUnit}.timer`)} ${shQuote(`${timerUnit}.service`)} 2>/dev/null || true`,
    `systemctl --user reset-failed ${shQuote(`${timerUnit}.timer`)} ${shQuote(`${timerUnit}.service`)} 2>/dev/null || true`,
    `systemd-run --user --quiet --collect --unit=${shQuote(timerUnit)} --on-active=${Math.max(1, Math.ceil(ttlS))}s /bin/sh -c ${shQuote(expireCmd)}`,
  ].join("\n");
}

/** Remote shell command that cancels `ark-test-expire-<name>.timer` and removes `/srv/ark/testmaps/<name>/lease.json`. */
export function buildRemoteLeaseClearScript(name: string): string {
  const safe = assertTestmapName(name);
  const timerUnit = `ark-test-expire-${safe}`;
  return [
    `systemctl --user stop ${shQuote(`${timerUnit}.timer`)} ${shQuote(`${timerUnit}.service`)} 2>/dev/null || true`,
    `systemctl --user reset-failed ${shQuote(`${timerUnit}.timer`)} ${shQuote(`${timerUnit}.service`)} 2>/dev/null || true`,
    `rm -f ${shQuote(`/srv/ark/testmaps/${safe}/lease.json`)}`,
  ].join("\n");
}

/** Remote shell command that installs + enables the periodic 5-minute host reaper timer (`ark-testmap-reaper.timer`). */
export function buildInstallHostReaperScript(): string {
  const py = `${buildReaperPythonSource()}
if __name__ == "__main__":
    for item in reap([]):
        print(f"reaped {item['name']}: {item['reason']}")
`;
  const pyB64 = Buffer.from(py, "utf8").toString("base64");
  const scriptPath = "/srv/ark/testmaps/reaper.py";
  const unitDir = "$HOME/.config/systemd/user";
  const serviceUnit = `[Unit]
Description=OpenARK expired testmap reaper

[Service]
Type=oneshot
ExecStart=/usr/bin/python3 ${scriptPath}
`;
  const timerUnit = `[Unit]
Description=Run OpenARK expired testmap reaper every 5 minutes

[Timer]
OnBootSec=2min
OnUnitActiveSec=5min
Persistent=true

[Install]
WantedBy=timers.target
`;
  return [
    `set -euo pipefail`,
    `mkdir -p /srv/ark/testmaps "${unitDir}"`,
    `printf '%s' ${shQuote(pyB64)} | base64 -d > ${shQuote(`${scriptPath}.tmp`)}`,
    `chmod 0755 ${shQuote(`${scriptPath}.tmp`)} && mv -f ${shQuote(`${scriptPath}.tmp`)} ${shQuote(scriptPath)}`,
    `cat > "${unitDir}/${HOST_REAPER_UNIT}.service" <<'EOF'\n${serviceUnit}EOF`,
    `cat > "${unitDir}/${HOST_REAPER_UNIT}.timer" <<'EOF'\n${timerUnit}EOF`,
    `systemctl --user daemon-reload`,
    `systemctl --user enable --now ${shQuote(`${HOST_REAPER_UNIT}.timer`)}`,
  ].join("\n");
}

/** Remote shell command that reaps expired/extra testmaps and prints JSON for VPS RAM + remaining testmaps + leases. */
export function buildRemoteReapAndListScript(extraReapNames: string[]): string {
  const namesJson = JSON.stringify(extraReapNames.map(assertTestmapName));
  const py = `${buildReaperPythonSource()}
def read_meminfo():
    vals = {}
    try:
        with open("/proc/meminfo", "r", encoding="utf-8") as f:
            for line in f:
                parts = line.split()
                if len(parts) >= 2:
                    vals[parts[0].rstrip(":")] = int(parts[1])
    except Exception:
        return None
    avail_kb = vals.get("MemAvailable", vals.get("MemFree", 0))
    total_kb = vals.get("MemTotal", 0)
    swap_used_kb = max(0, vals.get("SwapTotal", 0) - vals.get("SwapFree", 0))
    return {
        "available_mib": round(avail_kb / 1024, 1),
        "total_mib": round(total_kb / 1024, 1),
        "swap_used_mib": round(swap_used_kb / 1024, 1),
    }

def unit_rss_mib(unit):
    mc = subprocess.run(["systemctl", "--user", "show", "-p", "MemoryCurrent", "--value", unit], stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True).stdout.strip()
    if mc.isdigit() and int(mc) < (1 << 60):
        return round(int(mc) / (1024 * 1024), 1)
    mp = subprocess.run(["systemctl", "--user", "show", "-p", "MainPID", "--value", unit], stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True).stdout.strip()
    if mp.isdigit() and int(mp) > 0:
        try:
            with open(f"/proc/{mp}/status", "r", encoding="utf-8") as f:
                for line in f:
                    if line.startswith("VmRSS:"):
                        return round(int(line.split()[1]) / 1024, 1)
        except Exception:
            pass
    return None

extra = ${namesJson}
reaped = reap(extra)
reg = load_json(REG_PATH) or {"maps": {}}
maps = reg.get("maps") or {}
rows = []
for name in sorted(maps.keys()):
    e = maps[name]
    unit = e.get("unit") or f"ark-test-{name}.service"
    st = subprocess.run(["systemctl", "--user", "is-active", unit], stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True).stdout.strip() or "inactive"
    lease = load_json(os.path.join(ROOT, name, "lease.json"))
    rows.append({
        "name": name,
        "state": st,
        "owner": (lease or {}).get("owner") or e.get("owner") or "unknown",
        "branch": (lease or {}).get("branch"),
        "map": e.get("map") or (lease or {}).get("map") or "-",
        "game_port": e.get("game_port") or 0,
        "query_port": e.get("query_port") or 0,
        "rcon_port": e.get("rcon_port") or 0,
        "unit": unit,
        "created_unix": e.get("created_unix") or 0,
        "rss_mib": unit_rss_mib(unit) if st in ("active", "activating") else None,
        "lease": lease,
    })
print(json.dumps({"reaped": reaped, "mem": read_meminfo(), "rows": rows}))
`;
  const pyB64 = Buffer.from(py, "utf8").toString("base64");
  return `printf '%s' ${shQuote(pyB64)} | base64 -d | python3 -`;
}

/**
 * Remote event-driven RAM waiter (zero polling): blocks in kernel `select()` on Linux inotify
 * watching `/srv/ark/testmaps` for testmap down/reap events (and wakes at earliest lease expiry)
 * until VPS MemAvailable >= `minAvailMiB` (default 12 GiB = 8 GiB floor + 4 GiB new map).
 */
export function buildRemoteRamWaitScript(
  timeoutS: number = 1800,
  minAvailMiB: number = VPS_MIN_AVAIL_RAM_BEFORE_GIB * 1024,
): string {
  const py = `${buildReaperPythonSource()}
import ctypes, select

MIN_AVAIL_MIB = ${Math.round(minAvailMiB)}
DEADLINE = time.time() + ${Math.max(1, Math.round(timeoutS))}

def effective_avail_mib():
    vals = {}
    with open("/proc/meminfo", "r", encoding="utf-8") as f:
        for line in f:
            p = line.split()
            if len(p) >= 2:
                vals[p[0].rstrip(":")] = int(p[1])
    av = vals.get("MemAvailable", vals.get("MemFree", 0)) / 1024.0
    reg = load_json(REG_PATH) or {"maps": {}}
    pending = 0.0
    est_mib = ${VPS_TESTMAP_EST_RAM_GIB * 1024}
    for name, entry in (reg.get("maps") or {}).items():
        unit = entry.get("unit") or f"ark-test-{name}.service"
        st = subprocess.run(["systemctl", "--user", "is-active", unit], stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True).stdout.strip()
        if st not in ("active", "activating"):
            continue
        mc = subprocess.run(["systemctl", "--user", "show", "-p", "MemoryCurrent", "--value", unit], stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True).stdout.strip()
        rss = (int(mc) / (1024.0 * 1024.0)) if (mc.isdigit() and int(mc) < (1 << 60)) else 0.0
        if rss < est_mib:
            pending += (est_mib - rss)
    return av - pending

def next_expiry():
    reg = load_json(REG_PATH) or {"maps": {}}
    soonest = DEADLINE
    for name, entry in (reg.get("maps") or {}).items():
        lease = load_json(os.path.join(ROOT, name, "lease.json"))
        exp = parse_iso((lease or {}).get("expires"))
        if exp is None:
            created = entry.get("created_unix") or 0
            if created:
                exp = float(created) + MAX_UNLEASED_AGE_S
        if exp is not None and exp < soonest:
            soonest = exp
    return soonest

libc = ctypes.CDLL("libc.so.6", use_errno=True)
os.makedirs(ROOT, exist_ok=True)
fd = libc.inotify_init1(0o0004000) # IN_NONBLOCK
if fd < 0:
    sys.exit(2)
# IN_CLOSE_WRITE (0x08) | IN_MOVED_TO (0x80) | IN_DELETE (0x200)
libc.inotify_add_watch(fd, ROOT.encode("utf-8"), 0x288)
try:
    while True:
        NOW = time.time()
        reap([])
        av = effective_avail_mib()
        if av >= MIN_AVAIL_MIB:
            print(json.dumps({"ok": True, "available_mib": round(av, 1)}))
            sys.exit(0)
        rem = DEADLINE - time.time()
        if rem <= 0:
            print(json.dumps({"ok": False, "available_mib": round(av, 1)}))
            sys.exit(1)
        wake_in = max(0.5, min(rem, max(0.5, next_expiry() - time.time() + 1.0)))
        ready, _, _ = select.select([fd], [], [], wake_in)
        if ready:
            try:
                os.read(fd, 4096)
            except BlockingIOError:
                pass
finally:
    os.close(fd)
`;
  const pyB64 = Buffer.from(py, "utf8").toString("base64");
  return `printf '%s' ${shQuote(pyB64)} | base64 -d | python3 -`;
}

export interface VpsTestmapRow {
  name: string;
  state: string;
  owner: string;
  branch: string | null;
  map: string;
  gamePort: number;
  queryPort: number;
  rconPort: number;
  unit: string;
  since: string | null;
  expires: string | null;
  ageS: number | null;
  expiresInS: number | null;
  pid: number | null;
  rssMiB: number | null;
}

export interface ReapAndListResult {
  reaped: { name: string; reason: string }[];
  mem: VpsMemInfo | null;
  rows: VpsTestmapRow[];
}

export interface VpsRamCheck {
  ok: boolean;
  availGiB: number;
  afterGiB: number;
  swapUsedGiB: number;
  requiredAvailGiB: number;
  holders: { name: string; owner: string; branch: string | null; rssMiB: number | null; state: string; expiresInS: number | null }[];
  reason?: string;
}

/**
 * Guard VPS RAM before starting a new testmap (~4 GiB each):
 * refuses when `availableGiB - 4 < 8` GiB (i.e. < 12 GiB available), naming every testmap holding RAM and its owner.
 * Re-upping an already-active testmap does not add another 4 GiB.
 */
export function checkVpsTestmapRam(
  mem: VpsMemInfo | null,
  rows: VpsTestmapRow[],
  targetName: string,
  estMapGiB: number = VPS_TESTMAP_EST_RAM_GIB,
  minAfterGiB: number = VPS_MIN_FREE_RAM_AFTER_GIB,
): VpsRamCheck {
  const requiredAvailGiB = minAfterGiB + estMapGiB;
  const activeHolders = rows
    .filter((r) => r.state === "active" || r.state === "activating" || r.state === "online" || r.rssMiB !== null)
    .map((r) => ({ name: r.name, owner: r.owner, branch: r.branch, rssMiB: r.rssMiB, state: r.state, expiresInS: r.expiresInS }));
  if (!mem) {
    return { ok: true, availGiB: NaN, afterGiB: NaN, swapUsedGiB: NaN, requiredAvailGiB, holders: activeHolders };
  }
  const availGiB = mem.availableMiB / 1024;
  const swapUsedGiB = mem.swapUsedMiB / 1024;
  const alreadyUp = rows.some((r) => r.name === targetName && (r.state === "active" || r.state === "online"));
  // Reserve the unallocated headroom of other testmaps still booting (RSS < 4 GiB) so a burst of
  // simultaneous starts cannot all pass the check at 0.7 GiB RSS and then OOM/swap the box 60 s later.
  let pendingGiB = 0;
  for (const h of activeHolders) {
    if (h.name === targetName) continue;
    const rssGiB = h.rssMiB !== null ? h.rssMiB / 1024 : 0;
    if (rssGiB < estMapGiB) pendingGiB += estMapGiB - rssGiB;
  }
  const effectiveAvailGiB = availGiB - pendingGiB;
  const afterGiB = alreadyUp ? effectiveAvailGiB : effectiveAvailGiB - estMapGiB;
  if (afterGiB >= minAfterGiB) {
    return { ok: true, availGiB, afterGiB, swapUsedGiB, requiredAvailGiB, holders: activeHolders };
  }
  const holderList = activeHolders.length
    ? activeHolders
        .map((h) => {
          const who = h.branch ? `${h.owner}/${h.branch}` : h.owner;
          const memStr = h.rssMiB !== null ? `${(h.rssMiB / 1024).toFixed(1)} GiB` : h.state;
          const expStr = h.expiresInS !== null && h.expiresInS > 0 ? `, expires in ${formatDuration(h.expiresInS)}` : "";
          return `${h.name} (owner=${who}, ${memStr}${expStr})`;
        })
        .join(", ")
    : "no managed testmaps (RAM held by live maps/host)";
  const pendingNote = pendingGiB >= 0.5 ? ` (${pendingGiB.toFixed(1)} GiB reserved for booting testmaps)` : "";
  const reason =
    `VPS RAM too low for testmap '${targetName}': ${availGiB.toFixed(1)} GiB available${pendingNote} (swap used ${swapUsedGiB.toFixed(1)} GiB); ` +
    `+${estMapGiB} GiB would drop to ${afterGiB.toFixed(1)} GiB (< ${minAfterGiB} GiB floor). ` +
    `Holding RAM: ${holderList}. Pass --wait to wait by event until a testmap stops.`;
  return { ok: false, availGiB, afterGiB, swapUsedGiB, requiredAvailGiB, holders: activeHolders, reason };
}

/** Server libraries a testmap loads from its own folder, and the `ark testmap up` flag that picks each. */
export const TESTMAP_LIBS = [
  { flag: "--arkfix", file: "libarkfix.so" },
  { flag: "--livemods", file: "liblivemods.so" },
] as const;

/** The library each `--arkfix`/`--livemods` in `up` args asks for (absent: the host picks its default). */
export function requestedTestmapLibs(args: string[]): Record<string, string> {
  const out: Record<string, string> = {};
  for (const { flag, file } of TESTMAP_LIBS) {
    const i = args.indexOf(flag);
    if (i >= 0 && args[i + 1]) out[file] = args[i + 1]!;
  }
  return out;
}

/**
 * Bash that prints `LIB <file> <sha of the testmap's copy|missing> <sha of the requested file|missing|->`.
 * Before boot it shows a requested file is missing; after boot, which build the testmap loads.
 */
export function testmapLibScript(name: string, requested: Record<string, string>): string {
  const dir = `/srv/ark/testmaps/${assertTestmapName(name)}`;
  const sha = (p: string) => `$( [ -f ${shQuote(p)} ] && sha256sum ${shQuote(p)} | cut -c1-64 || echo missing)`;
  return TESTMAP_LIBS.map(({ file }) => `echo "LIB ${file} ${sha(`${dir}/${file}`)} ${requested[file] ? sha(requested[file]!) : "-"}"`).join("\n");
}

/**
 * Reads `testmapLibScript` output. `booted` checks the testmap's own copies too. Dec 13: a
 * testmap booted a stale libarkfix.so because the requested one was not there, and nothing said so.
 */
export function testmapLibVerdict(out: string, requested: Record<string, string>, booted: boolean): { lines: string[]; errors: string[] } {
  const lines: string[] = [];
  const errors: string[] = [];
  for (const m of out.matchAll(/^LIB (\S+) (\S+) (\S+)$/gm)) {
    const [, file, copy, want] = m as unknown as [string, string, string, string];
    const asked = requested[file];
    // Git Bash rewrites a `/tmp/x.so` argument into `C:/Users/<you>/AppData/Local/Temp/x.so`.
    if (asked && /^[A-Za-z]:[\\/]/.test(asked)) errors.push(`${file}: ${asked} is a Windows path, not a host path (Git Bash rewrote it: write //tmp/... or set MSYS_NO_PATHCONV=1)`);
    else if (asked && want === "missing") errors.push(`${file}: requested ${asked} does not exist on the host`);
    if (!booted) continue;
    if (copy === "missing") errors.push(`${file}: the testmap has no copy`);
    else if (asked && want !== "missing" && copy !== want) errors.push(`${file}: the testmap loads ${copy.slice(0, 12)}, not the requested ${asked} (${want.slice(0, 12)})`);
    else lines.push(`[testmap] ${file} sha256 ${copy.slice(0, 12)} (${asked ? `requested ${asked}` : "host default"})`);
  }
  return { lines, errors };
}

export function parseRemoteReapAndList(
  stdout: string,
  localLeases: TestmapLeaseRecord[] = [],
  nowMs: number = Date.now(),
): ReapAndListResult {
  const line = stdout.trim().split(/\r?\n/).reverse().find((l) => l.trim().startsWith("{"));
  if (!line) throw new Error(`unexpected testmap list output:\n${stdout.slice(-500)}`);
  const parsed = JSON.parse(line) as {
    reaped?: { name: string; reason: string }[];
    mem?: { available_mib: number; total_mib: number; swap_used_mib: number } | null;
    rows?: {
      name: string;
      state: string;
      owner: string;
      branch?: string | null;
      map: string;
      game_port: number;
      query_port: number;
      rcon_port: number;
      unit: string;
      created_unix: number;
      rss_mib?: number | null;
      lease?: TestmapLeaseRecord | null;
    }[];
  };
  const mem: VpsMemInfo | null = parsed.mem
    ? {
        availableMiB: Number(parsed.mem.available_mib),
        totalMiB: Number(parsed.mem.total_mib),
        swapUsedMiB: Number(parsed.mem.swap_used_mib),
      }
    : null;
  const localByName = new Map(localLeases.map((l) => [l.name, l]));
  const rows: VpsTestmapRow[] = (parsed.rows ?? []).map((r) => {
    const lease = r.lease ?? localByName.get(r.name) ?? null;
    const sinceIso = lease?.since ?? (r.created_unix > 0 ? new Date(r.created_unix * 1000).toISOString() : null);
    const expiresIso = lease?.expires ?? (r.created_unix > 0 ? new Date((r.created_unix + TESTMAP_MAX_TTL_S) * 1000).toISOString() : null);
    const sinceMs = sinceIso ? Date.parse(sinceIso) : NaN;
    const expMs = expiresIso ? Date.parse(expiresIso) : NaN;
    return {
      name: r.name,
      state: r.state,
      owner: lease?.owner ?? r.owner,
      branch: lease?.branch ?? r.branch ?? null,
      map: r.map,
      gamePort: r.game_port,
      queryPort: r.query_port,
      rconPort: r.rcon_port,
      unit: r.unit,
      since: sinceIso,
      expires: expiresIso,
      ageS: Number.isFinite(sinceMs) ? Math.max(0, Math.floor((nowMs - sinceMs) / 1000)) : null,
      expiresInS: Number.isFinite(expMs) ? Math.floor((expMs - nowMs) / 1000) : null,
      pid: lease?.pid ?? null,
      rssMiB: typeof r.rss_mib === "number" ? r.rss_mib : null,
    };
  });
  return { reaped: parsed.reaped ?? [], mem, rows };
}

export function formatTestmapTable(rows: VpsTestmapRow[]): string {
  if (!rows.length) return "No managed testmaps registered. Create one with: openark vps testmap up <name> --owner <you> --ttl 7200";
  const header = `${"NAME".padEnd(16)} ${"STATE".padEnd(10)} ${"OWNER".padEnd(18)} ${"MAP".padEnd(12)} ${"AGE".padEnd(8)} ${"EXPIRES".padEnd(14)} PORTS(G/Q/R)`;
  const lines = rows.map((r) => {
    const age = r.ageS !== null ? formatDuration(r.ageS) : "-";
    const exp = r.expiresInS === null
      ? "-"
      : r.expiresInS <= 0
        ? `expired ${formatDuration(-r.expiresInS)}`
        : `in ${formatDuration(r.expiresInS)}`;
    const owner = r.branch ? `${r.owner}(${r.branch})` : r.owner;
    return `${r.name.padEnd(16)} ${r.state.padEnd(10)} ${owner.slice(0, 18).padEnd(18)} ${r.map.padEnd(12)} ${age.padEnd(8)} ${exp.padEnd(14)} ${r.gamePort}/${r.queryPort}/${r.rconPort}`;
  });
  return [header, ...lines].join("\n");
}

function reapLocalDeadOrExpiredNames(home: string = defaultRigHome()): string[] {
  const reapable = findReapableTestmaps(listTestmapLeases(home));
  for (const item of reapable) {
    console.error(`[testmap-lease] auto-reaping ${item.name} (${item.reason}, owner=${item.lease.owner})`);
    releaseTestmapLease(item.name, home);
  }
  return reapable.map((r) => r.name);
}

export const TESTMAP_USAGE = `usage:
  openark vps testmap up <name> --owner <who> [--ttl <sec, default/max 7200>] [--from-save <Map>] [--sim] [--livemods-from-checkout] [--no-livemods] [--arkfix-mask <hex>] [--wait] [...]
      --from-save TheIsland   start from the live map's save, mods (live-mods.txt) and settings: wild dinos are there from tick 0
      --sim                   modharness (sim.sock, rcon-exec) chaining livemods as liblivemods.real.so; both from this checkout
      --livemods-from-checkout  this checkout's livemods instead of the live map's copy
      --arkfix|--livemods <so>  a host path under /srv/ark (the panel cannot see /tmp)
      every panel flag: openark vps cmd /srv/ark/bin/ark testmap up --help
  openark vps testmap status <name> [--json]        join line + password, ports, tick Hz, arkfix/livemods loaded vs live, mask, lease
  openark vps testmap swap <name> arkfix|livemods [--release] [--so <host .so>] [--handover]   build this checkout, install, print the hot swap
  openark vps testmap logs <name> [-n 200] [--since '10 min ago'] [--grep <re>] [--standby] [--game-log] [--until <re> --timeout <s>]
  openark vps testmap restart <name>                same unit, save, ports and libraries
  openark vps testmap remask <name> <hex|default>   new ARKFIX_MASK, restart in place (no reprovision)
  openark vps testmap fleet <prefix> --owner <who> --masks stock=0,d=default [up args]   one testmap per mask, in parallel
  openark vps testmap renew <name> [--owner <who>] [--ttl 7200]
  openark vps testmap give <name> <blueprint|item-num> [--qty 1] [--quality 0] [--bp] [--player <name|steamid>]
  openark vps testmap snapshot <name> --out <local .ark>   SaveWorld, wait for the save to land, download it
  openark vps testmap reclaim <name> [--observe 15]  one arkfix cold-page pass now (measurement only)
  openark vps testmap down <name> [--owner <who>] [--purge] [--force]
  openark vps testmap list [--json] | hold <name> [up options] | install-reaper`;

/** Splits `--sim` and `--livemods-from-checkout` out of up args; the rest go to `ark testmap up`. */
export function stripLocalUpFlags(args: string[]): { sim: boolean; fromCheckout: boolean; rest: string[] } {
  return {
    sim: args.includes("--sim"),
    fromCheckout: args.includes("--livemods-from-checkout"),
    rest: args.filter((a) => a !== "--sim" && a !== "--livemods-from-checkout"),
  };
}

/** A library override the panel cannot read: its systemd unit has a private /tmp (Dec 14: a testmap booted with neither library). */
export function privateTmpOverride(args: string[]): string | null {
  for (const flag of ["--arkfix", "--livemods"]) {
    const i = args.indexOf(flag);
    if (i >= 0 && args[i + 1] && /^\/(?:var\/)?tmp\//.test(args[i + 1]!)) return `${flag} ${args[i + 1]}`;
  }
  return null;
}

/**
 * Builds what `--sim` / `--livemods-from-checkout` ask for into the testmap's folder and returns the
 * `--livemods` file to boot. `--sim`: modharness from this checkout loads as liblivemods.so and chains
 * `liblivemods.real.so` (this checkout's livemods, or the live map's with neither flag).
 */
async function stageCheckoutLibs(name: string, map: string, sim: boolean, fromCheckout: boolean): Promise<string | null> {
  const dir = `/srv/ark/testmaps/${name}`;
  if (sim) {
    if (fromCheckout) {
      const rc = await runBuild(["livemods", "--fast", "--install-to", `${dir}/liblivemods.real.so`]);
      if (rc !== 0) throw new Error(`testmap up ${name}: livemods build failed`);
    } else {
      // Without a real.so the chain falls back to /srv/ark/bin's livemods, which only changes on a panel release.
      const live = `/srv/ark/maps/${map}/liblivemods.so`;
      const r = await sshRun(`set -e; mkdir -p ${shQuote(dir)}; src=${shQuote(live)}; [ -f "$src" ] || src=/srv/ark/bin/liblivemods.so; cp "$src" ${shQuote(`${dir}/liblivemods.real.so.new`)}; mv -f ${shQuote(`${dir}/liblivemods.real.so.new`)} ${shQuote(`${dir}/liblivemods.real.so`)}; echo "[testmap] chained livemods: $src"`);
      if (r.status !== 0) throw new Error(`testmap up ${name}: could not stage the live map's livemods`);
    }
    const rc = await runBuild(["modharness", "--fast", "--install-to", `${dir}/staged/`]);
    if (rc !== 0) throw new Error(`testmap up ${name}: modharness build failed`);
    return `${dir}/staged/libmodharness.so`;
  }
  if (fromCheckout) {
    const rc = await runBuild(["livemods", "--fast", "--install-to", `${dir}/staged/`]);
    if (rc !== 0) throw new Error(`testmap up ${name}: livemods build failed`);
    return `${dir}/staged/liblivemods.so`;
  }
  return null;
}

/** Run `openark vps testmap <up|down|list|status|hold|install-reaper> ...` with lease enforcement and reaping. */
/**
 * Why `renew` must refuse, or null: a lease lives as long as its testmap's test, so only its own
 * owner extends it (2 h at most from now), and only while the testmap is still leased.
 */
export function renewRefusal(host: TestmapLeaseRecord | null, owner: string | undefined, nowMs: number): string | null {
  if (!owner) return "renew needs --owner <who>";
  if (!host) return "no host lease (testmap down or never leased)";
  if (host.owner !== owner) return `leased by ${host.owner}, not ${owner}`;
  if (Date.parse(host.expires) <= nowMs) return `lease already expired at ${host.expires}`;
  return null;
}

export async function cmdTestmap(args: string[]): Promise<void> {
  const sub = args[0] ?? "list";
  const home = defaultRigHome();

  if (sub === "-h" || sub === "--help" || (sub === "up" && (args[1] === "--help" || args[1] === "-h"))) {
    console.log(TESTMAP_USAGE);
    return;
  }

  const dev = await cmdTestmapDev(sub, args.slice(1));
  if (dev !== null) process.exit(dev);

  if (sub === "install-reaper") {
    const r = await sshRun(buildInstallHostReaperScript());
    process.exit(r.status ?? 1);
  }

  if (sub === "list") {
    const json = args.includes("--json");
    const extraReap = reapLocalDeadOrExpiredNames(home);
    const out = sshExec(buildRemoteReapAndListScript(extraReap), { capture: true });
    const stdout = String(out.stdout ?? "");
    const stderr = String(out.stderr ?? "");
    if ((out.status ?? 1) !== 0) {
      throw new Error(`testmap list failed (${out.status}): ${(stderr || stdout).trim().slice(-400)}`);
    }
    const parsed = parseRemoteReapAndList(stdout, listTestmapLeases(home));
    for (const r of parsed.reaped) {
      releaseTestmapLease(r.name, home);
      if (!json) console.error(`[testmap-lease] auto-stopped ${r.name}: ${r.reason}`);
    }
    if (json) console.log(JSON.stringify(parsed, null, 2));
    else console.log(formatTestmapTable(parsed.rows));
    return;
  }

  if (sub === "up") {
    const local = stripLocalUpFlags(args);
    const plan = planTestmapUp(local.rest, { home });
    assertTestmapName(plan.name);
    const tmpOverride = privateTmpOverride(plan.forwardedArgs);
    if (tmpOverride) throw new Error(`testmap up ${plan.name} refused: ${tmpOverride} is in /tmp, which the panel cannot see (systemd PrivateTmp); put it under /srv/ark/testmaps/${plan.name}/ (openark vps put <file> /srv/ark/testmaps/${plan.name}/)`);
    if ((local.sim || local.fromCheckout) && plan.forwardedArgs.includes("--livemods")) throw new Error("--sim/--livemods-from-checkout pick livemods themselves; drop --livemods");
    if (plan.takeoverNote) console.error(`[testmap-lease] ${plan.takeoverNote}`);

    // Reap any expired or owner-dead testmaps on the host before starting a new one.
    const extraReap = reapLocalDeadOrExpiredNames(home).filter((n) => n !== plan.name);
    try {
      const reapOut = sshExec(buildRemoteReapAndListScript(extraReap), { capture: true });
      const reapStdout = String(reapOut.stdout ?? "");
      const reapStderr = String(reapOut.stderr ?? "");
      if ((reapOut.status ?? 1) !== 0) throw new Error((reapStderr || reapStdout).trim().slice(-300));
      const parsed = parseRemoteReapAndList(reapStdout, listTestmapLeases(home));
      for (const r of parsed.reaped) {
        releaseTestmapLease(r.name, home);
        console.error(`[testmap-lease] auto-stopped ${r.name}: ${r.reason}`);
      }
      // Also check if another machine's active host lease holds `plan.name`.
      const hostRow = parsed.rows.find((r) => r.name === plan.name);
      if (hostRow && hostRow.expiresInS !== null && hostRow.expiresInS > 0 && !plan.force && hostRow.owner !== plan.owner) {
        throw new LeaseHeldError(
          formatHeldMessage({
            name: hostRow.name,
            owner: hostRow.owner,
            branch: hostRow.branch ?? "unknown",
            since: hostRow.since ?? "?",
            expires: hostRow.expires ?? "?",
          }),
          [],
        );
      }
      // Guard VPS RAM (~4 GiB per new map; never drop below 8 GiB free while live maps run).
      const ram = checkVpsTestmapRam(parsed.mem, parsed.rows, plan.name);
      if (!ram.ok) {
        if (!plan.forwardedArgs.includes("--wait")) {
          throw new VpsRamLowError(ram.reason!);
        }
        console.error(`[testmap-ram] ${ram.reason}`);
        console.error(`[testmap-ram] waiting by event (inotify on /srv/ark/testmaps) until >= ${ram.requiredAvailGiB} GiB is available...`);
        const waitRes = await sshRun(buildRemoteRamWaitScript(1800, ram.requiredAvailGiB * 1024));
        if ((waitRes.status ?? 1) !== 0) {
          throw new VpsRamLowError(`timed out waiting for VPS RAM: ${ram.reason}`);
        }
      }
    } catch (e) {
      if (e instanceof LeaseHeldError || e instanceof VpsRamLowError) throw e;
      console.error(`[testmap-lease] warning: pre-up reap skipped: ${e instanceof Error ? e.message : String(e)}`);
    }

    if (local.sim || local.fromCheckout) {
      const mi = plan.forwardedArgs.findIndex((a) => a === "--from-save" || a === "--map");
      const staged = await stageCheckoutLibs(plan.name, mi >= 0 ? plan.forwardedArgs[mi + 1]! : "TheIsland", local.sim, local.fromCheckout);
      if (staged) plan.forwardedArgs.push("--livemods", staged);
    }
    // The requested server libraries must exist before boot, and be what the testmap loads after.
    const libs = requestedTestmapLibs(plan.forwardedArgs);
    if (Object.keys(libs).length) {
      const pre = testmapLibVerdict(String((await sshRun(testmapLibScript(plan.name, libs), { capture: true })).stdout), libs, false);
      if (pre.errors.length) throw new Error(`testmap up ${plan.name} refused: ${pre.errors.join("; ")}`);
    }
    const r = await sshRun([ARK_BIN, "testmap", ...plan.forwardedArgs].map(shQuote).join(" "));
    if ((r.status ?? 1) !== 0) process.exit(r.status ?? 1);
    const booted = testmapLibVerdict(String((await sshRun(testmapLibScript(plan.name, libs), { capture: true })).stdout), libs, true);
    for (const l of booted.lines) console.log(l);
    if (booted.errors.length) {
      await sshRun([ARK_BIN, "testmap", "down", plan.name, "--force"].map(shQuote).join(" "));
      throw new Error(`testmap ${plan.name} booted the wrong build and was stopped: ${booted.errors.join("; ")}`);
    }

    const lease = recordTestmapLease(plan, home);
    const arm = await sshRun(`${buildRemoteLeaseArmScript(lease, plan.ttlS)}\n${buildInstallHostReaperScript()}`);
    if ((arm.status ?? 1) !== 0) {
      console.error(`[testmap-lease] warning: failed to arm host expiry timer for ${plan.name} (local lease recorded)`);
    } else {
      console.log(`[testmap-lease] ${plan.name} leased by ${lease.owner} (${lease.branch}) until ${lease.expires} (host timer armed for ${plan.ttlS}s)`);
    }
    return;
  }

  if (sub === "renew") {
    const name = assertTestmapName(args[1] ?? "");
    const flagOf = (f: string) => {
      const i = args.indexOf(f);
      return i >= 0 ? args[i + 1] : args.find((a) => a.startsWith(`${f}=`))?.slice(f.length + 1);
    };
    const owner = flagOf("--owner");
    const ttlS = Number(flagOf("--ttl") ?? TESTMAP_MAX_TTL_S);
    let host: TestmapLeaseRecord | null = null;
    try {
      host = JSON.parse(String(sshExec(`cat /srv/ark/testmaps/${name}/lease.json`, { capture: true }).stdout ?? "")) as TestmapLeaseRecord;
    } catch {
      host = null;
    }
    const refusal = renewRefusal(host, owner, Date.now());
    if (refusal) throw new Error(`testmap renew ${name} refused: ${refusal}`);
    const lease = recordTestmapLease({ name, owner: owner!, branch: host!.branch, ttlS, map: host!.map, holderPid: host!.pid }, home);
    const arm = await sshRun(buildRemoteLeaseArmScript(lease, ttlS));
    if ((arm.status ?? 1) !== 0) throw new Error(`testmap renew ${name}: host expiry timer not re-armed`);
    console.log(`[testmap-lease] ${name} renewed for ${lease.owner} until ${lease.expires}`);
    return;
  }

  if (sub === "down") {
    const name = args[1];
    if (name && !name.startsWith("-")) {
      assertTestmapName(name);
      const force = args.includes("--force");
      const ownerIdx = args.indexOf("--owner");
      const callerOwner = ownerIdx >= 0 ? args[ownerIdx + 1] : args.find((a) => a.startsWith("--owner="))?.slice("--owner=".length);
      const existing = readTestmapLease(name, home);
      const st = testmapLeaseState(existing, Date.now(), isPidAlive);
      if (existing && st === "active" && !force && callerOwner !== existing.owner) {
        throw new LeaseHeldError(`refused: ${formatHeldMessage(existing)}; pass --owner ${existing.owner} (or --force)`, []);
      }
      // The host lease covers testmaps another checkout or machine started (no local lease here).
      if (!existing && !force) {
        const hostLease = String((await sshRun(`cat ${shQuote(`/srv/ark/testmaps/${name}/lease.json`)} 2>/dev/null`, { capture: true })).stdout);
        const owner = /"owner"\s*:\s*"([^"]+)"/.exec(hostLease)?.[1];
        const expires = /"expires"\s*:\s*"([^"]+)"/.exec(hostLease)?.[1];
        if (owner && callerOwner !== owner && expires && Date.parse(expires) > Date.now()) {
          throw new LeaseHeldError(`refused: testmap ${name} is held by ${owner} until ${expires}; pass --owner ${owner} (or --force)`, []);
        }
      }
      if (callerOwner) args.push("--reason", `manual by ${callerOwner}`);
      // Strip --owner before forwarding to remote `ark testmap down` (which only accepts --purge / --force).
      const forwarded: string[] = [];
      for (let i = 0; i < args.length; i++) {
        if (args[i] === "--owner") { i++; continue; }
        if (args[i]!.startsWith("--owner=")) continue;
        forwarded.push(args[i]!);
      }
      const r = await sshRun([ARK_BIN, "testmap", ...forwarded].map(shQuote).join(" "));
      if ((r.status ?? 1) !== 0) process.exit(r.status ?? 1);
      releaseTestmapLease(name, home);
      await sshRun(buildRemoteLeaseClearScript(name));
      return;
    }
  }

  // Forward `status`, `hold`, etc. directly.
  const r = await sshRun([ARK_BIN, "testmap", ...args].map(shQuote).join(" "));
  process.exit(r.status ?? 1);
}
