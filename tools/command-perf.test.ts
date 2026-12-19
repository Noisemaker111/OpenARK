import { expect, test } from "bun:test";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { compareReports, recordBuilds, samples, slowestCommands, summarize } from "./command-perf.ts";

test("compare recorded outcomes including existing failures, inputs and ordering, without exposing data", () => {
  const root = mkdtempSync(join(tmpdir(), "openark-compare-"));
  try {
    const write = (id: string, extra: object) => {
      const dir = join(root, "target", "offline-effects", id);
      mkdirSync(dir, {recursive:true});
      writeFileSync(join(dir,"report.json"), JSON.stringify({
        scope:"inventory", capture:"private", adapter:id, timesMs:{replay:40},
        status:"different", missing:[1,2], ...extra,
      }));
    };
    write("run-a", {});
    write("run-b", {timesMs:{replay:21}, totalMs:52, bootMs:{load:10}});
    const pair = compareReports(root,"run-a","run-b");
    expect(pair).toMatchObject({status:"different", changed:[], replayMs:[40,21], totalMs:[null,52]});
    expect(JSON.stringify(pair)).not.toContain("private");
    write("run-c", {capture:"other", missing:[2,1], extra:[3]});
    expect(compareReports(root,"run-a","run-c").changed).toEqual(["capture","missing","extra"]);
    expect(() => compareReports(root,"run-a","run-a")).toThrow();
    write("run-d", {timesMs:{}});
    expect(() => compareReports(root,"run-a","run-d")).toThrow();
  } finally { rmSync(root, {recursive:true, force:true}); }
});

test("medians use durations and the change uses chronological order", () => {
  const rows = [7, 2, 8, 3].map((ms, at) => ({stage: "check", ms, at}));
  expect(summarize(rows.reverse())).toEqual([{stage: "check", n: 4, median: 5, last: 3, delta: -5}]);
});

test("keep replay inputs and compiler output private, separate map sources and nested stages", () => {
  const root = mkdtempSync(join(tmpdir(), "openark-perf-"));
  try {
    const build = {name: "build installer", ok: true, output: "private", ms: 35};
    recordBuilds(root, "windows", [build, {...build, ok: false}, {...build, name: "ts private"}]);
    const target = join(root, "target");
    expect(readFileSync(join(target, "build-times.jsonl"), "utf8")).not.toContain("private");
    for (const [i, geometry] of [undefined, {cache:"private"}, {source:"private"}].entries()) {
      const dir = join(target, "offline-effects", "run-" + i);
      mkdirSync(dir, {recursive:true});
      writeFileSync(join(dir, "report.json"), JSON.stringify({
        expectedReplies: [], geometry, status:"different", timesMs:{replay: 12 + i},
      }));
    }
    writeFileSync(join(target, "land-runs.jsonl"),
      '{"stage":"land","event":"result","ok":true,"ms":100,"at":"2026-12-18T12:00:00Z"}\n{"stage":');
    const inventory = join(target,"offline-effects","run-inventory");
    mkdirSync(inventory);
    writeFileSync(join(inventory,"report.json"),JSON.stringify({
      save:"private", totalMs:140, timesMs:{replay:100}, bootMs:{hydrate_gameplay:80},
    }));
    const rows = summarize(samples(root));
    expect(slowestCommands(rows).map(r => r.stage)).toEqual(["inventory","land"]);
    expect(rows.map(r => r.stage)).toEqual(["inventory", "land", "inventory / replay",
      "inventory / boot / hydrate_gameplay", "windows / build installer",
      "movement content / replay", "movement cached / replay", "movement flat / replay"]);
    expect(rows.every(r => r.n === 1 && r.delta === null)).toBe(true);
  } finally { rmSync(root, {recursive:true, force:true}); }
});
