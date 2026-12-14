// The off-PC client's Workshop mods and the staging copy each gate client needs (Dec 13 2026).
import { describe, expect, test } from "bun:test";
import { lstatSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { stageClientModeArgs, stageHoldArgs } from "../vps/stage.ts";
import { goldbergModsDir, installServerMods, linkWorkshopMods, wineSteamcmdDir } from "./goldberg.ts";

/** Symlinks need Developer Mode or admin on Windows; the winclient slots run on Linux, where CI runs these for real. */
const canSymlink = (() => {
  const d = mkdtempSync(join(tmpdir(), "ark-symlink-probe-"));
  try {
    mkdirSync(join(d, "target"));
    symlinkSync(join(d, "target"), join(d, "link"));
    return true;
  } catch {
    return false;
  } finally {
    rmSync(d, { recursive: true, force: true });
  }
})();

describe("winclient Workshop mods come from the shared SteamCMD folder", () => {
  test.skipIf(!canSymlink)("every slot links every Workshop item and drops stale links", () => {
    const root = mkdtempSync(join(tmpdir(), "ark-winclient-mods-"));
    try {
      const workshop = join(root, "Steam", "steamapps", "workshop", "content", "346110");
      for (const id of ["1404697612", "569786012"]) mkdirSync(join(workshop, id), { recursive: true });
      writeFileSync(join(workshop, "notes.txt"), "");
      const mods = goldbergModsDir(join(root, "slot", "game"));
      expect(mods.replace(/\\/g, "/")).toEndWith("Steamworks/Steamv132/Win64/steam_settings/mods");
      // A setup-time link to an item the shared folder no longer has.
      mkdirSync(mods, { recursive: true });
      symlinkSync(join(workshop, "2863707757"), join(mods, "2863707757"));
      expect(linkWorkshopMods(mods, workshop)).toEqual(["1404697612", "569786012"]);
      expect(readdirSync(mods).sort()).toEqual(["1404697612", "569786012"]);
      // Mod added on the server after setup: the next slot copy picks it up.
      mkdirSync(join(workshop, "731604991"));
      expect(linkWorkshopMods(mods, workshop)).toEqual(["1404697612", "569786012", "731604991"]);
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  });

  test.skipIf(!canSymlink)("a slot gets every mod the server unpacked: folder linked, .mod copied, map folders skipped", () => {
    const root = mkdtempSync(join(tmpdir(), "ark-winclient-srvmods-"));
    try {
      const srv = join(root, "server", "Mods");
      for (const id of ["761535755", "569786012"]) {
        mkdirSync(join(srv, id), { recursive: true });
        writeFileSync(join(srv, `${id}.mod`), id);
      }
      mkdirSync(join(srv, "Ragnarok"));
      mkdirSync(join(srv, "123")); // unpacking, no .mod yet
      const client = join(root, "slot", "Mods");
      mkdirSync(join(client, "761535755"), { recursive: true }); // an older copy from setup
      expect(installServerMods(client, srv)).toEqual(["569786012", "761535755"]);
      expect(readdirSync(client).sort()).toEqual(["569786012", "569786012.mod", "761535755", "761535755.mod"]);
      expect(readFileSync(join(client, "761535755.mod"), "utf8")).toBe("761535755");
      expect(lstatSync(join(client, "761535755")).isSymbolicLink()).toBe(true);
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  });

  test("OPENARK_STEAMCMD_DIR is the SteamCMD root as a Wine Z: path", () => {
    expect(wineSteamcmdDir("/srv/ark/Steam/steamapps/workshop/content/346110")).toBe("Z:\\srv\\ark\\Steam");
  });
});

describe("the staging copy matches the client that checks it", () => {
  test("arkswarm (--no-client) gets a LAN copy; a real client gets one that answers A2S", () => {
    expect(stageHoldArgs("TheIsland", true)).toEqual(["--owner", "staging", "--from-save", "TheIsland", "--offpc-client", "--lan"]);
    expect(stageHoldArgs("TheIsland", false)).not.toContain("--lan");
  });

  test("with a client attached the gate's verdict is that client unless the caller chose", () => {
    expect(stageClientModeArgs(false, ["--map", "TheIsland"])).toEqual(["--client-mode", "warm"]);
    expect(stageClientModeArgs(true, ["--map", "TheIsland"])).toEqual([]);
    expect(stageClientModeArgs(false, ["--client-mode", "swarm"])).toEqual([]);
  });
});
