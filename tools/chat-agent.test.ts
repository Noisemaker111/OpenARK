import { describe, expect, test } from "bun:test";
import { type CatalogItem, chatSafe, currentValue, extractJson, lastUndoable, parseRequests, parseReceipt, requestOf, safetyGate, validatePlan } from "./chat-agent.ts";

const catalog: CatalogItem[] = [
  { name: "ResourceNoReplenishRadiusStructures", kind: "number", default: "1.0", apply_mode: "live" },
  { name: "AllowFlyerCarryPvE", kind: "bool", default: "False", apply_mode: "live" },
  { name: "ActiveTotalConversion", kind: "text", default: "", apply_mode: "restart" },
  { name: "MaxPlayers", kind: "number", default: "70", apply_mode: "restart" },
];

describe("chat buffer", () => {
  test("request records parse, bad lines drop", () => {
    const raw = '{"t":5,"steam":"7656","text":"ai closer"}\nnot json\n{"t":6,"steam":"7656","text":"ai undo"}\n{"t":7,"steam":"76';
    expect(parseRequests(raw)).toEqual([
      { t: 5, steam: "7656", text: "ai closer" },
      { t: 6, steam: "7656", text: "ai undo" },
    ]);
  });

  test("only lines starting with the ai word are requests", () => {
    expect(requestOf("ai resources closer")).toBe("resources closer");
    expect(requestOf("AI: undo")).toBe("undo");
    expect(requestOf("!ai, make tames faster")).toBe("make tames faster");
    expect(requestOf("air drop incoming")).toBeNull();
    expect(requestOf("ai")).toBeNull();
    expect(requestOf("said ai stuff")).toBeNull();
  });
});

describe("plan validation never trusts the model", () => {
  test("a live number setting passes", () => {
    const v = validatePlan({ kind: "settings", changes: [{ name: "resourcenoreplenishradiusstructures", value: "0.1" }], reply: "ok" }, catalog);
    expect(v).toEqual({ ok: true, plan: { kind: "settings", changes: [{ name: "ResourceNoReplenishRadiusStructures", value: "0.1" }], reply: "ok" } });
  });
  test("bools are normalised", () => {
    const v = validatePlan({ kind: "settings", changes: [{ name: "AllowFlyerCarryPvE", value: "true" }] }, catalog);
    expect(v.ok && v.plan.kind === "settings" && v.plan.changes[0]!.value).toBe("True");
  });
  test.each([
    [{ kind: "settings", changes: [{ name: "MadeUpSetting", value: "1" }] }, "not a server setting"],
    [{ kind: "settings", changes: [{ name: "MaxPlayers", value: "100" }] }, "needs a restart"],
    [{ kind: "settings", changes: [{ name: "ActiveTotalConversion", value: "x" }] }, "needs a restart"],
    [{ kind: "settings", changes: [{ name: "ResourceNoReplenishRadiusStructures", value: "-1" }] }, "not a sane number"],
    [{ kind: "settings", changes: [{ name: "ResourceNoReplenishRadiusStructures", value: "1e9" }] }, "not a sane number"],
    [{ kind: "settings", changes: [{ name: "AllowFlyerCarryPvE", value: "maybe" }] }, "True/False"],
    [{ kind: "settings", changes: [] }, "no setting"],
    [{ kind: "mod", title: "", idea: "x" }, "without a title"],
    [{ kind: "rm -rf" }, "unknown plan kind"],
    [null, "no plan"],
  ])("refuses %j", (plan, why) => {
    const v = validatePlan(plan, catalog);
    expect(v.ok).toBe(false);
    expect(!v.ok && v.why).toContain(why);
  });
});

describe("safety gate", () => {
  const jon = { id: "7656", name: "Jon" };
  test("admin alone may act", () => expect(safetyGate("7656", [jon], ["7656"])).toEqual({ ok: true, who: jon }));
  test("admin with someone else on the map waits", () => {
    const g = safetyGate("7656", [jon, { id: "1", name: "Shane" }], ["7656"]);
    expect(g).toEqual({ ok: false, wait: true, why: "Shane is online" });
  });
  test("non-admin is denied, not queued", () => {
    expect(safetyGate("9", [{ id: "9", name: "Bob" }], ["7656"])).toMatchObject({ ok: false, wait: false });
  });
  test("someone named like the admin is not the admin", () => expect(safetyGate("9", [{ id: "9", name: "Jon" }], ["7656"])).toMatchObject({ ok: false, wait: false }));
  test("a sender not on the map is denied", () => expect(safetyGate("7656", [], ["7656"])).toMatchObject({ ok: false, wait: false }));
});

describe("undo bookkeeping", () => {
  const row = (at: string, extra: object) => ({ at, map: "TheIsland", steamId: "7656", request: "x", kind: "settings", reply: "", ok: true, changes: [{ name: "A", from: "1.0", fromScope: "default", to: "0.1" }], ...extra });
  test("latest applied change that is not undone, never a dry run", () => {
    const rows = [row("t1", {}), row("t2", { dryRun: true })];
    expect(lastUndoable(rows, "TheIsland")?.at).toBe("t1");
    expect(lastUndoable([...rows, { ...row("t3", {}), kind: "undo", undoOf: "t1", changes: undefined }], "TheIsland")).toBeNull();
    expect(lastUndoable(rows, "Ragnarok")).toBeNull();
  });
  test("current value prefers the map override, then cluster, then default", () => {
    expect(currentValue({ maps: { TheIsland: "0.5" }, cluster: "0.8", default: "1.0" }, "TheIsland")).toEqual({ value: "0.5", from: "map" });
    expect(currentValue({ maps: {}, cluster: "0.8", default: "1.0" }, "TheIsland")).toEqual({ value: "0.8", from: "cluster" });
    expect(currentValue({ maps: {}, cluster: null, default: "1.0" }, "TheIsland")).toEqual({ value: "1.0", from: "default" });
  });
});

test("model text and chat text helpers", () => {
  expect(extractJson('```json\n{"kind":"undo","reply":""}\n```')).toEqual({ kind: "undo", reply: "" });
  expect(extractJson("no json")).toBeNull();
  expect(chatSafe('say "hi"\nthere')).toBe("say hi there");
});

describe("only settings the server really writes live", () => {
  test("a panel-live setting missing from the live receipt is refused", () => {
    const written = new Set(["resourcenoreplenishradiusstructures"]);
    expect(validatePlan({ kind: "settings", changes: [{ name: "AllowFlyerCarryPvE", value: "True" }] }, catalog, written)).toMatchObject({ ok: false });
    expect(validatePlan({ kind: "settings", changes: [{ name: "ResourceNoReplenishRadiusStructures", value: "0.1" }] }, catalog, written).ok).toBe(true);
  });
  test("receipt parse", () => {
    const r = parseReceipt('{"mtime_s":10,"mtime_ns":500000000,"count":1,"applied":["ResourceNoReplenishRadiusStructures"]}');
    expect(r?.mtime).toBe(10_500);
    expect(r?.applied.has("resourcenoreplenishradiusstructures")).toBe(true);
    expect(parseReceipt("nope")).toBeNull();
  });
});
