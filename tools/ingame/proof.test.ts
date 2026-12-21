import { describe, expect, test } from "bun:test";
import { mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { LANES, lanePaths, under } from "../ship-inputs.ts";
import { panelScript } from "./panel-step.ts";
import { loadProbes, need, type Probe, probeDef, type ProofRecord, probesFor, type ReleaseCommit, testHost, verdict } from "./proof.ts";

const root = resolve(import.meta.dir, "../..");
const paths = lanePaths(root);
const shipped = loadProbes(readFileSync(join(root, "tools/ingame/probes.json"), "utf8"));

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
    const v = verdict(n, probes, null, "k", ["ark"], all);
    expect(v.ok).toBe(false);
    expect(v.refusals.join("\n")).toContain("no in-game proof for this tree");
    expect(v.refusals.join("\n")).toContain("probe phone: not run");
  });

  test("every needed probe passed with an assertion and a capture: ok", () => {
    expect(verdict(n, probes, record(pass("client-join"), pass("phone")), "k", ["ark"], all).ok).toBe(true);
  });

  test("a failed probe, a false assertion, a missing capture or no capture at all: refused", () => {
    expect(verdict(n, probes, record(pass("client-join"), pass("phone", { ok: false, why: "exit 1" })), "k", [], all).refusals).toEqual(["probe phone: FAILED: exit 1 (phone)"]);
    expect(verdict(n, probes, record(pass("client-join"), pass("phone", { assertions: [{ what: "open", ok: false }] })), "k", [], all).ok).toBe(false);
    expect(verdict(n, probes, record(pass("client-join"), pass("phone", { assertions: [] })), "k", [], all).ok).toBe(false);
    expect(verdict(n, probes, record(pass("client-join"), pass("phone", { captures: [] })), "k", [], all).ok).toBe(false);
    expect(verdict(n, probes, record(pass("client-join"), pass("phone")), "k", [], (rel) => !rel.startsWith("phone/")).ok).toBe(false);
  });

  test("a probe that ran on the live game host proves nothing", () => {
    const v = verdict(n, probes, record(pass("client-join"), pass("phone", { host: "ark" })), "k", ["ark", "203.0.113.7"], all);
    expect(v.refusals).toEqual(["probe phone: REFUSED: ran on the live game host ark (phone)"]);
  });

  test("a probe with no runner yet cannot pass, and a file no probe covers is refused", () => {
    const exe = need([commit("c", ["installer/src/api/launch.rs"])], paths, probes);
    expect(verdict(exe, probes, record(pass("installer-join")), "k", [], all).refusals[0]).toContain("NO RUNNER");
    const odd = need([commit("d", ["site/index.html"])], paths, probes);
    expect(verdict(odd, probes, record(), "k", [], all).refusals[0]).toStartWith("no probe covers site/index.html (client)");
  });

  test("a probe or its client script changed since it ran: stale, refused; an unchanged one still proves", () => {
    const script = (body: string) => (f: string) => (f === "tools/ingame/scripts/phone.txt" ? body : "");
    const phone = { ...probes[1]!, run: ["vps", "client", "tools/ingame/scripts/phone.txt"] };
    const ps = [probes[0]!, phone];
    const ran = probeDef(phone, script("spawn\nphone\n"));
    const defs = (body: string) => new Map(ps.map((p) => [p.id, probeDef(p, script(body))]));
    const rec = record(pass("client-join", { def: probeDef(probes[0]!, script("")) }), pass("phone", { def: ran }));
    expect(verdict(n, ps, rec, "k", [], all, defs("spawn\nphone\n")).ok).toBe(true);
    expect(verdict(n, ps, rec, "k", [], all, defs("spawn\nphone\nui-dump phone\n")).refusals).toEqual(["probe phone: STALE: the probe or its script changed since it ran (phone)"]);
    expect(probeDef({ ...phone, what: "reworded", covers: ["x"] }, script("spawn\nphone\n"))).toBe(ran);
  });

  test("nothing player-facing: nothing to prove", () => {
    expect(verdict(need([commit("e", ["tools/check.ts"])], paths, probes), probes, null, "k", [], all).ok).toBe(true);
  });
});

describe("the shipped probes", () => {
  test("every lane path is covered by a probe, so no player-facing file can be unproven by omission", () => {
    const holes = LANES.flatMap((l) => paths[l].filter((p) => !probesFor(`${p}/x`, shipped, l).length && !probesFor(p, shipped, l).length).map((p) => `${l}: ${p}`));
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

  test("the test host comes from hosts.json (ingame, else offbox), so the harness moves boxes by config", () => {
    const f = join(mkdtempSync(join(tmpdir(), "ingame-hosts-")), "hosts.json");
    writeFileSync(f, JSON.stringify({ offbox: "box-a" }));
    expect(testHost({}, f)).toBe("box-a");
    writeFileSync(f, JSON.stringify({ offbox: "box-a", ingame: "box-b" }));
    expect(testHost({}, f)).toBe("box-b");
    expect(testHost({ ARK_INGAME_HOST: "box-c" }, f)).toBe("box-c");
  });
});
