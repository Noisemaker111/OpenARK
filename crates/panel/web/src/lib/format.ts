import type { MapStatus } from "./types";

export function formatBytes(b: number, gbDecimals = 1): string {
  if (!b || b <= 0) return "0 MB";
  const gb = b / (1024 * 1024 * 1024);
  if (gb >= 1) return `${gb.toFixed(gbDecimals)} GB`;
  return `${Math.round(b / (1024 * 1024))} MB`;
}

export function queryAddr(m: MapStatus): string {
  return m.query_address || m.address;
}

/** Numeric IPv4:QueryPort (from `m.steam`, falling back to `queryAddr`) for Steam Favorites. */
export function steamQueryAddr(m: MapStatus): string {
  const fromSteam = m.steam ? m.steam.replace(/^steam:\/\/connect\//i, "").split("/")[0] : "";
  return fromSteam || queryAddr(m);
}

export function gameAddr(m: MapStatus): string {
  return m.game_address || m.address;
}

export function steamLink(m: MapStatus, password = ""): string {
  return password ? `${m.steam}/${encodeURIComponent(password)}` : m.steam;
}

/** 1-click handler registered by Install-JonsPatch.bat (and older installers): launches patched ARK or switches maps live. */
export function arkJoinLink(m: MapStatus, password = ""): string {
  const g = gameAddr(m);
  const qPort = queryAddr(m).split(":").pop() || "27015";
  const qs = password ? `qport=${encodeURIComponent(qPort)}&pw=${encodeURIComponent(password)}` : `qport=${encodeURIComponent(qPort)}`;
  return `arkjoin://${g}?${qs}`;
}

export function consoleConnectCmd(m: MapStatus, password = ""): string {
  return password ? `open ${gameAddr(m)}?Password=${password}` : `open ${gameAddr(m)}`;
}

const PACK_KEY = "ark_speedup_pack_installed";

export function readHasSpeedupPack(): boolean {
  try {
    return window.localStorage.getItem(PACK_KEY) === "1";
  } catch {
    return false;
  }
}

export function writeHasSpeedupPack(v: boolean): void {
  try {
    if (v) window.localStorage.setItem(PACK_KEY, "1");
    else window.localStorage.removeItem(PACK_KEY);
  } catch {
    // ignore storage errors in private browsing
  }
}
