import { describe, expect, test } from "bun:test";
import { cpSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { checkCookedMod, checkModInfra, MANIFEST_FILE, parseManifest } from "./mod-infra.ts";
import { buildBlueprintUasset, parseAssetRef, type PropValue } from "../ark-render/tools/mod/uasset.ts";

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
    expect(failing("blood/panel/settings.blood", "check_builtin_mods(c, new)?", "")).toEqual(["mod-infra:client-lockstep"]);
  });

  test("a guessed world save folder fails", () => {
    const file = "ark-render/crates/livemods/src/spell_book/live.rs";
    expect(failing(file, ".join(folder)", ".join(ark_contracts::paths::map_name(Some(dir)))")).toEqual(["mod-infra:save-path"]);
  });

  test("a feature switch missing from ark settings fails", () => {
    expect(failing("blood/panel/catalog_data.blood", '"name":"DinoBooksEnabled"', '"name":"Gone"')).toEqual(["mod-infra:config-surface"]);
  });

  const folder = "OpenARKSpellBook";
  const packageRoot = `/Game/Mods/${folder}`;
  const bookDir = path.join(root, "ark-render/tools/mod/spell-book");
  const manifest = JSON.parse(readFileSync(path.join(bookDir, "mod.json"), "utf8"));

  function checkReplacement(name: string, parent: string, properties: Record<string, PropValue>) {
    const dir = mkdtempSync(path.join(tmpdir(), "openark-mod-infra-"));
    try {
      const bundle = path.join(dir, manifest.id);
      cpSync(path.join(bookDir, "dist", manifest.id), bundle, { recursive: true });
      writeFileSync(path.join(bundle, `${name}.uasset`), buildBlueprintUasset({
        packagePath: `${packageRoot}/${name}`, assetName: name, parent: parseAssetRef(parent), properties,
      }));
      return checkCookedMod(bundle, folder);
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  }

  test("rejects a texture whose skip offset is 8 bytes in a version 404 package", () => {
    const dir = mkdtempSync(path.join(tmpdir(), "openark-mod-infra-"));
    try {
      const bundle = path.join(dir, manifest.id);
      cpSync(path.join(bookDir, "dist", manifest.id), bundle, { recursive: true });
      expect(checkCookedMod(bundle, folder)).toEqual([]);
      const file = path.join(bundle, "T_DinoTome_Metal.uasset");
      const good = readFileSync(file);
      const dims = good.indexOf("PF_B8G8R8A8", good.readInt32LE(24)) - 4 - 12;
      writeFileSync(file, Buffer.concat([good.subarray(0, dims), Buffer.alloc(4), good.subarray(dims)]));
      expect(checkCookedMod(bundle, folder).filter((p) => p.includes("the game cannot read"))).toHaveLength(1);
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  test("rejects a cooked PrimalGameData without engram and station registration", () => {
    const bad = checkReplacement("PrimalGameData_BP_OpenARKSpellBook",
      "/Game/PrimalEarth/CoreBlueprints/PrimalGameData_BP.PrimalGameData_BP_C", {});
    expect(bad).toContain("primalitem_dinobook_metal: no registered EngramEntry in AdditionalEngramBlueprintClasses");
    expect(bad).toContain("primalitem_dinobook_metal: not in AdditionalStructureEngrams for storagebox_anvilbench_c");
    expect(bad).toContain("primalitem_dinobook_metal: not in AdditionalStructureEngrams for bp_smithyplus_c");
  });

  test("rejects a cooked book with an empty recipe or a stock Note icon", () => {
    const item = manifest.assets.find((a: { name: string }) => a.name === "PrimalItem_DinoBook_Metal");
    const bad = checkReplacement(item.name, item.parent, {
      ...item.properties,
      BaseCraftingResourceRequirements: { type: "resource_array", entries: [] },
      ItemIcon: { type: "object", ref: {
        classPackage: "/Script/Engine", className: "Texture2D",
        packagePath: "/Game/PrimalEarth/CoreBlueprints/Items/Misc/Icons/Note_Icon", objectName: "Note_Icon",
      } },
    });
    expect(bad).toContain("primalitem_dinobook_metal: empty or invalid BaseCraftingResourceRequirements");
    expect(bad.some((detail) => detail.includes("cooked custom Texture2D") && detail.includes("note_icon"))).toBe(true);
  });

  test("rejects a recipe routed to a nonexistent inventory component", () => {
    const item = manifest.assets.find((a: { name: string }) => a.name === "PrimalItem_DinoBook_Tek");
    const bad = checkReplacement(item.name, item.parent, {
      ...item.properties,
      CraftingRequiresInventoryComponent: { type: "object_array", refs: [
        parseAssetRef("/Game/PrimalEarth/CoreBlueprints/Inventories/PrimalInventoryBP_Missing"),
      ] },
    });
    expect(bad).toEqual([`primalitem_dinobook_tek: unknown crafting station ${"/game/primalearth/coreblueprints/inventories/primalinventorybp_missing.primalinventorybp_missing_c"}`]);
  });

  test("rejects a station-only book that would show in the player's own crafting menu", () => {
    const engram = manifest.assets.find((a: { name: string }) => a.name === "EngramEntry_DinoBook_Fab");
    expect(checkReplacement(engram.name, engram.parent, engram.properties)).toEqual([
      "primalitem_dinobook_fab: station-only item whose engram leaves bGiveBlueprintToPlayerInventory on, so it shows in the player's own crafting menu",
    ]);
  });
});

// The panel writes every setting nobody chose with its catalog default, live: a wrong one changes every player's game.
test("a setting nobody chose keeps what ARK itself starts it with", () => {
  const defaults = readFileSync(path.join(root, "openark-mod-check/game_defaults.txt"), "utf8");
  const mode = /^class ShooterGameMode\n((?: .*\n)*)/m.exec(defaults)![1]!;
  const own = new Map([...mode.matchAll(/^ (\w+)\[(\d+)\] \w+ (\S+)$/gm)].map((m) => [`${m[1]}[${m[2]}]`.toLowerCase(), m[3]!]));
  const number = (v: string) => (/^true$/i.test(v) ? 1 : /^false$/i.test(v) ? 0 : Number(v));
  for (const file of ["ark-render/crates/panel/static/settings.json", "blood/panel/catalog_data.blood"]) {
    const text = readFileSync(path.join(root, file), "utf8");
    const rows = JSON.parse(text.slice(text.indexOf("["), text.lastIndexOf("]") + 1)) as { file: string; name: string; default?: string; apply_mode?: string }[];
    const checked = rows.filter((r) => r.file === "Game.ini" && r.apply_mode !== "restart" && r.default).flatMap((r) => {
      const ark = own.get((r.name.endsWith("]") ? r.name : `${r.name}[0]`).toLowerCase());
      return ark === undefined ? [] : [{ name: r.name, ours: number(r.default!), ark: number(ark) }];
    });
    expect(checked.length).toBeGreaterThan(20);
    expect(checked.filter((c) => c.ours !== c.ark)).toEqual([]);
  }
});
