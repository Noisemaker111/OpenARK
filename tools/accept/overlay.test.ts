import { afterAll, describe, expect, test } from "bun:test";
import { existsSync, lstatSync, mkdirSync, mkdtempSync, readFileSync, renameSync, rmSync, statSync, truncateSync, utimesSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { assertThinSlot, pruneRigHome, pruneSlot, realUsage, syncOverlay } from "./overlay.ts";
import { prepareSlot } from "./rig.ts";

const roots: string[] = [];
afterAll(() => roots.forEach((r) => rmSync(r, { recursive: true, force: true })));
const temp = () => (roots.push(mkdtempSync(join(tmpdir(), "openark-overlay-"))), roots.at(-1)!);
const put = (root: string, rel: string, body = rel, size?: number) => {
  const p = join(root, rel);
  mkdirSync(dirname(p), { recursive: true });
  writeFileSync(p, body);
  if (size !== undefined) truncateSync(p, size); // sparse: logical GiBs without the disk
  return p;
};
const old = (p: string) => utimesSync(p, new Date(Date.now() - 3 * 86400_000), new Date(Date.now() - 3 * 86400_000));
const sameFile = (a: string, b: string) => statSync(a).ino === statSync(b).ino;
const WIN64 = "ShooterGame/Binaries/Win64";
const MAP = "ShooterGame/Content/Maps/TheIsland.umap";

function tiny() {
  const root = temp();
  const src = join(root, "tiny");
  put(src, MAP, "map", 3 * 1024 ** 3);
  put(src, "ShooterGame/Content/Mods/111/Dino.uasset");
  put(src, "ShooterGame/Content/Mods/111.mod");
  put(src, `${WIN64}/ShooterGame.exe`);
  put(src, "Engine/Binaries/ThirdParty/Steamworks/Steamv132/Win64/steam_api64.dll", "SteamUser018\0SteamClient017\0");
  put(src, `${WIN64}/ark-stream-cache/ark-stream-l2.bin`, "players cache");
  put(src, `${WIN64}/crash.dmp`);
  put(src, `${WIN64}/ark-payload/state.json`, JSON.stringify({ active_version: 7 }));
  put(src, `${WIN64}/ark-payload/payload-v7.dll`);
  put(src, `${WIN64}/ark-payload/payload-v6.dll`);
  return { root, src, home: join(root, "rig") };
}

describe("thin rig overlay", () => {
  test("prepareSlot links content, never copies the player's cache, and stays thin", () => {
    const { src, home } = tiny();
    put(home, "goldberg/steam_api64.dll", "gb", 600_000);
    const sp = prepareSlot("rig-1", false, { srcTiny: src, home });
    expect(sameFile(join(sp.dir, MAP), join(src, MAP))).toBe(true);
    expect(sameFile(join(sp.win64, "ShooterGame.exe"), join(src, `${WIN64}/ShooterGame.exe`))).toBe(false);
    expect(existsSync(join(home, "stream-cache", "ark-stream-l2.bin"))).toBe(false);
    expect(existsSync(join(sp.win64, "crash.dmp"))).toBe(false);
    expect(existsSync(join(sp.win64, "ark-payload", "payload-v7.dll"))).toBe(true);
    expect(existsSync(join(sp.win64, "ark-payload", "payload-v6.dll"))).toBe(false);
    expect(realUsage(sp.home).bytes).toBeLessThan(2 * 1024 ** 2);
    // What the rig staged survives the next prepare.
    put(sp.win64, "d3d11.dll", "staged");
    prepareSlot("rig-1", false, { srcTiny: src, home });
    expect(readFileSync(join(sp.win64, "d3d11.dll"), "utf8")).toBe("staged");
  });

  test("a full copy fails the guard, and a sync turns it back into links", () => {
    const { src, home } = tiny();
    const dst = join(home, "rig-1", "ARK (Stream)");
    const copy = put(dst, MAP, "map", 3 * 1024 ** 3);
    utimesSync(copy, statSync(join(src, MAP)).atime, statSync(join(src, MAP)).mtime);
    expect(() => assertThinSlot(join(home, "rig-1"))).toThrow(/not thin: 3\.00 GiB.*\n.*TheIsland\.umap/);
    expect(syncOverlay(src, dst).reclaimed).toBe(3 * 1024 ** 3);
    expect(assertThinSlot(join(home, "rig-1"))).toBeLessThan(1024 ** 2);
    // What the rig's ARK unpacked for itself during play is not a copy of the player's content.
    put(dst, "ShooterGame/Content/PrimalEarth/Unpacked.uasset", "x", 3 * 1024 ** 3);
    expect(assertThinSlot(join(home, "rig-1"), undefined, { dir: dst, src })).toBeLessThan(1024 ** 2);
  });

  test("replacing a linked file by rename leaves the player's bytes alone", () => {
    const { src, home } = tiny();
    const rel = "ShooterGame/Content/Mods/111/Dino.uasset";
    old(join(src, rel));
    syncOverlay(src, home);
    renameSync(put(home, `${rel}.new`, "rig build"), join(home, rel));
    syncOverlay(src, home);
    expect(readFileSync(join(src, rel), "utf8")).toBe(rel);
    expect(readFileSync(join(home, rel), "utf8")).toBe("rig build"); // newer than the source: the rig's own
  });

  test("another volume: content dirs are junctions, and switching modes or pruning never deletes through them", () => {
    const { src, home } = tiny();
    const dst = join(home, "rig-1", "ARK (Stream)");
    syncOverlay(src, dst, { hardlinks: false });
    expect(lstatSync(join(dst, "ShooterGame/Content/Maps")).isSymbolicLink()).toBe(true);
    expect(lstatSync(join(dst, "ShooterGame/Content/Mods/111")).isSymbolicLink()).toBe(true);
    expect(assertThinSlot(join(home, "rig-1"))).toBeLessThan(1024 ** 2);
    syncOverlay(src, dst, { hardlinks: true });
    expect(existsSync(join(src, MAP))).toBe(true);
    syncOverlay(src, dst, { hardlinks: false });
    mkdirSync(join(home, "ARK (Stream)"), { recursive: true });
    renameSync(join(home, "rig-1", "ARK (Stream)"), join(home, "ARK (Stream)", "legacy"));
    pruneRigHome(home);
    expect(existsSync(join(home, "ARK (Stream)"))).toBe(false);
    expect(existsSync(join(src, MAP))).toBe(true);
  });

  test("prunes day-old dumps, logs and saves, and an oversized stream cache", () => {
    const home = temp();
    const dir = join(home, "rig-1", "ARK (Stream)");
    const stale = ["Logs/a.dmp", "Logs/ShooterGame-backup.log", "SavedArksLocal/TheIsland.ark"].map((r) => put(dir, `ShooterGame/Saved/${r}`));
    stale.forEach(old);
    const fresh = put(dir, "ShooterGame/Saved/Logs/now.dmp");
    pruneSlot(dir, join(home, "rig-1", "appdata"));
    expect(stale.some(existsSync)).toBe(false);
    expect(existsSync(fresh)).toBe(true);
    put(home, "stream-cache/ark-stream-l2.bin", "x", 100);
    pruneRigHome(home, Date.now(), 1000);
    expect(existsSync(join(home, "stream-cache"))).toBe(true);
    pruneRigHome(home, Date.now(), 10);
    expect(existsSync(join(home, "stream-cache"))).toBe(false);
  });
});
