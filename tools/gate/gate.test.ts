// The test gate's discovery (every test file, every Cargo workspace, OS skips) and result parsing.
import { describe, expect, test } from "bun:test";
import { existsSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { expectedLandExit, packageRoot, repoCheckFindings, SERIAL_LANE, splitSerial, suiteLine, testBinaries } from "../check.ts";
import { cargoTestArgs, cargoWorkspaces, runnableDocExamples, tsTestFiles } from "./plan.ts";
import { bunSuiteCounts, parseBunJunit, parseLibtest, Pool, runSuite, sandboxEnv, slowest } from "./run.ts";

const repo = fileURLToPath(new URL("../../", import.meta.url));

describe("serial lane for wall-clock tests", () => {
  const cmd = ["exe", "--test-threads", "4", "-Z", "unstable-options", "--report-time"];
  test("a fully timed binary leaves the pool and runs with one thread", () => {
    const suite = { name: "rust games/evolved/ark-server test full_parity_20_clients", cmd: [...cmd], cwd: repo, timeoutMs: 1000 };
    const lane = splitSerial(suite)!;
    expect(lane.whole).toBe(true);
    expect(lane.serial.cmd).toEqual(["exe", "--test-threads", "1", "-Z", "unstable-options", "--report-time"]);
  });
  test("named timed tests run once each: the pooled run skips them, the lane runs only them", () => {
    const suite = { name: "rust games/evolved/ark-server lib ark_server", cmd: [...cmd], cwd: repo, timeoutMs: 1000 };
    const lane = splitSerial(suite)!;
    const named = SERIAL_LANE.find((e) => e.suite === suite.name)!.tests!;
    expect(lane.whole).toBe(false);
    expect(suite.cmd.slice(cmd.length)).toEqual(["--exact", ...named.flatMap((t) => ["--skip", t])]);
    expect(lane.serial.cmd).toEqual(["exe", "--test-threads", "1", "-Z", "unstable-options", "--report-time", "--exact", ...named]);
    const ok = named.map((t) => `test ${t} ... ok <0.5s>`).join("\n") + `\ntest result: ok. ${named.length} passed; 0 failed; 0 ignored`;
    expect(lane.serial.parse!(ok).fail).toBe(0);
    // A renamed test (filtered to nothing) or an ignored one fails the gate; no retry exists to hide it.
    expect(lane.serial.parse!(`test ${named[0]} ... ok <0.5s>\ntest result: ok. 1 passed; 0 failed; 0 ignored`).fail).toBe(1);
    expect(lane.serial.parse!(`test result: ok. 0 passed; 0 failed; ${named.length} ignored`).fail).toBe(1);
  });
  test("other suites stay in the pool", () => {
    expect(splitSerial({ name: "rust helpers/game-toolkit lib game_toolkit", cmd: [...cmd], cwd: repo, timeoutMs: 1000 })).toBeUndefined();
  });
  test("every lane entry names a real test target and real test functions", () => {
    for (const e of SERIAL_LANE) {
      const [, dir, kind, name] = /^rust (\S+) (\S+) (\S+)$/.exec(e.suite)!;
      const src = kind === "test" ? path.join(repo, dir!, "tests", `${name}.rs`) : kind === "lib" ? path.join(repo, dir!, "src") : path.join(repo, dir!, "src");
      expect(existsSync(src)).toBe(true);
      for (const t of e.tests ?? []) {
        const fn = t.split("::").at(-1)!;
        const hit = Bun.spawnSync(["git", "grep", "-q", `fn ${fn}(`, "--", dir!], { cwd: repo });
        expect(`${fn}: ${hit.exitCode}`).toBe(`${fn}: 0`);
      }
    }
  });
});

test("suite lines identify failures immediately and in the short ready tail", () => {
  const result = { name:"rust server", ms:250, ok:false, timedOut:false,
    output:"test error::works ... ok\ntest load::save ... FAILED <0.1s>\nmore diagnostics" };
  expect(suiteLine(result)).toEndWith("test load::save ... FAILED <0.1s>");
  expect(suiteLine({...result, output:"(fail) input > stale"})).toEndWith("(fail) input > stale");
  expect(suiteLine({...result, output:"a.ts(1,1): error TS1000: missing"})).toEndWith("error TS1000: missing");
  expect(suiteLine({...result, ok:true})).not.toContain("load::save");
});

function withDir(fn: (dir: string) => void | Promise<void>) {
  const dir = mkdtempSync(path.join(os.tmpdir(), "openark-gate-test-"));
  return Promise.resolve(fn(dir)).finally(() => rmSync(dir, { recursive: true, force: true }));
}
const write = (root: string, rel: string, text: string) => {
  mkdirSync(path.dirname(path.join(root, rel)), { recursive: true });
  writeFileSync(path.join(root, rel), text);
};

describe("discovery", () => {
  test("every *.test.ts in the repo, wherever it lives, never node_modules/target", () =>
    withDir((root) => {
      for (const f of ["tools/a.test.ts", "tools/kit/b.test.ts", "ark-render/tools/vps/c.test.ts", "site/d.test.ts"]) write(root, f, "");
      for (const f of ["node_modules/x/e.test.ts", "target/f.test.ts", ".git/g.test.ts", "tools/h.ts"]) write(root, f, "");
      expect(tsTestFiles(root)).toEqual(["ark-render/tools/vps/c.test.ts", "site/d.test.ts", "tools/a.test.ts", "tools/kit/b.test.ts"]);
    }));

  test("the real repo: root and ark-render tools tests are all found (CI once ran 4 of 25 ark-render ones)", () => {
    const files = tsTestFiles(repo);
    expect(files).toContain("tools/gate/gate.test.ts");
    expect(files).toContain("ark-render/tools/vps.test.ts");
    expect(files).toContain("ark-render/tools/bench/hidden-launch.test.ts");
    expect(files.filter((f) => f.startsWith("ark-render/")).length).toBeGreaterThan(20);
  });

  test("a TS test runs from its package root", () =>
    withDir((root) => {
      write(root, "package.json", "{}");
      write(root, "ark-render/package.json", "{}");
      expect(packageRoot(root, "ark-render/tools/vps/c.test.ts")).toBe("ark-render");
      expect(packageRoot(root, "tools/a.test.ts")).toBe(".");
    }));

  test("Cargo workspaces, OS-only packages and test features come from each Cargo.toml", () =>
    withDir((root) => {
      write(root, "Cargo.toml", '[workspace]\nmembers = ["a", "lin"]\n[workspace.metadata.openark]\ntest-features = ["a/serde"]\n');
      write(root, "a/Cargo.toml", '[package]\nname = "a"\n');
      write(root, "lin/Cargo.toml", '[package]\nname = "lin"\n[package.metadata.openark]\ntest-os = ["linux"]\n');
      write(root, "win/Cargo.toml", '[workspace]\n\n[workspace.metadata.openark]\ntest-os = ["windows"]\n\n[package]\nname = "win"\n');
      write(root, "a/src/lib.rs", "/// ```ignore\n/// x\n/// ```\n");
      write(root, "win/src/lib.rs", "//! ```text\n//! not rust\n//! ```\n/// ```\n/// assert!(true);\n/// ```\n");
      const onWin = cargoWorkspaces(root, "windows");
      expect(onWin.map((w) => [w.dir, w.skip ?? null, w.excluded.map((e) => e.name)])).toEqual([
        [".", null, ["lin"]],
        ["win", null, []],
      ]);
      expect(cargoTestArgs(onWin[0]!)).toEqual(["test", "--manifest-path", "Cargo.toml", "--workspace", "--profile", "fast", "--features", "a/serde", "--exclude", "lin"]);
      const onLinux = cargoWorkspaces(root, "linux");
      expect(onLinux[0]!.excluded).toEqual([]);
      expect(onLinux[1]!.skip).toBe("runs on windows only");
      // Only real Rust doc examples cost a `--doc` run; ignore/text fences don't.
      expect(runnableDocExamples(root, onWin[0]!)).toEqual([]);
      expect(runnableDocExamples(root, onWin[1]!)).toEqual(["win/src/lib.rs"]);
    }));

  test("the real repo: every workspace is found; Linux-only server crates and the Windows payload/installer are marked", () => {
    const win = cargoWorkspaces(repo, "windows");
    const core = [".", "ark-render", "ark-render/crates/ark-net-fast", "ark-render/crates/ark-texwire", "installer"];
    const dirs = win.map((w) => w.dir);
    for (const c of core) expect(dirs).toContain(c);
    expect(dirs.filter((d) => !core.includes(d)).every((d) => d.startsWith("games/evolved/"))).toBe(true);
    expect(win.find((w) => w.dir === "ark-render")!.excluded.map((e) => e.name).sort()).toEqual(["arkfix", "arkhook", "modharness", "offpc"]);
    const linux = cargoWorkspaces(repo, "linux");
    expect(linux.find((w) => w.dir === "installer")!.skip).toBe("runs on windows only");
    expect(linux.find((w) => w.dir === "ark-render")!.excluded.map((e) => e.name).sort()).toEqual(["ark-loader", "ark-render"]);
  });

  test("test binaries come from cargo's JSON artifacts (test profile + executable only)", () => {
    const art = (o: object) => JSON.stringify({ reason: "compiler-artifact", ...o });
    const lines = [
      art({ manifest_path: path.join(repo, "helpers", "steam-content", "Cargo.toml"), executable: "C:/t/steam_content-1.exe", profile: { test: true }, target: { name: "steam_content", kind: ["lib"] } }),
      art({ manifest_path: path.join(repo, "helpers", "steam-content", "Cargo.toml"), executable: null, profile: { test: false }, target: { name: "steam_content", kind: ["lib"] } }),
      art({ manifest_path: path.join(repo, "x", "Cargo.toml"), executable: "C:/t/x.exe", profile: { test: false }, target: { name: "x", kind: ["bin"] } }),
      '{"reason":"build-finished","success":true}',
      "not json",
    ].join("\n");
    expect(testBinaries(repo, lines)).toEqual([{ name: "helpers/steam-content lib steam_content", exe: "C:/t/steam_content-1.exe", crateDir: path.join(repo, "helpers", "steam-content") }]);
  });
});

describe("results", () => {
  test("libtest: totals across result lines and per-test --report-time times", () => {
    const out = [
      "test a::fast ... ok <0.001s>",
      "test b::slow ... ok <2.500s>",
      "test c::bad ... FAILED <0.010s>",
      "test result: FAILED. 2 passed; 1 failed; 3 ignored; 0 measured; 0 filtered out; finished in 2.51s",
      "test result: ok. 4 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s",
    ].join("\n");
    const c = parseLibtest(out);
    expect([c.pass, c.fail, c.skip]).toEqual([6, 1, 3]);
    expect(c.times.find((t) => t.test === "b::slow")!.ms).toBe(2500);
  });

  test("bun JUnit: pass/fail/skip per testcase with describe > name", () => {
    const xml = `<testsuites><testsuite name="f">
      <testcase name="ok &amp; fine" classname="grp" time="0.25" />
      <testcase name="bad" classname="grp" time="1.5"><failure type="AssertionError" /></testcase>
      <testcase name="later" classname="" time="0"><skipped /></testcase>
    </testsuite></testsuites>`;
    const c = parseBunJunit(xml);
    expect([c.pass, c.fail, c.skip]).toEqual([1, 1, 1]);
    expect(c.times[0]).toEqual({ test: "grp > ok & fine", ms: 250 });
  });

  test("a bun file that never wrote a report, or errored between tests, fails", () =>
    withDir((dir) => {
      expect(bunSuiteCounts(path.join(dir, "missing.xml"), "").fail).toBe(1);
      write(dir, "r.xml", '<testcase name="a" time="0" />');
      expect(bunSuiteCounts(path.join(dir, "r.xml"), " 1 pass\n").fail).toBe(0);
      expect(bunSuiteCounts(path.join(dir, "r.xml"), "# Unhandled error between tests\n 1 error\n").fail).toBe(1);
    }));

  test("only the expected pre-push main finding is allowed during land", () => {
    const ahead = "unpushed trunk: local main is 2 commits ahead of origin/main; push it";
    const out = JSON.stringify({ errors: [ahead] });
    expect(expectedLandExit(1, out, "land-run")).toBe(true);
    expect(expectedLandExit(1, out, undefined)).toBe(false);
    expect(expectedLandExit(2, out, "land-run")).toBe(false);
    expect(expectedLandExit(1, "bad output", "land-run")).toBe(false);
    expect(expectedLandExit(1, JSON.stringify({ errors: [ahead, "model pick: bad"] }), "land-run")).toBe(false);
  });

  test("repo-check: code findings fail, checkout-hygiene findings only print", () => {
    const j = JSON.stringify({ errors: ["stale worktree: /tmp/wt", "doc drift: a.md:1 -> x"], warnings: ["unmerged branch: b", "no LF line endings: x"] });
    expect(repoCheckFindings(j)).toEqual({ code: ["doc drift: a.md:1 -> x", "no LF line endings: x"], hygiene: ["stale worktree: /tmp/wt"] });
    expect(repoCheckFindings("garbage")).toBeNull();
  });

  test("slowest picks the n slowest tests across suites", () => {
    const r = (name: string, ms: number[]) => ({ name, ok: true, ms: 0, output: "", timedOut: false, counts: { pass: ms.length, fail: 0, skip: 0, times: ms.map((m, i) => ({ test: `${name}#${i}`, ms: m })) } });
    expect(slowest([r("a", [5, 50]), r("b", [20])], 2).map((t) => t.test)).toEqual(["a#1", "b#0"]);
  });
});

describe("running", () => {
  test("a suite past its deadline is killed and fails as timed out (no hung gate)", async () => {
    const r = await runSuite({ name: "hang", cmd: [process.execPath, "-e", "setInterval(() => {}, 1000)"], cwd: repo, timeoutMs: 300 });
    expect(r.ok).toBe(false);
    expect(r.timedOut).toBe(true);
  });

  test("exit code and parsed failures both decide ok", async () => {
    const fail = await runSuite({ name: "f", cmd: [process.execPath, "-e", "process.exit(3)"], cwd: repo, timeoutMs: 30_000 });
    expect(fail.ok).toBe(false);
    const parsed = await runSuite({ name: "p", cmd: [process.execPath, "-e", "console.log('x')"], cwd: repo, timeoutMs: 30_000, parse: () => ({ pass: 0, fail: 1, skip: 0, times: [] }) });
    expect(parsed.ok).toBe(false);
  });

  test("the pool runs suites pushed while it runs and resolves once all finished", async () => {
    const seen: string[] = [];
    const pool = new Pool(2, (r) => seen.push(r.name));
    const quick = (name: string) => ({ name, cmd: [process.execPath, "-e", "0"], cwd: repo, timeoutMs: 30_000 });
    pool.push(quick("a"), quick("b"), quick("c"));
    pool.push(quick("d"));
    await pool.drained();
    expect(seen.sort()).toEqual(["a", "b", "c", "d"]);
  });

  test("tests see a private LOCALAPPDATA/APPDATA/TEMP, never the player's", () =>
    withDir((base) => {
      const { env, dir } = sandboxEnv("run1", base);
      expect(env.LOCALAPPDATA!.startsWith(dir)).toBe(true);
      expect(env.APPDATA!.startsWith(dir)).toBe(true);
      expect(env.TEMP).toBe(env.TMP!);
      expect(env.TEMP!.startsWith(dir)).toBe(true);
      expect(Object.keys(env)).not.toContain("HOME");
      expect(Object.keys(env)).not.toContain("USERPROFILE");
    }));
});
