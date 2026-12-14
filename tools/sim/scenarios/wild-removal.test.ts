import { describe, expect, test } from "bun:test";
import { badFloors, countDelta, parseWitness, penetrationDelta, unexplained } from "./wild-removal.ts";

const hit = (key: string) => ({ start_penetrating: true, depth: 1.5, key, component: "", actor: "", item: -1 });

describe("wild-removal", () => {
  test("bad floor rows group by what the sweep started inside", () => {
    const rows = parseWitness(
      [
        JSON.stringify({ kind: "bad_floor", ids: "1:2", count: 3, hit: hit("InstancedStaticMeshComponent SM_Rock") }),
        JSON.stringify({ kind: "bad_floor", ids: "1:2", count: 7, hit: hit("InstancedStaticMeshComponent SM_Rock") }),
        JSON.stringify({ kind: "bad_floor", ids: "3:4", count: 1, hit: hit("InstancedStaticMeshComponent SM_Rock") }),
        JSON.stringify({ kind: "bad_floor", ids: "5:6", count: 2, hit: hit("LandscapeHeightfieldCollisionComponent") }),
        "not json",
      ].join("\n"),
    );
    expect(badFloors(rows)).toEqual({
      "InstancedStaticMeshComponent SM_Rock": { rows: 3, dinos: 2, max: 7 },
      LandscapeHeightfieldCollisionComponent: { rows: 1, dinos: 1, max: 2 },
    });
    expect(unexplained(rows, [0, 0, 0], "1:2")).toEqual([]);
  });

  test("penetration counters are the fight's share of the cumulative summary", () => {
    expect(penetrationDelta({ wild_calls: 10, half_limit: 1, past_limit: 0, max: 5 }, { wild_calls: 25, half_limit: 3, past_limit: 1, max: 11 })).toEqual({
      wild_calls: 15,
      half_limit: 2,
      past_limit: 1,
      max: 11,
    });
    expect(penetrationDelta(null, null)).toBeNull();
    expect(countDelta({ a: 5, b: 1 }, { a: 7, b: 1, c: 30 })).toEqual({ c: 30, a: 2 });
    expect(Object.keys(countDelta({ a: 5 }, { a: 7, c: 30 }))).toEqual(["c", "a"]);
  });
});
