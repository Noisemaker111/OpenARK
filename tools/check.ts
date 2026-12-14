// check.ts — Fast offline gate for the shared CLI and OpenARK checkout.
import { existsSync, readdirSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const cwd = fileURLToPath(new URL("../", import.meta.url));

/**
 * New git worktrees have no node_modules, so `tsc` and the tests failed until an agent noticed and
 * ran `bun install` by hand. Install from the lockfile wherever one is missing (root + ark-render).
 */
export function missingDeps(root: string): string[] {
  return [".", "ark-render"].filter((d) => existsSync(path.join(root, d, "bun.lock")) && !existsSync(path.join(root, d, "node_modules")));
}

/** Every root `tools/**\/*.test.ts` (a hand-kept list let new tests go unrun), plus the ark-render tools tests that cover root commands. */
export function rootTests(root: string): string[] {
  const out: string[] = [];
  const walk = (dir: string) => {
    for (const e of readdirSync(path.join(root, dir), { withFileTypes: true })) {
      const rel = `${dir}/${e.name}`;
      if (e.isDirectory() && e.name !== "node_modules") walk(rel);
      else if (e.name.endsWith(".test.ts")) out.push(rel);
    }
  };
  walk("tools");
  return [
    ...out.sort(),
    "ark-render/tools/worktree-setup.test.ts", "ark-render/tools/prologues.test.ts", "ark-render/tools/symbols.test.ts",
    // No AShooterCharacter field read through pawn_of: riding possesses the dino (Bronto crash, Dec 13 2026).
    "ark-render/tools/pawn-fields.test.ts",
  ];
}

if (import.meta.main) {
  for (const dir of missingDeps(cwd)) {
    console.log(`check: ${dir}/node_modules missing (new worktree); bun install --frozen-lockfile`);
    const code = await Bun.spawn([process.execPath, "install", "--frozen-lockfile"], { cwd: path.join(cwd, dir), stdout: "inherit", stderr: "inherit" }).exited;
    if (code !== 0) process.exit(code);
  }
  const commands = [
    [process.execPath, "tools/openark.ts", "hygiene-check"],
    // Root tools/site typecheck (deps from package.json + bun.lock). It caught tools/pack-patcher.ts calling removed variables.
    [process.execPath, "x", "tsc", "--noEmit", "-p", "."],
    // Many tests spawn real git/bun/cargo; with several agents building on this PC one can take minutes,
    // so the gate allows 3 min per test instead of bun's 5 s (a timeout under load is not a failure of the code).
    [process.execPath, "test", "--timeout", "180000", ...rootTests(cwd)],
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
}
