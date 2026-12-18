// Steam emulator (Goldberg) helpers shared by the off-PC Wine client (`winclient.ts`, synced by
// `vps.ts`) and the Windows accept rig (`tools/accept/rig.ts`). Node built-ins only so this file
// runs standalone on the VPS too.
import { copyFileSync, existsSync, lstatSync, mkdirSync, readdirSync, readFileSync, rmSync, statSync, symlinkSync, unlinkSync, writeFileSync } from "node:fs";
import { join } from "node:path";

const isDir = (p: string) => {
  try {
    return statSync(p).isDirectory();
  } catch {
    return false;
  }
};
const list = (p: string) => {
  try {
    return readdirSync(p);
  } catch {
    return [];
  }
};
const ascii = (a: string, b: string) => (a < b ? -1 : a > b ? 1 : 0);

export function symlinkForce(target: string, linkPath: string): void {
  try {
    const st = lstatSync(linkPath);
    if (st.isSymbolicLink() || st.isFile()) unlinkSync(linkPath);
    else rmSync(linkPath, { recursive: true, force: true });
  } catch {}
  symlinkSync(target, linkPath);
}

/** Extracts Steamworks interface version strings (Steamworks 1.32) from the original DLL bytes. */
export function extractSteamInterfaces(dllBytes: Uint8Array): string[] {
  const found = new Set<string>();
  const re = /_INTERFACE_VERSION[_0-9]+$|^Steam[A-Za-z]+[0-9]{3}$/;
  let runStart = -1;
  const flush = (end: number) => {
    if (runStart >= 0 && end - runStart >= 8) {
      const s = Buffer.from(dllBytes.subarray(runStart, end)).toString("ascii");
      if (re.test(s)) found.add(s);
    }
    runStart = -1;
  };
  for (let i = 0; i < dllBytes.length; i++) {
    const b = dllBytes[i]!;
    if (b >= 0x20 && b <= 0x7e) {
      if (runStart < 0) runStart = i;
    } else {
      flush(i);
    }
  }
  flush(dllBytes.length);
  return [...found].sort(ascii);
}

/** Steamworks 1.32 Win64 folder inside a client game tree (holds `steam_api64.dll` and `steam_settings/`). */
export function goldbergSteamDir(gameDir: string): string {
  return join(gameDir, "Engine", "Binaries", "ThirdParty", "Steamworks", "Steamv132", "Win64");
}

/** Goldberg's Workshop folder inside a client game tree (what its UGC reports as installed). */
export function goldbergModsDir(gameDir: string): string {
  return join(goldbergSteamDir(gameDir), "steam_settings", "mods");
}

export interface RigIdentity {
  accountName: string;
  steamId: string;
  listenPort: number;
  appId?: number;
}

export interface GoldbergInstallResult {
  steamDir: string;
  interfaces: number;
  accountName: string;
  steamId: string;
  listenPort: number;
}

/**
 * Per-slot Steam identity for the Windows accept rig so every slot (`rig-<n>`) and Jon never
 * collide: rig-1 is `76561198999000001`/`47585`, rig-2 `...00002`/`47586`, rig-3 `...00003`/`47587`.
 */
export function rigSlotIdentity(slot: string): RigIdentity {
  const m = /^rig-(\d+)$/.exec(slot);
  if (!m) throw new Error(`unknown rig slot '${slot}' (expected rig-<n>)`);
  const n = Number(m[1]);
  return { accountName: `openark-${slot}`, steamId: `7656119899900000${n}`, listenPort: 47584 + n, appId: 346110 };
}

function readTrim(p: string): string | null {
  try {
    return readFileSync(p, "utf8").trim();
  } catch {
    return null;
  }
}

/**
 * True when `gameDir` already has Goldberg installed with `identity`'s exact SteamID, account
 * name, listen port, local save dir, and non-empty `steam_interfaces.txt`.
 */
export function isGoldbergIdentityInstalled(gameDir: string, identity: RigIdentity, goldbergDllPath?: string): boolean {
  const steamDir = goldbergSteamDir(gameDir);
  const dll = join(steamDir, "steam_api64.dll");
  const settings = join(steamDir, "steam_settings");
  if (!existsSync(dll)) return false;
  if (goldbergDllPath && existsSync(goldbergDllPath)) {
    try {
      if (statSync(dll).size !== statSync(goldbergDllPath).size) return false;
    } catch {
      return false;
    }
  }
  const ifaces = readTrim(join(steamDir, "steam_interfaces.txt"));
  if (!ifaces || !ifaces.includes("SteamUser")) return false;
  if (readTrim(join(steamDir, "local_save.txt")) !== "goldberg_saves") return false;
  if (readTrim(join(settings, "force_account_name.txt")) !== identity.accountName) return false;
  if (readTrim(join(settings, "force_steamid.txt")) !== identity.steamId) return false;
  if (readTrim(join(settings, "force_listen_port.txt")) !== String(identity.listenPort)) return false;
  return true;
}

/**
 * Installs Goldberg `steam_api64.dll` and a slot-isolated Steam identity into `gameDir` only
 * (never touches Jon's Steam install or %APPDATA%). Preserves the original Valve DLL as
 * `steam_api64.orig.dll` so `steam_interfaces.txt` is always extracted from real Steamworks 1.32
 * bytes. Intentionally omits `steam_settings/mods` so UE4's `InstallSubscriptions` exits with
 * zero items (mods come from `Content/Mods` via anonymous SteamCMD / modsync).
 */
export function installGoldbergIdentity(
  gameDir: string,
  goldbergDllPath: string,
  identity: RigIdentity,
  opts?: { origDllPath?: string },
): GoldbergInstallResult {
  if (!existsSync(goldbergDllPath)) {
    throw new Error(`Goldberg steam_api64.dll missing at ${goldbergDllPath}`);
  }
  const steamDir = goldbergSteamDir(gameDir);
  mkdirSync(steamDir, { recursive: true });
  const dllPath = join(steamDir, "steam_api64.dll");
  const origBackup = join(steamDir, "steam_api64.orig.dll");
  const gbSize = statSync(goldbergDllPath).size;

  // Preserve the original Valve steam_api64.dll before replacing it so interface extraction is idempotent.
  if (!existsSync(origBackup)) {
    if (opts?.origDllPath && existsSync(opts.origDllPath)) {
      copyFileSync(opts.origDllPath, origBackup);
    } else if (existsSync(dllPath) && statSync(dllPath).size !== gbSize) {
      copyFileSync(dllPath, origBackup);
    }
  }

  const ifaceSource = existsSync(origBackup) ? origBackup : opts?.origDllPath;
  let ifaces: string[] = [];
  if (ifaceSource && existsSync(ifaceSource)) {
    ifaces = extractSteamInterfaces(readFileSync(ifaceSource));
  }
  if (!ifaces.length) {
    const existing = readTrim(join(steamDir, "steam_interfaces.txt"));
    if (existing) ifaces = existing.split(/\r?\n/).map((s) => s.trim()).filter(Boolean);
  }
  if (!ifaces.length) {
    throw new Error(`could not extract Steamworks 1.32 interfaces for ${gameDir} (no original steam_api64.dll found)`);
  }

  const appId = String(identity.appId ?? 346110);
  const settingsDir = join(steamDir, "steam_settings");
  mkdirSync(settingsDir, { recursive: true });
  // Remove any leftover steam_settings/mods so UE4's InstallSubscriptions sees 0 Steam items.
  rmSync(join(settingsDir, "mods"), { recursive: true, force: true });

  copyFileSync(goldbergDllPath, dllPath);
  writeFileSync(join(steamDir, "steam_interfaces.txt"), `${ifaces.join("\n")}\n`, "utf8");
  writeFileSync(join(steamDir, "steam_appid.txt"), `${appId}\n`, "utf8");
  writeFileSync(join(steamDir, "local_save.txt"), "goldberg_saves\n", "utf8");
  writeFileSync(join(settingsDir, "steam_appid.txt"), `${appId}\n`, "utf8");
  writeFileSync(join(settingsDir, "force_account_name.txt"), `${identity.accountName}\n`, "utf8");
  writeFileSync(join(settingsDir, "force_steamid.txt"), `${identity.steamId}\n`, "utf8");
  writeFileSync(join(settingsDir, "force_listen_port.txt"), `${identity.listenPort}\n`, "utf8");
  writeFileSync(join(settingsDir, "disable_overlay.txt"), "", "utf8");

  return {
    steamDir,
    interfaces: ifaces.length,
    accountName: identity.accountName,
    steamId: identity.steamId,
    listenPort: identity.listenPort,
  };
}

/**
 * The SteamCMD folder that holds `workshop` (`<dir>/steamapps/workshop/content/346110`), as a
 * Wine `Z:` path for the payload's `OPENARK_STEAMCMD_DIR`: its anonymous fallback then finds
 * every tree the server already downloaded and unpacks it without running steamcmd.exe.
 */
export function wineSteamcmdDir(workshop: string): string {
  const root = workshop.replace(/\/steamapps\/workshop\/content\/346110\/?$/, "");
  return `Z:${root.replace(/\//g, "\\")}`;
}

/**
 * Mirrors the shared anonymous-SteamCMD Workshop folder into goldberg's `steam_settings/mods`:
 * one link per item, stale links removed. Runs on every slot copy, not just at setup: a mod
 * the server gained after setup (569786012, Dec 13 2026) otherwise reads "Steam failed to
 * install" and the staging client never joins. Returns the linked ids.
 */
export function linkWorkshopMods(steamMods: string, workshop: string): string[] {
  mkdirSync(steamMods, { recursive: true });
  const ids = list(workshop).filter((n) => /^\d+$/.test(n) && isDir(join(workshop, n)));
  for (const name of list(steamMods)) {
    const p = join(steamMods, name);
    try {
      if (lstatSync(p).isSymbolicLink() && !ids.includes(name)) unlinkSync(p);
    } catch {}
  }
  for (const id of ids) symlinkForce(join(workshop, id), join(steamMods, id));
  return ids.sort(ascii);
}

/**
 * Installs every mod the server has unpacked into a slot's `Content/Mods`: the folder as a link,
 * `<id>.mod` as a copy. The server's unpack is the one the payload's own installer writes (same
 * files, `.mod` with an empty title like ARK's installer), so the client is ready before modsync
 * asks Steam. Goldberg reports "failed" for a Workshop item it has not installed (761535755 on
 * Dec 13 2026), and links in `steam_settings/mods` alone did not change that. Returns the ids.
 */
export function installServerMods(clientMods: string, serverMods: string): string[] {
  mkdirSync(clientMods, { recursive: true });
  const ids = list(serverMods).filter((n) => /^\d+$/.test(n) && isDir(join(serverMods, n)) && list(serverMods).includes(`${n}.mod`));
  for (const id of ids) {
    symlinkForce(join(serverMods, id), join(clientMods, id));
    copyFileSync(join(serverMods, `${id}.mod`), join(clientMods, `${id}.mod`));
  }
  return ids.sort(ascii);
}

/**
 * Makes a slot look like Tiny for `ids`: no `Content/Mods/<id>` (+ `.mod`) and no goldberg
 * Workshop link, so a live add of one of them has to go through the payload's own download
 * (anonymous SteamCMD into the slot's `Content/Mods`), as on a player's PC with ARK
 * uninstalled in Steam. Every slot otherwise gets every server mod pre-installed, which is
 * why the Dec 13 live-add runs never exercised the download. Returns the ids removed.
 */
export function withholdMods(gameDir: string, ids: string[]): string[] {
  // The slots' SteamCMD stays the shared tree. DEAD-END: a fresh per-slot SteamCMD folder:
  // 32-bit steamcmd.exe crashes at start in the slots' wow64 Wine (unimplemented
  // advapi32.SystemFunction036, exit 0x80000100, Dec 14 2026); the network half is proven on
  // Windows (modsync::anon live_steamcmd_job_installs_structures_plus: S+ 56.1 s, 100.7 MB).
  const removed: string[] = [];
  const clientMods = join(gameDir, "ShooterGame", "Content", "Mods");
  const steamMods = goldbergModsDir(gameDir);
  for (const id of ids) {
    let hit = false;
    for (const p of [join(clientMods, id), join(clientMods, `${id}.mod`), join(steamMods, id)]) {
      try {
        lstatSync(p);
      } catch {
        continue;
      }
      // A link is removed as the link, never followed into the server's shared tree.
      rmSync(p, { recursive: !lstatSync(p).isSymbolicLink(), force: true });
      hit = true;
    }
    if (hit) removed.push(id);
  }
  return removed;
}

/** `WINCLIENT_TINY_MODS=731604991,569786012` -> the ids, digits only. */
export function parseModIds(text: string | undefined): string[] {
  return [...new Set((text ?? "").split(/[\s,]+/).filter((s) => /^\d+$/.test(s)))];
}

/** The client is in-world and its script now waits for a live mount: time to add the mods. */
export function waitsForLiveMount(line: string): boolean {
  // The runner sees raw ark-render-diag.jsonl lines, where the quotes are escaped.
  return /waiting on step \d+: WaitEvent \{ ok: \\?"livemods_mounted/.test(line);
}

/** `live-mods.txt` after a live add: the current list (load order kept) plus `ids` at the end. */
export function withLiveAdds(current: string, ids: string[]): string {
  const have = parseModIds(current);
  return [...have, ...ids.filter((id) => !have.includes(id))].map((id) => `${id}\n`).join("");
}
