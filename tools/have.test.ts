import { describe, expect, test } from "bun:test";
import { mkdtempSync, mkdirSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { checkHaveMap, findSameBasenameDuplicates, queryHave, scanCrates } from "./have.ts";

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
      mkdirSync(path.join(tmp, "installer/src/api"), { recursive: true });
      mkdirSync(path.join(tmp, "ark-render/crates/panel/src/api"), { recursive: true });
      writeFileSync(path.join(tmp, "tools/openark.ts"), '{ name: "real-cmd", group: "meta", blurb: "ok" }\n');
      writeFileSync(path.join(tmp, "ark-render/tools/vps.ts"), 'case "info":\n');
      writeFileSync(path.join(tmp, "installer/src/cli.rs"), '"--json"\n');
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

  test("scanCrates finds live crates including ark-package, ark-mesh-preview, and ark-movement", () => {
    const names = new Set(scanCrates(ROOT).map((c) => c.name));
    expect(names.has("ark-package")).toBe(true);
    expect(names.has("ue-archive")).toBe(true);
    expect(names.has("ark-ui")).toBe(true);
    expect(names.has("ark-movement")).toBe(true);
    expect(names.has("livemods")).toBe(true);
  });

  test("findSameBasenameDuplicates detects collisions across tools/", () => {
    const dups = findSameBasenameDuplicates([
      { relPath: "tools/floor.ts", base: "floor.ts", doc: "", registered: true, isShim: false },
      { relPath: "tools/parity/floor.ts", base: "floor.ts", doc: "", registered: false, isShim: false },
      { relPath: "tools/unique.ts", base: "unique.ts", doc: "", registered: false, isShim: false },
    ]);
    expect(dups).toEqual([{ base: "floor.ts", paths: ["tools/floor.ts", "tools/parity/floor.ts"] }]);
  });

  test("real past jobs find existing pieces and overlap warnings", async () => {
    const pack = await queryHave("pack custom engram uasset mod", { root: ROOT });
    expect(pack.domains.map((d) => d.id)).toContain("mod-packing");
    expect(pack.domains[0]?.startWith).toContain("openark mod pack build");
    expect(pack.overlaps.map((o) => o.id)).toContain("uasset-four-parsers");
    expect(pack.crates.map((c) => c.name)).toContain("ark-package");

    const rewrite = await queryHave("PhysFalling movement port difftest", { root: ROOT });
    expect(rewrite.domains.map((d) => d.id)).toContain("rewrite");
    expect(rewrite.crates.map((c) => c.name)).toContain("ark-movement");
    expect(rewrite.commands.some((c) => c.cmd === "openark difftest")).toBe(true);

    const server = await queryHave("auto engrams live cluster swap", { root: ROOT });
    expect(server.overlaps.map((o) => o.id)).toContain("auto-engrams-workshop");
    expect(server.commands.some((c) => c.cmd === "openark live" || c.cmd === "openark sweep")).toBe(true);

    const sibling = await queryHave("jonpatch modding-accelerator", { root: ROOT });
    expect(sibling.siblings.map((s) => s.name)).toContain("jonpatch");
    expect(sibling.siblings.map((s) => s.name)).toContain("modding-accelerator");
  });
});
