// `openark vps profile live [--secs 20] [--hours 12]`: where running map servers' CPU goes, read-only.
// Samples every ShooterGameServer thread's user and kernel ticks over a window (/proc, no restart, no
// hot swap), shows the swap devices with the kernel's slot target (Stage 88: paging out near a full
// target device costs 200-700 ms of kernel CPU per MB instead of ~1-7), zswap traffic over the window,
// and every ram/cold reclaim pass the maps logged in the journal: GB paged out per map and reason, and
// the kernel CPU it cost (logged by arkfix since Stage 88; older lines: wall time minus paced sleeps).
import { shQuote, sshRun } from "../lib/ssh.ts";

export interface LiveOpts { secs: number; hours: number }

export function parseLiveArgs(args: string[]): LiveOpts {
  const v = (name: string, d: number) => {
    const i = args.indexOf(name);
    return i >= 0 && args[i + 1] ? Number(args[i + 1]) : d;
  };
  return { secs: v("--secs", 20), hours: v("--hours", 12) };
}

const JOURNAL_FILTER = String.raw`
import sys, json
for line in sys.stdin:
    try: j = json.loads(line)
    except Exception: continue
    u = j.get("_SYSTEMD_USER_UNIT") or j.get("_SYSTEMD_UNIT") or ""  # live maps are system units running as ark
    m = j.get("MESSAGE")
    if u.startswith("ark-map@") and isinstance(m, str) and "ram/cold " in m and " reclaim (observe" in m:
        print("PASS", u, int(j["__REALTIME_TIMESTAMP"]) // 1000000, m)
`;

/** Bash on the box: thread ticks at both ends of the window, swap, memory, zswap counters, journal passes. */
export function liveScript(o: LiveOpts): string {
  return `set -u
echo "HZ $(getconf CLK_TCK) NPROC $(nproc)"
pids=$(pgrep -u "$(id -u)" -x ShooterGameServ || true)
for p in $pids; do echo "PROC $p $(sed -n 's#.*/\\([^/]*\\.service\\)$#\\1#p' /proc/$p/cgroup | tail -1) $(awk '/^VmRSS:/{print $2}' /proc/$p/status)"; done
thr() { for t in /proc/$2/task/*; do awk -v L=$1 -v P=$2 -v T=\${t##*/} '{ i=index($0,"("); j=match($0,/\\) [A-Za-z] /); c=substr($0,i+1,j-i-1); gsub(/ /,"_",c); split(substr($0,j+2),f," "); print "THR",L,P,T,f[12],f[13],c }' $t/stat 2>/dev/null; done; }
box() { echo "BOX $1 $(date +%s.%N)"; awk -v L=$1 '/^(zswpout|zswpin|pswpout|allocstall_movable) /{print "VM",L,$1,$2}' /proc/vmstat; }
box a; for p in $pids; do thr a $p; done
sleep ${o.secs}
box b; for p in $pids; do thr b $p; done
awk 'NR>1{print "SWAP",$1,$3,$4,$5}' /proc/swaps
awk '/^(MemTotal|MemAvailable|SwapFree|Zswap|Zswapped):/{print "MEM",$1,$2}' /proc/meminfo
journalctl --user --since "-${o.hours}h" --no-pager -o json 2>/dev/null | python3 -c ${shQuote(JOURNAL_FILTER)}
`;
}

export interface SwapRow { name: string; size_kb: number; used_kb: number; prio: number }
export interface Pass { map: string; t: number; reason: string; clients: number; out_mb: number; wall_s: number; kernel_s: number; logged: boolean; pauses: number }
export interface MapCpu { map: string; pid: number; rss_mb: number; user_pct: number; kernel_pct: number; cold_pct: number; top: { name: string; pct: number }[] }
export interface Live { window_s: number; nproc: number; maps: MapCpu[]; swaps: SwapRow[]; mem: Record<string, number>; vm: Record<string, number>; passes: Pass[] }

const mapName = (unit: string) => unit.replace(/^ark-map@/, "").replace(/^ark-test-/, "test:").replace(/\.service$/, "");

/** One reclaim pass line from arkfix's ram/cold worker. Lines before Stage 88 carry no kernel time:
 *  it is estimated as wall time minus the ~1.06 ms sleep after each paced batch (256 KB boot, 128 KB live). */
export function parsePass(unit: string, t: number, msg: string): Pass | null {
  const m = msg.match(/ram\/cold (\S+) reclaim \(observe \d+ s, clients=(\d+)\): .*?paged_out=([\d.]+) MB.*?, (\d+) ms(?:, kernel ([\d.]+) s = [\d.]+ ms\/MB)?/);
  if (!m) return null;
  const [, reason, clients, out, wallMs, kernel] = m;
  const outMb = Number(out);
  const wall = Number(wallMs) / 1000;
  const batchKb = reason === "post-boot" ? 256 : 128;
  const est = Math.max(0, wall - ((outMb * 1024) / batchKb) * 0.00106);
  const pauses = Number(msg.match(/, paused (\d+) x [\d.]+ s at the swap-slot edge/)?.[1] ?? 0);
  return { map: mapName(unit), t, reason: reason!, clients: Number(clients), out_mb: outMb, wall_s: wall, kernel_s: kernel !== undefined ? Number(kernel) : est, logged: kernel !== undefined, pauses };
}

export function parseLive(out: string): Live {
  const hz = Number(out.match(/^HZ (\d+)/m)?.[1] ?? 100);
  const nproc = Number(out.match(/NPROC (\d+)/m)?.[1] ?? 1);
  const box = Object.fromEntries([...out.matchAll(/^BOX ([ab]) ([\d.]+)$/gm)].map((x) => [x[1]!, Number(x[2])]));
  const window_s = (box.b ?? 0) - (box.a ?? 0);
  const vmAt = (l: string) => Object.fromEntries([...out.matchAll(new RegExp(`^VM ${l} (\\w+) (\\d+)$`, "gm"))].map((x) => [x[1]!, Number(x[2])]));
  const [va, vb] = [vmAt("a"), vmAt("b")];
  const vm = Object.fromEntries(Object.keys(vb).map((k) => [k, (vb[k] ?? 0) - (va[k] ?? 0)]));
  const thr = new Map<string, { comm: string; u: number; s: number }>();
  const maps: MapCpu[] = [];
  for (const x of out.matchAll(/^THR a (\d+) (\d+) (\d+) (\d+) (\S+)$/gm)) thr.set(`${x[1]}/${x[2]}`, { comm: x[5]!, u: Number(x[3]), s: Number(x[4]) });
  for (const p of out.matchAll(/^PROC (\d+) (\S+) (\d+)$/gm)) {
    const pid = Number(p[1]);
    const groups = new Map<string, number>();
    let [u, s, cold] = [0, 0, 0];
    for (const x of out.matchAll(new RegExp(`^THR b ${pid} (\\d+) (\\d+) (\\d+) (\\S+)$`, "gm"))) {
      const a = thr.get(`${pid}/${x[1]}`) ?? { u: 0, s: 0 };
      const du = Math.max(0, Number(x[2]) - a.u);
      const ds = Math.max(0, Number(x[3]) - a.s);
      [u, s] = [u + du, s + ds];
      if (x[4] === "arkfix-cold-rec") cold += du + ds;
      const name = x[4]!.replace(/_?\d+$/, "") || "?";
      groups.set(name, (groups.get(name) ?? 0) + du + ds);
    }
    const pct = (ticks: number) => (window_s > 0 ? Math.round((ticks / hz / window_s) * 1000) / 10 : 0);
    const top = [...groups].sort((a, b) => b[1] - a[1]).slice(0, 3).filter(([, t]) => t > 0).map(([name, t]) => ({ name, pct: pct(t) }));
    maps.push({ map: mapName(p[2]!), pid, rss_mb: Math.round(Number(p[3]) / 1024), user_pct: pct(u), kernel_pct: pct(s), cold_pct: pct(cold), top });
  }
  const swaps = [...out.matchAll(/^SWAP (\S+) (\d+) (\d+) (-?\d+)$/gm)].map((x) => ({ name: x[1]!, size_kb: Number(x[2]), used_kb: Number(x[3]), prio: Number(x[4]) }));
  const mem = Object.fromEntries([...out.matchAll(/^MEM (\w+): (\d+)$/gm)].map((x) => [x[1]!, Number(x[2])]));
  const passes = [...out.matchAll(/^PASS (\S+) (\d+) (.*)$/gm)].map((x) => parsePass(x[1]!, Number(x[2]), x[3]!)).filter((x): x is Pass => !!x);
  return { window_s, nproc, maps: maps.sort((a, b) => b.user_pct + b.kernel_pct - (a.user_pct + a.kernel_pct)), swaps, mem, vm, passes };
}

/** The kernel's next swap slot comes from the highest priority with room (equal priorities pool). */
export function slotTarget(swaps: SwapRow[]): { name: string; prio: number; free_mb: number } | null {
  const room = swaps.filter((d) => d.used_kb < d.size_kb);
  if (!room.length) return null;
  const prio = Math.max(...room.map((d) => d.prio));
  const tier = room.filter((d) => d.prio === prio);
  return { name: tier[0]!.name, prio, free_mb: Math.floor(tier.reduce((a, d) => a + d.size_kb - d.used_kb, 0) / 1024) };
}

/** Passes grouped by map and reason, with GB/h over `hours` and kernel CPU. */
export function passTable(passes: Pass[], hours: number): { key: string; passes: number; gb: number; gb_h: number; kernel_s: number; ms_mb: number; estimated: boolean }[] {
  const g = new Map<string, Pass[]>();
  for (const p of passes) g.set(`${p.map} ${p.reason}${p.clients > 0 ? " (players on)" : ""}`, [...(g.get(`${p.map} ${p.reason}${p.clients > 0 ? " (players on)" : ""}`) ?? []), p]);
  const row = (key: string, ps: Pass[]) => {
    const mb = ps.reduce((a, p) => a + p.out_mb, 0);
    const k = ps.reduce((a, p) => a + p.kernel_s, 0);
    return { key, passes: ps.length, gb: mb / 1024, gb_h: mb / 1024 / hours, kernel_s: k, ms_mb: mb > 0 ? (k * 1000) / mb : 0, estimated: ps.some((p) => !p.logged) };
  };
  const rows = [...g].map(([k, ps]) => row(k, ps)).sort((a, b) => b.gb - a.gb);
  return passes.length ? [...rows, row("all maps", passes)] : rows;
}

export function formatLive(l: Live, o: LiveOpts): string {
  const out: string[] = [];
  out.push(`map servers over ${l.window_s.toFixed(1)} s (${l.nproc} CPUs; % of one core):`);
  out.push(`  ${"map".padEnd(18)} ${"user".padStart(6)} ${"kernel".padStart(6)} ${"RSS MB".padStart(7)} ${"cold".padStart(5)}  busiest threads`);
  for (const m of l.maps) out.push(`  ${m.map.padEnd(18)} ${m.user_pct.toFixed(1).padStart(6)} ${m.kernel_pct.toFixed(1).padStart(6)} ${String(m.rss_mb).padStart(7)} ${m.cold_pct.toFixed(1).padStart(5)}  ${m.top.map((t) => `${t.name} ${t.pct}`).join(", ")}`);
  const t = slotTarget(l.swaps);
  const edge = !t || t.free_mb < 512;
  out.push(`swap slot target: ${t ? `${t.name} p${t.prio}, ${t.free_mb} MB free` : "none (all full)"}${edge ? "  << AT THE EDGE: every new slot scans the device (200-700 ms of kernel CPU per MB paged)" : ""}`);
  out.push(`  ${l.swaps.map((d) => `${d.name.replace(/.*\//, "")} ${Math.floor(d.used_kb / 1024)}/${Math.floor(d.size_kb / 1024)} MB p${d.prio}`).join(", ")}`);
  const mbs = (pages: number) => ((pages * 4096) / 1_048_576 / Math.max(l.window_s, 1e-9)).toFixed(1);
  out.push(`zswap over the window: out ${mbs(l.vm.zswpout ?? 0)} MB/s, in ${mbs(l.vm.zswpin ?? 0)} MB/s; disk swap out ${mbs(l.vm.pswpout ?? 0)} MB/s; direct-reclaim stalls +${l.vm.allocstall_movable ?? 0}; pool ${Math.round((l.mem.Zswap ?? 0) / 1024)} MB holding ${Math.round((l.mem.Zswapped ?? 0) / 1024)} MB`);
  const rows = passTable(l.passes, o.hours);
  out.push(`ram/cold reclaim passes, last ${o.hours} h (journal; ~ = kernel time estimated from wall time):`);
  out.push(`  ${"map and reason".padEnd(40)} ${"passes".padStart(6)} ${"GB out".padStart(7)} ${"GB/h".padStart(6)} ${"kernel s".padStart(9)} ${"ms/MB".padStart(6)}`);
  for (const r of rows) {
    const est = r.estimated ? "~" : "";
    out.push(`  ${r.key.padEnd(40)} ${String(r.passes).padStart(6)} ${r.gb.toFixed(1).padStart(7)} ${r.gb_h.toFixed(2).padStart(6)} ${(est + r.kernel_s.toFixed(0)).padStart(9)} ${(est + r.ms_mb.toFixed(1)).padStart(6)}`);
  }
  const all = rows.find((r) => r.key === "all maps");
  if (all) out.push(`  = ${((all.kernel_s / (o.hours * 3600)) * 100).toFixed(2)}% of one core on average for reclaim, all maps`);
  return out.join("\n");
}

export async function cmdProfileLive(args: string[]) {
  const o = parseLiveArgs(args);
  const r = await sshRun(`bash -c ${shQuote(liveScript(o))} 2>&1`, { capture: true });
  if (r.status !== 0) throw new Error(`profile live failed (exit ${r.status}):\n${String(r.stdout).slice(-2000)}`);
  console.log(formatLive(parseLive(String(r.stdout)), o));
}
