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
import { arkJoinLink, readHasSpeedupPack, steamLink as buildSteamLink, steamQueryAddr, writeHasSpeedupPack } from "../lib/format";
import { notify } from "../lib/notify";
import { Button, Card, CardHeader, LinkButton } from "../components/ui";
import { MapThumb } from "../components/ArkIcon";

interface Props {
  status: StatusResp;
  clientInfo: ClientInfo | null;
  onJumpTab: (tab: "cluster" | "rates" | "mods" | "players" | "system") => void;
}

const WIN64_PATH = "C:\\Program Files (x86)\\Steam\\steamapps\\common\\ARK\\ShooterGame\\Binaries\\Win64";

export function GuideView({ status, clientInfo, onJumpTab }: Props) {
  const [copied, setCopied] = useState<string | null>(null);
  const [hasPack, setHasPack] = useState(() => readHasSpeedupPack());

  const online = status.maps.filter((m) => m.state === "online");
  const primary = online.find((m) => m.map === "TheIsland") || online[0] || status.maps[0];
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
          description="Stock Steam ARK joins with no mods or files required. Pick any online map below."
          actions={
            primary && primary.state === "online" ? (
              <div className="flex items-center gap-2">
                {hasPack ? (
                  <>
                    <LinkButton href={fastJoin(primary)} variant="primary">
                      <Play className="h-3.5 w-3.5 fill-current" />
                      Join {primary.title}
                    </LinkButton>
                    <LinkButton href={steamLink(primary)}>
                      Join via Steam
                    </LinkButton>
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
              <span className="font-medium text-fg-2">Option A (with JonsPatch — fastest):</span> Double-click the{" "}
              <span className="text-fg">Play ARK (JonsPatch)</span> Desktop shortcut created by the installer, or click{" "}
              <span className="text-fg">Join</span> above. Works with ARK closed or already open, auto-installs mods, and launches without BattlEye (keep Steam open).
            </div>
            <div>
              <span className="font-medium text-fg-2">Option B (Join via Steam):</span> Click <span className="text-fg">Join via Steam</span> above. Works with ARK closed or open (with JonsPatch installed, it also auto-installs mods and switches maps cleanly). If you installed JonsPatch, add <span className="font-mono text-fg-2">-NoBattlEye</span> to ARK&apos;s Steam Launch Options once so Steam skips BattlEye.
            </div>
            <div>
              <span className="font-medium text-fg-2">Option C (Steam Favorites — always works in stock ARK):</span> In Steam open{" "}
              <span className="font-mono text-fg-2">View → Game Servers → Favorites → Add Server</span>, paste the Query Port address above, then pick <span className="text-fg-2">Favorites</span> in ARK&apos;s server browser.
            </div>
            <div>
              <span className="font-medium text-fg-2">Traveling between maps:</span> Walk up to any Obelisk, Supply Drop, or Tek Transmitter in game to transfer your survivor and dinos to any other running map.
            </div>
          </div>

          {online.length > 1 && (
            <div className="px-4 py-3">
              <div className="text-[11px] font-medium text-subtle mb-2">All online maps ({online.length})</div>
              <div className="grid grid-cols-1 gap-2 sm:grid-cols-2">
                {online.map((m) => (
                  <div
                    key={m.map}
                    className="flex items-center justify-between gap-2 rounded-md border border-line bg-surface-2 px-2.5 py-2"
                  >
                    <div className="flex items-center gap-2.5 min-w-0">
                      <MapThumb map={m.map} title={m.title} />
                      <div className="min-w-0">
                        <div className="text-xs font-medium text-fg truncate">{m.title}</div>
                        <div className="font-mono text-[11px] text-subtle truncate">{steamQueryAddr(m)}</div>
                      </div>
                    </div>
                    <div className="flex items-center gap-1.5">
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

      {/* 2. Optional Windows JonsPatch */}
      <Card>
        <CardHeader
          title="2. JonsPatch Loader (one-time Windows install)"
          description="Install the small signed-update loader once. Performance fixes and improvements hot-load automatically when you launch or join — zero game files modified."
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
                  Current signed payload:{" "}
                  <span className="font-mono text-fg">v{clientInfo.payload.version}</span>
                  {clientInfo.payload.size_mb > 0 && (
                    <span className="text-muted"> ({clientInfo.payload.size_mb.toFixed(1)} MB)</span>
                  )}
                  {clientInfo.payload.note && (
                    <span className="text-muted"> — {clientInfo.payload.note}</span>
                  )}
                </div>
                <span className="font-mono text-[11px] text-subtle">
                  Loader v{clientInfo.loader_version ?? 1} · Ed25519 verified
                </span>
              </div>
              {clientInfo.players && clientInfo.players.length > 0 && (
                <div className="space-y-1 border-t border-line pt-2">
                  <div className="text-[11px] font-medium text-subtle">Players and versions</div>
                  <div className="divide-y divide-line rounded border border-line bg-bg/50">
                    {clientInfo.players.map((p) => {
                      const who = p.player || p.machine || "Unknown";
                      const cur = clientInfo.payload?.version ?? 0;
                      const statusText =
                        p.event === "rollback"
                          ? `rolled back (${p.detail || "auto-recovered"})`
                          : p.event === "refused"
                            ? `refused bad update`
                            : cur > 0 && p.payload_version >= cur
                              ? "up to date"
                              : "updates on next launch/join";
                      return (
                        <div key={`${p.player}-${p.machine}`} className="flex flex-wrap items-center justify-between gap-2 px-3 py-1.5">
                          <div className="text-fg">
                            {who}
                            {p.machine && p.player && p.machine !== p.player && (
                              <span className="text-subtle"> ({p.machine})</span>
                            )}
                            {p.online_map && <span className="text-muted"> · playing {p.online_map}</span>}
                          </div>
                          <div className="font-mono text-[11px] text-fg-2">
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
                <div className="font-medium text-fg">Install with one click (or drop the file manually)</div>
                <div className="text-muted">
                  Extract <span className="font-mono text-fg-2">JonsPatch.zip</span> and double-click{" "}
                  <span className="font-mono text-fg-2">Install-JonsPatch.bat</span>. It locates your Steam ARK install, copies{" "}
                  <span className="font-mono text-fg-2">d3d11.dll</span> into the <span className="font-mono text-fg-2">Win64</span> folder above, registers the website Join button, and adds a Desktop shortcut. Or download{" "}
                  <span className="font-mono text-fg-2">d3d11.dll</span> alone and paste it straight into that folder.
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
                  Use the Desktop shortcut or choose <span className="text-fg-2">Play ARK (No BattlEye Anti-Cheat)</span> in Steam. Our private cluster runs with BattlEye off so the DLL loads cleanly.
                </div>
              </div>
            </li>
            <li className="flex gap-3 px-4 py-3">
              <span className="flex h-5 w-5 shrink-0 items-center justify-center rounded-full border border-line-strong bg-surface-2 font-mono text-[11px] text-fg">
                3
              </span>
              <div className="space-y-0.5">
                <div className="font-medium text-fg">Undo in 1 second before joining BattlEye servers</div>
                <div className="text-muted">
                  Run <span className="font-mono text-fg-2">Uninstall-JonsPatch.bat</span> or delete <span className="font-mono text-fg-2">d3d11.dll</span> from <span className="font-mono text-fg-2">Win64</span> to go back to 100% stock ARK.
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
          title="3. How to change rates & manage the server here"
          description="Every approved Google account can start maps, tune rates live, and manage mods."
        />
        <div className="divide-y divide-line text-xs">
          <div className="flex flex-wrap items-center justify-between gap-3 px-4 py-3">
            <div className="flex items-start gap-2.5 min-w-0 flex-1">
              <Server className="h-4 w-4 text-accent mt-0.5 shrink-0" />
              <div>
                <div className="font-medium text-fg">Start maps & run admin commands</div>
                <div className="text-muted">
                  Start or stop any map on demand. Click a map row to open its live RCON console (<span className="font-mono text-fg-2">SaveWorld</span>, <span className="font-mono text-fg-2">DestroyWildDinos</span>, <span className="font-mono text-fg-2">SetTimeOfDay 12:00</span>) and live server log.
                </div>
              </div>
            </div>
            <Button size="sm" onClick={() => onJumpTab("cluster")}>Open Cluster</Button>
          </div>

          <div className="flex flex-wrap items-center justify-between gap-3 px-4 py-3">
            <div className="flex items-start gap-2.5 min-w-0 flex-1">
              <SlidersHorizontal className="h-4 w-4 text-accent mt-0.5 shrink-0" />
              <div>
                <div className="font-medium text-fg">Change rates live without kicking anyone</div>
                <div className="text-muted">
                  Pick a researched preset or drag any rate in <span className="font-mono text-fg-2">×</span> or <span className="font-mono text-fg-2">%</span>. XP, harvest, taming, breeding, and stats hot-reload straight into running maps. Only settings labeled <span className="text-amber-300">needs restart</span> require restarting; after changing wild dino max level, click <span className="text-fg-2">Wipe wild dinos</span> once.
                </div>
              </div>
            </div>
            <Button size="sm" onClick={() => onJumpTab("rates")}>Open Rates & Rules</Button>
          </div>

          <div className="flex flex-wrap items-center justify-between gap-3 px-4 py-3">
            <div className="flex items-start gap-2.5 min-w-0 flex-1">
              <Boxes className="h-4 w-4 text-accent mt-0.5 shrink-0" />
              <div>
                <div className="font-medium text-fg">Add & order Steam Workshop mods</div>
                <div className="text-muted">
                  Pick curated QoL mods (like Custom Dino Levels for better Island spawns) or paste any Workshop ID. Restart running maps once after changing mods; players auto-download them on join.
                </div>
              </div>
            </div>
            <Button size="sm" onClick={() => onJumpTab("mods")}>Open Mods</Button>
          </div>

          <div className="flex flex-wrap items-center justify-between gap-3 px-4 py-3">
            <div className="flex items-start gap-2.5 min-w-0 flex-1">
              <Users className="h-4 w-4 text-accent mt-0.5 shrink-0" />
              <div>
                <div className="font-medium text-fg">Players, automatic backups & Google invites</div>
                <div className="text-muted">
                  Message everyone, kick/ban, or restore world backups under Players & Backups. Owners can approve friends' Gmail addresses under Access & System (or via the Invite button on Cluster).
                </div>
              </div>
            </div>
            <Button size="sm" onClick={() => onJumpTab("players")}>Open Players</Button>
          </div>
        </div>
      </Card>
    </div>
  );
}
