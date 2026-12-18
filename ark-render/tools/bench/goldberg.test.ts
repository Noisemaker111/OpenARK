// The off-PC client's Workshop mods and the staging copy each gate client needs (Dec 13 2026).
import { describe, expect, test } from "bun:test";
import { lstatSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { stageClientModeArgs, stageHoldArgs } from "../vps/stage.ts";
import {
  goldbergModsDir,
  goldbergSteamDir,
  installGoldbergIdentity,
  installServerMods,
  isGoldbergIdentityInstalled,
  linkWorkshopMods,
  parseModIds,
  rigSlotIdentity,
  waitsForLiveMount,
  wineSteamcmdDir,
  withholdMods,
  withLiveAdds,
} from "./goldberg.ts";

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

  test.skipIf(!canSymlink)("a Tiny slot withholds mods: links and copies removed, the server's tree untouched", () => {
    const root = mkdtempSync(join(tmpdir(), "ark-winclient-tiny-"));
    try {
      const srv = join(root, "server", "Mods");
      mkdirSync(join(srv, "731604991"), { recursive: true });
      writeFileSync(join(srv, "731604991", "mod.info"), "S+");
      writeFileSync(join(srv, "731604991.mod"), "x");
      const game = join(root, "slot", "game");
      const client = join(game, "ShooterGame", "Content", "Mods");
      installServerMods(client, srv);
      const steamMods = goldbergModsDir(game);
      mkdirSync(steamMods, { recursive: true });
      symlinkSync(join(srv, "731604991"), join(steamMods, "731604991"));
      mkdirSync(join(client, "569786012"), { recursive: true }); // a real folder an earlier live add unpacked
      expect(withholdMods(game, ["731604991", "569786012", "42"])).toEqual(["731604991", "569786012"]);
      expect(readdirSync(client)).toEqual([]);
      expect(readdirSync(steamMods)).toEqual([]);
      expect(readFileSync(join(srv, "731604991", "mod.info"), "utf8")).toBe("S+");
      expect(parseModIds("731604991, 569786012 x 731604991")).toEqual(["731604991", "569786012"]);
      expect(parseModIds(undefined)).toEqual([]);
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  });

  test("--live-add fires on the script's livemods wait and appends in load order", () => {
    expect(waitsForLiveMount('[   70s] [in_world] bench: waiting on step 9: WaitEvent { ok: "livemods_mounted", fail: ["livemods_failed"] }')).toBe(true);
    expect(waitsForLiveMount(String.raw`{"t":82,"kind":"bench","msg":"waiting on step 9: WaitEvent { ok: \"livemods_mounted\", fail: [\"livemods_failed\"] }"}`)).toBe(true);
    expect(waitsForLiveMount("[   89s] [in_world] bench: waiting on step 8: Open { name: \"StorageBox\", secs: 45.0 }")).toBe(false);
    expect(withLiveAdds("", ["731604991"])).toBe("731604991\n");
    expect(withLiveAdds("1404697612\n731604991\n", ["731604991", "569786012"])).toBe("1404697612\n731604991\n569786012\n");
  });
});

describe("rig slot Goldberg identity", () => {
  test("rig-1, rig-2 and rig-3 get distinct SteamIDs, account names, and listen ports", () => {
    const id1 = rigSlotIdentity("rig-1");
    const id2 = rigSlotIdentity("rig-2");
    const id3 = rigSlotIdentity("rig-3");
    expect(new Set([id1.steamId, id2.steamId, id3.steamId]).size).toBe(3);
    expect(new Set([id1.accountName, id2.accountName, id3.accountName]).size).toBe(3);
    expect(new Set([id1.listenPort, id2.listenPort, id3.listenPort]).size).toBe(3);
    expect(id3).toMatchObject({ accountName: "openark-rig-3", steamId: "76561198999000003", listenPort: 47587 });
    for (const id of [id1, id2, id3]) expect(id.steamId).toMatch(/^7656119\d{10}$/);
  });

  test("installGoldbergIdentity backs up Valve DLL, extracts interfaces, writes isolated settings, and is idempotent", () => {
    const root = mkdtempSync(join(tmpdir(), "ark-rig-goldberg-"));
    try {
      const gameDir = join(root, "rig-1", "ARK (Stream)");
      const steamDir = goldbergSteamDir(gameDir);
      mkdirSync(steamDir, { recursive: true });
      const fakeOrig = Buffer.from("\0SteamUser018\0SteamFriends015\0STEAMUGC_INTERFACE_VERSION003\0");
      writeFileSync(join(steamDir, "steam_api64.dll"), fakeOrig);
      // Pre-existing mods dir should be removed so InstallSubscriptions sees 0 Steam items.
      mkdirSync(join(steamDir, "steam_settings", "mods", "12345"), { recursive: true });

      const fakeGb = join(root, "goldberg", "steam_api64.dll");
      mkdirSync(join(root, "goldberg"), { recursive: true });
      const gbBytes = Buffer.alloc(4096, 0x47);
      writeFileSync(fakeGb, gbBytes);

      const id = rigSlotIdentity("rig-1");
      expect(isGoldbergIdentityInstalled(gameDir, id, fakeGb)).toBe(false);

      const res = installGoldbergIdentity(gameDir, fakeGb, id);
      expect(res.interfaces).toBe(3);
      expect(res.steamId).toBe(id.steamId);
      expect(isGoldbergIdentityInstalled(gameDir, id, fakeGb)).toBe(true);
      expect(readFileSync(join(steamDir, "steam_api64.dll")).equals(gbBytes)).toBe(true);
      expect(readFileSync(join(steamDir, "steam_api64.orig.dll")).equals(fakeOrig)).toBe(true);
      expect(readFileSync(join(steamDir, "steam_interfaces.txt"), "utf8").trim().split("\n")).toEqual([
        "STEAMUGC_INTERFACE_VERSION003",
        "SteamFriends015",
        "SteamUser018",
      ]);
      expect(readFileSync(join(steamDir, "local_save.txt"), "utf8").trim()).toBe("goldberg_saves");
      expect(readFileSync(join(steamDir, "steam_settings", "force_steamid.txt"), "utf8").trim()).toBe(id.steamId);
      expect(readFileSync(join(steamDir, "steam_settings", "force_account_name.txt"), "utf8").trim()).toBe(id.accountName);
      expect(readFileSync(join(steamDir, "steam_settings", "force_listen_port.txt"), "utf8").trim()).toBe(String(id.listenPort));
      expect(readdirSync(join(steamDir, "steam_settings"))).not.toContain("mods");

      // Idempotent re-run still succeeds using steam_api64.orig.dll and preserves interfaces.
      const res2 = installGoldbergIdentity(gameDir, fakeGb, id);
      expect(res2.interfaces).toBe(3);
      expect(isGoldbergIdentityInstalled(gameDir, id, fakeGb)).toBe(true);
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  });
});
