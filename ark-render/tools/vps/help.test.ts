// Every verb vps.ts dispatches has exactly one help row with an example, and no row is stale.
import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { VPS_HIDDEN_VERBS, VPS_VERBS, vpsHelp } from "./help.ts";

const dispatched = [...readFileSync(new URL("../vps.ts", import.meta.url), "utf8").matchAll(/^\s*case "([a-z_-]+)":/gm)]
  .map((m) => m[1]!)
  .filter((v) => !VPS_HIDDEN_VERBS.has(v));

describe("vps help", () => {
  test("covers every dispatched verb once, with an example that calls it", () => {
    const rows = VPS_VERBS.map((v) => v.verb);
    expect(new Set(rows).size).toBe(rows.length);
    expect([...rows].sort()).toEqual([...new Set(dispatched)].sort());
    for (const v of VPS_VERBS) expect(v.example.startsWith(`openark vps ${v.verb}`)).toBe(true);
  });

  test("help <verb> prints that verb's flags; full help names the no-ssh rule", () => {
    expect(vpsHelp("live")).toContain("--wait-players");
    expect(vpsHelp("live")).toContain("--engine rust|cpp");
    expect(vpsHelp("live")).toContain("--allow-prod-rust");
    expect(vpsHelp("build")).toContain("ark-server");
    expect(vpsHelp()).toContain("never raw ssh");
  });

  test("full help carries the host facts workers kept re-probing", () => {
    const h = vpsHelp();
    for (const fact of ["no sudo", "perf_event_paranoid=4", "SIGABRT", "AF_INET6", "hitreg.jsonl", "server-linux"]) expect(h).toContain(fact);
  });
});
