// check.ts — Fast offline gate for the shared CLI and OpenARK checkout.
import { fileURLToPath } from "node:url";

const cwd = fileURLToPath(new URL("../", import.meta.url));
const commands = [
  [process.execPath, "test", "asa-render/tools/openark.test.ts", "asa-render/tools/usage.test.ts",
    "ark-render/tools/worktree-setup.test.ts"],
  ["repo-check", "--no-lost-work", "."],
];

for (const command of commands) {
  const child = Bun.spawn(command, { cwd, stdout: "inherit", stderr: "inherit" });
  const code = await child.exited;
  if (code !== 0) process.exit(code);
}
