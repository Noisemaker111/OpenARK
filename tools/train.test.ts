import { describe, expect, test } from "bun:test";
import { resolve } from "node:path";
import { laneChanges, lanePaths, pathDepClosure } from "./ship-inputs.ts";
import { classify, formatWaiting, lastShipped, plan, summarize, type TrainLine } from "./train.ts";

const root = resolve(import.meta.dir, "..");
const paths = lanePaths(root);

describe("lanes", () => {
  test("server = arkfix + livemods and their path deps; tools, docs and tests ship nothing", () => {
    expect(pathDepClosure(root, ["ark-render/crates/arkfix"])).toContain("games/evolved/ark-server-abi");
    expect(paths.server).toContain("ark-render/crates/arkhook");
    expect(paths.panel).toContain("ark-render/crates/arkrcon");
    const c = laneChanges(["tools/land.ts", "AGENTS.md", "tools/train.test.ts", "ark-render/crates/livemods/src/lib.rs", "ark-render/crates/panel/src/server.rs", "installer/src/main.rs", "helpers/ark-contracts/src/lib.rs"], paths);
    expect(c.server).toEqual(["ark-render/crates/livemods/src/lib.rs", "helpers/ark-contracts/src/lib.rs"]);
    expect(c.panel).toEqual(["ark-render/crates/panel/src/server.rs", "helpers/ark-contracts/src/lib.rs"]);
    expect(c.client).toEqual(["installer/src/main.rs", "helpers/ark-contracts/src/lib.rs"]);
    expect(Object.values(laneChanges(["tools/train.ts", "README.md", "STATE.md"], paths)).flat()).toEqual([]);
  });
});

describe("what waits to ship", () => {
  const commits = [
    { sha: "c4", subject: "panel: players page", body: "panel: players page\n", files: ["ark-render/crates/panel/src/server.rs"] },
    { sha: "c3", subject: "train tool", body: "train tool\n", files: ["tools/train.ts", "AGENTS.md"] },
    { sha: "c2", subject: "arkfix: save crash", body: "arkfix: save crash\n\nHotfix: maps crash on save\n", files: ["ark-render/crates/arkfix/src/save.rs"] },
    { sha: "c1", subject: "loader fix", body: "loader fix\n", files: ["ark-render/crates/ark-loader/src/lib.rs"] },
  ];
  // The server lane already shipped c1..c2 in an earlier train; the client and panel have shipped nothing since the tag.
  const unshipped = { server: new Set(["c3", "c4"]), panel: new Set(["c1", "c2", "c3", "c4"]), client: new Set(["c1", "c2", "c3", "c4"]) };
  const bases = { server: "s".repeat(40), panel: "v0.1.15", client: "v0.1.15" };

  test("hotfixes first, player-facing with their lanes, the rest never ships", () => {
    const w = summarize("head", bases, classify(commits, paths, unshipped));
    expect(w.lanes).toEqual(["panel", "client"]);
    // c2 changed the server, which already shipped it: no lane waits on it, so it is not listed as a hotfix waiting.
    expect(w.hotfixes).toEqual([]);
    expect(w.playerFacing.map((c) => [c.sha, c.lanes])).toEqual([["c4", ["panel"]], ["c1", ["client"]]]);
    expect(w.other.map((c) => c.sha)).toEqual(["c3", "c2"]);
  });

  test("a waiting hotfix is listed before everything else", () => {
    const all = { server: new Set(["c1", "c2", "c3", "c4"]), panel: new Set<string>(), client: new Set<string>() };
    const w = summarize("head", bases, classify(commits, paths, all));
    expect(w.lanes).toEqual(["server"]);
    expect(w.hotfixes.map((c) => [c.sha, c.hotfix])).toEqual([["c2", "maps crash on save"]]);
    const text = formatWaiting(w);
    expect(text.indexOf("HOTFIX waiting (1)")).toBeLessThan(text.indexOf("player-facing waiting"));
    expect(text).toContain("c2 [server] arkfix: save crash\n      Hotfix: maps crash on save");
    expect(text).toContain("not player-facing (3 commit(s)");
  });

  test("nothing player-facing: nothing ships", () => {
    const none = { server: new Set<string>(), panel: new Set<string>(), client: new Set<string>() };
    const w = summarize("head", bases, classify(commits, paths, none));
    expect(w.lanes).toEqual([]);
    expect(formatWaiting(w)).toContain("player-facing waiting: nothing");
    expect(plan(w.lanes)).toEqual([]);
  });

  test("order: server, panel, maps healthy, then client", () => {
    expect(plan(["server", "panel", "client"]).map((s) => s.split(":")[0])).toEqual(["server", "panel", "health", "client"]);
    expect(plan(["client"]).map((s) => s.split(":")[0])).toEqual(["client"]);
  });

  test("each server lane's base is its own last passed step", () => {
    const l = (step: "server" | "client", sha: string, ok: boolean): TrainLine => ({ run: "r", at: "", event: "step", step, sha, ok, ms: 1 });
    const lines = [l("server", "s1", true), l("client", "c1", true), l("server", "s2", false)];
    expect(lastShipped(lines, "server")).toBe("s1");
    expect(lastShipped(lines, "panel")).toBeNull();
  });
});
