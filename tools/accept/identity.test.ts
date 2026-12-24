// Rig slot Steam identity: which servers a Goldberg slot may join.
import { describe, expect, test } from "bun:test";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { goldbergSteamDir } from "../../ark-render/tools/bench/goldberg.ts";
import { assertJoinable, GAME_HOST, goldbergSteamId, joinRefusal, joinTarget, type TestmapRow } from "./identity.ts";

const rows: TestmapRow[] = [
  { name: "rigauth", query_port: 27042, offpc_client: true },
  { name: "par-a", query_port: 27050, offpc_client: false },
];

describe("Goldberg rig slots join only offpc testmaps", () => {
  test("join targets come from game join and game goto server:", () => {
    expect(joinTarget(["game", "join", `${GAME_HOST}:27042`, "--password-stdin"])).toBe(`${GAME_HOST}:27042`);
    expect(joinTarget(["game", "join", "--use-saved-password", `${GAME_HOST}:27042`])).toBe(`${GAME_HOST}:27042`);
    expect(joinTarget(["game", "goto", `server:${GAME_HOST}:27042`])).toBe(`${GAME_HOST}:27042`);
    expect(joinTarget(["join", "Ragnarok", "--password-stdin"])).toBe("Ragnarok");
    expect(joinTarget(["game", "state"])).toBeNull();
    expect(joinTarget(["launch", "--tiny"])).toBeNull();
  });

  test("an offpc testmap is joinable; a plain testmap, a live map and another host are refused with the reason", () => {
    const id = "76561198999000002";
    expect(joinRefusal(`${GAME_HOST}:27042`, rows, id)).toBeNull();
    expect(joinRefusal(`${GAME_HOST}:27050`, rows, id)).toContain("testmap 'par-a' was started without offpc_client");
    expect(joinRefusal(`${GAME_HOST}:27015`, rows, id)).toContain("no testmap answers on query port 27015");
    expect(joinRefusal("10.0.0.5:27015", rows, id)).toContain(`those run on ${GAME_HOST}`);
    expect(joinRefusal("TheIsland", rows, id)).toContain("a server name is a live map");
  });

  // On the game host itself its address is loopback, which reads as a local clone; rigs only run on the PC.
  test.skipIf(GAME_HOST === "127.0.0.1")("only a slot with a forced Goldberg Steam ID is checked", () => {
    const dir = mkdtempSync(join(tmpdir(), "rig-gb-"));
    try {
      const live = ["game", "join", `${GAME_HOST}:27015`];
      expect(goldbergSteamId(dir)).toBeNull();
      expect(() => assertJoinable(dir, live, () => rows)).not.toThrow();
      const settings = join(goldbergSteamDir(dir), "steam_settings");
      mkdirSync(settings, { recursive: true });
      writeFileSync(join(settings, "force_steamid.txt"), "76561198999000002\n");
      expect(goldbergSteamId(dir)).toBe("76561198999000002");
      expect(() => assertJoinable(dir, ["game", "join", "127.0.0.1:0"], () => {
        throw new Error("local joins must not contact the VPS");
      })).toThrow(/no matching running rust-loop clone/);
      expect(() => assertJoinable(dir, live, () => rows)).toThrow(/no testmap answers/);
      expect(() => assertJoinable(dir, ["game", "join", `${GAME_HOST}:27042`], () => rows)).not.toThrow();
      expect(() => assertJoinable(dir, ["game", "state"], () => { throw new Error("must not fetch"); })).not.toThrow();
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });
});
