import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";

const ROOT = resolve(import.meta.dir, "..");
const read = (path: string) => readFileSync(resolve(ROOT, path), "utf8");

describe("Blood build and check cache entrypoints", () => {
  test("setup-blood restores the 0.0.28 package cache, not the pre-0.0.28 paths", () => {
    const action = Bun.YAML.parse(read(".github/actions/setup-blood/action.yml")) as {
      runs: { steps: { uses?: string; with?: { path?: string; key?: string } }[] };
    };
    const pkgCache = action.runs.steps.find((s) => s.uses === "actions/cache@v4" && s.with?.path?.includes("pkgs"));
    expect(pkgCache?.with?.path?.trim()).toBe("~/.cache/blood/v1/pkgs");
    expect(pkgCache?.with?.path).not.toContain("~/.cache/blood/pkgs/");
    expect(pkgCache?.with?.path).not.toContain(".blood/pkgs");
  });

  test("warm and server-list caches keep Blood's shared compiled-object cache", () => {
    for (const file of [".github/workflows/warm.yml", ".github/workflows/server-list.yml"]) {
      expect(read(file)).not.toContain("rm -rf ~/.cache/blood/objs");
    }
  });

  test("warm's rebuild-from-nothing keeps the verified package cache", () => {
    const warm = read(".github/workflows/warm.yml");
    expect(warm).not.toContain("blood-ark-bpvm/.blood ~/.cache/blood\n");
    expect(warm).toContain(
      "rm -rf blood-ark-server/.blood blood-ark-bpvm/.blood ~/.cache/blood/v1/ws ~/.cache/blood/objs ~/.cache/blood/toolchain ~/.cache/blood/plan.key",
    );
  });
});
