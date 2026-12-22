import { useState } from "react";
import {
  Check,
  Copy,
  Download,
  ExternalLink,
  FolderOpen,
  Play,
  Server,
  SlidersHorizontal,
  Boxes,
  Users,
} from "lucide-react";
import type { ClientInfo, MapStatus, StatusResp } from "../lib/types";
import { arkJoinLink, pickPrimaryMap, readHasSpeedupPack, steamLink as buildSteamLink, steamQueryAddr, writeHasSpeedupPack } from "../lib/format";
import { notify } from "../lib/notify";
import { Button, Card, CardHeader, LinkButton } from "../components/ui";
import { MapThumb } from "../components/ArkIcon";

interface Props {
  status: StatusResp;
  clientInfo: ClientInfo | null;
  onJumpTab: (tab: "cluster" | "rates" | "mods" | "players" | "system") => void;
}

const WIN64_PATH = "C:\\Program Files (x86)\\Steam\\steamapps\\common\\ARK\\ShooterGame\\Binaries\\Win64";

const IN_GAME_PERKS: Array<[string, string]> = [
  [
    "Automatic ~5 s live updates",
    "Signed client updates hot-reload automatically while you are playing — no restart, no disconnect, and automatic rollback if anything fails.",
  ],
  [
    "1-click website Join & ~0.6 s server list",
    "Auto-installs missing Workshop mods before connecting, stops the 5,000-server list flood that chokes routers, and lets you rejoin right away after a load crash.",
  ],
  [
    "Animated hitboxes & crossbow reload fix",
    "Creatures within 150 m sync at 1000 Hz with live animated server hitboxes, crossbow/longneck reloads never stick empty, and client-assisted arrow hits count cleanly.",
  ],
  [
    "Middle-mouse pings, command wheel (waypoints) & @bob chat helper",
    "Quick middle-click pings what you're aiming at — on foot, riding any dino (driver or passenger, ground/air/water), or aiming/scoped (dinos with a knockout panel, or plain ground; never drops a waypoint). Hold middle mouse for the command wheel with Waypoint and Ping side by side (right-clicking the full map also drops a waypoint, and middle-clicking the full map pings there). Typing, menus, and structure placement stay blocked. Type @bob <question> in chat for instant taming, rate, and spawn answers using this server's live settings.",
  ],
];

export function GuideView({ status, clientInfo, onJumpTab }: Props) {
  const [copied, setCopied] = useState<string | null>(null);
  const [hasPack, setHasPack] = useState(() => readHasSpeedupPack());

  const online = status.maps.filter((m) => m.state === "online");
  const primary = pickPrimaryMap(status.maps);
  const pw = status.join.password || "";
  const fastJoin = (m: MapStatus) => arkJoinLink(m, pw);
  const steamLink = (m: MapStatus) => buildSteamLink(m, pw);
  const joinLink = (m: MapStatus) => (hasPack ? fastJoin(m) : steamLink(m));
  const markHasPack = () => {
    setHasPack(true);
    writeHasSpeedupPack(true);
  };

  const copy = (key: string, value: string, label: string) => {
    navigator.clipboard.writeText(value).then(() => {
      setCopied(key);
      notify.ok(`Copied ${label}`);
      setTimeout(() => setCopied(null), 1600);
    });
  };

  return (
    <div className="space-y-4">
      {/* 1. How to connect */}
      <Card>
        <CardHeader
          title="1. Connect to the server"
          description="Use 1-click website Join with JonsPatch (fastest, auto-installs mods) or connect with stock Steam ARK."
          actions={
            primary && primary.state === "online" ? (
              <div className="flex flex-wrap items-center gap-2">
                {hasPack ? (
                  <>
                    <LinkButton href={fastJoin(primary)} variant="primary">
                      <Play className="h-3.5 w-3.5 fill-current" />
                      Join {primary.title}
                    </LinkButton>
                    <LinkButton href={steamLink(primary)}>Join via Steam</LinkButton>
                  </>
                ) : (
                  <>
                    <LinkButton href={steamLink(primary)} variant="primary">
                      <Play className="h-3.5 w-3.5 fill-current" />
                      Join via Steam
                    </LinkButton>
                    <Button onClick={() => copy("qaddr", steamQueryAddr(primary), "Steam Favorites address")}>
                      {copied === "qaddr" ? <Check className="h-3.5 w-3.5 text-emerald-400" /> : <Copy className="h-3.5 w-3.5" />}
                      Copy address
                    </Button>
                  </>
                )}
              </div>
            ) : undefined
          }
        />

        <div className="divide-y divide-line">
          {primary && (
            <div className="grid grid-cols-1 gap-3 px-4 py-3.5 sm:grid-cols-3">
              <div className="space-y-1">
                <div className="text-[11px] font-medium text-subtle">Steam Favorites address (Query Port)</div>
                <div className="flex items-center gap-1.5">
                  <code className="rounded bg-bg px-2 py-1 font-mono text-xs text-fg border border-line-strong">
                    {steamQueryAddr(primary)}
                  </code>
                  <Button
                    size="icon"
                    variant="ghost"
                    aria-label="Copy Steam Favorites address"
                    onClick={() => copy("qaddr", steamQueryAddr(primary), "Steam Favorites address")}
                  >
                    {copied === "qaddr" ? <Check className="h-3.5 w-3.5 text-emerald-400" /> : <Copy className="h-3.5 w-3.5" />}
                  </Button>
                </div>
              </div>

              <div className="space-y-1">
                <div className="text-[11px] font-medium text-subtle">Server join password</div>
                <div className="flex items-center gap-1.5">
                  <code className="rounded bg-bg px-2 py-1 font-mono text-xs text-fg border border-line-strong">
                    {pw || "(none)"}
                  </code>
                  {pw && (
                    <Button
                      size="icon"
                      variant="ghost"
                      aria-label="Copy join password"
                      onClick={() => copy("pw", pw, "join password")}
                    >
                      {copied === "pw" ? <Check className="h-3.5 w-3.5 text-emerald-400" /> : <Copy className="h-3.5 w-3.5" />}
                    </Button>
                  )}
                </div>
              </div>

              <div className="space-y-1">
                <div className="text-[11px] font-medium text-subtle">Direct Steam link</div>
                <div className="flex items-center gap-1.5">
                  <code className="rounded bg-bg px-2 py-1 font-mono text-xs text-fg border border-line-strong truncate">
                    {steamLink(primary)}
                  </code>
                  <Button
                    size="icon"
                    variant="ghost"
                    aria-label="Copy Steam link"
                    onClick={() => copy("steam", steamLink(primary), "Steam link")}
                  >
                    {copied === "steam" ? <Check className="h-3.5 w-3.5 text-emerald-400" /> : <Copy className="h-3.5 w-3.5" />}
                  </Button>
                </div>
              </div>
            </div>
          )}

          <div className="px-4 py-3 text-xs text-muted space-y-1.5">
            <div>
              <span className="font-medium text-fg-2">1-click website Join (with JonsPatch — fastest):</span> Click{" "}
              <span className="text-fg">Join</span> here or on the Cluster tab, or open the{" "}
              <span className="text-fg">Play ARK (JonsPatch)</span> Desktop shortcut. Works with ARK closed or already running, auto-installs missing Workshop mods before joining, cancels the server-list flood so joining never stalls, and skips BattlEye.
            </div>
            <div>
              <span className="font-medium text-fg-2">Join via Steam:</span> Click <span className="text-fg">Join via Steam</span> above. Add{" "}
              <span className="font-mono text-fg-2">-NoBattlEye</span> to ARK&apos;s Steam Launch Options once if you have JonsPatch installed.
            </div>
            <div>
              <span className="font-medium text-fg-2">Steam Favorites (stock ARK):</span> In Steam open{" "}
              <span className="font-mono text-fg-2">View → Game Servers → Favorites → Add Server</span>, paste the Query Port address above, then pick{" "}
              <span className="text-fg-2">Favorites</span> in ARK&apos;s server browser.
            </div>
            <div>
              <span className="font-medium text-fg-2">Traveling between maps:</span> Use any Obelisk, Supply Drop, or Tek Transmitter in-game to move your survivor and dinos to any other running map.
            </div>
          </div>

          {online.length > 1 && (
            <div className="px-4 py-3">
              <div className="text-[11px] font-medium text-subtle mb-2">All online maps ({online.length})</div>
              <div className="divide-y divide-line rounded-md border border-line bg-surface-2">
                {online.map((m) => (
                  <div key={m.map} className="flex items-center justify-between gap-2 px-3 py-2">
                    <div className="flex items-center gap-2.5 min-w-0">
                      <MapThumb map={m.map} title={m.title} />
                      <div className="min-w-0">
                        <div className="text-xs font-medium text-fg truncate">{m.title}</div>
                        <div className="font-mono text-[11px] text-subtle truncate">{steamQueryAddr(m)}</div>
                      </div>
                    </div>
                    <div className="flex items-center gap-1.5 shrink-0">
                      <LinkButton href={joinLink(m)} size="sm" variant="secondary">
                        <ExternalLink className="h-3 w-3" />
                        {hasPack ? "Join" : "Steam"}
                      </LinkButton>
                      {hasPack && (
                        <LinkButton href={steamLink(m)} size="sm" variant="ghost">
                          Steam
                        </LinkButton>
                      )}
                    </div>
                  </div>
                ))}
              </div>
            </div>
          )}
        </div>
      </Card>

      {/* 2. One-time JonsPatch Loader */}
      <Card>
        <CardHeader
          title="2. JonsPatch Loader (install once, never again)"
          description="Install the tiny signed loader once — never reinstall again. Updates hot-reload automatically in-game within ~5 seconds while you play, with zero restart or disconnect and automatic rollback if anything fails."
          actions={
            clientInfo?.available ? (
              <>
                <LinkButton href="/api/client/jonspatch.zip" variant="primary" onClick={markHasPack}>
                  <Download className="h-3.5 w-3.5" />
                  Download Loader ({clientInfo.size_mb?.toFixed(2)} MB)
                </LinkButton>
                <LinkButton href="/api/client/dll" variant="secondary" onClick={markHasPack}>
                  d3d11.dll only
                </LinkButton>
              </>
            ) : undefined
          }
        />

        <div className="divide-y divide-line text-xs">
          {clientInfo?.payload && (
            <div className="px-4 py-3 space-y-2">
              <div className="flex flex-wrap items-center justify-between gap-2">
                <div className="text-fg-2">
                  Active signed payload:{" "}
                  <span className="font-mono text-fg">v{clientInfo.payload.version}</span>
                  {clientInfo.payload.size_mb > 0 && (
                    <span className="text-muted"> ({clientInfo.payload.size_mb.toFixed(1)} MB)</span>
                  )}
                  {clientInfo.payload.note && (
                    <span className="text-muted"> — {clientInfo.payload.note}</span>
                  )}
                </div>
                <span className="font-mono text-[11px] text-subtle">
                  Loader v{clientInfo.loader_version ?? 1} · Ed25519 verified · auto-rollback
                </span>
              </div>
              {clientInfo.players && clientInfo.players.length > 0 && (
                <div className="space-y-1 border-t border-line pt-2">
                  <div className="text-[11px] font-medium text-subtle">Player versions</div>
                  <div className="divide-y divide-line rounded border border-line bg-bg/50">
                    {clientInfo.players.map((p) => {
                      const who = p.player || p.machine || "Unknown";
                      const cur = clientInfo.payload?.version ?? 0;
                      const behind = cur > 0 && p.payload_version < cur;
                      const isBad = p.event === "rollback" || p.event === "refused";
                      const statusText =
                        p.event === "rollback"
                          ? `rolled back (${p.detail || "auto-recovered"})`
                          : p.event === "refused"
                            ? "refused bad signature"
                            : !behind
                              ? "up to date"
                              : p.online_map
                                ? `behind v${cur} · reloading (~5 s)`
                                : `behind v${cur} · updates on launch`;
                      return (
                        <div key={`${p.player}-${p.machine}`} className="flex flex-wrap items-center justify-between gap-2 px-3 py-1.5">
                          <div className="text-fg">
                            {who}
                            {p.machine && p.player && p.machine !== p.player && (
                              <span className="text-subtle"> ({p.machine})</span>
                            )}
                            {p.online_map && <span className="text-muted"> · playing {p.online_map}</span>}
                          </div>
                          <div className={`font-mono text-[11px] ${isBad || behind ? "text-amber-300" : "text-fg-2"}`}>
                            v{p.payload_version} · {statusText}
                          </div>
                        </div>
                      );
                    })}
                  </div>
                </div>
              )}
            </div>
          )}

          {/* What you get in-game */}
          <div className="divide-y divide-line">
            {IN_GAME_PERKS.map(([title, desc]) => (
              <div key={title} className="px-4 py-2.5">
                <div className="font-medium text-fg">{title}</div>
                <div className="mt-0.5 text-muted">{desc}</div>
              </div>
            ))}
          </div>

          <div className="px-4 py-3 space-y-1.5">
            <div className="flex items-center gap-1.5 text-[11px] font-medium text-subtle">
              <FolderOpen className="h-3.5 w-3.5" />
              Where d3d11.dll goes (next to ShooterGame.exe)
            </div>
            <div className="flex flex-wrap items-center gap-2">
              <code className="flex-1 min-w-0 rounded bg-bg px-2.5 py-1.5 font-mono text-[11px] text-fg border border-line-strong break-all">
                {WIN64_PATH}
              </code>
              <Button
                size="sm"
                variant="secondary"
                onClick={() => copy("path", WIN64_PATH, "ARK Win64 folder path")}
              >
                {copied === "path" ? <Check className="h-3.5 w-3.5 text-emerald-400" /> : <Copy className="h-3.5 w-3.5" />}
                Copy path
              </Button>
            </div>
          </div>

          <ol className="divide-y divide-line">
            <li className="flex gap-3 px-4 py-3">
              <span className="flex h-5 w-5 shrink-0 items-center justify-center rounded-full border border-line-strong bg-surface-2 font-mono text-[11px] text-fg">
                1
              </span>
              <div className="space-y-0.5">
                <div className="font-medium text-fg">Install once with one click (or drop d3d11.dll manually)</div>
                <div className="text-muted">
                  Extract <span className="font-mono text-fg-2">JonsPatch.zip</span> and double-click{" "}
                  <span className="font-mono text-fg-2">Install-JonsPatch.bat</span>. It finds Steam ARK, copies{" "}
                  <span className="font-mono text-fg-2">d3d11.dll</span> into <span className="font-mono text-fg-2">Win64</span>, registers 1-click website Join, and adds a Desktop shortcut. You never need to reinstall it — future updates hot-reload automatically in-game.
                </div>
              </div>
            </li>
            <li className="flex gap-3 px-4 py-3">
              <span className="flex h-5 w-5 shrink-0 items-center justify-center rounded-full border border-line-strong bg-surface-2 font-mono text-[11px] text-fg">
                2
              </span>
              <div className="space-y-0.5">
                <div className="font-medium text-fg">Launch ARK without BattlEye</div>
                <div className="text-muted">
                  Use the Desktop shortcut, click <span className="text-fg-2">Join</span> on this site, or pick{" "}
                  <span className="text-fg-2">Play ARK (No BattlEye Anti-Cheat)</span> in Steam.
                </div>
              </div>
            </li>
            <li className="flex gap-3 px-4 py-3">
              <span className="flex h-5 w-5 shrink-0 items-center justify-center rounded-full border border-line-strong bg-surface-2 font-mono text-[11px] text-fg">
                3
              </span>
              <div className="space-y-0.5">
                <div className="font-medium text-fg">Remove in 1 second before joining BattlEye servers</div>
                <div className="text-muted">
                  Run <span className="font-mono text-fg-2">Uninstall-JonsPatch.bat</span> or delete{" "}
                  <span className="font-mono text-fg-2">d3d11.dll</span> from <span className="font-mono text-fg-2">Win64</span> to return to 100% stock ARK.
                </div>
              </div>
            </li>
          </ol>

          {clientInfo?.sha256 && (
            <div className="px-4 py-2.5 flex items-center justify-between gap-2 bg-surface-2/60">
              <span className="font-mono text-[11px] text-subtle truncate">SHA-256: {clientInfo.sha256}</span>
              <Button size="sm" variant="ghost" onClick={() => copy("sha", clientInfo.sha256!, "SHA-256")}>
                Copy
              </Button>
            </div>
          )}
        </div>
      </Card>

      {/* 3. How to manage the cluster on this website */}
      <Card>
        <CardHeader
          title="3. Manage maps, rates & mods from here"
          description="Every approved Google account can start maps, tune rates live, and install mods."
        />
        <div className="divide-y divide-line text-xs">
          <div className="flex flex-wrap items-center justify-between gap-3 px-4 py-3">
            <div className="flex items-start gap-2.5 min-w-0 flex-1">
              <Server className="h-4 w-4 text-accent mt-0.5 shrink-0" />
              <div>
                <div className="font-medium text-fg">Start maps & run admin commands</div>
                <div className="text-muted">
                  Start or stop any map on demand. Click a map row to open its live RCON console (
                  <span className="font-mono text-fg-2">SaveWorld</span>, <span className="font-mono text-fg-2">DestroyWildDinos</span>,{" "}
                  <span className="font-mono text-fg-2">SetTimeOfDay 12:00</span>) and server log.
                </div>
              </div>
            </div>
            <Button size="sm" onClick={() => onJumpTab("cluster")}>
              Open Cluster
            </Button>
          </div>

          <div className="flex flex-wrap items-center justify-between gap-3 px-4 py-3">
            <div className="flex items-start gap-2.5 min-w-0 flex-1">
              <SlidersHorizontal className="h-4 w-4 text-accent mt-0.5 shrink-0" />
              <div>
                <div className="font-medium text-fg">Change rates live without kicking anyone</div>
                <div className="text-muted">
                  Pick a preset or tune any rate in <span className="font-mono text-fg-2">×</span> or{" "}
                  <span className="font-mono text-fg-2">%</span>. XP, harvest, taming, breeding, and stats hot-reload straight into running maps.
                </div>
              </div>
            </div>
            <Button size="sm" onClick={() => onJumpTab("rates")}>
              Open Rates & Rules
            </Button>
          </div>

          <div className="flex flex-wrap items-center justify-between gap-3 px-4 py-3">
            <div className="flex items-start gap-2.5 min-w-0 flex-1">
              <Boxes className="h-4 w-4 text-accent mt-0.5 shrink-0" />
              <div>
                <div className="font-medium text-fg">Install Steam Workshop mods live</div>
                <div className="text-muted">
                  New Workshop mods mount live into running maps and JonsPatch clients with zero restart after staging. Removing or reordering switches over cleanly.
                </div>
              </div>
            </div>
            <Button size="sm" onClick={() => onJumpTab("mods")}>
              Open Mods
            </Button>
          </div>

          <div className="flex flex-wrap items-center justify-between gap-3 px-4 py-3">
            <div className="flex items-start gap-2.5 min-w-0 flex-1">
              <Users className="h-4 w-4 text-accent mt-0.5 shrink-0" />
              <div>
                <div className="font-medium text-fg">Players, automatic backups & Google invites</div>
                <div className="text-muted">
                  Message everyone, kick or ban, or restore world backups under Players & Backups. Owners approve friends&apos; Gmail addresses under Access & Whitelist.
                </div>
              </div>
            </div>
            <Button size="sm" onClick={() => onJumpTab("players")}>
              Open Players
            </Button>
          </div>
        </div>
      </Card>
    </div>
  );
}
