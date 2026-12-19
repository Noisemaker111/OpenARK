import { expect, test } from "bun:test";
import { replayObservations } from "./replay-observations.ts";

// Synthetic decoded events only; no private evidence in tests.
type Ev = Record<string, unknown>;
const input = (name: string): Ev => ({ dir: "C2S", kind: "rpc", name });
const spawn = (guid: number, cls: string, loc?: string): Ev => ({
  dir: "S2C", kind: "spawn", guid, actor_guid: guid, class: cls, actor: cls,
  ...(loc !== undefined ? { detail: `loc=[${loc}] vel=[0,0,0]` } : {}),
});
const props = (guid: number, cls: string, body: Record<string, unknown>): Ev => ({
  dir: "S2C", kind: "props", guid, actor_guid: guid, class: cls, props: body,
});
const dinoProps = (guid: number, cls: string, id1: number, id2: number, extra: Record<string, unknown> = {}): Ev =>
  props(guid, cls, { DinoID1: id1, DinoID2: id2, ...extra });

test("pairs by DinoID across renumbered GUIDs and compares appearance and coverage", () => {
  const stock: Ev[] = [
    input("In1"),
    spawn(10, "Dino_C", "1,2,3"),
    dinoProps(10, "Dino_C", 5, 6, { RemoteRole: 0 }),
    input("In2"),
    props(10, "Dino_C", { RemoteRole: 1 }),
  ];
  const rust: Ev[] = [
    input("In1"),
    input("In2"),
    spawn(99, "Dino_C", "9,9,9"), // moved before first observation: site must not be required
    dinoProps(99, "Dino_C", 5, 6, { RemoteRole: 3 }),
  ];
  const r = replayObservations(stock, rust);
  expect(r.inputs).toEqual({ stock: 2, rust: 2, matchedPrefix: 2 });
  expect(r.pairing.paired).toBe(1);
  expect(r.pairing.byBasis).toEqual({ dino: 1, site: 0, ordinal: 0 });
  expect(r.actors[0]).toMatchObject({
    identity: "dino:Dino_C|5/6",
    basis: ["dino", "ordinal"], // equal class counts, so ordinal agrees too
    inputOrdinalDelta: 1,
  });
  expect(r.actors[0]!.stock).toMatchObject({ firstIndex: 1, inputOrdinal: 1, propsCount: 2, hasInitialProps: true, hasSubsequentProps: true });
  expect(r.actors[0]!.rust).toMatchObject({ firstIndex: 2, inputOrdinal: 2, propsCount: 1, hasSubsequentProps: false });
  expect(r.appearance).toEqual({ sameInputOrdinal: 0, stockLater: 0, rustLater: 1, beyondMatchedPrefix: 0 });
  expect(r.coverage.initial).toEqual({ both: 1, stockOnly: 0, rustOnly: 0, neither: 0 });
  expect(r.coverage.subsequent).toEqual({ both: 0, stockOnly: 1, rustOnly: 0, neither: 0 });
  expect(JSON.parse(JSON.stringify(r))).toEqual(r);
});

test("pairs by unique spawn site when session StructureIDs differ", () => {
  const stock: Ev[] = [
    spawn(20, "Wall_C", "1,0,0"),
    props(20, "Wall_C", { StructureID: 100 }),
    props(20, "Wall_C", { StructureID: 100, Health: 5 }),
  ];
  const rust: Ev[] = [
    spawn(70, "Wall_C", "1,0,0"),
    props(70, "Wall_C", { StructureID: 7 }),
  ];
  const r = replayObservations(stock, rust);
  expect(r.pairing).toMatchObject({ paired: 1, byBasis: { dino: 0, site: 1, ordinal: 0 } });
  expect(r.actors[0]!.identity).toBe("site:Wall_C|1,0,0");
  expect(r.coverage.subsequent).toEqual({ both: 0, stockOnly: 1, rustOnly: 0, neither: 0 });
});

test("dino identity wins over a conflicting site candidate; the loser is ambiguous", () => {
  const stock: Ev[] = [
    spawn(1, "Dino_C", "1,0,0"),
    dinoProps(1, "Dino_C", 10, 20),
  ];
  const rust: Ev[] = [
    spawn(8, "Dino_C", "2,0,0"),
    dinoProps(8, "Dino_C", 10, 20),
    spawn(9, "Dino_C", "1,0,0"), // at the stock actor's spawn site, but a different dino
    dinoProps(9, "Dino_C", 30, 40),
  ];
  const r = replayObservations(stock, rust);
  expect(r.pairing.paired).toBe(1);
  expect(r.actors[0]!.basis).toEqual(["dino"]);
  expect(r.pairing.ambiguousRust).toBe(1);
  expect(r.pairing.rustOnly).toBe(0);
  expect(r.pairing.ambiguousStock).toBe(0);
});

test("duplicate site keys never pair", () => {
  const stock: Ev[] = [spawn(1, "Wall_C", "1,0,0"), spawn(2, "Wall_C", "1,0,0")];
  const rust: Ev[] = [spawn(5, "Wall_C", "1,0,0")];
  const r = replayObservations(stock, rust);
  expect(r.pairing.paired).toBe(0);
  expect(r.pairing.stockOnly).toBe(2);
  expect(r.pairing.rustOnly).toBe(1);
});

test("ordinal pairing needs equal spawn counts on both sides", () => {
  const stock: Ev[] = [spawn(1, "Foo_C", "1,0,0"), spawn(2, "Foo_C", "2,0,0")];
  const equal: Ev[] = [spawn(7, "Foo_C", "8,0,0"), spawn(8, "Foo_C", "9,0,0")];
  const more: Ev[] = [...equal, spawn(9, "Foo_C", "10,0,0")];

  const paired = replayObservations(stock, equal);
  expect(paired.pairing).toMatchObject({ paired: 2, byBasis: { dino: 0, site: 0, ordinal: 2 } });
  expect(paired.actors.map((a) => a.identity)).toEqual(["Foo_C#0", "Foo_C#1"]);

  const unpaired = replayObservations(stock, more);
  expect(unpaired.pairing.paired).toBe(0);
  expect(unpaired.pairing.stockOnly).toBe(2);
  expect(unpaired.pairing.rustOnly).toBe(3);
});

test("appearance after the matched input prefix is flagged beyond it", () => {
  const stock: Ev[] = [
    input("In1"), input("In2"), input("In3"),
    spawn(10, "Dino_C", "1,0,0"),
    dinoProps(10, "Dino_C", 5, 6),
  ];
  const rust: Ev[] = [
    input("In1"),
    spawn(99, "Dino_C", "2,0,0"),
    dinoProps(99, "Dino_C", 5, 6),
    input("Other"),
  ];
  const r = replayObservations(stock, rust);
  expect(r.inputs.matchedPrefix).toBe(1);
  expect(r.pairing.paired).toBe(1);
  expect(r.appearance.beyondMatchedPrefix).toBe(1);
  expect(r.actors[0]!.stock.beyondMatchedPrefix).toBe(true);
  expect(r.actors[0]!.rust.beyondMatchedPrefix).toBe(false);
  expect(r.actors[0]!.stock.inputOrdinal).toBe(3);
});

test("an actor whose DinoID changes mid-observation never pairs", () => {
  const stock: Ev[] = [
    spawn(1, "Dino_C", "1,0,0"),
    dinoProps(1, "Dino_C", 5, 6),
    dinoProps(1, "Dino_C", 7, 8),
  ];
  const rust: Ev[] = [
    spawn(9, "Dino_C", "1,0,0"),
    dinoProps(9, "Dino_C", 5, 6),
  ];
  const r = replayObservations(stock, rust);
  expect(r.pairing.paired).toBe(0);
  expect(r.pairing.ambiguousStock).toBe(1);
  expect(r.pairing.rustOnly).toBe(1);
});

test("a re-spawned GUID with the same DinoID merges into one logical actor", () => {
  const stock: Ev[] = [
    spawn(10, "Ptero_C", "1,0,0"),
    dinoProps(10, "Ptero_C", 5, 6),
    spawn(10, "Ptero_C", "4,0,0"), // channel reopen, same dino
    dinoProps(10, "Ptero_C", 5, 6),
    props(10, "Ptero_C", { RemoteRole: 1 }),
  ];
  const rust: Ev[] = [
    spawn(50, "Ptero_C", "9,0,0"),
    dinoProps(50, "Ptero_C", 5, 6),
    props(50, "Ptero_C", { RemoteRole: 2 }),
  ];
  const r = replayObservations(stock, rust);
  expect(r.sides.stock.actors).toBe(1);
  expect(r.sides.stock.spawns).toBe(2);
  expect(r.pairing.paired).toBe(1);
  expect(r.actors[0]!.stock.propsCount).toBe(3);
  expect(r.coverage.subsequent).toEqual({ both: 1, stockOnly: 0, rustOnly: 0, neither: 0 });
});

test("pairing accounts for every actor exactly once", () => {
  const stock: Ev[] = [
    spawn(1, "Dino_C", "1,0,0"), dinoProps(1, "Dino_C", 5, 6),
    spawn(2, "Wall_C", "3,0,0"),
    spawn(3, "Stray_C", "4,0,0"),
  ];
  const rust: Ev[] = [
    spawn(8, "Dino_C", "2,0,0"), dinoProps(8, "Dino_C", 5, 6),
    spawn(9, "Wall_C", "3,0,0"),
    spawn(10, "Extra_C", "5,0,0"),
  ];
  const r = replayObservations(stock, rust);
  expect(r.pairing.paired).toBe(2);
  expect(r.pairing.paired + r.pairing.stockOnly + r.pairing.ambiguousStock).toBe(r.sides.stock.actors);
  expect(r.pairing.paired + r.pairing.rustOnly + r.pairing.ambiguousRust).toBe(r.sides.rust.actors);
  expect(replayObservations([], []).pairing.paired).toBe(0);
});

test("stable review rejects order-only pairs and caps observation at semantic mismatch", () => {
  const events = [input("SameName"), spawn(2,"Unknown"), spawn(4,"Dino"), dinoProps(4,"Dino",1,2)];
  const r = replayObservations(events,events,{stableOnly:true,inputLimit:0});
  expect(r.pairing.paired).toBe(1);
  expect(r.pairing.byBasis.ordinal).toBe(0);
  expect(r.appearance.beyondMatchedPrefix).toBe(1);
});

test("a shared location cannot rescue conflicting IDs or turn component data into actor updates", () => {
  const side = (id:number) => [spawn(2,"Dino","1,2,3"),dinoProps(2,"Dino",id,2),
    {...props(5,"Component",{active:true}),actor_guid:2}];
  expect(replayObservations(side(1),side(3)).pairing.paired).toBe(0);
  expect(replayObservations(side(1),side(1)).actors[0]!.stock.propsCount).toBe(1);
});
