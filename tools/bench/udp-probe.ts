#!/usr/bin/env bun
/**
 * Fresh-route UDP loss: once a second, a request from a new UDP socket to 8.8.8.8 DNS and to
 * an ARK server's query port, plus one from a kept socket. A PC whose router is flooded (the
 * stock server list pinged every ARK server on the internet) loses replies on new routes only.
 *
 *   bun tools/bench/udp-probe.ts [seconds=60] [host=77.216.152.253] [queryPort=27015]
 *
 *   seconds=0 runs until stdin closes; `run.ts --udp-probe` runs it that way for a game run.
 */
import { createSocket, type Socket } from "node:dgram";

/** Starts the probes (one request a second each, 1 s to answer); `stop()` ends them. */
export function udpProbe(host: string, port: number, since: () => number, say: (m: string, c?: string) => void) {
  const a2s = Buffer.concat([Buffer.from([0xff, 0xff, 0xff, 0xff, 0x54]), Buffer.from("Source Engine Query\0")]);
  const dns = Buffer.from("abcd01000001000000000000076578616d706c6503636f6d0000010001", "hex");
  const probes = [
    { name: "dns_new", host: "8.8.8.8", port: 53, req: dns, fresh: true },
    { name: "a2s_new", host, port, req: a2s, fresh: true },
    { name: "a2s_kept", host, port, req: a2s, fresh: false },
  ];
  const stats = { sent: 0, lost: {} as Record<string, number>, lostAt: [] as { t: number; probe: string }[] };
  let stop = false;
  for (const pr of probes) {
    (async () => {
      let kept: Socket | undefined;
      while (!stop) {
        const s = pr.fresh || !kept ? createSocket("udp4") : kept;
        if (!pr.fresh) kept = s;
        const t0 = performance.now();
        stats.sent++;
        const ok = await new Promise<boolean>((res) => {
          const to = setTimeout(() => (s.removeAllListeners("message"), res(false)), 1000);
          s.on("message", (m) => {
            if (pr.req === a2s && m[4] === 0x41) return void s.send(Buffer.concat([a2s, m.subarray(5, 9)]), pr.port, pr.host);
            clearTimeout(to);
            s.removeAllListeners("message");
            res(true);
          });
          s.send(pr.req, pr.port, pr.host);
        });
        if (pr.fresh) s.close();
        if (!ok) {
          stats.lost[pr.name] = (stats.lost[pr.name] ?? 0) + 1;
          stats.lostAt.push({ t: Number(since().toFixed(1)), probe: pr.name });
          say(`udp probe: ${pr.name} lost a reply`, "\x1b[33m");
        }
        await new Promise((r) => setTimeout(r, Math.max(0, 1000 - (performance.now() - t0))));
      }
      kept?.close();
    })();
  }
  return { stats, stop: () => (stop = true) };
}


if (import.meta.main) {
  // seconds=0: until stdin closes (how run.ts runs it, in its own process so the runner's
  // file reads never delay a reply past the 1 s it gets).
  const [secs = "60", host = "77.216.152.253", port = "27015"] = process.argv.slice(2);
  const t0 = performance.now();
  const since = () => (performance.now() - t0) / 1000;
  const p = udpProbe(host, Number(port), since, (m) => console.log(`[${since().toFixed(1)}s] ${m}`));
  if (Number(secs) > 0) await new Promise((r) => setTimeout(r, Number(secs) * 1000));
  else await new Promise((r) => (process.stdin.on("end", r), process.stdin.on("close", r), process.stdin.resume()));
  p.stop();
  await new Promise((r) => setTimeout(r, 1100));
  console.log(JSON.stringify({ seconds: Number(since().toFixed(1)), ...p.stats }));
  process.exit(0);
}
