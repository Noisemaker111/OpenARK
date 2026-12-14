import { describe, expect, test } from "bun:test";
import { per100, stuckDestroys } from "./spawn-in-rock.ts";
import type { WitnessRow } from "./wild-removal.ts";

const row = (o: Partial<WitnessRow>): WitnessRow => ({ t: 0, kind: "destroy", ids: "1:1", class: "Scorpion_Character_BP_C", name: "", level: 1, dead: false, stasised: false, x: 0, y: 0, z: 0, cause: "", callers: [], ...o });

describe("spawn-in-rock", () => {
  test("a stuck destroy names what its last floor sweep started inside", () => {
    const rows = [
      row({ kind: "bad_floor", ids: "7:7", count: 1, hit: { start_penetrating: true, depth: 2, key: "HierarchicalInstancedStaticMeshComponent UltimateRock_06", component: "", actor: "", item: 17 } }),
      row({ kind: "bad_floor", ids: "7:7", count: 11, hit: { start_penetrating: true, depth: 2.63, key: "HierarchicalInstancedStaticMeshComponent UltimateRock_06", component: "", actor: "", item: 17 } }),
      row({ ids: "7:7", cause: "stuck-in-floor: more than 10 failed floor depenetrations (BadFloorPenetrationCount)", age_s: 0.4, x: 5, y: 6, z: 7 }),
      row({ ids: "8:8", cause: "corpse: 100 dmg" }),
    ];
    expect(stuckDestroys(rows)).toEqual([
      { ids: "7:7", class: "Scorpion_Character_BP_C", age_s: 0.4, at: [5, 6, 7], inside: "HierarchicalInstancedStaticMeshComponent UltimateRock_06", depth: 2.63 },
    ]);
  });

  test("rate per 100 spawns", () => {
    expect(per100(3, 400)).toBe(0.75);
    expect(per100(0, 0)).toBeNull();
  });
});
