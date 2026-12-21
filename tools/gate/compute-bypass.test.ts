// The bypass check: OpenARK never runs its gate's heavy steps on Jon's PC outside compute. Dec 21: six workers'
// `ready`/`land` gates ran tools/check.ts straight on the PC at once, 30+ min each at 99% CPU, and every worker invented
// its own coping (longer limits, polling, reruns). This file imports nothing from the gate, so it can be run against
// any revision of it: on the Dec 21 trunk both tests fail (ready/land spawned check.ts; a direct run started suites).
import { describe, expect, test } from "bun:test";
import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";

const root = path.resolve(import.meta.dir, "..", "..");
const stub = `${process.execPath} ${path.join(import.meta.dir, "compute-stub.ts")}`;

describe("no heavy gate step on the PC outside compute", () => {
  test("ready and land start the gate only through gate/compute.ts, and spawn no cargo or check.ts themselves", () => {
    for (const file of ["tools/openark-ready.ts", "tools/land.ts"]) {
      const src = readFileSync(path.join(root, file), "utf8");
      const code = src.replace(/^\s*\/\/.*$/gm, "");
      expect(code).toContain("gate/compute.ts");
      expect(code).not.toMatch(/["']tools\/check\.ts["']|["']check\.ts["']\s*\]/);
      expect(code).not.toMatch(/\[\s*(?:cargo|["']cargo(?:\.exe)?["'])\s*,/);
    }
  });

  test.if(process.platform === "win32")("a direct `bun tools/check.ts` on the PC starts no suite here and hands both parts to compute", async () => {
    const dir = mkdtempSync(path.join(tmpdir(), "openark-compute-route-"));
    const log = path.join(dir, "compute.jsonl");
    try {
      const env: Record<string, string> = { ...(process.env as Record<string, string>), OPENARK_COMPUTE: stub, COMPUTE_STUB_LOG: log, COMPUTE_STUB_EXIT: "0", OPENARK_GATE_NO_RECORD: "1" };
      delete env.COMPUTE_JOB_ID;
      const p = Bun.spawn([process.execPath, path.join(root, "tools", "check.ts")], { cwd: root, env, stdout: "pipe", stderr: "pipe" });
      // A run that starts suites on the PC prints its plan ("check: N TS test files ...") before any work: fail at once.
      let out = "";
      const started = (async () => {
        const dec = new TextDecoder();
        for await (const chunk of p.stdout) {
          out += dec.decode(chunk);
          if (/check: \d+ TS test files/.test(out)) {
            Bun.spawnSync(["taskkill", "/PID", String(p.pid), "/T", "/F"]);
            return true;
          }
        }
        return false;
      })();
      const ranHere = await started;
      await p.exited;
      expect(ranHere ? `ran the gate on the PC outside compute:\n${out}` : "").toBe("");
      const calls = readFileSync(log, "utf8").trim().split("\n").map((l) => JSON.parse(l) as string[]);
      expect(calls.map((c) => c.join(" ")).sort()).toEqual([
        "--here -- bun tools/check.ts --part pc",
        "--need os=linux -- bun tools/check.ts",
      ]);
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  }, 60_000);

});
