// Server builds compile on compute and the box gets only the files; the box build is the fallback.
import { afterAll, describe, expect, spyOn, test } from "bun:test";
import { spawnSync } from "node:child_process";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { inflateSync } from "node:zlib";
import type { SshResult } from "../lib/ssh.ts";
import { cargoEnv, combineTargetSpecs, linuxMembers, runBuild, targetSpec, workspaceManifestScript, workspaceRoots } from "./build.ts";
import { describeLiveBuildFailure, liveBuildScript } from "./live.ts";
import {
  BOX_TRIPLE,
  COMPUTE_BUILD_TIMEOUT_MS,
  COMPUTE_NEED,
  compiledCrates,
  computeCommand,
  glibcFits,
  isWindowsPath,
  offBoxBuildScript,
  prebuiltOnBox,
  repoRoots,
  sanitizeComputeEnv,
  type OffBoxBuilder,
  type OffBoxRequest,
} from "./offbox.ts";

const BASH = process.platform === "win32" ? "C:/Program Files/Git/usr/bin/bash.exe" : "bash";
const parses = (script: string) => spawnSync(BASH, ["-n"], { input: script, encoding: "utf8" });

/** All file paths in a packDeltaFiles payload. */
function packedPaths(buf: Buffer): string[] {
  const raw = inflateSync(buf);
  const out: string[] = [];
  let off = 0;
  while (off + 4 <= raw.length) {
    const plen = raw.readUInt32LE(off);
    off += 4;
    if (plen === 0) break;
    out.push(raw.subarray(off, off + plen).toString("utf8"));
    off += plen + 32;
    const dlen = raw.readUInt32LE(off);
    off += 4 + dlen;
  }
  return out;
}

function livemodsRequest(): OffBoxRequest {
  const spec = targetSpec("livemods");
  const members = [...new Set([...linuxMembers(), ...spec.members])];
  return { packages: spec.packages, profile: "fast", artifacts: ["liblivemods.so"], env: cargoEnv(spec, "fast"), roots: workspaceRoots(spec.paths, members, undefined, true), members };
}

describe("the compute build script", () => {
  test("builds in a persistent cache workspace with the box's manifest, for the box's target, and copies only the artifacts out", () => {
    const req = livemodsRequest();
    const s = offBoxBuildScript(req, "target/offbox/x", workspaceManifestScript(req.members));
    expect(parses(s).stderr).toBe("");
    expect(parses(s).status).toBe(0);
    expect(s).toContain(`--target ${BOX_TRIPLE}`);
    expect(s).toContain("--profile fast");
    // The box's `fast` (dev, opt-level 0), not the repo's (release, opt-level 2).
    expect(s).toContain('inherits = "dev"');
    // Persistent cache target + mtime-preserving checksum sync so warm Boat VMs stay hot across worktrees.
    expect(s).toContain('CARGO_TARGET_DIR="$BASE/target"');
    // A Windows caller's CARGO_TARGET_DIR must never key Boat's $BASE or reach its cargo.
    expect(s).toContain("unset CARGO_TARGET_DIR");
    expect(s).toContain('BASE="$HOME/.cache/openark-offbox"');
    expect(s).toContain("OFFBOX_BASE $BASE");
    expect(s).not.toContain("${CARGO_TARGET_DIR");
    expect(s).toContain("rsync -rlp --checksum --delete");
    expect(s).toContain('cd "$S/ark-render"');
    expect(s).toContain('cp "$T/liblivemods.so" "$OUT/target/fast/"');
    expect(s).toContain("OFFBOX_GLIBC");
    // Members' ../ path deps come along (ark-stream needs ../helpers/steam-content).
    expect(s).toMatch(/'helpers\/steam-content'/);
    // Compute placement requires an exclusive Linux VM with cargo.
    expect(COMPUTE_NEED).toContain("quiet");
    expect(COMPUTE_NEED).toContain("os=linux");
    expect(COMPUTE_NEED).toContain("tool=cargo");
  });

  test("CARGO_TARGET_DIR sanitization: a Windows leak is stripped from the Linux compute env", () => {
    const env = sanitizeComputeEnv({ PATH: "/usr/bin", CARGO_TARGET_DIR: "C:\\Users\\jon\\OpenARK\\target" }); // public-leak: ok
    expect(env.CARGO_TARGET_DIR).toBeUndefined();
    expect(env.PATH).toBe("/usr/bin");
    expect(sanitizeComputeEnv({ CARGO_TARGET_DIR: "/home/jon/target" }).CARGO_TARGET_DIR).toBeUndefined(); // public-leak: ok
    expect(isWindowsPath("C:\\Users\\jon\\target")).toBe(true); // public-leak: ok
    expect(isWindowsPath("C:/Users/jon/target")).toBe(true); // public-leak: ok
    expect(isWindowsPath("\\\\server\\share\\target")).toBe(true);
    expect(isWindowsPath("/home/jon/target")).toBe(false); // public-leak: ok
    expect(COMPUTE_BUILD_TIMEOUT_MS).toBe(600_000);
  });

  test("roots become repo-root paths, excluding top-level Cargo.toml manifests and missing paths", () => {
    expect(repoRoots(["crates/livemods", "../helpers/ark-contracts", "../Cargo.toml", "Cargo.toml", "crates/no-such-crate"])).toEqual([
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

  test("the box gets only the built files and runs no cargo (multi-target arkfix + livemods)", async () => {
    const root = mkdtempSync(join(tmpdir(), "offbox-out-"));
    mkdirSync(join(root, "target", "fast"), { recursive: true });
    writeFileSync(join(root, "target", "fast", "libarkfix.so"), "ELF1");
    writeFileSync(join(root, "target", "fast", "difftest_replay"), "ELF1B");
    writeFileSync(join(root, "target", "fast", "liblivemods.so"), "ELF2");
    let gotReq: OffBoxRequest | null = null;
    const built: OffBoxBuilder = async (req) => {
      gotReq = req;
      return { root, files: ["target/fast/libarkfix.so", "target/fast/difftest_replay", "target/fast/liblivemods.so"], compiled: ["arkfix", "livemods"], place: "boat:test", ms: 1000 };
    };
    const calls: { cmd: string; input?: Buffer }[] = [];
    const run = async (cmd: string, o?: { input?: string | Buffer }): Promise<SshResult> => {
      calls.push({ cmd, input: o?.input as Buffer | undefined });
      return { status: 0, stdout: "", stderr: "" };
    };
    expect(await runBuild(["arkfix", "livemods"], undefined, run, built)).toBe(0);
    expect(gotReq!.packages).toEqual(["arkfix", "livemods"]);
    expect(gotReq!.artifacts).toEqual(["libarkfix.so", "difftest_replay", "liblivemods.so"]);
    const script = calls[0]!.cmd;
    expect(script).not.toMatch(/cargo build/);
    expect(script).toContain(".fingerprint");
    expect(script).toContain("on boat:test");
    expect(packedPaths(calls[0]!.input!)).toEqual(["target/fast/libarkfix.so", "target/fast/difftest_replay", "target/fast/liblivemods.so"]);
    expect(logs.join("\n")).toContain("rebuilt: arkfix, livemods");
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

  test("combineTargetSpecs merges packages and artifacts and rejects mixed OS targets", () => {
    const both = combineTargetSpecs(["arkfix", "livemods"]);
    expect(both.packages).toEqual(["arkfix", "livemods"]);
    expect(both.artifacts.map((a) => a.file)).toEqual(["libarkfix.so", "difftest_replay", "liblivemods.so"]);
    expect(() => combineTargetSpecs(["arkfix", "dll"])).toThrow(/Cannot mix Windows and Linux/);
  });
});

describe("live build with compute", () => {
  test("prebuilt and box scripts parse cleanly with bash -n for all, gate, and --libs (with quotes/spaces)", () => {
    const pre = liveBuildScript("all", true);
    expect(pre.script).not.toMatch(/cargo build/);
    expect(pre.script).toContain("STEP=prebuilt");
    expect(pre.script).toContain("LIVE_ARTIFACTS");
    expect(parses(pre.script).stderr).toBe("");
    expect(parses(pre.script).status).toBe(0);
    const box = liveBuildScript("all", false);
    expect(box.script).toMatch(/cargo build --release/);
    expect(parses(box.script).stderr).toBe("");
    expect(parses(box.script).status).toBe(0);
    expect(pre.request.packages).toEqual(["arkfix", "livemods", "ark-panel", "arkswarm"]);
    expect(pre.request.artifacts).toEqual(["libarkfix.so", "liblivemods.so", "ark", "arkswarm"]);
    const gate = liveBuildScript("gate", true);
    expect(gate.request.packages).toEqual(["ark-panel", "arkswarm"]);
    expect(parses(gate.script).stderr).toBe("");
    const withLibs = liveBuildScript({ libs: "/srv/ark/live/with space's" }, true);
    expect(parses(withLibs.script).stderr).toBe("");
    expect(parses(withLibs.script).status).toBe(0);
  });

  test("describeLiveBuildFailure names the failing step and ssh stderr", () => {
    const msg = describeLiveBuildFailure(2, "STEP=sync\nLIVE_STEP_FAILED prebuilt exit 1: chmod 755 ...", "ssh: connection reset");
    expect(msg).toContain("prebuilt exit 1");
    expect(msg).toContain("ssh stderr: ssh: connection reset");
  });
});
