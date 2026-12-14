// The off-PC Wine client's Steam side: the goldberg emulator's interface list and the Workshop
// mods it reports as installed. `vps.ts` ships this file next to winclient.ts (syncWinclient).
import { copyFileSync, lstatSync, mkdirSync, readdirSync, rmSync, statSync, symlinkSync, unlinkSync } from "node:fs";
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

/** Goldberg's Workshop folder inside a client game tree (what its UGC reports as installed). */
export function goldbergModsDir(gameDir: string): string {
  return join(gameDir, "Engine", "Binaries", "ThirdParty", "Steamworks", "Steamv132", "Win64", "steam_settings", "mods");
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
