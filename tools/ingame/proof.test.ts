import { describe, expect, test } from "bun:test";
import { mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { LANES, lanePaths, under } from "../ship-inputs.ts";
import { panelScript } from "./panel-step.ts";
import { laneKeyOf, loadProbes, loadRolloutCovered, need, needsOf, needsScore, SMOKE_PROBES, type Probe, probeDef, type ProofRecord, probesFor, type ReleaseCommit, testHost, testHostViolations, verdict } from "./proof.ts";

const root = resolve(import.meta.dir, "../..");
const paths = lanePaths(root);
const shippedText = readFileSync(join(root, "tools/ingame/probes.json"), "utf8");
const shipped = loadProbes(shippedText);
const shippedRollout = loadRolloutCovered(shippedText);

const probes: Probe[] = [
  { id: "client-join", what: "joins", lanes: ["client"], covers: ["ark-render/crates/ark-render", "helpers"], run: ["vps", "client", "x"], expect: [{ what: "in world", re: "in_world" }] },
  { id: "phone", what: "phone", lanes: ["client"], covers: ["ark-render/crates/ark-render/src/phone"], run: ["vps", "client", "phone"], expect: [{ what: "open", re: "phone" }] },
  { id: "server-libs", what: "libs", lanes: ["server"], covers: ["ark-render/crates/livemods", "helpers"], run: ["vps", "prove"], expect: [{ what: "ok", re: "ok" }] },
  { id: "installer-join", what: "exe", lanes: ["client"], covers: ["installer"], run: [], expect: [] },
];
const commit = (sha: string, files: string[]): ReleaseCommit => ({
  sha: sha.padEnd(40, "0"),
  subject: `commit ${sha}`,
  files,
  lanes: LANES.filter((l) => files.some((f) => paths[l].some((p) => under(f, p)))),
});
const pass = (id: string, over: Partial<ProofRecord["probes"][number]> = {}) => ({
  id,
  ok: true,
  at: "2026-12-21T21:00:00Z",
  host: "test-box",
  ms: 1000,
  assertions: [{ what: "it held", ok: true, saw: "in_world" }],
  captures: [`${id}/run.log`],
  ...over,
});
const record = (...p: ProofRecord["probes"]): ProofRecord => ({ version: 1, key: "k", sha: "s", probes: p });
const all = () => true;
/** Every probe's record is `r` (one lane set in these tests). */
const at = (r: ProofRecord | null, exists: (rel: string) => boolean = all) => () => ({ key: "k", record: r, exists });

describe("which probes prove a file", () => {
  test("the most specific covers path wins; equal paths need every probe that names them", () => {
    expect(probesFor("ark-render/crates/ark-render/src/phone/mod.rs", probes)).toEqual(["phone"]);
    expect(probesFor("ark-render/crates/ark-render/src/hooks.rs", probes)).toEqual(["client-join"]);
    expect(probesFor("helpers/ark-contracts/src/lib.rs", probes)).toEqual(["client-join", "server-libs"]);
    expect(probesFor("helpers/ark-contracts/src/lib.rs", probes, "server")).toEqual(["server-libs"]);
    expect(probesFor("tools/train.ts", probes)).toEqual([]);
  });

  test("a release needs the probes of its player-facing files only; tools and docs need nothing", () => {
    const n = need([commit("a", ["ark-render/crates/ark-render/src/phone/ui.rs", "tools/train.ts", "AGENTS.md"]), commit("b", ["ark-render/crates/livemods/src/lib.rs"])], paths, probes);
    expect([...n.probes.keys()].sort()).toEqual(["phone", "server-libs"]);
    expect(n.uncovered).toEqual([]);
  });

  test("--skip-client: client files are not proven when the client lane does not ship", () => {
    const n = need([commit("a", ["ark-render/crates/ark-render/src/phone/ui.rs", "ark-render/crates/livemods/src/lib.rs"])], paths, probes, ["server", "panel"]);
    expect([...n.probes.keys()]).toEqual(["server-libs"]);
  });

  test("a file shared by lanes is proven in each lane it ships by that lane's probes, never by another lane's", () => {
    const shared = [commit("h", ["helpers/ark-contracts/src/lib.rs"])];
    expect([...need(shared, paths, probes, ["server"]).probes.keys()]).toEqual(["server-libs"]);
    expect([...need(shared, paths, probes, ["client", "server"]).probes.keys()].sort()).toEqual(["client-join", "server-libs"]);
    const noPanel = need(shared, paths, probes, ["panel"]);
    expect(noPanel.uncovered.map((u) => u.file)).toEqual(["helpers/ark-contracts/src/lib.rs (panel)"]);
  });
});

describe("train refuses a sha without in-game proof", () => {
  const release = [commit("a", ["ark-render/crates/ark-render/src/phone/ui.rs"]), commit("b", ["ark-render/crates/ark-render/src/hooks.rs"])];
  const n = need(release, paths, probes);

  test("no record: refused, naming the run that proves it", () => {
    const v = verdict(n, probes, at(null), ["ark"]);
    expect(v.ok).toBe(false);
    expect(v.refusals.join("\n")).toContain("probe phone: not run at this client tree (key k)");
    expect(v.refusals.join("\n")).toContain("openark ingame run");
  });

  test("every needed probe passed with an assertion and a capture: ok", () => {
    expect(verdict(n, probes, at(record(pass("client-join"), pass("phone"))), ["ark"]).ok).toBe(true);
  });

  test("a failed probe, a false assertion, a missing capture or no capture at all: refused", () => {
    expect(verdict(n, probes, at(record(pass("client-join"), pass("phone", { ok: false, why: "exit 1" }))), []).refusals).toEqual(["probe phone: FAILED: exit 1 (phone)"]);
    expect(verdict(n, probes, at(record(pass("client-join"), pass("phone", { assertions: [{ what: "open", ok: false }] }))), []).ok).toBe(false);
    expect(verdict(n, probes, at(record(pass("client-join"), pass("phone", { assertions: [] }))), []).ok).toBe(false);
    expect(verdict(n, probes, at(record(pass("client-join"), pass("phone", { captures: [] }))), []).ok).toBe(false);
    expect(verdict(n, probes, at(record(pass("client-join"), pass("phone")), (rel) => !rel.startsWith("phone/")), []).ok).toBe(false);
  });

  test("a probe that ran on the live game host proves nothing", () => {
    const v = verdict(n, probes, at(record(pass("client-join"), pass("phone", { host: "ark" }))), ["ark", "203.0.113.7"]);
    expect(v.refusals).toEqual(["probe phone: REFUSED: ran on the live game host ark (phone)"]);
  });

  test("a probe with no runner yet cannot pass, and a file no probe covers is refused", () => {
    const exe = need([commit("c", ["installer/src/api/launch.rs"])], paths, probes);
    expect(verdict(exe, probes, at(record(pass("installer-join"))), []).refusals[0]).toContain("NO RUNNER");
    const odd = need([commit("d", ["site/index.html"])], paths, probes);
    expect(verdict(odd, probes, at(record()), []).refusals[0]).toStartWith("no probe covers site/index.html (client)");
  });

  test("a probe or its client script changed since it ran: stale, refused; an unchanged one still proves", () => {
    const script = (body: string) => (f: string) => (f === "tools/ingame/scripts/phone.txt" ? body : "");
    const phone = { ...probes[1]!, run: ["vps", "client", "tools/ingame/scripts/phone.txt"] };
    const ps = [probes[0]!, phone];
    const ran = probeDef(phone, script("spawn\nphone\n"));
    const defs = (body: string) => new Map(ps.map((p) => [p.id, probeDef(p, script(body))]));
    const rec = record(pass("client-join", { def: probeDef(probes[0]!, script("")) }), pass("phone", { def: ran }));
    expect(verdict(n, ps, at(rec), [], defs("spawn\nphone\n")).ok).toBe(true);
    expect(verdict(n, ps, at(rec), [], defs("spawn\nphone\nui-dump phone\n")).refusals).toEqual(["probe phone: STALE: the probe or its script changed since it ran (phone)"]);
    expect(probeDef({ ...phone, what: "reworded", covers: ["x"] }, script("spawn\nphone\n"))).toBe(ran);
  });

  test("nothing player-facing: nothing to prove", () => {
    expect(verdict(need([commit("e", ["tools/check.ts"])], paths, probes), probes, at(null), []).ok).toBe(true);
  });

  test("each probe is proven at its own lanes' tree: a payload landing keeps the server proof", () => {
    // A fake tree: `ls-tree` of the asked paths, one line per file under them.
    const tree = (files: Record<string, string>) => (ps: string[]) =>
      Object.entries(files)
        .filter(([f]) => ps.some((p) => under(f, p)))
        .map(([f, blob]) => `100644 blob ${blob}\t${f}`)
        .join("\n");
    const before = { "ark-render/crates/ark-render/src/hooks.rs": "a1", "ark-render/crates/livemods/src/lib.rs": "b1", "helpers/ark-contracts/src/lib.rs": "c1" };
    const payload = { ...before, "ark-render/crates/ark-render/src/hooks.rs": "a2" };
    const shared = { ...before, "helpers/ark-contracts/src/lib.rs": "c2" };
    const key = (lane: "client" | "server", files: Record<string, string>) => laneKeyOf([lane], paths, tree(files));
    expect(key("client", payload)).not.toBe(key("client", before));
    expect(key("server", payload)).toBe(key("server", before));
    expect(key("server", shared)).not.toBe(key("server", before));
    expect(key("client", shared)).not.toBe(key("client", before));
    expect(key("client", before)).not.toBe(key("server", before));

    const release = need([commit("p", ["ark-render/crates/ark-render/src/hooks.rs", "ark-render/crates/livemods/src/lib.rs"])], paths, probes);
    const byLane = (p: Probe) => (p.lanes.includes("server") ? { key: "s", record: record(pass("server-libs")), exists: all } : { key: "c", record: null, exists: all });
    const v = verdict(release, probes, byLane, []);
    expect(v.refusals).toEqual(["probe client-join: not run at this client tree (key c): `openark ingame run` proves it on the test host (joins)"]);
  });
});

describe("the shipped probes", () => {
  test("every lane path is covered by a probe or rolloutCovered, so no player-facing file can be unproven by omission", () => {
    const covered = (p: string, l: (typeof LANES)[number]) =>
      probesFor(`${p}/x`, shipped, l).length > 0 ||
      probesFor(p, shipped, l).length > 0 ||
      (shippedRollout[l]?.some((r) => under(p, r)) ?? false);
    const holes = LANES.flatMap((l) => paths[l].filter((p) => !covered(p, l)).map((p) => `${l}: ${p}`));
    expect(holes).toEqual([]);
  });

  test("a probe that runs asserts something, and its client scripts exist", () => {
    for (const p of shipped.filter((p) => p.run.length)) {
      expect(p.expect.length).toBeGreaterThan(0);
      for (const a of p.run.filter((a) => a.startsWith("tools/ingame/scripts/"))) expect(readFileSync(join(root, a), "utf8").length).toBeGreaterThan(0);
    }
  });

  test("the panel probe's serve cannot touch the host's units: no user bus, no maps, its own port and folder", () => {
    const sh = panelScript("/ws/target/fast/ark");
    expect(sh).toContain('DBUS_SESSION_BUS_ADDRESS="unix:path=$D/run/none"');
    expect(sh).toContain('c["maps"] = []');
    expect(sh).toContain("mktemp -d /tmp/ingame-panel.");
    expect(sh).not.toMatch(/systemctl|sudo/);
    expect(sh).toContain('init "$D/ark" ingame.invalid >/dev/null');
  });

  test("ask 75: no shipped probe or hosts.json ingame role points at a separate ARK test host", () => {
    const f = join(mkdtempSync(join(tmpdir(), "ingame-no-host-")), "hosts.json");
    writeFileSync(f, JSON.stringify({ offbox: "box-a" }));
    expect(testHostViolations(shipped, f)).toEqual([]);
    expect(needsScore(shipped, f).ok).toBe(true);
    expect(needsScore(shipped, f).game.sort()).toEqual([...SMOKE_PROBES].sort());
    writeFileSync(f, JSON.stringify({ offbox: "box-a", ingame: "box-b" }));
    expect(testHostViolations(shipped, f)[0]).toContain('"ingame": "box-b"');
    expect(needsScore(shipped, f).ok).toBe(false);
  });

  test("the legacy testHost helper reads hosts.json (ingame, else offbox), kept for live-host refusal tests", () => {
    const f = join(mkdtempSync(join(tmpdir(), "ingame-hosts-")), "hosts.json");
    writeFileSync(f, JSON.stringify({ offbox: "box-a" }));
    expect(testHost({}, f)).toBe("box-a");
    writeFileSync(f, JSON.stringify({ offbox: "box-a", ingame: "box-b" }));
    expect(testHost({}, f)).toBe("box-b");
    expect(testHost({ ARK_INGAME_HOST: "box-c" }, f)).toBe("box-c");
  });
});

describe("assertions over a probe's output", () => {
  test("expect (with min), reject and same each hold or fail on the lines a run printed", async () => {
    const { assertAll } = await import("./ingame.ts");
    const run = [
      "signed local payload v999.0.0 (code 999000000) -> x (sha256 d2ef449cbfb0a146)",
      "[client] loader: this checkout's d3d11.dll sha256 1685dca4c4a3342b (/ws/d3d11.dll)",
      "[run] loader d3d11.dll sha256 1685dca4c4a3342b (/ws/d3d11.dll)",
      "loader: payload v999000000 active (sha256 d2ef449cbfb0, 102 hooks, tag=standard)",
      "loadfix: a active",
      "loadfix: b active",
    ].join("\n");
    const same = [
      { what: "loader", a: "\\[client\\] loader: this checkout's d3d11.dll sha256 ([0-9a-f]{16})", b: "\\[run\\] loader d3d11.dll sha256 ([0-9a-f]{16})" },
      { what: "payload", a: "signed local payload v999\\.0\\.0 .*\\(sha256 ([0-9a-f]{12})", b: "loader: payload v999000000 active \\(sha256 ([0-9a-f]{12})" },
    ];
    const ok = assertAll([{ what: "two loadfix", re: "loadfix: .*active", min: 2 }], [run], 0, [{ what: "no failed hook", re: "(?i)hook failed" }], same);
    expect(ok.map((a) => a.ok)).toEqual([true, true, true, true, true]);
    const stale = run.replace("[run] loader d3d11.dll sha256 1685dca4c4a3342b", "[run] loader d3d11.dll sha256 aaaaaaaaaaaaaaaa");
    expect(assertAll([], [stale], 0, [], same).map((a) => a.ok)).toEqual([true, false, true]);
    expect(assertAll([{ what: "three", re: "loadfix", min: 3 }], [run], 0).map((a) => a.ok)).toEqual([true, false]);
    expect(assertAll([], [`${run}\nchat: Hook failed (prologue)`], 1, [{ what: "no failed hook", re: "(?i)hook failed" }]).map((a) => a.ok)).toEqual([false, false]);
  });
});

describe("the PC accept rig is retired: releases are proven in game", () => {
  test("app-release never asks for the rig (accept gate / accept run); its real-use gate is the in-game proof", () => {
    const src = readFileSync(join(root, "tools/app-release.ts"), "utf8");
    expect(src).not.toMatch(/acceptGate|accept run|accept gate|accept\/rig|accept\/gate/);
    expect(src).toMatch(/releaseGate\(/);
    expect(src).toMatch(/ingameVerdict\(sha, waiting\(sha\), \["client"\]\)/);
  });

  test("every accept.json scenario is replaced by an in-game client probe that every client release needs", () => {
    const accept = JSON.parse(readFileSync(join(root, "accept.json"), "utf8")) as { scenarios: { id: string }[] };
    const missing = accept.scenarios
      .map((s) => s.id)
      .filter((id) => !shipped.some((p) => p.replaces?.includes(id) && p.always && p.lanes.includes("client")));
    expect(missing).toEqual([]);
  });

  test("an always probe is needed by every release of its lane, and by no other lane's release", () => {
    const ps: Probe[] = [...probes, { id: "cold-boot", what: "boots", lanes: ["client"], covers: ["installer/src/releases.rs"], run: ["vps", "client", "x"], expect: [{ what: "w", re: "w" }], always: true }];
    expect([...need([commit("a", ["ark-render/crates/ark-render/src/hooks.rs"])], paths, ps).probes.keys()].sort()).toEqual(["client-join", "cold-boot"]);
    expect([...need([commit("b", ["ark-render/crates/livemods/src/lib.rs"])], paths, ps).probes.keys()]).toEqual(["server-libs"]);
    expect([...need([commit("c", ["ark-render/crates/ark-render/src/hooks.rs"])], paths, ps, ["server", "panel"]).probes.keys()]).toEqual([]);
  });
});

describe("what a probe needs (only the smoke may need ARK's real programs)", () => {
  const p = (id: string, run: string[]): Probe => ({ id, what: id, lanes: ["client"], covers: ["x"], run, expect: [{ what: "w", re: "w" }] });
  test("a Wine client, testmap, or PC smoke run needs the game; panel/update-button legacy runs need the host; mod/code checks are code; unknown counts as game", () => {
    expect(needsOf(p("a", ["vps", "client", "s.txt"]))).toBe("game");
    expect(needsOf(p("b", ["ingame", "sim", "crafting"]))).toBe("game");
    expect(needsOf(p("f", ["ingame", "pc-smoke", "client-join"]))).toBe("game");
    expect(needsOf(p("c", ["ingame", "panel"]))).toBe("host");
    expect(needsOf(p("d", ["mod", "check", "phone"]))).toBe("code");
    expect(needsOf(p("g", ["ingame", "code", "panel"]))).toBe("code");
    expect(needsOf(p("e", ["something", "new"]))).toBe("game");
  });

  test("the score passes only when every probe outside the smoke is code and no probe targets a remote test host", () => {
    const f = join(mkdtempSync(join(tmpdir(), "ingame-score-")), "hosts.json");
    writeFileSync(f, JSON.stringify({}));
    const smoke = SMOKE_PROBES.map((id) => p(id, ["ingame", "pc-smoke", id]));
    expect(needsScore([...smoke, p("ui", ["mod", "ui", "wheel"])], f).ok).toBe(true);
    const s = needsScore([...smoke, p("tiny", ["vps", "client", "t.txt"]), p("panel", ["ingame", "panel"])], f);
    expect(s.ok).toBe(false);
    expect(s.toMove).toEqual(["tiny", "panel"]);
    expect(s.testHostIssues.length).toBe(2);
    const remoteSmoke = needsScore([p("client-join", ["vps", "client", "s.txt"])], f);
    expect(remoteSmoke.ok).toBe(false);
    expect(remoteSmoke.testHostIssues.length).toBe(1);
  });

  test("the smoke probes exist in the shipped probes", () => {
    for (const id of SMOKE_PROBES) expect(shipped.some((q) => q.id === id)).toBe(true);
  });
});
