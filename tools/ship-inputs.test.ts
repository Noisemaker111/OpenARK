import { describe, expect, test } from "bun:test";
import { existsSync } from "node:fs";
import { join, resolve } from "node:path";
import { embeddedFiles, laneChanges, lanePaths, pathDepClosure, shippedCrates } from "./ship-inputs.ts";

const root = resolve(import.meta.dir, "..");
const paths = lanePaths(root);

describe("lanes", () => {
  const lanesOf = (...files: string[]) => Object.entries(laneChanges(files, paths)).filter(([, f]) => f.length).map(([l]) => l);
  test("each shipped thing's sources ship it; tools, docs, tests and the paused server ship nothing", () => {
    expect(pathDepClosure(root, ["ark-render/crates/arkfix"])).toContain("games/evolved/ark-server-abi");
    expect(lanesOf("ark-render/crates/livemods/src/lib.rs")).toEqual(["server"]);
    expect(lanesOf("ark-render/crates/panel/src/server.rs")).toEqual(["panel"]);
    expect(lanesOf("helpers/ark-contracts/src/lib.rs")).toEqual(["server", "panel", "client"]);
    expect(lanesOf("ark-render/crates/ark-ui/src/reload_card.rs")).toEqual(["client"]);
    expect(lanesOf("openark-blood-ui/main.blood", "blood-ark-client/main.blood")).toEqual(["app"]);
    expect(lanesOf("tools/ship.ts", "README.md", "AGENTS.md", "games/evolved/ark-server/src/lib.rs")).toEqual([]);
    expect(lanesOf("bin/blood-ark-server/main.blood", "blood-ark-server/server.blood")).toEqual(["server"]);
    expect(lanesOf("blood-ark-core/uasset.blood", "blood-ark-frame/frame.blood")).toEqual(["server", "app"]);
  });
  test("what the hand-kept lists missed: the Blood panel, a mod's texture (#246), and files a crate embeds", () => {
    expect(lanesOf("blood/panel/work.blood")).toEqual(["panel"]);
    expect(lanesOf("ark-render/tools/mod/spell-book/dist/999000095/T_DinoTome_Metal.uasset")).toEqual(["mods", "client"]);
    expect(lanesOf("blood-mods/dino-books/server.blood")).toEqual(["server"]);
    expect(lanesOf("blood-mods/mod/game.blood")).toEqual(["server"]);
    expect(lanesOf("rust-toolchain.toml")).toEqual(["server", "panel", "client"]);
  });
});

test("every file a shipped crate embeds is there: a change to one alone builds no Rust in the queue (door.json)", () => {
  const files = embeddedFiles(root, shippedCrates(root));
  expect(files).toContain("ark-render/tools/mod/spell-book/art/arms.json");
  expect(files.filter((f) => !existsSync(join(root, f)))).toEqual([]);
});
