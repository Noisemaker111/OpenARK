// Server builds compile on compute and the box gets only the files; the box build is the fallback.
import { afterAll, describe, expect, spyOn, test } from "bun:test";
import { spawnSync } from "node:child_process";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { inflateSync } from "node:zlib";
import type { SshResult } from "../lib/ssh.ts";
import { cargoEnv, linuxMembers, runBuild, targetSpec, workspaceManifestScript, workspaceRoots } from "./build.ts";
import { liveBuildScript } from "./live.ts";
import {
  BOX_TRIPLE,
  compiledCrates,
  computeCommand,
  prebuiltOnBox,
  glibcFits,
  offBoxBuildScript,
  repoRoots,
  type OffBoxBuilder,
  type OffBoxRequest,
} from "./offbox.ts";

const BASH = process.platform === "win32" ? "C:/Program Files/Git/usr/bin/bash.exe" : "bash";
const parses = (script: string) => spawnSync(BASH, ["-n"], { input: script, encoding: "utf8" });

/** The first file path in a packDeltaFiles payload. */
function firstPackedPath(buf: Buffer): string {
  const raw = inflateSync(buf);
  return raw.subarray(4, 4 + raw.readUInt32LE(0)).toString("utf8");
}

function livemodsRequest(): OffBoxRequest {
  const spec = targetSpec("livemods");
  const members = [...new Set([...linuxMembers(), ...spec.members])];
  return { packages: spec.packages, profile: "fast", artifacts: ["liblivemods.so"], env: cargoEnv(spec, "fast"), roots: workspaceRoots(spec.paths, members, undefined, true), members };
}

describe("the compute build script", () => {
  test("builds in a scratch copy with the box's manifest, for the box's target, and copies only the artifacts out", () => {
    const req = livemodsRequest();
    const s = offBoxBuildScript(req, "target/offbox/x", workspaceManifestScript(req.members));
    expect(parses(s).stderr).toBe("");
    expect(s).toContain(`--target ${BOX_TRIPLE}`);
    expect(s).toContain("--profile fast");
    // The box's `fast` (dev, opt-level 0), not the repo's (release, opt-level 2).
    expect(s).toContain('inherits = \\"dev\\"'.replace(/\\"/g, '"'));
    expect(s).toContain('CARGO_TARGET_DIR="$S/target"');
    expect(s).toContain('cd "$S/ark-render"');
    expect(s).toContain('cp "$T/liblivemods.so" "$OUT/target/fast/"');
    // Members' ../ path deps come along (ark-stream needs ../helpers/steam-content).
    expect(s).toMatch(/'helpers\/steam-content'/);
  });

  test("roots become repo-root paths, missing ones dropped", () => {
    expect(repoRoots(["crates/livemods", "../helpers/ark-contracts", "../Cargo.toml", "crates/no-such-crate"])).toEqual([
      "Cargo.toml",
      "ark-render/crates/livemods",
      "helpers/ark-contracts",
    ]);
  });

  test("on the box, prebuilt files get cargo's 0755 back and a later box build relinks them", () => {
    const s = prebuiltOnBox(["ark-panel", "livemods"], ["ark", "liblivemods.so"], "release");
    expect(s).toContain(`chmod 755 "$WS/target/release"/'ark' "$WS/target/release"/'liblivemods.so'`);
    expect(s).toContain('rm -rf "$WS/target/release"/.fingerprint/ark-panel-* "$WS/target/release"/.fingerprint/ark_panel-*');
    expect(s).toContain('"$WS/target/release"/.fingerprint/livemods-*');
  });

  test.skipIf(process.platform === "win32")("unpacked like the box does, a prebuilt binary runs", () => {
    const ws = mkdtempSync(join(tmpdir(), "offbox-mode-"));
    try {
      mkdirSync(join(ws, "target", "release"), { recursive: true });
      writeFileSync(join(ws, "target", "release", "ark"), "#!/bin/sh\necho ran\n", { mode: 0o644 });
      const r = spawnSync("bash", ["-c", `WS=${ws}\n${prebuiltOnBox(["ark-panel"], ["ark"], "release")}\n"$WS/target/release/ark"`], { encoding: "utf8" });
      expect(r.stdout.trim()).toBe("ran");
    } finally {
      rmSync(ws, { recursive: true, force: true });
    }
  });

  test("glibc: a library loads only on a box with the same or newer glibc", () => {
    expect(glibcFits("2.34", "2.39")).toBe(true);
    expect(glibcFits("2.39", "2.39")).toBe(true);
    expect(glibcFits("2.40", "2.39")).toBe(false);
    expect(glibcFits("2.4", "2.39")).toBe(true);
    expect(glibcFits("", "2.39")).toBe(false);
    expect(glibcFits("2.39", "")).toBe(false);
  });

  test("compiled crates come from cargo's Compiling lines", () => {
    expect(compiledCrates("   Compiling arkfix v0.1.0 (/x)\n   Compiling serde v1\n   Compiling arkfix v0.1.0 (/x)\n")).toEqual(["arkfix", "serde"]);
  });

  test("compute runs as node <compute.mjs>, never through the .cmd launcher's cmd.exe", () => {
    const dir = mkdtempSync(join(tmpdir(), "compute-launcher-"));
    try {
      writeFileSync(join(dir, "compute.cmd"), '@echo off\r\nnode "C:\\x\\compute\\tools\\compute.mjs" %*');
      const cmd = computeCommand({ PATH: dir });
      if (process.platform === "win32") expect(cmd).toEqual(["node", "C:\\x\\compute\\tools\\compute.mjs"]);
      else expect(cmd).toEqual(["compute"]);
      if (process.platform === "win32") expect(computeCommand({ PATH: join(dir, "none") })).toBeNull();
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });
});

describe("vps build with compute", () => {
  const logs: string[] = [];
  const log = spyOn(console, "log").mockImplementation((...a: unknown[]) => void logs.push(a.join(" ")));
  afterAll(() => log.mockRestore());

  test("the box gets only the built file and runs no cargo", async () => {
    const root = mkdtempSync(join(tmpdir(), "offbox-out-"));
    mkdirSync(join(root, "target", "fast"), { recursive: true });
    writeFileSync(join(root, "target", "fast", "liblivemods.so"), "ELF");
    const built: OffBoxBuilder = async () => ({ root, files: ["target/fast/liblivemods.so"], compiled: ["livemods"], place: "boat:test", ms: 1000 });
    const calls: { cmd: string; input?: Buffer }[] = [];
    const run = async (cmd: string, o?: { input?: string | Buffer }): Promise<SshResult> => {
      calls.push({ cmd, input: o?.input as Buffer | undefined });
      return { status: 0, stdout: "", stderr: "" };
    };
    expect(await runBuild(["livemods"], undefined, run, built)).toBe(0);
    const script = calls[0]!.cmd;
    expect(script).not.toMatch(/cargo build/);
    expect(script).toContain(".fingerprint");
    expect(script).toContain("on boat:test");
    expect(firstPackedPath(calls[0]!.input!)).toBe("target/fast/liblivemods.so");
    expect(logs.join("\n")).toContain("rebuilt: livemods");
    expect(logs.at(-1)).toContain("build ok");
  });

  test("with no compute machine the box builds as before", async () => {
    const calls: string[] = [];
    const run = async (cmd: string): Promise<SshResult> => (calls.push(cmd), { status: 0, stdout: "", stderr: "" });
    expect(await runBuild(["livemods"], undefined, run, async () => null)).toBe(0);
    expect(calls[0]).toMatch(/cargo build --profile fast -p .*livemods/);
  });

  test("client DLLs, tests and standalone crates never go to compute", async () => {
    let asked = 0;
    const builder: OffBoxBuilder = async () => (asked++, null);
    const run = async (): Promise<SshResult> => ({ status: 0, stdout: "", stderr: "" });
    await runBuild(["livemods", "--test"], undefined, run, builder);
    await runBuild(["dll", "--no-download"], undefined, run, builder);
    expect(asked).toBe(0);
  });
});

describe("live build with compute", () => {
  test("prebuilt: the host hashes what it got and runs no cargo; both scripts parse", () => {
    const pre = liveBuildScript("all", true);
    expect(pre.script).not.toMatch(/cargo build/);
    expect(pre.script).toContain("STEP=prebuilt");
    expect(pre.script).toContain("LIVE_ARTIFACTS");
    expect(parses(pre.script).stderr).toBe("");
    const box = liveBuildScript("all", false);
    expect(box.script).toMatch(/cargo build --release/);
    expect(parses(box.script).stderr).toBe("");
    expect(pre.request.packages).toEqual(["arkfix", "livemods", "ark-panel", "arkswarm"]);
    expect(pre.request.artifacts).toEqual(["libarkfix.so", "liblivemods.so", "ark", "arkswarm"]);
    expect(liveBuildScript("gate", true).request.packages).toEqual(["ark-panel", "arkswarm"]);
  });
});
