import { expect, test } from "bun:test";
import { spawn } from "node:child_process";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import type { LiveBuild } from "./live-build.ts";
import { modReloadScript, type ReloadAnswer, reloadMods, staleMods } from "./mod-reload.ts";

const live = (reloaded?: Record<string, number>): LiveBuild => ({
  panel: null, libs: null, bins: { panel: null, ark: null, running: null }, payload: 0, listed: ["9"],
  maps: [{ map: "TheIsland", startedMs: 100, arkfix: null, livemods: null, reloaded }],
  mods: { "9.mod": { blob: "a", ms: 50 }, "9/x": { blob: "b", ms: 200 }, "8/y": { blob: "c", ms: 900 } },
});

test("a map is stale until it started or reloaded after its mod's files came", () => {
  expect(staleMods(live())).toEqual({ TheIsland: ["9"] });
  expect(staleMods(live({ "9": 150 }))).toEqual({ TheIsland: ["9"] });
  expect(staleMods(live({ "9": 201 }))).toEqual({});
});

const inner = (script: string) => script.match(/^\/usr\/local\/bin\/bun -e '([\s\S]*)'$/)![1]!.replace(/'\\''/g, "'");

test("the host asks each map, returns its own answer, and takes back a request nobody took", async () => {
  const maps = mkdtempSync(join(tmpdir(), "mod-reload-"));
  try {
    for (const m of ["TheIsland", "Old"]) mkdirSync(join(maps, m));
    const req = join(maps, "TheIsland", "live-mod-reload.req");
    writeFileSync(join(maps, "TheIsland", "live-mod-reload.res"), '{"id":"before","ok":true}\n');
    const p = spawn(process.execPath, ["-e", inner(modReloadScript({ TheIsland: ["9", "7"], Old: ["9"] }, "r1", maps.replaceAll("\\", "/"), 2_000))]);
    let out = "";
    p.stdout.on("data", (d) => (out += d));
    const done = new Promise((r) => p.on("close", r));
    while (!existsSync(req)) await Bun.sleep(5);
    expect(readFileSync(req, "utf8")).toBe("r1 9,7\n");
    rmSync(req);
    writeFileSync(join(maps, "TheIsland", "live-mod-reload.res"), '{"id":"r1","ok":true,"changed":2,"objects":3,"ms":1.5}\n');
    await done;
    const [island, old] = JSON.parse(out) as ReloadAnswer[];
    expect(island).toEqual({ id: "r1", map: "TheIsland", ok: true, changed: 2, objects: 3, ms: 1.5 } as ReloadAnswer);
    expect(old!.error).toContain("never took the request");
    expect(existsSync(join(maps, "Old", "live-mod-reload.req"))).toBe(false);
  } finally {
    rmSync(maps, { recursive: true, force: true });
  }
});

test("a refusal fails with the map's reason; nothing stale asks nobody", async () => {
  const run = (async () => ({ status: 0, stdout: '[{"map":"TheIsland","ok":false,"error":"PrimalItem_X has new variables"}]\n', stderr: "" })) as never;
  await expect(reloadMods({ TheIsland: ["9"] }, () => {}, run)).rejects.toThrow("TheIsland: PrimalItem_X has new variables");
  expect(await reloadMods({}, () => {}, (() => { throw new Error("asked"); }) as never)).toEqual([]);
});
