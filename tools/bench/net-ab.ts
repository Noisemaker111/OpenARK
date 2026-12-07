#!/usr/bin/env bun
/**
 * A/B of the server's send rates and server-side animation on a testmap, with a warm
 * client fighting: for each variant it writes the testmap's `net-rate.kv`
 * (crates/livemods/src/netrate.rs), runs tools/bench/fight.txt on the warm client (VPS
 * Wine client by default; pass --pc for local PC warm client), and records what the server
 * sent each client (tcpdump on the game port, through `ssh my-server` sudo), the server's CPU
 * over the run (/proc stat), and the hit judge's lines (hitreg.jsonl): verdicts and how
 * far the server's creature and pose were from the player's screen.
 *
 *   bun tools/bench/net-ab.ts --testmap hitisland [--runs 1] [--pc] [--variant 'name:key=v;key=v' ...]
 *     default variants:
 *       stock:     off=1;log=1
 *       fast:      rate=1000000;near_hz=1000;log=1
 *       fast_anim: rate=1000000;near_hz=1000;near_anim=1;log=1
 *   Output: one summary line per variant, and target/bench/net-ab-<stamp>.json.
 */
import { spawn, spawnSync } from "node:child_process";
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";

const REPO = join(import.meta.dir, "..", "..");
const args = process.argv.slice(2);
const opt = (k: string) => {
  const i = args.indexOf(k);
  return i >= 0 ? args[i + 1] : undefined;
};
const has = (k: string) => args.includes(k);
const tm = opt("--testmap") ?? "hitisland";
const runs = Number(opt("--runs") ?? 1);
const usePc = has("--pc");
const variants: { name: string; kv: string }[] = [];
for (let i = 0; i < args.length; i++) {
  if (args[i] === "--variant") {
    const s = args[i + 1];
    const at = s.indexOf(":");
    variants.push(at < 0 ? { name: s, kv: "" } : { name: s.slice(0, at), kv: s.slice(at + 1).replaceAll(";", "\n") });
  }
}
if (!variants.length) {
  variants.push(
    { name: "stock", kv: "off=1\nlog=1" },
    { name: "fast", kv: "rate=1000000\nnear_hz=1000\nlog=1" },
    { name: "fast_anim", kv: "rate=1000000\nnear_hz=1000\nnear_anim=1\nlog=1" },
  );
}

const ssh = (host: string, cmd: string, input?: string) => {
  const r = spawnSync("ssh", ["-o", "BatchMode=yes", host, cmd], { encoding: "utf8", input });
  if (r.status) throw new Error(`ssh ${host} ${cmd}: ${r.stderr}`);
  return r.stdout;
};
const info = JSON.parse(ssh("ark", `/srv/ark/bin/ark testmap status ${tm} --json`));
const state = info.state_dir as string;
const port = info.game_port as number;
const ap = info.admin_password as string;
const pid = ssh("ark", `pgrep -f 'ShooterGameServer.*Port=${port}\\?' | head -1`).trim();
if (!pid) throw new Error(`no server process for testmap ${tm}`);

let vpsWin64 = "";
if (!usePc) {
  const ws = JSON.parse(ssh("ark", `/srv/ark/winclient/winclient.sh warm-status ${tm}`));
  if (!ws.active || !ws.status?.serving || !ws.status?.in_body) {
    throw new Error(`VPS warm client on ${tm} not ready: ${JSON.stringify(ws)}`);
  }
  vpsWin64 = ws.win64 as string;
  console.log(`[net-ab] using VPS warm client on ${tm} (${vpsWin64}, map=${ws.status.map})`);
}

const lines = (file: string) => Number(ssh("ark", `wc -l < ${state}/${file} 2>/dev/null || echo 0`).trim()) || 0;
const after = (file: string, n: number) =>
  ssh("ark", `tail -n +${n + 1} ${state}/${file} 2>/dev/null || true`)
    .split("\n")
    .filter(Boolean)
    .map((l) => JSON.parse(l));
const cpuTicks = () => {
  const f = ssh("ark", `cat /proc/${pid}/stat`).split(") ")[1].split(" ");
  return Number(f[11]) + Number(f[12]);
};
const median = (v: number[]) => (v.length ? [...v].sort((a, b) => a - b)[Math.floor(v.length / 2)] : NaN);

const rawFight = readFileSync(join(REPO, "tools", "bench", "fight.txt"), "utf8")
  .replace(/\r\n/g, "\n")
  .replaceAll("{admin-password}", ap)
  .split("\n")
  .filter((l) => l.trim().toLowerCase() !== "quit")
  .join("\n") + "\n";

async function runFight(vName: string, runIdx: number): Promise<{ status: number | null; note: string }> {
  if (usePc) {
    const out = join(REPO, "target", "bench", `net-ab-${vName}-${runIdx}`);
    return await new Promise((done) => {
      const p = spawn("bun", [join(REPO, "tools", "bench", "warm-exec.ts"), join(REPO, "tools", "bench", "fight.txt"), "--admin-password", ap, "--out", out]);
      let o = "";
      p.stdout.on("data", (d: Buffer) => (o += d));
      p.stderr.on("data", (d: Buffer) => (o += d));
      p.on("close", (status) => done({ status, note: o.split("\n").slice(-3).join(" ") }));
    });
  }
  // Drive VPS Wine warm client via ark-bench-req.txt -> ark-bench-res.json.
  const id = `netab-${vName}-${runIdx}-${Date.now()}`;
  const reqBody = `#id=${id}\n${rawFight}`;
  const remoteScript = `set -euo pipefail
W=${JSON.stringify(vpsWin64)}
rm -f "$W/ark-bench-cancel"
cat > "$W/ark-bench-req.txt.tmp"
mv "$W/ark-bench-req.txt.tmp" "$W/ark-bench-req.txt"
for i in $(seq 1 360); do
  if [ -f "$W/ark-bench-res.json" ]; then
    got=$(jq -r '.id // ""' "$W/ark-bench-res.json" 2>/dev/null || true)
    if [ "$got" = ${JSON.stringify(id)} ]; then
      cat "$W/ark-bench-res.json"
      exit 0
    fi
  fi
  sleep 0.5
done
echo '{"ok":false,"error":"timeout waiting for ark-bench-res.json"}'
exit 1
`;
  return await new Promise((done) => {
    const p = spawn("ssh", ["-o", "BatchMode=yes", "ark", `bash -s`]);
    let o = "";
    p.stdout.on("data", (d: Buffer) => (o += d));
    p.stderr.on("data", (d: Buffer) => (o += d));
    p.stdin.write(remoteScript + "\n");
    p.stdin.end();
    // Wait: remoteScript reads stdin! Pass reqBody via python/heredoc instead.
    p.on("close", (status) => done({ status, note: o.trim() }));
  });
}

// Clean heredoc version for VPS client execution (zero stdin collision).
async function runFightVps(vName: string, runIdx: number): Promise<{ status: number | null; note: string }> {
  const id = `netab-${vName}-${runIdx}-${Date.now()}`;
  const reqB64 = Buffer.from(`#id=${id}\n${rawFight}`, "utf8").toString("base64");
  const cmd = `W=${JSON.stringify(vpsWin64)}; rm -f "$W/ark-bench-cancel"; printf '%s' ${JSON.stringify(reqB64)} | base64 -d > "$W/ark-bench-req.txt.tmp" && mv "$W/ark-bench-req.txt.tmp" "$W/ark-bench-req.txt"; for i in $(seq 1 360); do if [ -f "$W/ark-bench-res.json" ] && grep -q ${JSON.stringify(`"id":"${id}"`)} "$W/ark-bench-res.json" 2>/dev/null; then cat "$W/ark-bench-res.json"; exit 0; fi; sleep 0.5; done; echo '{"ok":false,"error":"timeout"}'; exit 1`;
  return await new Promise((done) => {
    const p = spawn("ssh", ["-o", "BatchMode=yes", "ark", cmd]);
    let o = "";
    p.stdout.on("data", (d: Buffer) => (o += d));
    p.stderr.on("data", (d: Buffer) => (o += d));
    p.on("close", (status) => done({ status, note: o.trim() }));
  });
}

type Result = {
  variant: string;
  run: number;
  secs: number;
  cpu_pct: number;
  out_bps: Record<string, number>;
  verdicts: Record<string, number>;
  moved_cm: number;
  pose_cm: number;
  mesh_cm: number;
  anim_cm: number;
  mesh_tick_pct: number;
  near: number;
  anim_en: number;
  anim_inst: number;
  reenforced: number;
};
const results: Result[] = [];
for (let r = 0; r < runs; r++) {
  for (const v of variants) {
    if (v.kv) ssh("ark", `cat > ${state}/net-rate.kv`, v.kv + "\n");
    else ssh("ark", `rm -f ${state}/net-rate.kv`);
    // Give the 100 ms inotify pass a moment to apply net-rate.kv before starting the fight.
    Bun.sleepSync(350);
    const h0 = lines("hitreg.jsonl");
    const n0 = lines("net-rate.jsonl");
    const bytes: Record<string, number> = {};
    const cap = spawn("ssh", ["-o", "BatchMode=yes", "vps", `sudo tcpdump -i any -n -q -l 'udp and src port ${port}'`]);
    let buf = "";
    cap.stdout.on("data", (d: Buffer) => {
      buf += d.toString();
      const parts = buf.split("\n");
      buf = parts.pop() ?? "";
      for (const l of parts) {
        const m = l.match(/> (\d+\.\d+\.\d+\.\d+)\.\d+: UDP, length (\d+)/);
        if (m) bytes[m[1]] = (bytes[m[1]] ?? 0) + Number(m[2]) + 28;
      }
    });
    const c0 = cpuTicks();
    const t0 = performance.now();
    const w = usePc ? await runFight(v.name, r) : await runFightVps(v.name, r);
    const secs = (performance.now() - t0) / 1000;
    const c1 = cpuTicks();
    cap.kill();
    spawnSync("ssh", ["-o", "BatchMode=yes", "vps", `sudo pkill -f "tcpdump -i any -n -q -l udp and src port ${port}" || true`]);
    if (w.status) console.error(`[net-ab] fight failed (${v.name} run ${r}): ${w.note}`);
    const hits = after("hitreg.jsonl", h0);
    const net = after("net-rate.jsonl", n0);
    const verdicts: Record<string, number> = {};
    for (const h of hits) verdicts[h.verdict] = (verdicts[h.verdict] ?? 0) + 1;
    const tickHits = hits.filter((h) => h.mesh_tick != null);
    const res: Result = {
      variant: v.name,
      run: r,
      secs: Math.round(secs * 10) / 10,
      cpu_pct: Math.round(((c1 - c0) / 100 / secs) * 1000) / 10,
      out_bps: Object.fromEntries(Object.entries(bytes).map(([ip, b]) => [ip, Math.round(b / secs)])),
      verdicts,
      moved_cm: median(hits.map((h) => h.moved_cm).filter((x) => x != null)),
      pose_cm: median(hits.map((h) => h.pose_cm).filter((x) => x != null)),
      mesh_cm: median(hits.map((h) => h.mesh_cm).filter((x) => x != null)),
      anim_cm: median(hits.map((h) => h.anim_cm).filter((x) => x != null)),
      mesh_tick_pct: tickHits.length ? Math.round((tickHits.filter((h) => h.mesh_tick).length / tickHits.length) * 100) : -1,
      near: Math.max(0, ...net.map((n) => n.near ?? 0)),
      anim_en: Math.max(0, ...net.map((n) => n.anim_en ?? 0)),
      anim_inst: Math.max(0, ...net.map((n) => n.anim_inst ?? 0)),
      reenforced: net.reduce((a, n) => a + (n.reenforced ?? 0), 0),
    };
    results.push(res);
    console.log(`[net-ab] ${JSON.stringify(res)}`);
  }
}
ssh("ark", `rm -f ${state}/net-rate.kv`);
mkdirSync(join(REPO, "target", "bench"), { recursive: true });
const file = join(REPO, "target", "bench", `net-ab-${Date.now()}.json`);
writeFileSync(file, JSON.stringify(results, null, 1));
console.log(`[net-ab] ${file}`);
