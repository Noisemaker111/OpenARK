import { expect, test } from "bun:test";
import { join } from "node:path";

const root = join(import.meta.dir, "..");
const script = join(import.meta.dir, "score-paths.py");
const python = Bun.which("python3");

function paths(side: string): string[] {
  const out = Bun.spawnSync([python ?? "python3", script, side], { stdout: "pipe", stderr: "pipe" });
  expect(out.exitCode).toBe(0);
  return out.stdout.toString().trim().split("\n").filter(Boolean);
}

test.skipIf(!python)("score paths cover every shared dependency each published score reads", () => {
  const server = paths("server");
  for (const path of [
    "blood-ark-server",
    "blood-ark-bpvm",
    "blood-ark-core",
    "blood-ark-frame",
    "blood-ark-client/mod-host",
    "ark-server-list",
    "stock-answers",
    "tools/stock-answers.sh",
    ".github/workflows/server-list.yml",
    "workspace.blood",
    "package.lock",
  ]) expect(server).toContain(path);

  const client = paths("client");
  for (const path of [
    "blood-ark-client",
    "blood-ark-bpvm",
    "blood-ark-core",
    "blood-ark-frame",
    "ark-client-list",
    "ark-server-list",
    "client-answers",
    "tools/client-answers.sh",
    ".github/workflows/server-list.yml",
    "workspace.blood",
    "package.lock",
  ]) expect(client).toContain(path);

  const scripts = paths("scripts");
  for (const path of ["blood-ark-bpvm", "blood-ark-core", "stock-answers", "tools/script-answers.sh", ".github/workflows/scripts.yml"]) {
    expect(scripts).toContain(path);
  }
});

test.skipIf(!python)("answer cache invalidates the same shared inputs", () => {
  const out = Bun.spawnSync([python ?? "python3", "-m", "unittest", "tools/test_answer_cache.py"], { cwd: root, stdout: "pipe", stderr: "pipe" });
  expect(out.exitCode).toBe(0);
});
