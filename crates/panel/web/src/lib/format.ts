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

export function gameAddr(m: MapStatus): string {
  return m.game_address || m.address;
}

export function steamLink(m: MapStatus, password = ""): string {
  return password ? `${m.steam}/${encodeURIComponent(password)}` : m.steam;
}
