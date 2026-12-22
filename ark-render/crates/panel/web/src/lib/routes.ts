import {
  Activity,
  Archive,
  BookOpen,
  Boxes,
  FolderOpen,
  Gauge,
  PawPrint,
  Radar,
  Server,
  Settings,
  ShieldCheck,
  SlidersHorizontal,
  Terminal,
  Users,
} from "lucide-react";
import type { GameServerTab } from "../views/GameServerView";

export type ArkTabId = "cluster" | "live" | "analytics" | "dinos" | "guide" | "performance" | "rates" | "mods" | "players" | "backups" | "system";
export type Scope = { kind: "hub" } | { kind: "access" } | { kind: "games" } | { kind: "ark" } | { kind: "server"; id: string };

export const ARK_TABS: Array<{ id: ArkTabId; label: string; short: string; Icon: typeof Server; mobile?: boolean }> = [
  { id: "cluster", label: "Server tools", short: "Tools", Icon: Server, mobile: true },
  { id: "live", label: "Live Truth", short: "Live", Icon: Radar, mobile: false },
  { id: "analytics", label: "Analytics", short: "Stats", Icon: Activity, mobile: false },
  { id: "dinos", label: "Wild Dinos", short: "Dinos", Icon: PawPrint, mobile: false },
  { id: "guide", label: "How to join", short: "Join", Icon: BookOpen, mobile: false },
  { id: "performance", label: "Performance", short: "Speed", Icon: Gauge, mobile: false },
  { id: "rates", label: "Settings", short: "Settings", Icon: SlidersHorizontal, mobile: true },
  { id: "mods", label: "Mods", short: "Mods", Icon: Boxes, mobile: true },
  { id: "players", label: "Players", short: "Players", Icon: Users, mobile: true },
  { id: "backups", label: "Backups", short: "Backups", Icon: Archive },
  { id: "system", label: "System", short: "System", Icon: Settings, mobile: true },
];

export const SERVER_TABS: Array<{ id: GameServerTab; label: string; short: string; Icon: typeof Terminal }> = [
  { id: "console", label: "Console & Status", short: "Console", Icon: Terminal },
  { id: "whitelist", label: "Whitelist", short: "Whitelist", Icon: ShieldCheck },
  { id: "settings", label: "Settings", short: "Settings", Icon: SlidersHorizontal },
  { id: "files", label: "Files", short: "Files", Icon: FolderOpen },
  { id: "backups", label: "Backups", short: "Backups", Icon: Archive },
];

const ARK_HASH_ALIASES = new Map<string, ArkTabId>([
  ["settings", "rates"],
  ["play", "guide"],
  ["maps", "cluster"],
  ["activity", "system"],
  ["census", "dinos"],
  ["truth", "live"],
  ["drift", "live"],
]);

export function parseLocation(
  path = window.location.pathname,
  rawHash = window.location.hash,
): { scope: Scope; arkTab: ArkTabId; serverTab: GameServerTab } {
  const hash = rawHash.replace("#", "").split("/")[0];

  if (path.startsWith("/access")) {
    return { scope: { kind: "access" }, arkTab: "cluster", serverTab: "console" };
  }

  if (path.startsWith("/games")) {
    return { scope: { kind: "games" }, arkTab: "cluster", serverTab: "console" };
  }

  const srvMatch = path.match(/^\/server\/([A-Za-z0-9_-]+)/);
  if (srvMatch) {
    const serverTab = SERVER_TABS.some((t) => t.id === hash) ? (hash as GameServerTab) : "console";
    return { scope: { kind: "server", id: srvMatch[1] }, arkTab: "cluster", serverTab };
  }

  const arkTab: ArkTabId = ARK_TABS.some((t) => t.id === hash)
    ? (hash as ArkTabId)
    : ARK_HASH_ALIASES.get(hash) ?? "cluster";

  if (path.startsWith("/ark") || Boolean(hash)) {
    return { scope: { kind: "ark" }, arkTab, serverTab: "console" };
  }
  return { scope: { kind: "hub" }, arkTab: "cluster", serverTab: "console" };
}
