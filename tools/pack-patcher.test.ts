// pack-patcher.test.ts — pure-core tests for tools/pack-patcher.ts bundle planning & compliance audit.
import { describe, expect, test } from "bun:test";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import {
  FORBIDDEN_LEGACY_FILENAMES,
  auditZeroCopyrightedGameFiles,
  defaultBundleEntries,
  parseArgs,
} from "./pack-patcher.ts";

describe("parseArgs", () => {
  test("defaults to dist/ark-patcher without zip or build skips", () => {
    const opts = parseArgs([], "/repo");
    expect(opts.outDir).toBe(path.join("/repo", "dist", "ark-patcher"));
    expect(opts.zip).toBe(false);
    expect(opts.dryRun).toBe(false);
    expect(opts.skipBuild).toBe(false);
    expect(opts.skipProve).toBe(false);
  });

  test("parses --zip-out, --dry-run, --skip-build, and --skip-prove", () => {
    const opts = parseArgs(
      ["--zip-out", "dist/custom.zip", "--dry-run", "--skip-build", "--skip-prove", "--json"],
      "/repo",
    );
    expect(opts.zip).toBe(true);
    expect(opts.zipOutPath).toBe(path.resolve("/repo", "dist", "custom.zip"));
    expect(opts.dryRun).toBe(true);
    expect(opts.skipBuild).toBe(true);
    expect(opts.skipProve).toBe(true);
    expect(opts.json).toBe(true);
  });

  test("rejects unknown arguments", () => {
    expect(() => parseArgs(["--bogus"], "/repo")).toThrow("Unknown argument");
  });
});

describe("defaultBundleEntries", () => {
  test("ASE-only bundle: patcher + ASE d3d11.dll, ark_symbols.bin, signed ark-payload/ (no ASA payloads)", () => {
    const entries = defaultBundleEntries("/repo", "/ase-repo");
    const dests = entries.map((e) => e.destRel);
    expect(dests).not.toContain("payloads/asa/VERSION.dll");
    expect(dests).not.toContain("payloads/asa/asa_client_prof.dll");
    expect(dests).not.toContain("payloads/asa/ark_renderer_host.dll");
    expect(dests).not.toContain("payloads/asa/ark_vk_pipeline.dll");
    expect(dests).not.toContain("payloads/asa/asa-client-stream.exe");
    expect(dests.every((d) => !d.startsWith("payloads/asa/"))).toBe(true);
    expect(dests).toContain("payloads/ase/d3d11.dll");
    expect(dests).toContain("payloads/ase/ark_symbols.bin");
    expect(dests).toContain("payloads/ase/ark_vk_pipeline.dll");
    expect(dests).toContain(process.platform === "win32" ? "ark-patcher.exe" : "ark-patcher");
    const patcher = entries[0];
    expect(patcher?.srcPath).toBe(path.join("/repo", "installer", "target", "release", process.platform === "win32" ? "ark-patcher.exe" : "ark-patcher"));
    // The patcher binary itself stays the only required artifact (payloads fail closed at install time).
    expect(entries.filter((e) => e.required)).toHaveLength(1);
  });
});

describe("auditZeroCopyrightedGameFiles", () => {
  test("passes a clean ASE bundle and flags game assets", () => {
    const dir = mkdtempSync(path.join(tmpdir(), "ark-patcher-audit-"));
    try {
      writeFileSync(path.join(dir, "ark-patcher.exe"), "exe");
      writeFileSync(path.join(dir, "ark_vk_pipeline.dll"), "vk");
      const clean = auditZeroCopyrightedGameFiles(dir);
      expect(clean.ok).toBe(true);
      expect(clean.checked).toBe(2);
      expect(FORBIDDEN_LEGACY_FILENAMES.size).toBe(0);

      writeFileSync(path.join(dir, "pakchunk0-Windows.pak"), "game-asset");
      const withPak = auditZeroCopyrightedGameFiles(dir);
      expect(withPak.ok).toBe(false);
      expect(withPak.violations.some((v) => v.includes(".pak"))).toBe(true);
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });
});
