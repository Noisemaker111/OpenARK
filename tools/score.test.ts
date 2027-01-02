import { describe, expect, test } from "bun:test";
import { createHash } from "node:crypto";
import {
  existsSync,
  lstatSync,
  mkdtempSync,
  mkdirSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import os from "node:os";
import path from "node:path";
import {
  appendHistoryIfChanged,
  computeScorerKey,
  parseScoreArgs,
  pathMatchesAnyPrefix,
  publishScoresAtomic,
  verdictMappingsForSide,
  withEphemeralVerdicts,
  type SideScore,
} from "./score";

function makeTempDir(prefix: string): string {
  return mkdtempSync(path.join(os.tmpdir(), prefix));
}

function populateVerdicts(scoresDir: string): void {
  for (const side of ["server", "client"] as const) {
    for (const m of verdictMappingsForSide(scoresDir, side)) {
      mkdirSync(path.dirname(m.source), { recursive: true });
      writeFileSync(m.source, `dummy-${side}-${path.basename(m.source)}\n`);
    }
  }
}

describe("score helpers", () => {
  test("pathMatchesAnyPrefix handles exact files and directory prefixes", () => {
    const serverPrefixes = ["blood-ark-server", "blood-ark-core", "workspace.blood"];
    expect(pathMatchesAnyPrefix("docs/scores.md", serverPrefixes)).toBe(false);
    expect(pathMatchesAnyPrefix("tools/score.ts", serverPrefixes)).toBe(false);
    expect(pathMatchesAnyPrefix("blood-ark-client/ui.blood", serverPrefixes)).toBe(false);
    expect(pathMatchesAnyPrefix("blood-ark-server/main.blood", serverPrefixes)).toBe(true);
    expect(pathMatchesAnyPrefix("blood-ark-server-extra/main.blood", serverPrefixes)).toBe(false);
    expect(pathMatchesAnyPrefix("blood-ark-core/lib.blood", serverPrefixes)).toBe(true);
    expect(pathMatchesAnyPrefix("workspace.blood", serverPrefixes)).toBe(true);
  });

  test("parseScoreArgs accepts valid flags and rejects bad --side", () => {
    const opts = parseScoreArgs(["--side=server", "--dry-run", "--json", "--refresh-answers"], "/repo");
    expect(opts.side).toBe("server");
    expect(opts.dryRun).toBe(true);
    expect(opts.json).toBe(true);
    expect(opts.refreshAnswers).toBe(true);
    expect(opts.incremental).toBe(true);
    expect(() => parseScoreArgs(["--side=invalid"], "/repo")).toThrow("invalid --side=invalid");
  });

  test("withEphemeralVerdicts symlinks cleanly, restores backups, and cleans up on throw", () => {
    const root = makeTempDir("score-repo-");
    const scoresDir = makeTempDir("score-data-");
    try {
      populateVerdicts(scoresDir);
      // Pre-existing file on one target must be preserved across the call.
      const existingTarget = path.join(root, "stock-answers/verdicts.tsv");
      mkdirSync(path.dirname(existingTarget), { recursive: true });
      writeFileSync(existingTarget, "original-content\n");

      const seen = withEphemeralVerdicts(root, scoresDir, "server", () => {
        expect(lstatSync(existingTarget).isFile()).toBe(true);
        expect(lstatSync(existingTarget).isSymbolicLink()).toBe(false);
        return readFileSync(existingTarget, "utf8");
      });
      expect(seen).toContain("dummy-server-verdicts.tsv");
      // Original file restored; symlink-only targets deleted.
      expect(lstatSync(existingTarget).isSymbolicLink()).toBe(false);
      expect(readFileSync(existingTarget, "utf8")).toBe("original-content\n");
      expect(existsSync(path.join(root, "stock-answers/verdicts-by-value.tsv"))).toBe(false);

      // Cleanup also runs when the callback throws.
      expect(() =>
        withEphemeralVerdicts(root, scoresDir, "client", () => {
          expect(lstatSync(path.join(root, "client-answers/verdicts.tsv")).isFile()).toBe(true);
          expect(lstatSync(path.join(root, "client-answers/verdicts.tsv")).isSymbolicLink()).toBe(false);
          throw new Error("boom");
        }),
      ).toThrow("boom");
      expect(existsSync(path.join(root, "client-answers/verdicts.tsv"))).toBe(false);
      expect(existsSync(path.join(root, "client-answers/script-verdicts.tsv"))).toBe(false);
    } finally {
      rmSync(root, { recursive: true, force: true });
      rmSync(scoresDir, { recursive: true, force: true });
    }
  });

  test("publishScoresAtomic updates latest files, SHA256SUMS, and history idempotently", () => {
    const scoresDir = makeTempDir("score-pub-");
    try {
      const latestDir = path.join(scoresDir, "latest");
      mkdirSync(latestDir, { recursive: true });
      writeFileSync(path.join(latestDir, "denied-exact-server.tsv"), "keep-me\n");

      const prevServer: SideScore = {
        product: "ARK server, whole list",
        matched: 35000,
        present: 11000,
        total: 48131,
        parts: [{ name: "setting", matched: 700, present: 2800, total: 3547 }],
        commit: "1111111111111111111111111111111111111111",
        scriptCommit: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        at: "2027-01-01T00:00:00Z",
      };
      publishScoresAtomic(scoresDir, prevServer.commit, prevServer.scriptCommit, { server: prevServer }, prevServer.at);

      const nextServer: SideScore = {
        ...prevServer,
        matched: 35100,
        present: 10900,
        parts: [{ name: "setting", matched: 800, present: 2700, total: 3547 }],
        commit: "2222222222222222222222222222222222222222",
        at: "2027-01-02T00:00:00Z",
      };
      publishScoresAtomic(scoresDir, nextServer.commit, nextServer.scriptCommit, { server: nextServer }, nextServer.at);

      const summary = JSON.parse(readFileSync(path.join(latestDir, "summary.json"), "utf8"));
      expect(summary.commit).toBe(nextServer.commit);
      expect(summary.previous_refresh_commit).toBe(prevServer.commit);
      expect(summary.server.current.matched).toBe(35100);
      expect(summary.server.delta_vs_previous_refresh.matched).toBe(100);
      expect(summary.server.changed_vs_previous_refresh).toHaveLength(1);
      expect(summary.server.changed_vs_previous_refresh[0].delta_matched).toBe(100);

      // Verify SHA256SUMS includes both updated and preserved files and every hash matches.
      const sumsText = readFileSync(path.join(latestDir, "SHA256SUMS"), "utf8").trim().split("\n");
      expect(sumsText.some((l) => l.endsWith("  denied-exact-server.tsv"))).toBe(true);
      expect(sumsText.some((l) => l.endsWith("  server-score.json"))).toBe(true);
      expect(sumsText.some((l) => l.endsWith("  summary.json"))).toBe(true);
      for (const line of sumsText) {
        const [digest, name] = line.split("  ");
        const actual = createHash("sha256").update(readFileSync(path.join(latestDir, name!))).digest("hex");
        expect(actual).toBe(digest);
      }

      // history.jsonl has 2 entries; re-appending identical score+commit is a no-op.
      expect(appendHistoryIfChanged(scoresDir, "server", nextServer)).toBe(false);
      const historyLines = readFileSync(path.join(scoresDir, "history.jsonl"), "utf8").trim().split("\n");
      expect(historyLines).toHaveLength(2);
    } finally {
      rmSync(scoresDir, { recursive: true, force: true });
    }
  });

  test("computeScorerKey is deterministic and tracks .blood edits", () => {
    const root = makeTempDir("score-key-");
    try {
      mkdirSync(path.join(root, "ark-server-list"), { recursive: true });
      const f = path.join(root, "ark-server-list/main.blood");
      writeFileSync(f, "fn main() {}\n");
      const k1 = computeScorerKey(root, "server", "blood 0.0.28");
      const k2 = computeScorerKey(root, "server", "blood 0.0.28");
      expect(k1).toBe(k2);
      writeFileSync(f, "fn main() { let x = 1 }\n");
      const k3 = computeScorerKey(root, "server", "blood 0.0.28");
      expect(k3).not.toBe(k1);
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  });
});
