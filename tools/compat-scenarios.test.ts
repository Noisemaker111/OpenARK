import { expect, test } from "bun:test";
import { existsSync } from "node:fs";
import { join } from "node:path";
import {
  COMPAT_SCENARIOS,
  COMPAT_SCENARIO_IDS,
  evaluateCapture,
  getScenario,
  main,
  overallExitCode,
  runBoundedTests,
  type CompatReportLike,
} from "./compat-scenarios.ts";

const root = join(import.meta.dir, "..");

// Synthetic capture factories only — never private capture data.
function cleanReport(overrides: Partial<CompatReportLike> = {}): CompatReportLike {
  const actions = {
    ServerReceivedPlayerControllerAck: 1,
    ServerAcknowledgePossession: 1,
    ServerMoveDual: 40,
    ServerRequestActorItems: 2,
    ServerSetViewingInventory: 1,
    ServerRequestPlaceStructure: 1,
    ServerStartFire: 3,
    ServerStopFire: 3,
    ServerTransferItemToRemoteInventory: 1,
  };
  const coverage = { actions, unknown: 0, undecodedInputs: 0, spawns: 12, fields: 400, decodedRequests: 50 };
  return {
    status: "observed-match",
    gaps: [],
    matchingPrefix: 50,
    firstInputMismatch: null,
    firstResponseMismatch: null,
    differences: [],
    transitions: [],
    groups: {},
    stock: { ...coverage },
    rust: { ...coverage },
    receipt: { complete: true },
    itemEvidence: { paired: 2 },
    ...overrides,
  };
}
const fields = ["Rider", "MountedDino", "Torpor", "CurrentHealth"];
const verdict = (id: (typeof COMPAT_SCENARIO_IDS)[number], report: CompatReportLike, f: string[] = fields) =>
  evaluateCapture(report, { fields: f, ids: [id] })[0]!;

test("every scenario maps to existing automated tests and recorded proof requirements", () => {
  expect(COMPAT_SCENARIOS.map((s) => s.id)).toEqual([...COMPAT_SCENARIO_IDS]);
  for (const s of COMPAT_SCENARIOS) {
    expect(s.automatedTests.length).toBeGreaterThan(0);
    expect(s.recordedProof.length).toBeGreaterThan(0);
    for (const t of s.automatedTests) {
      expect(t.bounded).toBe(true);
      const referenced = t.argv.find((a) => a.endsWith(".test.ts") || a.endsWith("Cargo.toml"))!;
      expect(existsSync(join(root, referenced)), `${s.id} references missing ${referenced}`).toBe(true);
    }
  }
});

test("a clean complete capture is observed-match for wire-provable scenarios", () => {
  const report = cleanReport();
  for (const id of ["join", "inventory" /*, building/combat/riding covered below*/] as const)
    expect(verdict(id, report).verdict).toBe("observed-match");
  expect(verdict("building", report).verdict).toBe("observed-match");
  expect(verdict("combat-taming", report).verdict).toBe("observed-match");
  expect(verdict("riding", report).verdict).toBe("observed-match");
  expect(verdict("transfer", report).verdict).toBe("observed-match");
  expect(overallExitCode(evaluateCapture(report, { fields })).valueOf()).toBe(2); // save-reload has no wire proof
});

test("gaps make even an action-complete capture inconclusive, never a pass", () => {
  const report = cleanReport({ status: "inconclusive", gaps: ["stock: 255 undecoded events", "rust: 15 undecoded events"] });
  for (const id of COMPAT_SCENARIO_IDS) {
    if (id === "save-reload") continue;
    expect(verdict(id, report).verdict, id).toBe("inconclusive");
  }
});

test("missing decoded actions are missing-proof, distinguished from passed tests", () => {
  const actions = { ServerReceivedPlayerControllerAck: 1, ServerMove: 1 };
  const report = cleanReport({ stock: { actions, decodedRequests: 1 }, rust: { actions, decodedRequests: 1 } });
  expect(verdict("building", report).verdict).toBe("missing-proof");
  expect(verdict("building", report).reasons.join(" ")).toContain("ServerRequestPlaceStructure");
  expect(verdict("combat-taming", report).verdict).toBe("missing-proof");
  expect(verdict("transfer", report).verdict).toBe("missing-proof");
  // StopFire alone does not prove combat (no StartFire anywhere).
  const stopOnly = cleanReport({
    stock: { actions: { ServerStopFire: 2 } },
    rust: { actions: { ServerStopFire: 2 } },
  });
  expect(verdict("combat-taming", stopOnly).verdict).toBe("missing-proof");
});

test("relevant differences are different; unrelated differences do not block a scoped scenario", () => {
  const buildingDiff = cleanReport({
    differences: [{ dir: "S2C", kind: "divergent_property", name: "StructureID", identity: "Wall#1" }],
    transitions: [{ field: "Wall#1.StructureID" }],
  });
  expect(verdict("building", buildingDiff).verdict).toBe("different");
  const unrelated = cleanReport({
    groups: { "S2C divergent_property ReplicatedCurrentHealth": 5 },
    differences: [{ dir: "S2C", kind: "divergent_property", name: "ReplicatedCurrentHealth", identity: "Dodo#1" }],
  });
  expect(verdict("building", unrelated).verdict).toBe("observed-match"); // health is outside building scope
  expect(verdict("combat-taming", unrelated).verdict).toBe("different"); // health is in combat scope
  const inventorySpread = cleanReport({
    differences: [{ dir: "S2C", kind: "divergent_rpc", name: "ClientAddActorItem", identity: "Survivor#0" }],
  });
  expect(verdict("inventory", inventorySpread).verdict).toBe("different");
});

test("inventory item evidence differences fail inventory even with clean wire gaps", () => {
  const report = cleanReport({ itemEvidence: { paired: 318, different: { creation_time: 200 }, stockOnly: 7, rustOnly: 28 } as never });
  const e = verdict("inventory", report);
  expect(e.verdict).toBe("different");
  expect(e.reasons.join(" ")).toContain("itemEvidence");
});

test("save-reload is missing-proof from any wire report, however clean", () => {
  const e = verdict("save-reload", cleanReport());
  expect(e.verdict).toBe("missing-proof");
  expect(e.reasons.join(" ")).toContain("cannot prove save fidelity");
});

test("riding needs replicated Rider/MountedDino fields, not just a mount-rules unit test", () => {
  const report = cleanReport();
  expect(verdict("riding", report, []).verdict).toBe("missing-proof");
  expect(verdict("riding", report, ["Rider"]).verdict).toBe("missing-proof");
  expect(verdict("riding", report, fields).verdict).toBe("observed-match");
});

test("join first-response mismatch is different, and receipt/incomplete coverage cannot pass", () => {
  const mismatch = cleanReport({ firstResponseMismatch: { index: 0, stock: "ClientSetHUD", rust: "ClientClearTribeRequest" } });
  expect(verdict("join", mismatch).verdict).toBe("different");
  const noReceipt = cleanReport({ receipt: { complete: false } });
  expect(verdict("join", noReceipt).verdict).toBe("inconclusive");
});

test("bounded runner passes argv through an injected runner and reports failures distinctly", () => {
  const seen: string[][] = [];
  const ok = runBoundedTests(["inventory"], {
    runner: (argv) => {
      seen.push(argv);
      return { exitCode: 0, stdout: "ok", stderr: "" };
    },
  });
  expect(ok[0]!.results.every((r) => r.ok)).toBe(true);
  expect(seen.length).toBe(getScenario("inventory").automatedTests.length);
  const failing = runBoundedTests(["join"], { runner: () => ({ exitCode: 101, stdout: "", stderr: "boom" }) });
  expect(failing[0]!.results.every((r) => !r.ok && r.exitCode === 101)).toBe(true);
  expect(failing[0]!.results[0]!.tail).toContain("boom");
});

test("CLI list/show are runnable without touching rigs, servers or private data", () => {
  expect(main(["list"])).toBe(0);
  expect(main(["show", "transfer"])).toBe(0);
  expect(() => main(["show", "nope"])).toThrow();
  expect(() => main(["bogus"])).toThrow();
});

test("stock repeats and partial reports cannot prove Rust compatibility", () => {
  for (const report of [
    cleanReport({comparison: "stock-vs-stock"}),
    cleanReport({transitions: undefined}),
    cleanReport({receipt: {complete:false}}),
    cleanReport({status:"inconclusive"}),
  ]) expect(verdict("join", report).verdict).toBe("inconclusive");
});

test("a renamed or filtered-out test cannot pass by exit code alone", () => {
  const runs = runBoundedTests(["join"], {runner: () => ({exitCode:0, stdout:"running 0 tests", stderr:""})});
  expect(runs[0]!.results.every(r => !r.ok)).toBe(true);
});
