// pack-patcher.pbt.test.ts — Stage 3G · Agent 3G.2: @anomaly/tear property
// bug-hunt on pack-patcher.ts bundle audit (ZERO GPU / ZERO cargo). Every
// property here was run against the pre-fix code first; the shrunk `tpbt1_...`
// counterexamples it caught are pinned as deterministic tests below, and the
// properties stay as permanent regression coverage.

import { describe, expect, test } from "bun:test";
import { gen, property } from "@anomaly/tear/pbt";
import { propTest } from "@anomaly/tear/pbt/bun";
import { mkdirSync, mkdtempSync, readdirSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import {
  FORBIDDEN_GAME_EXTENSIONS,
  FORBIDDEN_GAME_FILENAMES,
  auditZeroCopyrightedGameFiles,
} from "./pack-patcher";

/**
 * Intended audit semantics (oracle): normalize each path segment off both
 * separators, cut NTFS ADS (`:stream`), strip trailing dots/spaces Windows
 * ignores, lowercase. A file is a violation when its normalized basename is
 * a forbidden game binary OR any dot-suffix of the basename is a forbidden
 * game-asset extension (so `evil.pak.txt`, `.pak`, `evil.pak ` all count).
 */
function oracleViolates(rel: string): boolean {
  const segments = rel.split(/[\\/]+/).filter((s) => s.length > 0);
  const rawBase = segments[segments.length - 1] ?? "";
  const base = rawBase.split(":")[0]!.replace(/[\s.]+$/, "").toLowerCase();
  if (FORBIDDEN_GAME_FILENAMES.has(base)) return true;
  const parts = base.split(".");
  for (let i = 1; i < parts.length; i++) {
    if (FORBIDDEN_GAME_EXTENSIONS.has(`.${parts[i]}`)) return true;
  }
  return false;
}

function listRelPaths(root: string, dir: string = root, out: string[] = []): string[] {
  for (const ent of readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, ent.name);
    if (ent.isDirectory()) listRelPaths(root, full, out);
    else out.push(path.relative(root, full).replace(/\\/g, "/"));
  }
  return out.sort();
}

const nameGen = gen.oneOf(
  gen.constantFrom(
    // Clean bundle members (must never false-positive).
    "ark-patcher.exe", "ark_vk_pipeline.dll", "ark_renderer_host.dll",
    "VERSION.dll", "asa_client_prof.dll", "README.txt", "SHA256SUMS.txt",
    "payload-v1.dll", "payload-v1.manifest.json", "notes.txt", "archive.tar.gz",
    "noext", "pak", "my.txt.notes",
    // Forbidden plain / case / nested-style variants.
    "pakchunk0-Windows.pak", "PAKCHUNK0.PAK", "global.Ucas", "global.utoc",
    "ShooterGame.pdb", "TheIsland.umap", "movie.bk2", "clip.mp4",
    "ArkAscended.exe", "steam_api64.dll", "STEAM_API64.DLL",
    // Smuggling spellings: dotfile, trailing dot/space, double extensions.
    ".pak", ".ucas", "evil.pak ", "evil.pak.", "evil.pak..", "evil.ucas ",
    "ArkAscended.exe ", "ArkAscended.exe.", "evil.pak.txt", "evil.txt.pak",
    "evil.pak.backup", "game.uasset ", "x.PDB.",
  ),
  gen.record({
    stem: gen.constantFrom("pakchunk0", "global", "evil", "TheIsland", "clip"),
    mid: gen.constantFrom("", ".txt", ".backup", ".v2"),
    ext: gen.constantFrom(".pak", ".PAK", ".ucas", ".utoc", ".pdb", ".txt", ".dll", ".pak ", ".pak."),
    trail: gen.constantFrom("", " ", ".", " ."),
  }).map((r) => `${r.stem}${r.mid}${r.ext}${r.trail}`),
);

describe("auditZeroCopyrightedGameFiles properties (Stage 3G.2)", () => {
  propTest(
    "audit: ok iff no on-disk file violates the normalized forbidden oracle (nested + smuggled names)",
    { maxRuns: 50 },
    property(
      gen.array(nameGen, { minLength: 1, maxLength: 5 }),
      gen.constantFrom("", "payloads/asa", "a/b/c", "deep"),
      (names, subdir) => {
        const dir = mkdtempSync(path.join(tmpdir(), "pack-audit-pbt-"));
        try {
          writeFileSync(path.join(dir, "ark-patcher.exe"), "exe");
          const targetDir = subdir ? path.join(dir, ...subdir.split("/")) : dir;
          if (subdir) mkdirSync(targetDir, { recursive: true });
          for (const name of names) {
            try {
              writeFileSync(path.join(targetDir, name), "data");
            } catch {
              // Filesystem rejects some spellings (e.g. separators); the
              // oracle below is computed from what actually landed on disk.
            }
          }
          const onDisk = listRelPaths(dir);
          const expectViolation = onDisk.some(oracleViolates);
          const result = auditZeroCopyrightedGameFiles(dir);
          expect(result.checked, "checked-count").toBe(onDisk.length);
          expect(result.ok, `onDisk=${JSON.stringify(onDisk)}`).toBe(!expectViolation);
          if (expectViolation) {
            expect(result.violations.length, "violations-listed").toBeGreaterThan(0);
          }
        } finally {
          rmSync(dir, { recursive: true, force: true });
        }
      },
    ),
  );

  // Shrunk pre-fix token: tpbt1_VFBCVAEA4w-YPWTQT8EFAAEAAAIAGSYAAAIAAAQABwAABAEABAIAAwMBAgMCAQAEAQMEAYBIfRs
  test("pinned: dotfile `.pak` is a game asset, not an extension-less name", () => {
    const dir = mkdtempSync(path.join(tmpdir(), "pack-audit-dotfile-"));
    try {
      writeFileSync(path.join(dir, "ark-patcher.exe"), "exe");
      writeFileSync(path.join(dir, ".pak"), "game-asset");
      const r = auditZeroCopyrightedGameFiles(dir);
      expect(r.ok).toBe(false);
      expect(r.violations.some((v) => v.includes(".pak"))).toBe(true);
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  test("pinned: trailing dot/space cannot smuggle `.pak`/`.ucas`/game binaries past the audit", () => {
    for (const bad of ["evil.pak ", "evil.pak.", "evil.ucas ", "ArkAscended.exe ", "ArkAscended.exe.", "game.PDB."]) {
      const dir = mkdtempSync(path.join(tmpdir(), "pack-audit-trail-"));
      try {
        writeFileSync(path.join(dir, "ark-patcher.exe"), "exe");
        writeFileSync(path.join(dir, bad), "game-asset");
        const r = auditZeroCopyrightedGameFiles(dir);
        expect(r.ok, JSON.stringify(bad)).toBe(false);
      } finally {
        rmSync(dir, { recursive: true, force: true });
      }
    }
  });

  test("pinned: forbidden extension buried under a double extension still counts", () => {
    for (const bad of ["evil.pak.txt", "evil.pak.backup", "global.ucas.txt"]) {
      const dir = mkdtempSync(path.join(tmpdir(), "pack-audit-double-"));
      try {
        writeFileSync(path.join(dir, "ark-patcher.exe"), "exe");
        writeFileSync(path.join(dir, bad), "game-asset");
        expect(auditZeroCopyrightedGameFiles(dir).ok, JSON.stringify(bad)).toBe(false);
      } finally {
        rmSync(dir, { recursive: true, force: true });
      }
    }
  });

  test("pinned: deeply nested forbidden assets are caught wherever they hide", () => {
    const dir = mkdtempSync(path.join(tmpdir(), "pack-audit-deep-"));
    try {
      writeFileSync(path.join(dir, "ark-patcher.exe"), "exe");
      mkdirSync(path.join(dir, "a", "b", "c"), { recursive: true });
      writeFileSync(path.join(dir, "a", "b", "c", "pakchunk99-Windows.UCAS"), "game-asset");
      const r = auditZeroCopyrightedGameFiles(dir);
      expect(r.ok).toBe(false);
      expect(r.checked).toBe(2);
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  test("pinned: a symlinked `.pak` is audited by its link name, not skipped", () => {
    const dir = mkdtempSync(path.join(tmpdir(), "pack-audit-link-"));
    try {
      writeFileSync(path.join(dir, "ark-patcher.exe"), "exe");
      writeFileSync(path.join(dir, "real.txt"), "data");
      let linked = true;
      try {
        symlinkSync(path.join(dir, "real.txt"), path.join(dir, "linked.pak"));
      } catch {
        linked = false; // No symlink privilege on this host; property above covers ordinary files.
      }
      if (linked) {
        expect(auditZeroCopyrightedGameFiles(dir).ok).toBe(false);
      }
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  test("pinned: clean bundle with look-alike names still passes", () => {
    const dir = mkdtempSync(path.join(tmpdir(), "pack-audit-clean-"));
    try {
      for (const name of ["ark-patcher.exe", "pak", "my.txt.notes", "archive.tar.gz", "payload-v1.manifest.json"]) {
        writeFileSync(path.join(dir, name), "data");
      }
      const r = auditZeroCopyrightedGameFiles(dir);
      expect(r.ok).toBe(true);
      expect(r.checked).toBe(5);
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });
});
