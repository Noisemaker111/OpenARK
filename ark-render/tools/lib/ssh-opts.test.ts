// Every ssh the tools start fails in seconds on a dead host (SSH_OPTS), and a dead host makes
// `vps cmd` exit non-zero fast with ssh's own error. Dec 13: ssh to a down VPS hung 334 s and 394 s.
import { describe, expect, test } from "bun:test";
import { spawnSync } from "node:child_process";
import { readdirSync, readFileSync, statSync } from "node:fs";
import { join, relative, resolve } from "node:path";
import { SSH_CONNECT_TIMEOUT_S, SSH_OPTS } from "./ssh.ts";

const ROOT = resolve(import.meta.dir, "..", "..", "..");

function tsFiles(dir: string, out: string[] = []): string[] {
  for (const e of readdirSync(dir, { withFileTypes: true })) {
    if (e.name === "node_modules" || e.name === "target" || e.name.startsWith(".")) continue;
    const p = join(dir, e.name);
    if (e.isDirectory()) tsFiles(p, out);
    else if (p.endsWith(".ts") && !p.endsWith(".test.ts")) out.push(p);
  }
  return out;
}

/** ssh spawns (`spawn("ssh", [...])`, `sh("ssh", ...)`, watch-run argv lists starting `"ssh",`) with no connect timeout. */
export function sshSpawnsWithoutTimeout(src: string): number[] {
  const bad: number[] = [];
  const re = /(?:\b(?:spawn|spawnSync|sh|execFileSync)\(\s*"(?:ssh|scp)"\s*,)|(?:^\s*"ssh",\s*$)/gm;
  for (const m of src.matchAll(re)) {
    const window = src.slice(m.index!, m.index! + 400);
    // `ssh -G` only prints the resolved config; it never connects.
    if (/^[^\n]*\[\s*"-G"/.test(window)) continue;
    if (!/SSH_OPTS|ConnectTimeout=/.test(window)) bad.push(src.slice(0, m.index!).split("\n").length);
  }
  return bad;
}

describe("ssh options", () => {
  test("SSH_OPTS never prompts, times out the connect, and drops a silent host", () => {
    const s = SSH_OPTS.join(" ");
    expect(s).toContain("BatchMode=yes");
    expect(s).toContain(`ConnectTimeout=${SSH_CONNECT_TIMEOUT_S}`);
    expect(s).toContain("ServerAliveInterval=");
    expect(SSH_CONNECT_TIMEOUT_S).toBeLessThanOrEqual(8);
  });

  test("the scanner flags an ssh spawn without the options", () => {
    expect(sshSpawnsWithoutTimeout(`spawnSync("ssh", ["-o", "BatchMode=yes", host, cmd]);`)).toEqual([1]);
    expect(sshSpawnsWithoutTimeout(`spawnSync("ssh", [...SSH_OPTS, host, cmd]);`)).toEqual([]);
    expect(sshSpawnsWithoutTimeout(`return [\n  "ssh",\n  "--stall",\n  "-o",\n  "BatchMode=yes",\n];`)).toEqual([2]);
  });

  test("every ssh spawn in the repo tools uses SSH_OPTS (or its own ConnectTimeout)", () => {
    const offenders: string[] = [];
    for (const dir of ["tools", "ark-render/tools", "installer"]) {
      let st;
      try {
        st = statSync(join(ROOT, dir));
      } catch {
        continue;
      }
      if (!st.isDirectory()) continue;
      for (const f of tsFiles(join(ROOT, dir))) {
        for (const line of sshSpawnsWithoutTimeout(readFileSync(f, "utf8"))) offenders.push(`${relative(ROOT, f)}:${line}`);
      }
    }
    expect(offenders).toEqual([]);
  });

  test("a dead host fails `vps cmd` fast with ssh's error, not a hang", () => {
    // 192.0.2.1 is TEST-NET-1: never routed, so TCP connect hangs until ssh's own timeout.
    const t0 = performance.now();
    const r = spawnSync(process.execPath, [join(ROOT, "ark-render", "tools", "vps.ts"), "cmd", "true"], {
      env: { ...process.env, ARK_SSH_HOST: "192.0.2.1" },
      encoding: "utf8",
      timeout: 60_000,
    });
    const secs = (performance.now() - t0) / 1000;
    expect(r.status).not.toBe(0);
    expect(r.status).not.toBeNull();
    expect(`${r.stderr}`).toMatch(/timed out|unreachable|Connection/i);
    // ssh gives up at its ConnectTimeout; bun startup and a loaded PC add seconds (11.3 s seen under the full gate).
    // A hang runs to the 60 s spawn timeout, which is what this catches.
    expect(secs).toBeLessThan(SSH_CONNECT_TIMEOUT_S * 3);
  }, 70_000);
});
