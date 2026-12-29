import { describe, expect, test } from "bun:test";
import { mkdtempSync, mkdirSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { checkHaveMap, findSameBasenameDuplicates } from "./have.ts";

const ROOT = path.resolve(import.meta.dir, "..");

describe("openark have", () => {
  test("real tools/have-map.json passes live verification against repo paths, crates, and CLIs", () => {
    expect(checkHaveMap(ROOT)).toEqual([]);
  });

  test("checkHaveMap fails closed on missing path, crate, or fake CLI command", () => {
    const tmp = mkdtempSync(path.join(os.tmpdir(), "openark-have-"));
    try {
      mkdirSync(path.join(tmp, "tools"), { recursive: true });
      mkdirSync(path.join(tmp, "ark-render/tools"), { recursive: true });
      mkdirSync(path.join(tmp, "openark-blood-ui"), { recursive: true });
      mkdirSync(path.join(tmp, "ark-render/crates/panel/src/api"), { recursive: true });
      writeFileSync(path.join(tmp, "tools/openark.ts"), '{ name: "real-cmd", group: "meta", blurb: "ok" }\n');
      writeFileSync(path.join(tmp, "ark-render/tools/vps.ts"), 'case "info":\n');
      writeFileSync(path.join(tmp, "openark-blood-ui/api.blood"), 'ApiCommand { name: "status", summary: "ok" }\n');
      writeFileSync(path.join(tmp, "openark-blood-ui/drive.blood"), '"--drive"\n');
      writeFileSync(path.join(tmp, "package.json"), JSON.stringify({ scripts: { check: "x" } }));
      writeFileSync(
        path.join(tmp, "tools/have-map.json"),
        JSON.stringify({
          domains: [
            {
              id: "d1",
              title: "D1",
              summary: "Test",
              keywords: ["test"],
              startWith: ["openark nonexistent"],
              crates: ["missing-crate"],
              paths: ["tools/missing.ts"],
              reuseBeforeBuilding: [],
            },
          ],
          overlaps: [],
          siblings: [],
        }),
      );
      const problems = checkHaveMap(tmp);
      expect(problems.some((p) => p.includes("nonexistent"))).toBe(true);
      expect(problems.some((p) => p.includes("missing-crate"))).toBe(true);
      expect(problems.some((p) => p.includes("tools/missing.ts"))).toBe(true);
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  });

  test("findSameBasenameDuplicates detects collisions across tools/", () => {
    const dups = findSameBasenameDuplicates([
      { relPath: "tools/floor.ts", base: "floor.ts", doc: "", registered: true, isShim: false },
      { relPath: "tools/parity/floor.ts", base: "floor.ts", doc: "", registered: false, isShim: false },
      { relPath: "tools/unique.ts", base: "unique.ts", doc: "", registered: false, isShim: false },
    ]);
    expect(dups).toEqual([{ base: "floor.ts", paths: ["tools/floor.ts", "tools/parity/floor.ts"] }]);
  });

});
