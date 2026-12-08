#!/usr/bin/env bun
// Fresh-route UDP loss probe: sends 1 Hz DNS + A2S queries on fresh and kept sockets to detect router NAT exhaustion.
/**
 *   bun tools/bench/udp-probe.ts [seconds=60] [host=<vps>] [queryPort=27015]
 *   seconds=0 runs until stdin closes; `run.ts --udp-probe` runs it that way for a game run.
 */
import { createSocket, type Socket } from "node:dgram";
import { resolveVpsIp } from "../lib/env.ts";

/** Starts the probes (one request a second each, 1 s to answer); `await stop()` aborts waits and closes sockets cleanly. */
export function udpProbe(host: string, port: number, since: () => number, say: (m: string, c?: string) => void) {
  const a2s = Buffer.concat([Buffer.from([0xff, 0xff, 0xff, 0xff, 0x54]), Buffer.from("Source Engine Query\0")]);
  const dns = Buffer.from("abcd01000001000000000000076578616d706c6503636f6d0000010001", "hex");
  const probes = [
    { name: "dns_new", host: "8.8.8.8", port: 53, req: dns, fresh: true },
    { name: "a2s_new", host, port, req: a2s, fresh: true },
    { name: "a2s_kept", host, port, req: a2s, fresh: false },
  ];
  const stats = { sent: 0, lost: {} as Record<string, number>, lostAt: [] as { t: number; probe: string }[] };
  const ac = new AbortController();

  const waitCadence = (ms: number) =>
    new Promise<void>((res) => {
      if (ms <= 0 || ac.signal.aborted) return res();
      const t = setTimeout(res, ms);
      ac.signal.addEventListener("abort", () => (clearTimeout(t), res()), { once: true });
    });

  const tasks = probes.map(async (pr) => {
    let kept: Socket | undefined;
    while (!ac.signal.aborted) {
      const s = pr.fresh || !kept ? createSocket("udp4") : kept;
      if (!pr.fresh) kept = s;
      const t0 = performance.now();
      stats.sent++;
      const ok = await new Promise<boolean>((res) => {
        const done = (v: boolean) => {
          clearTimeout(to);
          ac.signal.removeEventListener("abort", onAbort);
          s.removeAllListeners("message");
          res(v);
        };
        const onAbort = () => done(true);
        const to = setTimeout(() => done(false), 1000);
        ac.signal.addEventListener("abort", onAbort, { once: true });
        s.on("message", (m) => {
          if (pr.req === a2s && m[4] === 0x41) return void s.send(Buffer.concat([a2s, m.subarray(5, 9)]), pr.port, pr.host);
          done(true);
        });
        s.send(pr.req, pr.port, pr.host);
      });
      if (pr.fresh) s.close();
      if (!ok && !ac.signal.aborted) {
        stats.lost[pr.name] = (stats.lost[pr.name] ?? 0) + 1;
        stats.lostAt.push({ t: Number(since().toFixed(1)), probe: pr.name });
        say(`udp probe: ${pr.name} lost a reply`, "\x1b[33m");
      }
      await waitCadence(1000 - (performance.now() - t0));
    }
    kept?.close();
  });

  return {
    stats,
    stop: async () => {
      ac.abort();
      await Promise.all(tasks);
    },
  };
}

if (import.meta.main) {
  const [secs = "60", host = resolveVpsIp(), port = "27015"] = process.argv.slice(2);
  const t0 = performance.now();
  const since = () => (performance.now() - t0) / 1000;
  const p = udpProbe(host, Number(port), since, (m) => console.log(`[${since().toFixed(1)}s] ${m}`));
  if (Number(secs) > 0) await new Promise((r) => setTimeout(r, Number(secs) * 1000));
  else await new Promise((r) => (process.stdin.on("end", r), process.stdin.on("close", r), process.stdin.resume()));
  await p.stop();
  console.log(JSON.stringify({ seconds: Number(since().toFixed(1)), ...p.stats }));
  process.exit(0);
}
