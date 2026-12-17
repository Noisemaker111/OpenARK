// `play-proof.ts` pure helpers: LOG_DISCONNECT matching, CLI parsing, fresh-spawn & harvest facts.
import { describe, expect, test } from "bun:test";
import {
  freshSpawnProblems,
  harvestTelemetry,
  isLogDisconnectLine,
  keyLogLines,
  logDisconnectLines,
  parseCliArgs,
  type GameState,
} from "./play-proof.ts";

describe("LOG_DISCONNECT matcher", () => {
  test("the hook-install diagnostic line does NOT trigger LOG_DISCONNECT", () => {
    const line = "[+ 585ms] diag: UNetConnection::Close caller-stack hook active";
    expect(isLogDisconnectLine(line)).toBe(false);
    expect(logDisconnectLines(`${line}\n`)).toEqual([]);
    // It still appears in the key-log summary for diagnostics.
    expect(keyLogLines(line)).toEqual([line]);
  });

  test("real UNetConnection::Close and ReceivedBunch failures DO trigger LOG_DISCONNECT", () => {
    const lines = [
      "[+ 900ms] UNetConnection::Close: connection closed by peer",
      "[+ 901ms] diag: UNetConnection::Close(0x0000012345678) stack=...",
      "[+ 902ms] ReceivedBunch: failed to read bunch",
      "[+ 903ms] diag: FObjectReplicator::ReceivedBunch_WrappedNet FAILED class=Foo net_guid=12 unmapped=true",
    ];
    for (const line of lines) expect(isLogDisconnectLine(line)).toBe(true);
    expect(logDisconnectLines(lines.join("\r\n"))).toEqual(lines);
  });

  test("mixed log streams fail only on the real close/bunch errors", () => {
    const fresh = [
      "[+ 585ms] diag: UNetConnection::Close caller-stack hook active",
      "[+ 1200ms] world_spawn TheIsland",
      "[+ 2000ms] UNetConnection::Close: timed out",
    ].join("\n");
    expect(logDisconnectLines(fresh)).toEqual(["[+ 2000ms] UNetConnection::Close: timed out"]);
  });
});

describe("CLI arg parsing", () => {
  test("--scenario scratch-survival parses cleanly with its defaults", () => {
    const a = parseCliArgs(["147.135.6.166:27021", "--scenario", "scratch-survival"]);
    expect(a.server).toBe("147.135.6.166:27021");
    expect(a.scenario).toBe("scratch-survival");
    expect(a.doMove).toBe(true);
    expect(a.requireHarvest).toBe(true);
    expect(a.holdSec).toBe(3);
    expect(a.waitSec).toBe(420);
    expect(a.keepOpen).toBe(false);
    expect(a.skipRemote).toBe(false);
  });

  test("option values never steal the server positional; --rig/--no-require-harvest work", () => {
    const a = parseCliArgs([
      "--rig",
      "worker-151",
      "--scenario=scratch-survival",
      "--password",
      "pw",
      "--out",
      "target/shots",
      "--no-require-harvest",
      "147.135.6.166:27021",
    ]);
    expect(a.rig).toBe("worker-151");
    expect(a.server).toBe("147.135.6.166:27021");
    expect(a.password).toBe("pw");
    expect(a.scenario).toBe("scratch-survival");
    expect(a.outDir).toBe("target/shots");
    expect(a.requireHarvest).toBe(false);
  });

  test("basic/full-play defaults stay stable and invalid args fail clearly", () => {
    const basic = parseCliArgs(["host:27015"]);
    expect(basic.scenario).toBe("basic");
    expect(basic.doMove).toBe(false);
    expect(basic.requireHarvest).toBe(false);
    expect(basic.holdSec).toBe(15);
    const full = parseCliArgs(["host:27015", "--scenario", "full-play", "--require-harvest=true"]);
    expect(full.scenario).toBe("full-play");
    expect(full.doMove).toBe(true);
    expect(full.requireHarvest).toBe(true);
    expect(full.holdSec).toBe(3);
    expect(() => parseCliArgs([])).toThrow(/missing <host:qport>/);
    expect(() => parseCliArgs(["host:27015", "--scenario", "nope"])).toThrow(/unknown scenario/);
    expect(() => parseCliArgs(["host:27015", "--rig"])).toThrow(/--rig needs a value/);
  });
});

describe("fresh-spawn invariants & harvest telemetry", () => {
  const fresh: GameState = {
    phase: "in_world",
    hud_visible: true,
    equipped_weapon: "WeapFists_C",
    own_inventory_items: 1,
    player: { level: 1, engram_points: 0, stats: [["stamina", 100, 100], ["weight", 10, 300]] },
  };

  test("a fresh scratch spawn passes every invariant", () => {
    expect(freshSpawnProblems(fresh)).toEqual([]);
  });

  test("each violated fresh-spawn invariant is reported", () => {
    const bad: GameState = {
      phase: "character_creation",
      hud_visible: false,
      equipped_weapon: "WeapStonePick_C",
      own_inventory_items: 0,
      player: { level: 2, engram_points: 4, stats: [] },
    };
    const tags = freshSpawnProblems(bad).map((p) => p.split(":")[0]);
    expect(tags).toEqual(["SPAWN_PHASE", "HUD_BLIND", "SPAWN_WEAPON", "SPAWN_INVENTORY", "SPAWN_LEVEL", "SPAWN_ENGRAM_POINTS"]);
    expect(freshSpawnProblems(null)).toEqual(["STATE_UNAVAILABLE: game state returned nothing in-world"]);
  });

  test("harvest telemetry extracts inventory plus weight/stamina current and max", () => {
    expect(harvestTelemetry(fresh)).toEqual({
      inventory: 1,
      weight: { current: 10, max: 300 },
      stamina: { current: 100, max: 100 },
    });
  });
});
