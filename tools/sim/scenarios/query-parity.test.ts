import { describe, expect, test } from "bun:test";
import { answer, badFloorPoints, parsePoints, probes } from "./query-parity.ts";

const hit = (cls: string, name: string, over: Partial<Record<string, unknown>> = {}) => ({
  Component: { class: cls, name },
  Item: 44,
  bBlockingHit: true,
  bStartPenetrating: false,
  Time: 0.61604,
  PenetrationDepth: 0,
  ImpactPoint: { Z: -13696.27 },
  ...over,
});

describe("query-parity", () => {
  test("an answer is every world hit in the column, sorted, without pawns", () => {
    const hits = [
      hit("HierarchicalInstancedStaticMeshComponent", "HISM_19", { bBlockingHit: false }),
      hit("CapsuleComponent", "CollisionCylinder"),
      hit("BrushComponent", "BrushComponent0", { bBlockingHit: false, bStartPenetrating: true, Item: -1, Time: 0 }),
    ];
    expect(answer(hits as never)).toBe(
      "BrushComponent:BrushComponent0#-1 -S t=0.000 z=-13696 d=0 | HierarchicalInstancedStaticMeshComponent:HISM_19#44 -- t=0.616 z=-13696 d=0",
    );
    expect(answer([])).toBe("miss");
    const inside = hit("HierarchicalInstancedStaticMeshComponent", "HISM_29", { bStartPenetrating: true, Time: 0, PenetrationDepth: 12.34, ImpactNormal: { X: 0.6, Y: -0.8, Z: 0 } });
    expect(answer([inside] as never)).toBe("HierarchicalInstancedStaticMeshComponent:HISM_29#44 BS t=0.000 z=-13696 d=12.3 n=0.60,-0.80,0.00");
  });

  test("points come from --at and from one bad_floor row per dino", () => {
    expect(parsePoints("1,2,3;4,5,x;7,8,9")).toEqual([
      [1, 2, 3],
      [7, 8, 9],
    ]);
    const rows = [
      JSON.stringify({ kind: "bad_floor", ids: "1:2", x: 10, y: 20, z: 30 }),
      JSON.stringify({ kind: "bad_floor", ids: "1:2", x: 11, y: 21, z: 31 }),
      JSON.stringify({ kind: "destroy", ids: "3:4", x: 0, y: 0, z: 0 }),
    ].join("\n");
    expect(badFloorPoints(rows)).toEqual([[10, 20, 30]]);
  });

  test("each point gets seven shapes down 25 columns and capsule sweeps from the point itself", () => {
    const p = probes([0, 0, 0]);
    expect(p.length).toBe(175 + 24);
    expect(new Set(p.map((x) => x.key)).size).toBe(199);
    expect(p.find((x) => x.key === "0,0,0 0,0 capsule single")?.fn).toBe("CapsuleTraceSingleForObjects");
    expect(p.find((x) => x.key === "0,0,0 contact r60 floor")?.args.End).toEqual([0, 0, -2.4]);
    expect(p.find((x) => x.key === "0,0,0 0,0 box")?.fn).toBe("BoxTraceMultiForObjects");
  });
});
