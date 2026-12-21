import { describe, expect, test } from "bun:test";
import { existsSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import type { SshResult } from "../lib/ssh.ts";
import { budgetEnv, clientRun, clientRunsTable, collectWinclientSyncFiles, syncWinclient } from "./stage.ts";

describe("vps/stage syncWinclient import-graph walking", () => {
  test("collectWinclientSyncFiles includes winclient.ts, goldberg.ts, and winclient-payload.ts with entry last", () => {
    const files = collectWinclientSyncFiles();
    const rels = files.map((f) => f.rel);
    expect(rels).toContain("winclient-payload.ts");
    expect(rels).toContain("goldberg.ts");
    expect(rels.at(-1)).toBe("winclient.ts");
    for (const f of files) {
      expect(existsSync(f.abs)).toBe(true);
      expect(f.repoPath).toBe(`ark-render/tools/bench/${f.rel}`);
    }
  });

  test("syncWinclient uploads every walked local import before swapping winclient.ts", async () => {
    const calls: Array<{ cmd: string; input?: string | Buffer }> = [];
    const runner = async (cmd: string, opts?: { input?: string | Buffer }): Promise<SshResult> => {
      calls.push({ cmd, input: opts?.input });
      return { status: 0, stdout: "", stderr: "" };
    };

    const code = await syncWinclient({ runner });
    expect(code).toBe(0);

    const cmds = calls.map((c) => c.cmd);
    const payloadIdx = cmds.findIndex((c) => c.includes("/srv/ark/winclient/winclient-payload.ts"));
    const goldbergIdx = cmds.findIndex((c) => c.includes("/srv/ark/winclient/goldberg.ts"));
    const entryIdx = cmds.findIndex((c) => c.includes("/srv/ark/winclient/winclient.ts"));
    expect(payloadIdx).toBeGreaterThanOrEqual(0);
    expect(goldbergIdx).toBeGreaterThanOrEqual(0);
    expect(entryIdx).toBe(cmds.length - 1);
    expect(payloadIdx).toBeLessThan(entryIdx);
    expect(goldbergIdx).toBeLessThan(entryIdx);
    for (const c of calls) {
      expect(typeof c.input).toBe("string");
      expect(String(c.input)).not.toContain("\r\n");
    }
  });

  test("walks transitive and nested local imports, tolerates cycles, and refuses escaping or missing imports", async () => {
    const root = mkdtempSync(join(tmpdir(), "ark-sync-winclient-"));
    try {
      const dir = join(root, "bench");
      mkdirSync(join(dir, "sub"), { recursive: true });
      writeFileSync(join(dir, "winclient.ts"), '#!/usr/bin/env bun\nimport { a } from "./a.ts";\nconsole.log(a);\n');
      writeFileSync(join(dir, "a.ts"), 'import { b } from "./sub/b";\nexport const a = b;\n');
      writeFileSync(join(dir, "sub", "b.ts"), 'import type { T } from "./type-only.ts";\nimport { a } from "../a.ts";\nexport const b = 1;\nvoid a;\n');

      const walked = collectWinclientSyncFiles(join(dir, "winclient.ts"));
      expect(walked.map((f) => f.rel)).toEqual(["a.ts", "sub/b.ts", "winclient.ts"]);

      const cmds: string[] = [];
      const code = await syncWinclient({
        entryPath: join(dir, "winclient.ts"),
        runner: async (cmd) => {
          cmds.push(cmd);
          return { status: 0, stdout: "", stderr: "" };
        },
      });
      expect(code).toBe(0);
      expect(cmds.some((c) => c.includes("mkdir -p '/srv/ark/winclient/sub'") && c.includes("/srv/ark/winclient/sub/b.ts"))).toBe(true);

      writeFileSync(join(root, "outside.ts"), "export const x = 1;\n");
      writeFileSync(join(dir, "escape.ts"), 'import { x } from "../outside.ts";\nconsole.log(x);\n');
      expect(() => collectWinclientSyncFiles(join(dir, "escape.ts"))).toThrow(/escapes/i);

      writeFileSync(join(dir, "broken.ts"), 'import { nope } from "./missing.ts";\nconsole.log(nope);\n');
      expect(() => collectWinclientSyncFiles(join(dir, "broken.ts"))).toThrow(/unresolved local import/i);
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  });
});

describe("client --repeat", () => {
  test("reads join and in-world seconds from the watchdog lines", () => {
    const out = "[    4s] [menu] bench: waiting on step 1\n[    5s] [join_sent] join: open 127.0.0.1:7827\n[   80s] [in_world] bench: the game shows TheIsland\n";
    expect(clientRun(out, 0, 91.4)).toEqual({ ok: true, wallS: 91, joinS: 5, worldS: 80, verdict: "ok" });
  });
  test("a failed run keeps the watchdog's verdict", () => {
    const r = clientRun("[    5s] [menu] join_stage: Loading\nFAILED: phase 'menu' timed out after 60 s (budget 60 s)\n", 1, 70);
    expect(r).toMatchObject({ ok: false, joinS: null, worldS: null, verdict: "phase 'menu' timed out after 60 s (budget 60 s)" });
    expect(clientRunsTable([r])).toContain("0/1 runs passed");
  });
});

describe("vps client phase budgets", () => {
  test("WINCLIENT_*_BUDGET_S from this side's env reach the remote run; anything else or a non-number does not", () => {
    expect(budgetEnv({ WINCLIENT_BOOT_BUDGET_S: "900", WINCLIENT_MENU_BUDGET_S: "300", WINCLIENT_ROOT: "/x", WINCLIENT_JOIN_BUDGET_S: "1; rm -rf /", PATH: "p" })).toBe("WINCLIENT_BOOT_BUDGET_S=900 WINCLIENT_MENU_BUDGET_S=300 ");
    expect(budgetEnv({})).toBe("");
  });
});

describe("vps client --win64-file", () => {
  test("a run's files go next to ShooterGame.exe and the slot is put back after, an existing file restored", async () => {
    const { mkdtempSync, mkdirSync, writeFileSync, readFileSync, existsSync } = await import("node:fs");
    const { tmpdir } = await import("node:os");
    const { join } = await import("node:path");
    const { stageWin64Files } = await import("../bench/winclient-payload.ts");
    const root = mkdtempSync(join(tmpdir(), "win64-files-"));
    const win64 = join(root, "Win64");
    const from = join(root, "from");
    mkdirSync(win64);
    mkdirSync(from);
    writeFileSync(join(win64, "ark_opt_override.env"), "ARK_OPT_DISABLE=visfix\n");
    writeFileSync(join(from, "ark_opt_override.env"), "ARK_OPT_ENABLE=chat\n");
    writeFileSync(join(from, "ark-stream.json"), "{}");
    const undo = stageWin64Files(win64, from);
    expect(readFileSync(join(win64, "ark_opt_override.env"), "utf8")).toBe("ARK_OPT_ENABLE=chat\n");
    expect(existsSync(join(win64, "ark-stream.json"))).toBe(true);
    undo();
    expect(readFileSync(join(win64, "ark_opt_override.env"), "utf8")).toBe("ARK_OPT_DISABLE=visfix\n");
    expect(existsSync(join(win64, "ark-stream.json"))).toBe(false);
    expect(stageWin64Files(win64, "")).toBeInstanceOf(Function);
  });
});
