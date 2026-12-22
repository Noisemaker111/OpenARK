import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { evaluateRecordedReleases, evaluateReplay, type ReplayFixture, validateStreamConfigFixture } from "./code-step.ts";

const root = resolve(import.meta.dir, "../..");

describe("code-only release probes (ask 74)", () => {
  test("phone-server and shrink-gate real server replays pass", () => {
    for (const id of ["phone-server", "shrink-gate"]) {
      const f = JSON.parse(readFileSync(join(root, `tools/ingame/files/replays/${id}.json`), "utf8")) as ReplayFixture;
      expect(evaluateReplay(f).ok).toBe(true);
    }
  });

  test("crafting real server replay passes all 11 cases, while the old broken capture still fails", () => {
    const f = JSON.parse(readFileSync(join(root, "tools/ingame/files/replays/crafting.json"), "utf8")) as ReplayFixture;
    expect(evaluateReplay(f).ok).toBe(true);
    const broken: ReplayFixture = {
      probe: "crafting",
      captured_at: "2026-12-21T21:18:00Z",
      captured_from_sha: "77e3513f7a",
      source_file: "old",
      result: {
        pass: false,
        notes: ["box unchanged in case 1: pull did not run"],
        metrics: {
          ownCraftFromOpenBox: { pass: false },
          ownCraftFromOpenArgentavis: { pass: false },
          ownCraftFromOpenSmithy: { pass: false },
          ownCraftFiveInARow: { pass: false, picks: 0 },
        },
      },
    };
    const v = evaluateReplay(broken);
    expect(v.ok).toBe(false);
    expect(v.problems.join("\n")).toContain("box unchanged in case 1: pull did not run");
    expect(v.problems.join("\n")).toContain("ownCraftFiveInARow: pass=false (picks=0)");
    expect(v.problems.join("\n")).toContain("ownCraftNotEnoughInBox missing or failed");
  });

  test("Tiny ark-stream.json fixture validates cleanly and rejects malformed config", () => {
    const raw = readFileSync(join(root, "tools/ingame/files/tiny/ark-stream.json"), "utf8");
    expect(validateStreamConfigFixture(raw).ok).toBe(true);
    expect(validateStreamConfigFixture('{"schema_version":2}').ok).toBe(false);
    expect(validateStreamConfigFixture("not json").ok).toBe(false);
  });

  test("recorded GitHub releases fixture offers a newer checksum-pinned release from v0.1.0", () => {
    const releases = JSON.parse(readFileSync(join(root, "tools/ingame/files/update-button/releases.json"), "utf8"));
    const v = evaluateRecordedReleases(releases, "v0.1.0");
    expect(v.ok).toBe(true);
    expect(v.latest).toMatch(/^v\d+\.\d+\.\d+$/);
    const stale = evaluateRecordedReleases(releases, "v99.0.0");
    expect(stale.ok).toBe(false);
  });
});
