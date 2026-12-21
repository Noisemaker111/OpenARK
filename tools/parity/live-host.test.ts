// No test target may be the live game host, which runs the live maps: parity (and its Rust side and builds), coverage
// and the in-game proof all refuse it by alias, public name or address. 2026-12-21: parity fell back to it whenever the
// off-box host was full, unreachable or unset.
import { describe, expect, test } from "bun:test";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve as resolvePath } from "node:path";
import { GAME_HOST_NAMES, isLiveHost, LIVE_HOST_ALIASES, refuseLiveHost } from "../../ark-render/tools/lib/env.ts";
import { safeTestHost } from "../ingame/proof.ts";
import { assertSafeCoverageHost } from "../port-factory/coverage.ts";
import { defaultParityHost, type HostCapacity, NO_PARITY_HOST, overflowHosts, resolveParityHost, selectParityHost } from "./remote.ts";

const LIVE = "203.0.113.7";
/** `ssh -G` as a fake: the live aliases, an alias someone added for the same box, the test box, a raw address. */
const ADDR: Record<string, string> = { ark: LIVE, vps: LIVE, "game-alias": LIVE, "ark-test": "198.51.100.4", "spare-test": "198.51.100.5" };
const resolveH = (h: string) => ADDR[h] ?? h;
const LIVE_NAMES = [...LIVE_HOST_ALIASES, ...GAME_HOST_NAMES, "game-alias", LIVE, `ubuntu@game-alias`, "ark:22", "VPS"];

const cap = (host: string, free: boolean): HostCapacity => ({
  host,
  snap: {} as HostCapacity["snap"],
  busy: free ? [] : ["paging out 5000 KB/s"],
  ramMaps: free ? 8 : 0,
  freeCpus: free ? 8 : 0,
});

describe("the live game host, by any name", () => {
  test("its aliases, public names, an alias resolving to its address, and the address itself", () => {
    for (const h of LIVE_NAMES) expect(isLiveHost(h, resolveH)).toBe(true);
    for (const h of ["ark-test", "spare-test", "ark-offbox"]) expect(isLiveHost(h, resolveH)).toBe(false);
    expect(() => refuseLiveHost("game-alias", "a Rust parity run", resolveH)).toThrow(/refusing a Rust parity run on game-alias: it is the live game host/);
    expect(refuseLiveHost("ark-test", "a parity run", resolveH)).toBe("ark-test");
  });
});

describe("parity never targets it", () => {
  test("configured off-box hosts drop it; with none left there is no host, not the game host", () => {
    expect(overflowHosts({ ARK_PARITY_OVERFLOW_HOSTS: "game-alias, ark-test, vps, " + LIVE }, resolveH)).toEqual(["ark-test"]);
    for (const raw of ["", "ark", "game-alias", `vps,${LIVE}`]) expect(() => defaultParityHost({ ARK_PARITY_OVERFLOW_HOSTS: raw }, resolveH)).toThrow(NO_PARITY_HOST);
    for (const h of LIVE_NAMES) expect(() => resolveParityHost(h, {}, resolveH)).toThrow(/live game host/);
    expect(resolveParityHost("spare-test", {}, resolveH)).toBe("spare-test");
  });

  test("selection: room wins, a busy test host queues the run, an unreachable one refuses; the live host is never probed", async () => {
    const probed: string[] = [];
    const probe = (state: Record<string, boolean | "down">) => async (h: string) => {
      probed.push(h);
      if (state[h] === "down" || state[h] === undefined) throw new Error(`ssh: connect to host ${h}: timed out`);
      return cap(h, state[h] === true);
    };
    const env = { ARK_PARITY_OVERFLOW_HOSTS: "ark-test,spare-test,game-alias" };
    expect((await selectParityHost(4, undefined, undefined, { env, resolve: resolveH, probe: probe({ "ark-test": false, "spare-test": true }) })).host).toBe("spare-test");
    const queued = await selectParityHost(4, undefined, undefined, { env, resolve: resolveH, probe: probe({ "ark-test": false, "spare-test": "down" }) });
    expect(queued.host).toBe("ark-test");
    expect(queued.reasons.length).toBeGreaterThan(0);
    await expect(selectParityHost(4, undefined, undefined, { env, resolve: resolveH, probe: probe({}) })).rejects.toThrow(/refusing to fall back to the live game host/);
    await expect(selectParityHost(4, undefined, undefined, { env: { ARK_PARITY_OVERFLOW_HOSTS: "" }, resolve: resolveH, probe: probe({}) })).rejects.toThrow(NO_PARITY_HOST);
    for (const h of LIVE_NAMES) await expect(selectParityHost(4, h, undefined, { env, resolve: resolveH, probe: probe({}) })).rejects.toThrow(/live game host/);
    expect(probed.filter((h) => isLiveHost(h, resolveH))).toEqual([]);
  });

  test("no parity or coverage code falls back to SSH_HOST (the live host's alias) as a target outside the guard", () => {
    for (const f of ["tools/parity/remote.ts", "tools/parity/run.ts", "tools/parity/rust-engine.ts", "tools/port-factory/coverage.ts"]) {
      const src = readFileSync(resolvePath(import.meta.dir, "../..", f), "utf8").split("\n");
      const bad = src.filter((l) => /(\?\?|\|\|)\s*SSH_HOST\b|host:\s*SSH_HOST\b/.test(l) && !/refuseLiveHost|host \?\? SSH_HOST, snap/.test(l));
      expect({ f, bad }).toEqual({ f, bad: [] });
    }
  });
});

describe("coverage and the in-game proof never target it", () => {
  test("coverage refuses every live name", () => {
    for (const h of LIVE_NAMES) expect(() => assertSafeCoverageHost(h, resolveH)).toThrow(/live game host/);
    expect(() => assertSafeCoverageHost("ark-test", resolveH)).not.toThrow();
  });

  test("the in-game test host is refused when it is, or resolves to, the live host (ingame, offbox or env)", () => {
    const dir = mkdtempSync(join(tmpdir(), "live-host-"));
    try {
      const file = join(dir, "hosts.json");
      for (const hosts of [{ ingame: "game-alias" }, { offbox: "vps" }, { ingame: LIVE, offbox: "ark-test" }]) {
        writeFileSync(file, JSON.stringify(hosts));
        expect(() => safeTestHost({}, file, resolveH)).toThrow(/refusing in-game test host .*: it is the live game host/);
      }
      expect(() => safeTestHost({ ARK_INGAME_HOST: "game-alias" }, file, resolveH)).toThrow(/live game host/);
      writeFileSync(file, JSON.stringify({ ingame: "ark-test", offbox: "ark-test" }));
      expect(safeTestHost({}, file, resolveH)).toBe("ark-test");
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });
});
