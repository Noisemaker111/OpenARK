// The gate never runs on Jon's PC outside compute (gate/compute.ts). Dec 21: six workers' `ready`/`land` gates ran
// tools/check.ts straight on the PC at once, 30+ min each at 99% CPU, and every worker invented its own coping.
import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import path from "node:path";
import { mustRouteThroughCompute, PC_LINTS, staticSuites } from "../check.ts";
import { COMPUTE_UNPLACED, gateParts, wholeOnPc } from "./compute.ts";
import { cargoWorkspaces, cargoTestArgs, pcWorkspaces } from "./plan.ts";

const root = path.resolve(import.meta.dir, "..", "..");

describe("the gate runs through compute", () => {
  test("a direct run on the PC (no compute job) is routed; inside a compute job, on Linux or for --list it runs", () => {
    expect(mustRouteThroughCompute("win32", {}, true, ["bun", "check.ts"])).toBe(true);
    expect(mustRouteThroughCompute("win32", { COMPUTE_JOB_ID: "cj-1" }, true, ["bun", "check.ts"])).toBe(false);
    expect(mustRouteThroughCompute("linux", {}, true, ["bun", "check.ts"])).toBe(false);
    expect(mustRouteThroughCompute("win32", {}, true, ["bun", "check.ts", "--list"])).toBe(false);
    expect(mustRouteThroughCompute("win32", {}, false, ["bun", "check.ts"])).toBe(false); // no compute on this machine
  });

  test("both parts go to compute: the Linux part needs Linux, the PC part runs --here (PC slot); no box means the whole gate --here", () => {
    const [linux, pc] = gateParts(["compute"]);
    expect(linux!.argv).toEqual(["compute", "--need", "os=linux", "--", "bun", "tools/check.ts"]);
    expect(pc!.argv).toEqual(["compute", "--here", "--", "bun", "tools/check.ts", "--part", "pc"]);
    expect(wholeOnPc(["compute"]).argv).toEqual(["compute", "--here", "--", "bun", "tools/check.ts"]);
    expect(COMPUTE_UNPLACED).toBe(69);
  });

  test("the PC part keeps everything a Linux box cannot run", () => {
    const linux = new Map(cargoWorkspaces(root, "linux").map((w) => [w.dir, w]));
    const pc = new Map(pcWorkspaces(root).map((w) => [w.dir, w]));
    for (const [dir, lin] of linux) {
      const p = pc.get(dir)!;
      if (lin.skip) expect(p.skip ?? "", `${dir} runs on Windows only, so the PC part runs it whole`).toBe("");
      for (const e of lin.excluded) {
        if (p.skip || p.only === undefined) continue; // whole workspace on the PC
        expect(p.only, `${dir}: ${e.name} is Windows-only, so the PC part tests it`).toContain(e.name);
      }
      if (p.only) expect(cargoTestArgs(p)).not.toContain("--workspace");
    }
    // The game payload is Windows-only: it must never move to Linux.
    expect(pc.get("ark-render")?.only).toContain("ark-render");
    // Every lint the PC part keeps exists under that name (a rename would silently drop it from the PC part).
    const names = new Set(staticSuites(root).map((s) => s.name));
    for (const n of ["lint prologues", "lint symbols", "lint wire-pdb"]) expect(names.has(n) && PC_LINTS.includes(n)).toBe(true);
  });
});
