import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { checkModInfra, lockedOutBy, MANIFEST_FILE, parseManifest } from "./mod-infra.ts";

const root = fileURLToPath(new URL("../", import.meta.url));
const real = (rel: string) => readFileSync(path.join(root, rel), "utf8").replace(/\r\n/g, "\n");
const failing = (file: string, from: string, to: string) => {
  expect(real(file)).toContain(from);
  return checkModInfra(root, (rel) => (rel === file ? real(rel).replace(from, to) : real(rel))).filter((c) => !c.ok).map((c) => c.id);
};

describe("mod infra", () => {
  test("this repo passes", () => {
    expect(checkModInfra(root).filter((c) => !c.ok)).toEqual([]);
  });

  test("a built-in mod left in ARK's Workshop installer fails", () => {
    expect(failing("ark-render/crates/panel/src/config.rs", "ids.retain(|id| id != DINO_BOOKS_MOD_ID);", "")).toEqual(["mod-infra:workshop-deletion"]);
  });

  test("listing a built-in mod players cannot get yet fails", () => {
    const mods = parseManifest(real(MANIFEST_FILE));
    expect(lockedOutBy(mods, ["999000095"], 1022)).toHaveLength(1);
    expect(lockedOutBy(mods, ["999000095"], 1023)).toEqual([]);
    expect(failing("blood/panel/settings.blood", "check_builtin_mods(c, new)?", "")).toEqual(["mod-infra:client-lockstep"]);
  });

  test("a guessed world save folder fails", () => {
    const file = "ark-render/crates/livemods/src/spell_book/live.rs";
    expect(failing(file, ".join(folder)", ".join(ark_contracts::paths::map_name(Some(dir)))")).toEqual(["mod-infra:save-path"]);
  });

  test("a feature switch missing from ark settings fails", () => {
    expect(failing("blood/panel/catalog_data.blood", '"name":"DinoBooksEnabled"', '"name":"Gone"')).toEqual(["mod-infra:config-surface"]);
  });
});
