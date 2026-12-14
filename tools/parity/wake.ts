// `bun tools/parity/wake.ts <testmap> [--modes none,pawn,direct,direct_pawn,pc_pawn] [--secs 30] [--seed 1] [--route <secs> [--freeze]] [--down]`
// Which stand-in for a player wakes and moves wild dinos (livemods parity_probe/wake.rs, the fact in
// ark-server-abi sim.rs WILD_AI_WAKE). Builds this checkout's arkfix + livemods on the box, boots the
// testmap from the live TheIsland save with them (or swaps livemods into it live when it is already up),
// writes parity-wake.req and prints one line per mode and second; `--route N` runs the parity probe's own
// route (its stand-in player, `--freeze`: the wild-frozen negative control) for N s instead. Testmaps only; --down removes it after.
import { shQuote, sshRun } from "../../ark-render/tools/lib/ssh.ts";
import { buildServerLibs } from "../../ark-render/tools/vps/live.ts";

async function ssh(cmd: string, onLine?: (l: string) => void): Promise<string> {
  let partial = "";
  const r = await sshRun(`bash -c ${shQuote(cmd)} 2>&1`, {
    capture: true,
    ...(onLine
      ? {
          onOutput: (chunk: Buffer) => {
            const lines = (partial + chunk.toString("utf8")).split("\n");
            partial = lines.pop() ?? "";
            for (const l of lines) onLine(l);
          },
        }
      : {}),
  });
  const out = String(r.stdout);
  if (r.status !== 0) throw new Error(`remote step failed (exit ${r.status}):\n${out.trim().split("\n").slice(-20).join("\n")}`);
  return out;
}

const flag = (args: string[], name: string, d: string) => {
  const i = args.indexOf(name);
  return i >= 0 && args[i + 1] ? args[i + 1]! : d;
};

export interface WakeRow { kind: string; mode: string; t: number; near: number; stasised: number; ctrl: number; ctrl_stasised: number; moved: number; vel: number; target: number; sleeping: number; pawn: boolean; pawn_stasised: boolean; restasised?: number; frames?: number; caster_ok?: boolean; pc?: boolean; pc_player_state?: boolean }

/** One line per row: what each stand-in woke and moved. */
export function wakeLine(r: WakeRow): string {
  return `${r.mode.padEnd(12)} t ${String(r.t).padStart(3)}  fps ${String(r.frames ?? "?").padStart(3)}  near ${String(r.near).padStart(3)}  stasised ${String(r.stasised).padStart(3)} (re ${r.restasised ?? 0})  ctrl ${r.ctrl}/${r.ctrl_stasised} st  moved ${String(r.moved).padStart(3)}  vel ${String(r.vel).padStart(3)}  target ${r.target}  sleep ${r.sleeping}${r.pawn ? `  pawn${r.pawn_stasised ? " (stasised)" : ""}` : ""}${r.caster_ok ? "  caster" : ""}${r.pc ? `  pc${r.pc_player_state ? "+ps" : ""}` : ""}`;
}

async function main(args: string[]) {
  const name = args[0];
  if (!name || name.startsWith("-")) throw new Error("usage: bun tools/parity/wake.ts <testmap> [--modes none,pawn,direct,direct_pawn] [--secs 30] [--seed 1] [--down]");
  const modes = flag(args, "--modes", "none,bare,pawn,direct,direct_pawn");
  const secs = Number(flag(args, "--secs", "30"));
  const seed = Number(flag(args, "--seed", "1"));
  const dir = `/srv/ark/testmaps/${name}`;
  console.log("building arkfix + livemods on the box");
  const b = await buildServerLibs();
  console.log(`built: livemods ${b.hashes.livemods!.slice(0, 12)}`);
  const up = (await ssh(`ark testmap list 2>/dev/null | awk '{print $1}' | grep -qx ${shQuote(name)} && echo UP || echo DOWN`)).includes("UP");
  if (!up) {
    console.log(`starting testmap ${name} from the TheIsland save`);
    await ssh(`ark testmap up ${name} --owner parity-wake --map TheIsland --from-save TheIsland --arkfix ${shQuote(b.arkfix)} --livemods ${shQuote(b.livemods)} && ark wait ${name} ready`, (l) => console.log(`  ${l}`));
  } else {
    // Live swap: arkfix's inotify host reloads liblivemods.so when it changes.
    const out = await ssh(`cmp -s ${shQuote(b.livemods)} ${dir}/liblivemods.so && echo SAME || { cp ${shQuote(b.livemods)} ${dir}/.liblivemods.so.new && mv ${dir}/.liblivemods.so.new ${dir}/liblivemods.so && echo SWAPPED; }`);
    console.log(out.includes("SWAPPED") ? "livemods swapped into the running testmap" : "testmap already runs this livemods");
    if (out.includes("SWAPPED")) await ssh(`timeout 120 journalctl --user -u ark-test-${name}.service -f -n 0 | grep -m1 -E "livemods.*(loaded|reload)"`, (l) => console.log(`  ${l}`)).catch(() => console.log("  (no reload line in 120 s)"));
  }
  // Writes a request file and prints the output file's rows until its last one (or the cap).
  const follow = (req: string, reqFile: string, out: string, total: number, done: string, show: (r: Record<string, unknown>, l: string) => void) =>
    ssh(
      `rm -f ${dir}/state/${out}; printf %s ${shQuote(req)} > ${dir}/state/${reqFile}; touch ${dir}/state/${out}; timeout ${total} tail -n +1 -F ${dir}/state/${out} | while read -r l; do echo "$l"; case "$l" in ${done}|*'"error"'*) break;; esac; done`,
      (l) => (l.startsWith("{") ? show(JSON.parse(l), l) : console.log(`  ${l}`)),
    ).catch((e) => console.log(String(e)));
  const route = Number(flag(args, "--route", "0"));
  if (route > 0) {
    // The parity probe's own route (stand_in.rs) on this testmap: what a parity run's route will do.
    const freeze = args.includes("--freeze");
    console.log(`parity route: ${route} s, seed ${seed}${freeze ? ", wild AI frozen" : ""}`);
    const req = `run wake-route\nempty_secs 5\nroute_secs ${route}\nseed ${seed}\nwaypoints 2\n${freeze ? "freeze_wild 1\n" : ""}`;
    await follow(req, "parity.req", "parity.jsonl", route + 90, `*'"kind":"end"'*`, (r, l) => {
      const s = r as { kind: string; t: number; phase: string; frames: number; dinos: { awake: number; moving: number }; near: { total: number; awake: number; moving: number } };
      if (s.kind === "s") console.log(`${s.phase.padEnd(6)} t ${String(s.t).padStart(3)}  fps ${String(s.frames).padStart(3)}  near ${s.near.total} awake ${s.near.awake} moving ${s.near.moving}  map awake ${s.dinos.awake} moving ${s.dinos.moving}`);
      else console.log(`  ${l.slice(0, 300)}`);
    });
  } else {
    console.log(`wake test: ${modes}, ${secs} s each`);
    await follow(`mode ${modes}\nsecs ${secs}\nseed ${seed}\n`, "parity-wake.req", "parity-wake.jsonl", modes.split(",").length * secs + 60, "*wake-end*", (r, l) => {
      if (r.kind === "wake") console.log(wakeLine(r as unknown as WakeRow) + ((r.t as number) % 10 === 5 ? `\n      ${JSON.stringify(r.sample)}` : ""));
      else console.log(`  ${l.slice(0, 400)}`);
    });
  }
  if (args.includes("--down")) console.log(await ssh(`ark testmap down ${name} --purge`));
}

if (import.meta.main) {
  main(process.argv.slice(2)).catch((e) => {
    console.error(e instanceof Error ? e.message : e);
    process.exit(1);
  });
}
