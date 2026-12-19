import { expect, test } from "bun:test";
import { compareEffects, decodeReplay, extractEffects } from "./offline-effects.ts";

// Synthetic decoder rows exercise the comparison, never supply expected gameplay.
const id = [17, 29];
const item = "ItemNetInfo { item_id1: 17, item_id2: 29 }";
const props = (guid: number, props: object) => ({dir: "S2C", kind: "props", guid, props});
const links = {TargetingTeam: 31, Owner: "guid:8", Instigator: "guid:8", MyPawn: "guid:8"};
const spawn = (guid: number, name: string) => ({dir: "S2C", kind: "spawn", guid, class: name});
const baseline = [
  {...props(8, {TargetingTeam: 31, Controller: "guid:2", CurrentWeapon: "guid:10"}), class: "PlayerPawnTest_C"},
  spawn(10, "WeapFists_C"), props(10, links),
];
const add = {dir: "S2C", kind: "rpc", guid: 2, name: "ClientAddActorItem",
  args: {forInventory: "guid:6", ItemInfo: item}, detail: "item_path=/Game/Test.Test_C"};
const use = {dir: "C2S", kind: "rpc", guid: 2, t_ms: 100, name: "ServerRequestInventoryUseItem",
  args: {InventoryComp: "guid:6", ItemId: id}};
const effect = [
  props(8, {CurrentWeapon: "guid:12"}), spawn(12, "TestWeapon_C"),
  props(12, {...links, AssociatedItemNetInfo: item}),
];
const lines = (rows: object[]) => rows.map(row => JSON.stringify(row)).join("\n");
const capture = (...rows: object[]) => extractEffects(lines([...baseline, add, ...rows]));
const events = (rows: object[]) => rows.map(row => "event " + JSON.stringify(row)).join("\n");
const replay = (rows: object[]) => ["pawn 8", events(baseline), "end 0", events(rows), "end 1"].join("\n");

test("matches forward references and accounts for unrelated requests and undecoded data", () => {
  const ref = capture({...use, name: "ServerMove"}, use, {kind:"raw_undecoded", guid:20, dir:"S2C"}, ...effect);
  expect(ref.skippedInputs).toBe(1);
  expect(ref.undecoded["S2C unknown"]).toBe(1);
  const remapped = [spawn(42, "TestWeapon_C"), props(42, {...links, AssociatedItemNetInfo: item}),
    props(8, {CurrentWeapon: "guid:42"})];
  expect(compareEffects(ref.steps, decodeReplay(replay(remapped), ref.steps))).toEqual([]);
});

test("detects missing, extra, transient null, incorrect linkage and identity changes", () => {
  const {steps} = capture(use, ...effect);
  for (const rows of [[], [...effect, props(8, {CurrentWeapon: "guid:0"})],
      [props(8, {CurrentWeapon: "guid:0"}), ...effect], [...effect, props(12, {Owner:"guid:99"})],
      [...effect, props(12, {TargetingTeam: 32})],
      [...effect, props(12, {AssociatedItemNetInfo: [17, 30]})]]) {
    expect(compareEffects(steps, decodeReplay(replay(rows), steps))).toHaveLength(1);
  }
  expect(() => compareEffects(steps, [])).toThrow("Incomplete");
});

test("rejects missing evidence, stale inventory, undecoded pawn and conflicting possession", () => {
  const remove = {...add, name:"ClientRemoveActorItem", args:{forInventory:"guid:6", ItemId:id}};
  for (const rows of [[...baseline, add], [add, use, ...effect], [...baseline, use, ...effect],
      [...baseline, add, remove, use, ...effect], [...baseline, add, use, ...effect.slice(0,1)],
      [...baseline, add, use, {...use, kind:"raw_undecoded"}, ...effect],
      [...baseline, add, use, {kind:"raw_undecoded", guid:8, dir:"S2C"}, ...effect],
      [...baseline, add, {...use, name:"ServerAcknowledgePossession", args:{P:"guid:7"}}, use, ...effect]]) {
    expect(() => extractEffects(lines(rows))).toThrow();
  }
});

test("rejects truncated and out-of-order adapter receipts", () => {
  const {steps} = capture(use, ...effect);
  const good = replay(effect);
  for (const bad of [good.replace("end 1", "end 2"), good.replace("end 1", ""), good + "\nend 1",
      good.replace("pawn 8", "pawn 8\npawn 9"), replay([{kind:"raw_undecoded"}])]) {
    expect(() => decodeReplay(bad, steps)).toThrow();
  }
});
