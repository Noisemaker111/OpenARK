// check.ts — Fast offline gate for the shared CLI and OpenARK checkout.
import { fileURLToPath } from "node:url";

const cwd = fileURLToPath(new URL("../", import.meta.url));
const commands = [
  [process.execPath, "tools/openark.ts", "hygiene-check"],
  // Root tools/site typecheck (deps from package.json + bun.lock). It caught tools/pack-patcher.ts calling removed variables.
  [process.execPath, "x", "tsc", "--noEmit", "-p", "."],
  [
    process.execPath, "test", "tools/openark.test.ts", "tools/release-version.test.ts", "tools/kit/kit.test.ts", "tools/usage.test.ts",
    "tools/stream-simulation.test.ts", "tools/tiny-stages.test.ts", "tools/tiny-bench.test.ts", "tools/tiny-trace.test.ts",
    "tools/diag-reports.test.ts", "tools/accept/scenarios.test.ts", "tools/server-mcp.test.ts",
    "ark-render/tools/worktree-setup.test.ts", "ark-render/tools/prologues.test.ts", "ark-render/tools/symbols.test.ts",
    // No AShooterCharacter field read through pawn_of: riding possesses the dino (Bronto crash, Dec 13 2026).
    "ark-render/tools/pawn-fields.test.ts",
  ],
  // Every hook prologue paired with its symbol; compared with ShooterGame.exe where its PDB exists (skips elsewhere).
  [process.execPath, "ark-render/tools/prologues.ts"],
  // Every symbol name the payload source writes resolves in ShooterGame.pdb (PDB part skips where there is none).
  [process.execPath, "ark-render/tools/symbols.ts"],
];
const repoCheck = Bun.which("repo-check");
if (repoCheck) commands.push([repoCheck, "--no-lost-work", "."]);
else console.log("repo-check unavailable in this environment");

for (const command of commands) {
  const child = Bun.spawn(command, { cwd, stdout: "inherit", stderr: "inherit" });
  const code = await child.exited;
  if (code !== 0) process.exit(code);
}
