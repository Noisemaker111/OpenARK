// ko.ts — `openark sim ko <species>`: a stand-in shooter knocks a wild dino out on a testmap and the
// result says whether it stayed in the world (livemods `probe/ko.rs` does the work through
// `dino-ko.req` -> `dino-ko.json`; a worker wrote that probe because no verb did it, Dec 14).
// A spawned specimen is fresh by default: a rerun once reused the Therizino the run before had
// knocked out, so its numbers were not a first knockout (`--reuse` keeps the old behaviour).
import { shQuote, sshRun } from "../../ark-render/tools/lib/ssh.ts";
import { parseVec3 } from "./player.ts";
import { getFlag } from "./runner.ts";

/** `dino-ko.req` lines for a knockout of `species`. */
export function koRequest(o: { species: string; at?: string; spawn?: string; secs?: number; arrows?: number; netrate?: boolean; reuse?: boolean; ko?: boolean }): string {
  const lines = [`species=${o.species}`];
  if (o.at) lines.push(`at=${parseVec3(o.at).join(" ")}`);
  if (o.spawn) lines.push(`spawn=${o.spawn}`);
  if (o.spawn && !o.reuse) lines.push("fresh=1");
  lines.push(`secs=${o.secs ?? 60}`, `netrate=${o.netrate ? 1 : 0}`, `ko=${o.ko === false ? 0 : 1}`);
  if (o.arrows) lines.push(`arrows=${o.arrows}`);
  return `${lines.join("\n")}\n`;
}

const RUN_PY = `
import ctypes, json, os, select, sys, time
st, body, limit = sys.argv[1], sys.argv[2], float(sys.argv[3])
res, req = st + "/dino-ko.json", st + "/dino-ko.req"
try: os.remove(res)
except FileNotFoundError: pass
libc = ctypes.CDLL("libc.so.6", use_errno=True)
ifd = libc.inotify_init1(0x800 | 0x80000)
libc.inotify_add_watch(ifd, st.encode(), 0x8 | 0x80)
open(req + ".tmp", "w").write(body); os.rename(req + ".tmp", req)
deadline = time.time() + limit
while time.time() < deadline:
    try:
        v = json.load(open(res))
        if "error" in v or "in_world_at_end" in v: print(json.dumps(v)); sys.exit(0)
    except Exception: pass
    r, _, _ = select.select([ifd], [], [], max(0.05, min(1.0, deadline - time.time())))
    if r: os.read(ifd, 65536)
sys.stderr.write("no dino-ko.json result within %d s (is livemods with the probe loaded on this testmap?)\\n" % limit); sys.exit(1)
`.trim();

export async function cmdSimKo(args: string[]): Promise<number> {
  const testmap = getFlag(args, "--testmap");
  const species = args.find((a, i) => !a.startsWith("--") && !["--testmap", "--at", "--spawn", "--secs", "--arrows"].includes(args[i - 1] ?? ""));
  if (!testmap || !species) {
    console.error("usage: openark sim ko <species> --testmap <name> [--spawn /Game/...BP --at x,y,z] [--secs 60] [--arrows N] [--netrate] [--reuse] [--no-ko]");
    return 2;
  }
  const secs = Number(getFlag(args, "--secs") ?? "60");
  const body = koRequest({
    species,
    at: getFlag(args, "--at"),
    spawn: getFlag(args, "--spawn"),
    secs,
    arrows: Number(getFlag(args, "--arrows") ?? "0"),
    netrate: args.includes("--netrate"),
    reuse: args.includes("--reuse"),
    ko: !args.includes("--no-ko"),
  });
  const limit = Math.min(570, secs + 60);
  const st = `/srv/ark/testmaps/${testmap}/state`;
  const r = await sshRun(`python3 -c ${shQuote(RUN_PY)} ${shQuote(st)} ${shQuote(body)} ${limit}`, { capture: true });
  if ((r.status ?? 1) !== 0) {
    console.error(`sim ko: ${String(r.stderr || r.stdout).trim()}`);
    return 1;
  }
  console.log(JSON.stringify(JSON.parse(String(r.stdout)), null, 2));
  return 0;
}
