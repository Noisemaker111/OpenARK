// The real-use gate: `openark app-release` and `openark land` call this before anything else. It is closed
// unless every accept.json scenario passed on this PC against the files as they are now (`accept`, on PATH,
// source ~/4thwall/tools/accept.ts; passes in ~/.accept/OpenARK/ledger.jsonl, shared by worktrees).
// It only compares hashes (well under a second); `accept run` launches the rig (a second ARK) for what hot reload
// cannot carry: the loader, the installer, and the cold boot app-release ships. In-game changes use `openark dev`.
// No scenario logs in to a server, so none waits on Jon's game or Steam session (Stage 82).
import { resolve } from "node:path";
import { gateText, parityGate } from "../parity/gate.ts";

const root = resolve(import.meta.dir, "../..");

/** Throws with accept's reasons when any scenario is not PROVEN on these files, or a perf default has no current parity record. */
export function acceptGate(): string {
  const parity = parityGate(true);
  if (parity.errors.length) throw new Error(`${gateText(parity)}\nA speedup only ships with a passing world-parity run on this code (openark parity).`);
  const run = () => Bun.spawnSync(["accept", "gate", "--repo", root], { cwd: root, stdout: "pipe", stderr: "pipe" });
  let p: ReturnType<typeof run>;
  try {
    p = run();
  } catch (e) {
    throw new Error(`\`accept\` is not on PATH (${e}); it gates every release and land on real use (tools/accept/gate.ts)`);
  }
  const out = (p.stdout.toString() + p.stderr.toString()).trim();
  if (p.exitCode !== 0) {
    throw new Error(
      `${out}\nA change that runs in the game is tried by hot reload first: bun tools/openark.ts dev (Jon's running Tiny; --server <map> for arkfix/livemods).\n` +
        "The rig (accept run, a second ARK beside Jon's game) proves what hot reload cannot carry (loader, installer) and the cold boot app-release ships.",
    );
  }
  return `${gateText(parity)}\n${out}`;
}

/**
 * The gate's verdict as a warning, never a throw. `land` does not use this: it takes a hot-reload record from
 * `openark dev` for in-game changes and runs the rig only for what hot reload cannot carry (tools/gate/real-use.ts).
 * `app-release` (what reaches players) stays hard-gated by acceptGate().
 */
export function acceptWarn(): string {
  try {
    return acceptGate();
  } catch (e) {
    return `WARNING real-use gate not green (app-release will refuse):\n${(e as Error).message}`;
  }
}
