// Offline tests for `bun tools/vps.ts ship`: what it deploys, builds, stages and publishes.
import { describe, expect, test } from "bun:test";
import { formatTimings, parsePromotePlan, payloadGitSha, planShip, stagingNeeds } from "./vps.ts";

const HEAD = "4f69639aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const LIVE = "671146fbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

describe("ship plan", () => {
  test("deploys only when HEAD is not live, builds the client only when client crates changed", () => {
    const same = planShip({ headSha: HEAD, liveSha: HEAD, clientSha: "abc1234", changedSinceClient: ["crates/panel/src/gate.rs"], skipClient: false });
    expect(same.deploy).toBe(false);
    expect(same.buildClient).toBe(false);

    const both = planShip({ headSha: HEAD, liveSha: LIVE, clientSha: "abc1234", changedSinceClient: ["crates/ark-render/src/hooks.rs", "crates/arkfix/src/lib.rs"], skipClient: false });
    expect(both.deploy).toBe(true);
    expect(both.buildClient).toBe(true);

    // Windows paths from git on the PC still count.
    expect(planShip({ headSha: HEAD, liveSha: HEAD, clientSha: "abc1234", changedSinceClient: ["crates\\dxbc\\src\\spirv.rs"], skipClient: false }).buildClient).toBe(true);
    // A crate whose name starts like a client crate does not.
    expect(planShip({ headSha: HEAD, liveSha: HEAD, clientSha: "abc1234", changedSinceClient: ["crates/arkpdb-tools/x.rs"], skipClient: false }).buildClient).toBe(false);
  });

  test("an unknown live payload commit builds the client (bytes decide publishing); --skip-client never builds", () => {
    expect(planShip({ headSha: HEAD, liveSha: null, clientSha: null, changedSinceClient: null, skipClient: false })).toMatchObject({ deploy: true, buildClient: true });
    expect(planShip({ headSha: HEAD, liveSha: HEAD, clientSha: null, changedSinceClient: null, skipClient: true }).buildClient).toBe(false);
  });

  test("the payload note carries the commit it was built from", () => {
    expect(payloadGitSha("ship 4f69639 git=4f69639aaaaa")).toBe("4f69639aaaaa");
    expect(payloadGitSha("payload v12")).toBeNull();
    expect(payloadGitSha(undefined)).toBeNull();
  });
});

describe("rollout plan from the VPS", () => {
  const out = [
    "warning: something on stderr-ish stdout",
    JSON.stringify({
      changes: [
        { kind: "livemods", hash: "1".repeat(64), maps: ["TheIsland", "Gen2"], blocked: false, passed: false },
        { kind: "arkfix", hash: "2".repeat(64), maps: [], blocked: false, passed: false },
      ],
      canaries: ["TheIsland"],
      in_place: ["Gen2"],
      handover: [],
      current: ["Ragnarok"],
      refusals: ["livemods 111111111111 has no staging pass"],
    }),
    "",
  ].join("\n");

  test("stages only libraries that change somewhere and have no pass", () => {
    const p = parsePromotePlan(out)!;
    expect(p.canaries).toEqual(["TheIsland"]);
    expect(stagingNeeds(p)).toEqual({ stage: ["livemods"], blocked: [] });
  });

  test("a blocked changing build stops the ship; a blocked build no map needs does not", () => {
    const p = parsePromotePlan(out)!;
    p.changes[0].blocked = true;
    p.changes[1].blocked = true;
    expect(stagingNeeds(p)).toEqual({ stage: [], blocked: [`livemods ${"1".repeat(12)}`] });
  });

  test("an old ark without 'promote all' gives no plan rather than a crash", () => {
    expect(parsePromotePlan("unknown promote kind 'all'")).toBeNull();
    expect(parsePromotePlan("{not json")).toBeNull();
  });
});

test("timing table names every phase, skipped ones too", () => {
  const t = formatTimings([["build", 61234], ["stage", null], ["promote", 4100], ["client_publish", null], ["total", 66000]]);
  expect(t).toContain("build           61.23 s");
  expect(t).toContain("stage           skipped");
  expect(t.split("\n")).toHaveLength(5);
});
