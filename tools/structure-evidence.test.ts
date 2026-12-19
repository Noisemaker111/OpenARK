import { expect, test } from "bun:test";
import { compareStructureSites } from "./structure-evidence.ts";

// Synthetic decoded recordings only; no private evidence in tests.
function ev(event: Record<string, unknown>, i = 0) {
  return JSON.stringify({ dir: "S2C", t_ms: i, ...event });
}

function structure(guid: number, cls: string, loc: string, id: number, linked: Record<number, number> = {}, extra: Record<string, unknown>[] = []) {
  const linkedProps = Object.fromEntries(Object.entries(linked).map(([slot, value]) => [`LinkedStructuresID[${slot}]`, value]));
  return [
    ev({ kind: "spawn", guid, class: cls, detail: `loc=[${loc}] vel=[0,0,0]` }),
    ev({ kind: "props", guid, class: cls, props: { StructureID: id } }),
    ...Object.keys(linkedProps).length ? [ev({ kind: "props", guid, class: cls, props: linkedProps })] : [],
    ...extra,
  ].join("\n");
}

test("pairs unique exact sites across different IDs and checks neighbor slots in order", () => {
  const stock = [
    structure(10, "Wall_C", "1,0,0", 100, { 0: 200, 1: 300 }),
    structure(11, "Floor_C", "2,0,0", 200),
    structure(12, "Floor_C", "3,0,0", 300),
  ].join("\n");
  // Rust renumbers every GUID and StructureID; sites and slot order are the identity.
  const rust = [
    structure(50, "Wall_C", "1,0,0", 7, { 0: 8, 1: 9 }),
    structure(51, "Floor_C", "2,0,0", 8),
    structure(52, "Floor_C", "3,0,0", 9),
  ].join("\n");
  const result = compareStructureSites(stock, rust);
  expect(result.pairedSites).toBe(3);
  expect(result.idChanges).toEqual({
    total: 5, matchedSites: 3, unresolvedSites: 0, sameNeighbor: 2, differentNeighbor: 0, unresolvedNeighbor: 0,
  });
  expect(result.slots).toEqual({ total: 2, sameNeighbor: 2, differentNeighbor: 0, unresolved: 0, missing: 0, extra: 0 });
  expect(JSON.parse(JSON.stringify(result))).toEqual(result);

  // Same neighbors in swapped slots are a different ordered neighborhood.
  const swapped = compareStructureSites(stock, [
    structure(50, "Wall_C", "1,0,0", 7, { 0: 9, 1: 8 }),
    structure(51, "Floor_C", "2,0,0", 8),
    structure(52, "Floor_C", "3,0,0", 9),
  ].join("\n"));
  expect(swapped.slots.differentNeighbor).toBe(2);
  expect(swapped.idChanges).toEqual({ ...result.idChanges, sameNeighbor: 0, differentNeighbor: 2 });
  expect(swapped.samples.differentNeighbor[0]).toMatchObject({
    site: { class: "Wall_C", loc: "1,0,0" },
    slot: 0,
    stockId: 200,
    rustId: 9,
    stockNeighbor: { class: "Floor_C", loc: "2,0,0" },
    rustNeighbor: { class: "Floor_C", loc: "3,0,0" },
  });

  // A slot present on one side only is missing/extra, never silently dropped.
  const oneSided = compareStructureSites(stock, [
    structure(50, "Wall_C", "1,0,0", 7, { 0: 8 }),
    structure(51, "Floor_C", "2,0,0", 8),
    structure(52, "Floor_C", "3,0,0", 9),
  ].join("\n"));
  expect(oneSided.slots).toMatchObject({ total: 2, sameNeighbor: 1, missing: 1 });
  expect(oneSided.idChanges).toEqual({ ...result.idChanges, total: 4, sameNeighbor: 1 });
  expect(oneSided.samples.missing[0]).toMatchObject({ slot: 1, stockId: 300, rustId: null });
});

test("equal numeric IDs contribute no changes even when those slots point to different actors", () => {
  const row = (left: number, right: number) => [
    structure(10, "Wall_C", "1,0,0", 10, { 0: 20, 1: 30, 2: 99, 3: left }),
    structure(11, "Floor_C", "2,0,0", left),
    structure(12, "Floor_C", "3,0,0", right),
  ].join("\n");
  const result = compareStructureSites(row(20, 30), row(30, 20));
  expect(result.slots).toMatchObject({ total: 4, sameNeighbor: 1, differentNeighbor: 2, unresolved: 1 });
  expect(result.idChanges).toEqual({
    total: 3, matchedSites: 2, unresolvedSites: 0, sameNeighbor: 1, differentNeighbor: 0, unresolvedNeighbor: 0,
  });
});

test("exact site strings never pair approximately", () => {
  const stock = structure(10, "Wall_C", "1.0,0,0", 100);
  const rust = structure(50, "Wall_C", "1,0,0", 7);
  const result = compareStructureSites(stock, rust);
  expect(result.pairedSites).toBe(0);
  expect(result.sites.stockOnly).toEqual([{ class: "Wall_C", loc: "1.0,0,0", structureID: 100 }]);
  expect(result.sites.rustOnly).toEqual([{ class: "Wall_C", loc: "1,0,0", structureID: 7 }]);
});

test("an ambiguous site does not pair, and neighbors pointing at it stay unresolved", () => {
  const beds = (base: number, first: number) => [0, 1].map((n) => structure(base + n * 2, "Bed_C", "5,0,0", first + n)).join("\n");
  const stock = [
    beds(10, 100),
    structure(20, "Wall_C", "1,0,0", 300, { 0: 100 }),
  ].join("\n");
  const rust = [
    beds(50, 7),
    structure(60, "Wall_C", "1,0,0", 9, { 0: 7 }),
  ].join("\n");
  const result = compareStructureSites(stock, rust);
  expect(result.pairedSites).toBe(1); // only the wall; the shared bed site has two actors per side
  expect(result.idChanges).toMatchObject({ total: 2, matchedSites: 1, sameNeighbor: 0, unresolvedNeighbor: 1 });
  expect(result.stock.ambiguousSites).toEqual([{ site: { class: "Bed_C", loc: "5,0,0" }, actors: 2, structureIDs: [100, 101] }]);
  expect(result.slots).toMatchObject({ total: 1, unresolved: 1 });
  expect(result.unresolvedReasons["ambiguous-site"]).toEqual({ stock: 1, rust: 1 });
  expect(result.samples.unresolved[0]).toMatchObject({ stockReason: "ambiguous-site", rustReason: "ambiguous-site" });
});

test("unknown neighbors are unresolved with the reason kept, including one-sided sites", () => {
  const stock = structure(10, "Wall_C", "1,0,0", 100, { 0: 999, 1: 555 });
  const rust = [
    structure(50, "Wall_C", "1,0,0", 7, { 0: 888, 1: 9 }),
    structure(51, "Floor_C", "2,0,0", 9), // exists only on the rust side
  ].join("\n");
  const result = compareStructureSites(stock, rust);
  expect(result.slots).toMatchObject({ total: 2, unresolved: 2 });
  expect(result.idChanges).toMatchObject({ total: 3, matchedSites: 1, unresolvedNeighbor: 2 });
  expect(result.unresolvedReasons["unknown-id"]).toEqual({ stock: 2, rust: 1 });
  expect(result.samples.unresolved[0]).toMatchObject({ slot: 0, stockReason: "unknown-id", rustReason: "unknown-id" });
  // Slot 1 proves the neighbor exists in neither recording on stock, and only in rust on the other side.
  expect(result.samples.unresolved[1]).toMatchObject({
    slot: 1,
    stockNeighbor: null,
    rustNeighbor: { class: "Floor_C", loc: "2,0,0" },
  });
  expect(result.sites.rustOnly).toEqual([{ class: "Floor_C", loc: "2,0,0", structureID: 9 }]);
});

test("an ID collision never resolves, and is listed instead of guessed", () => {
  const stock = [
    structure(10, "Wall_C", "1,0,0", 100),
    structure(11, "Floor_C", "2,0,0", 100), // same StructureID claimed twice
    structure(12, "Ceiling_C", "3,0,0", 300, { 0: 100 }),
  ].join("\n");
  const rust = [
    structure(50, "Wall_C", "1,0,0", 7),
    structure(51, "Floor_C", "2,0,0", 8),
    structure(52, "Ceiling_C", "3,0,0", 9, { 0: 7 }),
  ].join("\n");
  const result = compareStructureSites(stock, rust);
  expect(result.stock.idCollisions).toHaveLength(1);
  expect(result.stock.idCollisions[0]!.structureID).toBe(100);
  expect(result.idChanges).toEqual({
    total: 4, matchedSites: 1, unresolvedSites: 2, sameNeighbor: 0, differentNeighbor: 0, unresolvedNeighbor: 1,
  });
  expect(result.slots).toMatchObject({ total: 1, unresolved: 1 });
  expect(result.unresolvedReasons["id-collision"]).toEqual({ stock: 1, rust: 0 });
  expect(result.samples.unresolved[0]).toMatchObject({ stockReason: "id-collision", rustReason: null });
});

test("a duplicate owner ID outside paired sites blocks credit for an otherwise matching link", () => {
  const stock = [
    structure(10, "Wall_C", "1,0,0", 100, { 0: 200 }),
    structure(11, "Floor_C", "2,0,0", 200),
  ].join("\n");
  const rust = [
    structure(50, "Wall_C", "1,0,0", 7, { 0: 8 }),
    structure(51, "Floor_C", "2,0,0", 8),
    structure(52, "Wall_C", "3,0,0", 7),
  ].join("\n");
  const result = compareStructureSites(stock, rust);
  expect(result.pairedSites).toBe(2);
  expect(result.slots.sameNeighbor).toBe(1);
  expect(result.idChanges).toEqual({
    total: 3, matchedSites: 1, unresolvedSites: 1, sameNeighbor: 0, differentNeighbor: 0, unresolvedNeighbor: 1,
  });
});

test("unseen endpoints retain repeated references and splits beyond the sample limit", () => {
  const wall = (base:number, split:boolean) => structure(base, "Wall_C", "1,0,0", base,
    Object.fromEntries(Array.from({length:12}, (_,i) => [i, base + (split && i === 11 ? 2 : 1)])));
  // Even identical numbers in separate sessions are not a wire match.
  const same = compareStructureSites(wall(20,false),wall(20,false));
  expect(same.slots).toMatchObject({total:12,unresolved:12,sameNeighbor:0,differentNeighbor:0});
  expect(same.idChanges.total).toBe(0);
  const split = compareStructureSites(wall(20,false),wall(40,true));
  expect(split.samples.unresolved).toHaveLength(10);
  expect(split.idChanges).toMatchObject({ total: 13, matchedSites: 1, unresolvedNeighbor: 12 });
  expect(split.slots).toEqual(same.slots);
  expect(split.unclaimedIds).toEqual({
    stock:[{id:21,references:12,oppositeIds:[41,42]}],
    rust:[{id:41,references:11,oppositeIds:[21]},{id:42,references:1,oppositeIds:[21]}],
  });
});

test("a reused GUID closes the old actor: reopens merge, new sites do not inherit props", () => {
  const reopened = [
    // Channel 10 carries a wall, then reopens at the same site with the same ID.
    structure(10, "Wall_C", "1,0,0", 100, { 0: 200 }),
    structure(10, "Wall_C", "1,0,0", 100, { 1: 200 }),
    structure(11, "Floor_C", "2,0,0", 200),
  ].join("\n");
  const rust = [
    structure(50, "Wall_C", "1,0,0", 7, { 0: 8, 1: 8 }),
    structure(51, "Floor_C", "2,0,0", 8),
  ].join("\n");
  const merged = compareStructureSites(reopened, rust);
  expect(merged.stock).toMatchObject({ logicalStructures: 2, reopenMerged: 1, ambiguousSites: [] });
  expect(merged.slots).toMatchObject({ total: 2, sameNeighbor: 2 });

  // The same GUID reappearing at a different site is a new actor: props after
  // the re-spawn must not rewrite the first wall's neighborhood.
  const reused = [
    structure(10, "Wall_C", "1,0,0", 100, { 0: 200 }),
    structure(10, "Wall_C", "9,0,0", 300, { 0: 999 }),
    structure(11, "Floor_C", "2,0,0", 200),
  ].join("\n");
  const result = compareStructureSites(reused, rust);
  expect(result.pairedSites).toBe(2); // wall@1 and floor@2; wall@9 is stock-only
  expect(result.sites.stockOnly).toContainEqual({ class: "Wall_C", loc: "9,0,0", structureID: 300 });
  // If props bled across the reuse, wall@1 slot 0 would now point at unknown 999.
  expect(result.slots).toMatchObject({ total: 2, sameNeighbor: 1, extra: 1, unresolved: 0 });
});

test("only S2C actor props count; subobject props and dead IDs cannot invent neighbors", () => {
  const stock = [
    structure(10, "Wall_C", "1,0,0", 100, { 0: 0 }),
    // A subobject props event for a component of the wall must not overwrite slot 0.
    ev({ kind: "props", guid: 99, actor_guid: 10, props: { "LinkedStructuresID[0]": 200 } }),
    // C2S props are not replicated state.
    JSON.stringify({ dir: "C2S", t_ms: 3, kind: "props", guid: 10, props: { "LinkedStructuresID[0]": 200 } }),
    structure(11, "Floor_C", "2,0,0", 200),
  ].join("\n");
  const rust = [
    structure(50, "Wall_C", "1,0,0", 7, { 0: 8 }),
    structure(51, "Floor_C", "2,0,0", 8),
  ].join("\n");
  const result = compareStructureSites(stock, rust);
  expect(result.slots).toMatchObject({ total: 1, unresolved: 1 });
  expect(result.unresolvedReasons["invalid-id"]).toEqual({ stock: 1, rust: 0 });
  expect(result.idChanges).toMatchObject({ total: 2, matchedSites: 2, unresolvedNeighbor: 0 });

  expect(compareStructureSites("", "")).toMatchObject({ pairedSites: 0, slots: { total: 0 } });
  expect(() => compareStructureSites("{not json", "")).toThrow("line 1");
});
