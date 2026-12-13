// The real-use gate: `openark app-release` and `openark land` call this before anything else. It is closed
// unless every accept.json scenario passed on this PC against the files as they are now (`accept`, on PATH,
// source ~/4thwall/tools/accept.ts; passes in ~/.accept/OpenARK/ledger.jsonl, shared by worktrees).
// It only compares hashes (well under a second); `accept run` is what launches the rig and proves things.
import { resolve } from "node:path";

const root = resolve(import.meta.dir, "../..");

/** Throws with accept's reasons when any scenario is not PROVEN on these files. */
export function acceptGate(): string {
  const run = () => Bun.spawnSync(["accept", "gate", "--repo", root], { cwd: root, stdout: "pipe", stderr: "pipe" });
  let p: ReturnType<typeof run>;
  try {
    p = run();
  } catch (e) {
    throw new Error(`\`accept\` is not on PATH (${e}); it gates every release and land on real use (tools/accept/gate.ts)`);
  }
  const out = (p.stdout.toString() + p.stderr.toString()).trim();
  if (p.exitCode !== 0) throw new Error(`${out}\nProve them: accept run   (the rig: bun tools/accept/rig.ts status)`);
  return out;
}
