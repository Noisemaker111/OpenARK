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
  test("ships the Vulkan pipeline DLL for both games and the ASA renderer host for Perf only", () => {
    const entries = defaultBundleEntries("/repo", "/ase-repo");
    const dests = entries.map((e) => e.destRel);
    expect(dests).toContain("payloads/asa/ark_vk_pipeline.dll");
    expect(dests).toContain("payloads/ase/ark_vk_pipeline.dll");
    expect(dests).toContain("payloads/asa/VERSION.dll");
    expect(dests).toContain("payloads/asa/asa_client_prof.dll");
    expect(dests).toContain("payloads/asa/ark_renderer_host.dll");
    expect(dests).not.toContain("payloads/ase/ark_renderer_host.dll");
    const host = entries.find((e) => e.destRel === "payloads/asa/ark_renderer_host.dll");
    expect(host?.srcPath).toContain("ark_renderer_host.dll");
    expect(host?.label.toLowerCase()).toContain("ark_renderer_host");
    // The patcher binary itself stays the only required artifact (payloads fail closed at install time).
    expect(entries.filter((e) => e.required)).toHaveLength(1);
  });
});

describe("auditZeroCopyrightedGameFiles", () => {
  test("passes a clean bundle (renderer host allowed) and flags game assets", () => {
    const dir = mkdtempSync(path.join(tmpdir(), "ark-patcher-audit-"));
    try {
      writeFileSync(path.join(dir, "ark-patcher.exe"), "exe");
      writeFileSync(path.join(dir, "ark_vk_pipeline.dll"), "vk");
      // ark_renderer_host.dll is now a first-class ASA Perf payload, not a forbidden legacy file.
      writeFileSync(path.join(dir, "ark_renderer_host.dll"), "renderer-host");
      const clean = auditZeroCopyrightedGameFiles(dir);
      expect(clean.ok).toBe(true);
      expect(clean.checked).toBe(3);
      expect(FORBIDDEN_LEGACY_FILENAMES.has("ark_renderer_host.dll")).toBe(false);
      rmSync(path.join(dir, "ark_renderer_host.dll"));

      writeFileSync(path.join(dir, "pakchunk0-Windows.pak"), "game-asset");
      const withPak = auditZeroCopyrightedGameFiles(dir);
      expect(withPak.ok).toBe(false);
      expect(withPak.violations.some((v) => v.includes(".pak"))).toBe(true);
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });
});
