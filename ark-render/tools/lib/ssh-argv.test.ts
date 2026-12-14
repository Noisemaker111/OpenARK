// Every remote command reaches the host byte for byte, over the mux and over plain ssh.
// Dec 14: two box builds died with "bash: -c: line 115: unexpected EOF while looking for matching `''".
// sshRun fell back to plain ssh (the mux was cold, and v1 also refused any command over ~12 KB: its
// base64 X-Cmd header hit Bun.serve's 16 KiB cap), and Git's ssh.exe (an MSYS program) re-parsed the
// Windows command line: it cut the 11719-char command at 8186 chars, inside the `bun -e '...'` unpacker.
// Windows OpenSSH delivered it whole, so it failed only from shells with Git's /usr/bin first on PATH.
import { describe, expect, test } from "bun:test";
import { spawnSync } from "node:child_process";
import { existsSync, readdirSync, readFileSync, statSync } from "node:fs";
import { join, relative, resolve } from "node:path";
import { liveBuildScript } from "../vps/live.ts";
import { muxExecBody, shQuote, SSH_ARGV_MAX, sshCommandArgs, WATCH_RUN_SSH_MAX_CMD_BYTES, watchRunCommandArg, withCargoPath } from "./ssh.ts";

const ROOT = resolve(import.meta.dir, "..", "..", "..");
/** Git's own bash: an MSYS program, so it parses its Windows command line the way Git's ssh.exe does. */
const MSYS_BASH = "C:/Program Files/Git/usr/bin/bash.exe";
const onWindowsGit = process.platform === "win32" && existsSync(MSYS_BASH);
const BASH = onWindowsGit ? MSYS_BASH : "bash";

/** The exact remote command `vps live` / `openark parity run` sends for the server build. */
function liveBuildCommand(): string {
  return withCargoPath(`bash -c ${shQuote(liveBuildScript("all").script)} 2>&1`);
}

/** The remote command an MSYS ssh.exe sends for these argv words (ssh joins them with spaces). */
function throughMsysSsh(args: string[]): string {
  const r = spawnSync(MSYS_BASH, ["-c", 'printf %s "$*"', "ssh", ...args], { encoding: "utf8" });
  expect(r.status).toBe(0);
  return r.stdout;
}

function bashParses(script: string): { ok: boolean; err: string } {
  const r = spawnSync(BASH, ["-n"], { input: script, encoding: "utf8" });
  return { ok: r.status === 0, err: String(r.stderr).trim() };
}

/** What the host's bash runs for `bash -c "$(echo <b64> | base64 -d)"`. */
function decodeWrapped(remote: string): string {
  const m = remote.match(/^bash -c "\$\(echo ([A-Za-z0-9+/=]+) \| base64 -d\)"$/);
  expect(m).not.toBeNull();
  return Buffer.from(m![1]!, "base64").toString("utf8");
}

describe("ssh command arguments", () => {
  test("short plain words go as they are; anything else as base64 that decodes to the same bytes", () => {
    expect(sshCommandArgs("sudo bash -s")).toEqual(["sudo bash -s"]);
    const cmd = `printf '%s\\n' "a\\\\b" $HOME {x,y} 'it'\\''s'\n`;
    const args = sshCommandArgs(cmd);
    expect(decodeWrapped(args.join(" "))).toBe(cmd);
    // Only the base64 word is long, and it holds nothing a Windows argv parser touches.
    for (const a of args) expect(a.length < 16 || /^[A-Za-z0-9+/=]+$/.test(a)).toBe(true);
    expect(() => sshCommandArgs(`echo '${"x".repeat(SSH_ARGV_MAX)}'`)).toThrow(/too long/);
  });

  test("watch-run ssh gets the command as is, and one over its budget is refused before it can be cut", () => {
    expect(watchRunCommandArg(`bun -e 'x'`)).toBe(`bun -e 'x'`);
    expect(() => watchRunCommandArg(`bun -e '${"x".repeat(WATCH_RUN_SSH_MAX_CMD_BYTES)}'`)).toThrow(/watch-run ssh budget/);
  });

  test("the live build script parses as bash before it leaves this PC", () => {
    expect(bashParses(liveBuildCommand())).toEqual({ ok: true, err: "" });
  });

  test.skipIf(!onWindowsGit)("raw through an MSYS ssh argv the live build is cut and bash rejects it (the Dec 14 failure)", () => {
    const sent = liveBuildCommand();
    const got = throughMsysSsh([sent]);
    expect(sent.length).toBeGreaterThan(8186);
    expect(got.length).toBe(8186);
    const { ok, err } = bashParses(got);
    expect(ok).toBe(false);
    expect(err).toMatch(/unexpected EOF while looking for matching/);
  });

  test.skipIf(!onWindowsGit)("through sshCommandArgs the live build arrives byte for byte and parses", () => {
    const sent = liveBuildCommand();
    const args = sshCommandArgs(sent);
    const got = throughMsysSsh(args);
    expect(got).toBe(args.join(" "));
    const decoded = decodeWrapped(got);
    expect(decoded).toBe(sent);
    expect(bashParses(decoded).ok).toBe(true);
  });
});

describe("mux exec body", () => {
  test("carries a command far past the 16 KiB header cap, then stdin", () => {
    const cmd = `echo '${"y".repeat(64 * 1024)}'`;
    const body = muxExecBody(cmd, Buffer.from([0, 1, 2]));
    const len = body.readUInt32LE(0);
    expect(body.subarray(4, 4 + len).toString("utf8")).toBe(cmd);
    expect([...body.subarray(4 + len)]).toEqual([0, 1, 2]);
  });

  test("a 64 KB body reaches a Bun.serve handler whole", async () => {
    const server = Bun.serve({ hostname: "127.0.0.1", port: 0, fetch: async (req) => new Response(String((await req.arrayBuffer()).byteLength)) });
    try {
      const body = muxExecBody(`echo '${"z".repeat(64 * 1024)}'`);
      const res = await fetch(`http://127.0.0.1:${server.port}/exec`, { method: "POST", body: body as BodyInit });
      expect(await res.text()).toBe(String(body.length));
    } finally {
      server.stop(true);
    }
  });
});

function tsFiles(dir: string, out: string[] = []): string[] {
  for (const e of readdirSync(dir, { withFileTypes: true })) {
    if (e.name === "node_modules" || e.name === "target" || e.name.startsWith(".")) continue;
    const p = join(dir, e.name);
    if (e.isDirectory()) tsFiles(p, out);
    else if (p.endsWith(".ts") && !p.endsWith(".test.ts")) out.push(p);
  }
  return out;
}

/**
 * ssh spawns whose remote command skips sshCommandArgs (or watchRunCommandArg for a `watch-run ssh`
 * argv list); a short plain literal such as "bash -s" is fine.
 */
export function sshSpawnsWithRawCommand(src: string): number[] {
  const bad: number[] = [];
  const re = /(?:\b(?:spawn|spawnSync|sh|execFileSync)\(\s*"ssh"\s*,)|(?:^\s*"ssh",\s*$)/gm;
  for (const m of src.matchAll(re)) {
    const window = src.slice(m.index!, m.index! + 400);
    if (/^[^\n]*\[\s*"-G"/.test(window)) continue; // `ssh -G` only prints config
    if (/\.\.\.sshCommandArgs\(/.test(window)) continue;
    if (/^\s*"ssh",/.test(window) && /watchRunCommandArg\(/.test(window)) continue;
    if (/,\s*"[A-Za-z0-9_@%+=:,./ -]+"\s*\]/.test(window)) continue;
    bad.push(src.slice(0, m.index!).split("\n").length);
  }
  return bad;
}

describe("every ssh spawn sends its command through sshCommandArgs", () => {
  test("the scanner flags a raw command and passes the helper or a plain literal", () => {
    expect(sshSpawnsWithRawCommand(`spawn("ssh", [...SSH_OPTS, host, cmd]);`)).toEqual([1]);
    expect(sshSpawnsWithRawCommand(`spawn("ssh", [...SSH_OPTS, host, ...sshCommandArgs(cmd)]);`)).toEqual([]);
    expect(sshSpawnsWithRawCommand(`spawnSync("ssh", [...SSH_OPTS, host, "sudo bash -s"], {});`)).toEqual([]);
    expect(sshSpawnsWithRawCommand(`return [\n  "ssh",\n  ...SSH_OPTS,\n  host,\n  remoteCmd,\n];`)).toEqual([2]);
    expect(sshSpawnsWithRawCommand(`return [\n  "ssh",\n  ...SSH_OPTS,\n  host,\n  "--",\n  watchRunCommandArg(remoteCmd),\n];`)).toEqual([]);
    // A plain ssh spawn cannot use the watch-run helper: ssh.exe itself would cut the command.
    expect(sshSpawnsWithRawCommand(`spawn("ssh", [...SSH_OPTS, host, watchRunCommandArg(cmd)]);`)).toEqual([1]);
  });

  test("no ssh spawn in the repo tools sends a raw command", () => {
    const offenders: string[] = [];
    for (const dir of ["tools", "ark-render/tools", "installer"]) {
      const at = join(ROOT, dir);
      if (!existsSync(at) || !statSync(at).isDirectory()) continue;
      for (const f of tsFiles(at)) {
        for (const line of sshSpawnsWithRawCommand(readFileSync(f, "utf8"))) offenders.push(`${relative(ROOT, f)}:${line}`);
      }
    }
    expect(offenders).toEqual([]);
  });
});
