// pack-patcher.test.ts — Offline unit tests for self-contained OpenARK.exe packager.
import { describe, expect, test } from "bun:test";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import {
  ASE_REPO_ROOT,
  auditZeroCopyrightedGameFiles,
  encodeCompactSymbolsBin,
  parseArgs,
  sha256File,
} from "./pack-patcher.ts";

describe("pack-patcher", () => {
  test("parseArgs parses self-contained flags and rejects retired --zip flag", () => {
    const opts = parseArgs(["--version", "v0.1.0", "--build-payloads", "--require-all-payloads", "--json"]);
    expect(opts.version).toBe("0.1.0");
    expect(opts.buildPayloads).toBe(true);
    expect(opts.requireAllPayloads).toBe(true);
    expect(opts.json).toBe(true);
    expect(() => parseArgs(["--zip"])).toThrow(/Unknown argument: --zip/);
  });

  test("encodeCompactSymbolsBin encodes checked-in ark_symbols.json cleanly (bit-exact with pdbscan when available)", () => {
    const jsonPath = path.join(ASE_REPO_ROOT, "crates", "ark-render", "generated", "ark_symbols.json");
    expect(existsSync(jsonPath)).toBe(true);
    const tmp = mkdtempSync(path.join(tmpdir(), "openark-sym-test-"));
    try {
      const outBin = path.join(tmp, "ark_symbols.bin");
      const n = encodeCompactSymbolsBin(jsonPath, outBin);
      const buf = readFileSync(outBin);
      expect(n).toBe(buf.length);
      expect(buf.subarray(0, 8).toString("ascii")).toBe("ARKSYMV1");
      expect(buf.readUInt32LE(8)).toBe(1);
      expect(buf.readUInt32LE(24)).toBeGreaterThan(400);

      const pdbscan = path.join(ASE_REPO_ROOT, "target", "release", process.platform === "win32" ? "pdbscan.exe" : "pdbscan");
      const pdbPath = "C:\\Program Files (x86)\\Steam\\steamapps\\common\\ARK\\ShooterGame\\Binaries\\Win64\\ShooterGame.pdb";
      if (process.platform === "win32" && existsSync(pdbscan) && existsSync(pdbPath)) {
        const refBin = path.join(tmp, "ref.bin");
        const r = Bun.spawnSync([
          pdbscan,
          "client",
          "export-symbols",
          refBin,
          "--src",
          path.join(ASE_REPO_ROOT, "crates", "ark-render", "src"),
          "--src",
          path.join(ASE_REPO_ROOT, "crates", "ark-render", "examples", "benchcheck.rs"),
        ]);
        expect(r.exitCode).toBe(0);
        expect(sha256File(outBin)).toBe(sha256File(refBin));
      }
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  });

  test("auditZeroCopyrightedGameFiles rejects game assets and executables", () => {
    const tmp = mkdtempSync(path.join(tmpdir(), "openark-audit-test-"));
    try {
      mkdirSync(path.join(tmp, "asa"), { recursive: true });
      writeFileSync(path.join(tmp, "asa", "VERSION.dll"), "ok");
      expect(auditZeroCopyrightedGameFiles(tmp).ok).toBe(true);

      writeFileSync(path.join(tmp, "asa", "pakchunk0-Windows.ucas"), "forbidden");
      const bad = auditZeroCopyrightedGameFiles(tmp);
      expect(bad.ok).toBe(false);
      expect(bad.violations[0]).toContain(".ucas");
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  });
});
