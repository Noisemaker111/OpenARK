// e2e-steam-clean.test.ts — unit tests for PE64 inspection / snapshots / launcher validation,
// plus a full real-binary integration run when the compiled artifacts are present.
import { describe, expect, test } from "bun:test";
import { existsSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import {
  assertIsolatedSteamRoot,
  binaryCandidates,
  buildMockLocalconfigVdf,
  diffSnapshots,
  findOpenarkLeftovers,
  inspectPe64,
  parseArgs,
  resolveRealBinaries,
  runCleanSteamE2e,
  snapshotTree,
  snapshotsEqual,
  validateLauncherCmd,
} from "./e2e-steam-clean.ts";

/** Build a minimal synthetic PE32+ image with one section and the given export names. */
function syntheticPe64(exportsList: string[]): Buffer {
  const buf = Buffer.alloc(1024, 0);
  buf[0] = 0x4d; // MZ
  buf[1] = 0x5a;
  const peOff = 0x80;
  buf.writeUInt32LE(peOff, 0x3c);
  buf.write("PE\0\0", peOff, "latin1");
  buf.writeUInt16LE(0x8664, peOff + 4); // machine x86_64
  buf.writeUInt16LE(1, peOff + 6); // one section
  buf.writeUInt16LE(240, peOff + 20); // optional header size (PE32+)
  buf.writeUInt16LE(0x20b, peOff + 24); // PE32+ magic
  const secOff = peOff + 24 + 240;
  const secRva = 0x1000;
  const secRaw = 0x200;
  buf.writeUInt32LE(secRva, secOff + 12);
  buf.writeUInt32LE(0x200, secOff + 8);
  buf.writeUInt32LE(secRaw, secOff + 20);
  // Export directory at RVA secRva (file offset secRaw): count @+24, names RVA @+32.
  const expOff = secRaw;
  buf.writeUInt32LE(exportsList.length, expOff + 24);
  const namesRva = secRva + 0x40;
  buf.writeUInt32LE(namesRva, expOff + 32);
  buf.writeUInt32LE(secRva, peOff + 24 + 112); // export dir RVA (PE32+ DataDirectory[0])
  buf.writeUInt32LE(0x200, peOff + 24 + 116); // export dir size
  let strOff = secRaw + 0x80;
  exportsList.forEach((name, i) => {
    buf.writeUInt32LE(secRva + (strOff - secRaw), secRaw + 0x40 + i * 4);
    buf.write(name, strOff, "latin1");
    strOff += name.length + 1;
  });
  return buf;
}

describe("parseArgs", () => {
  test("defaults: no keep, no json, no receipt/tempRoot", () => {
    const o = parseArgs([], "/repo");
    expect(o.keep).toBe(false);
    expect(o.json).toBe(false);
    expect(o.receiptPath).toBeNull();
    expect(o.tempRoot).toBeNull();
  });

  test("parses --keep/--json/--receipt/--temp-root", () => {
    const o = parseArgs(["--keep", "--json", "--receipt", "r.json", "--temp-root", "C:\\t\\openark-steam-e2e-x"], "/repo");
    expect(o.keep).toBe(true);
    expect(o.json).toBe(true);
    expect(o.receiptPath).toBe(path.resolve("/repo", "r.json"));
    expect(o.tempRoot).toBe(path.resolve("/repo", "C:\\t\\openark-steam-e2e-x"));
  });

  test("rejects unknown flags and missing values", () => {
    expect(() => parseArgs(["--bogus"], "/repo")).toThrow("Unknown argument");
    expect(() => parseArgs(["--receipt"], "/repo")).toThrow("--receipt requires");
  });
});

describe("inspectPe64", () => {
  test("accepts a synthetic PE32+ x86_64 image and lists its exports", () => {
    const info = inspectPe64(syntheticPe64(["ark_vk_pipeline_abi_version", "ark_vk_pipeline_create"]));
    expect(info.isPe64).toBe(true);
    expect(info.machine).toBe("8664");
    expect(info.exports).toEqual(["ark_vk_pipeline_abi_version", "ark_vk_pipeline_create"]);
  });

  test("rejects truncated, non-MZ, wrong-machine, and PE32 (32-bit) images", () => {
    expect(inspectPe64(Buffer.from("tiny")).isPe64).toBe(false);
    const notMz = syntheticPe64([]);
    notMz[0] = 0x00;
    expect(inspectPe64(notMz).problems.join(" ")).toContain("MZ");
    const arm64 = syntheticPe64([]);
    arm64.writeUInt16LE(0xaa64, 0x84);
    const armInfo = inspectPe64(arm64);
    expect(armInfo.isPe64).toBe(false);
    expect(armInfo.problems.join(" ")).toContain("8664");
    const pe32 = syntheticPe64([]);
    pe32.writeUInt16LE(0x10b, 0x98);
    expect(inspectPe64(pe32).isPe64).toBe(false);
  });
});

describe("binaryCandidates", () => {
  test("covers both games with the Vulkan ABI export requirement and no legacy host", () => {
    const cands = binaryCandidates("/repo", "/ase");
    const labels = cands.map((c) => c.label);
    expect(labels.some((l) => l.includes("ark-patcher"))).toBe(true);
    expect(labels.some((l) => l.includes("asa_client_prof"))).toBe(true);
    expect(labels.some((l) => l.includes("ark_vk_pipeline"))).toBe(true);
    expect(labels.some((l) => l.includes("d3d11"))).toBe(true);
    expect(labels.some((l) => l.includes("ark_payload"))).toBe(true);
    const vk = cands.find((c) => c.label === "ark_vk_pipeline.dll");
    expect(vk?.requiredExports).toContain("ark_vk_pipeline_abi_version");
    for (const c of cands) {
      expect(c.destRel.toLowerCase()).not.toContain("ark_renderer_host");
      expect(c.candidates.join(" ").toLowerCase()).not.toContain("ark_renderer_host");
    }
  });
});

describe("snapshot helpers", () => {
  test("diffSnapshots reports added/removed/modified; equality is exact", () => {
    const before = { "a.txt": "1", "b.txt": "2", "c.txt": "3" };
    const after = { "a.txt": "1", "b.txt": "XX", "d.txt": "4" };
    expect(diffSnapshots(before, after)).toEqual({ added: ["d.txt"], removed: ["c.txt"], modified: ["b.txt"] });
    expect(snapshotsEqual(before, { ...before })).toBe(true);
    expect(snapshotsEqual(before, after)).toBe(false);
  });

  test("snapshotTree + findOpenarkLeftovers on a real temp tree", () => {
    const dir = mkdtempSync(path.join(tmpdir(), "openark-steam-e2e-test-"));
    try {
      mkdirSync(path.join(dir, "sub"), { recursive: true });
      writeFileSync(path.join(dir, "game.exe"), "ORIG");
      writeFileSync(path.join(dir, "sub", "ark_vk_pipeline.dll"), "LEFTOVER");
      writeFileSync(path.join(dir, "sub", "save.dat"), "KEEP");
      const snap = snapshotTree(dir);
      expect(Object.keys(snap)).toHaveLength(3);
      expect(findOpenarkLeftovers(dir)).toEqual(["sub/ark_vk_pipeline.dll"]);
      writeFileSync(path.join(dir, "game.exe"), "ORIG");
      expect(snapshotsEqual(snapshotTree(dir), snap)).toBe(true);
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });
});

describe("validateLauncherCmd + mock VDF", () => {
  test("resolves %WIN64% refs and flags missing files without executing", () => {
    const dir = mkdtempSync(path.join(tmpdir(), "openark-launcher-test-"));
    try {
      writeFileSync(path.join(dir, "ArkAscended.exe"), "EXE");
      writeFileSync(path.join(dir, "asa-client-stream.exe"), "EXE");
      const cmd = [
        `if not exist "%WIN64%\\asa-client-stream.exe" ( exit /b 1 )`,
        `start "" /B "%WIN64%\\asa-client-stream.exe" --from-config "%CFG%"`,
        `"%WIN64%\\ArkAscended.exe" -NoBattlEye -arkstream %*`,
        `"%WIN64%\\missing.dll"`,
        `if exist "%WIN64%\\ark-stream.exe" ( start "" /B "%WIN64%\\ark-stream.exe" )`,
      ].join("\r\n");
      const v = validateLauncherCmd(cmd, dir, "ArkAscended.exe");
      expect(v.hasGameExeRef).toBe(true);
      expect(v.missing).toEqual(["missing.dll"]);
      expect(v.optionalMissing).toEqual(["ark-stream.exe"]);
      expect(v.refs).toContain("asa-client-stream.exe");
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  test("mock localconfig.vdf is canonical (round-trip stable) and carries both games' flags", () => {
    const vdf = buildMockLocalconfigVdf();
    expect(vdf).toContain(`"2399830"`);
    expect(vdf).toContain(`"-d3d12 -ResX=1920"`);
    expect(vdf).toContain(`"-nomansky"`);
    expect(vdf.endsWith("}\n")).toBe(true);
    // Leaf lines use the serializer's \t\t separator.
    expect(vdf).toContain(`"LaunchOptions"\t\t"-d3d12 -ResX=1920"`);
  });
});

describe("assertIsolatedSteamRoot", () => {
  test("accepts temp openark-steam-e2e trees, refuses real Steam locations", () => {
    expect(() =>
      assertIsolatedSteamRoot(path.join(tmpdir(), "opencode", "openark-steam-e2e-abc123", "Steam")),
    ).not.toThrow();
    expect(() =>
      assertIsolatedSteamRoot("C:\\Program Files (x86)\\Steam\\steamapps\\common\\ARK"),
    ).toThrow("Program Files");
    expect(() => assertIsolatedSteamRoot("C:\\Users\\someone\\Games\\Steam")).toThrow("isolated");
  });
});

// Full integration: only when every real binary has actually been built on this machine.
const resolvedNow = resolveRealBinaries();
const allRealPresent =
  resolvedNow.every((b) => b.srcPath !== null && b.proof?.isPe64 === true) &&
  existsSync(path.join(ASE_REPO_ROOT_SENTINEL(), "target", "release", "ark_symbols.bin"));

function ASE_REPO_ROOT_SENTINEL(): string {
  // binaryCandidates already resolved ASE paths; reuse the d3d11 candidate's repo root.
  const d3d11 = resolvedNow.find((b) => b.label.includes("d3d11"))!;
  return path.resolve(path.dirname(d3d11.srcPath!), "..", "..");
}

describe("full clean Steam E2E (real binaries)", () => {
  const runIt = allRealPresent ? test : test.skip;
  runIt(
    "install -> cutover/perf -> selective uninstall restores both games byte-for-byte",
    async () => {
      const receipt = await runCleanSteamE2e({ keep: false, json: false, receiptPath: null, tempRoot: null });
      expect(receipt.ok).toBe(true);
      expect(receipt.syntheticFallback).toBe(false);
      expect(receipt.games.map((g) => g.game)).toEqual(["asa", "ase"]);
      expect(receipt.binaries.length).toBe(7);
      expect(receipt.binaries.every((b) => b.isPe64 && b.bytes > 0)).toBe(true);
      const asa = receipt.games[0];
      const ase = receipt.games[1];
      expect(asa.realShaderCutoverRecorded).toBe(true);
      expect(asa.originalTreeRestored).toBe(true);
      expect(asa.leftovers).toEqual([]);
      expect(ase.aseCutoverFailsClosed).toBe(true);
      expect(ase.originalTreeRestored).toBe(true);
      expect(ase.leftovers).toEqual([]);
      expect(receipt.finalVdfByteIdentical).toBe(true);
      expect(receipt.forbiddenLegacyPresent).toEqual([]);
      expect(receipt.checks.length).toBeGreaterThan(15);
      expect(existsSync(receipt.tempRoot)).toBe(false); // cleaned up (no --keep)
    },
    300_000,
  );
});
