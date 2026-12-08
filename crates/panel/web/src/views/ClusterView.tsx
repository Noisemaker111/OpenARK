import { useState } from "react";
import {
  Play,
  Square,
  RotateCw,
  Save,
  Copy,
  Download,
  UserPlus,
  ChevronDown,
  ChevronRight,
  SlidersHorizontal,
  Check,
  Loader2,
} from "lucide-react";
import type { ClientInfo, ClientPlayerVersion, LogsResp, MapStatus, SettingsResp, StatusResp } from "../lib/types";
import { durSec, formatGb, post } from "../lib/api";
import { arkJoinLink, readHasSpeedupPack, steamLink as buildSteamLink, steamQueryAddr, writeHasSpeedupPack } from "../lib/format";
import { notify, track } from "../lib/notify";
import { MapThumb } from "../components/ArkIcon";
import { Button, Card, CardHeader, Input, LinkButton, Switch } from "../components/ui";

interface Props {
  status: StatusResp;
  cfg: SettingsResp | null;
  clientInfo: ClientInfo | null;
  logs: LogsResp | null;
  onRefresh: () => Promise<void>;
  onRefreshSettings: () => Promise<void>;
  onJumpMapOverrides: (map: string) => void;
  expandedMap: string | null;
  setExpandedMap: (map: string | null) => void;
}

const VERB: Record<string, [string, string]> = {
  start: ["Starting", "Started"],
  stop: ["Stopping", "Stopped"],
  restart: ["Restarting", "Restarted"],
  save: ["Saving", "Saved"],
};

export function MapState({ state }: { state: MapStatus["state"] }) {
  if (state === "starting")
    return (
      <span className="inline-flex items-center gap-1 text-amber-300">
        <Loader2 className="h-3 w-3 animate-spin" />
        Starting
      </span>
    );
  return state === "online" ? <span className="text-emerald-400">Online</span> : <span className="text-subtle">Stopped</span>;
}

export function ClusterView({
  status,
  cfg,
  clientInfo,
  logs,
  onRefresh,
  onRefreshSettings,
  onJumpMapOverrides,
  expandedMap,
  setExpandedMap,
}: Props) {
  const [showPack, setShowPack] = useState(false);
  const [hasPack, setHasPack] = useState(() => readHasSpeedupPack());
  const [showInvite, setShowInvite] = useState(false);
  const [inviteEmail, setInviteEmail] = useState("");
  const [copiedKey, setCopiedKey] = useState<string | null>(null);
  const [consoleInputs, setConsoleInputs] = useState<Record<string, string>>({});
  const [consoleLogs, setConsoleLogs] = useState<Record<string, string[]>>({});
  const [confirmStop, setConfirmStop] = useState<string | null>(null);

  const online = status.maps.filter((m) => m.state === "online");
  const running = status.maps.filter((m) => m.state !== "stopped");
  const totalPlayers = running.reduce((a, m) => a + m.players.length, 0);
  const totalCpu = running.reduce((a, m) => a + (m.stats?.cpu_percent || 0), 0);
  const totalRam = running.reduce((a, m) => a + (m.stats?.ram_mb || 0), 0);
  const busyAll = status.jobs.some((j) => j.running);
  const busyMap = (m: string) => status.jobs.some((j) => j.running && (!j.map || j.map === m));

  const primaryMap = online.find((m) => m.map === "TheIsland") || online[0] || status.maps[0];
  const latestPayloadVer = clientInfo?.payload?.version ?? 0;
  const playerVersions = new Map<string, ClientPlayerVersion>();
  for (const cp of clientInfo?.players ?? []) {
    if (cp.player) playerVersions.set(cp.player.toLowerCase(), cp);
  }
  const pw = status.join.password || "";
  const fastJoin = (m: MapStatus) => arkJoinLink(m, pw);
  const steamLink = (m: MapStatus) => buildSteamLink(m, pw);
  const joinLink = (m: MapStatus) => (hasPack ? fastJoin(m) : steamLink(m));
  const toggleHasPack = (v: boolean) => {
    setHasPack(v);
    writeHasSpeedupPack(v);
  };

  const copyText = (key: string, val: string, label: string) => {
    navigator.clipboard.writeText(val).then(() => {
      setCopiedKey(key);
      notify.ok(`Copied ${label}`);
      setTimeout(() => setCopiedKey(null), 1600);
    });
  };

  const runMapAction = async (m: MapStatus, what: string) => {
    if ((what === "stop" || what === "restart") && m.players.length > 0 && confirmStop !== `${m.map}:${what}`) {
      setConfirmStop(`${m.map}:${what}`);
      return;
    }
    setConfirmStop(null);
    const [doing, done] = VERB[what] || [what, what];
    await track(
      `${doing} ${m.title}…`,
      async () => {
        const r = await post<{ reply?: string }>(`/api/map/${m.map}/${what}`);
        await onRefresh();
        return r;
      },
      (r) => ({ title: `${done} ${m.title}`, description: r.reply }),
    );
  };

  const runClusterAction = (what: string, label: string) =>
    track(
      `${label}…`,
      async () => {
        await post(`/api/cluster/${what}`);
        await onRefresh();
      },
      { title: `${label} started`, description: "It shows here when it finishes." },
    );

  const runRcon = async (map: string, cmd: string) => {
    const clean = cmd.trim();
    if (!clean) return;
    setConsoleInputs((p) => ({ ...p, [map]: "" }));
    setConsoleLogs((p) => ({ ...p, [map]: [...(p[map] || []), `› ${clean}`].slice(-120) }));
    try {
      const r = await post<{ replies: Array<{ reply: string }> }>("/api/console", { text: clean, map });
      const lines = r.replies.map((x) => (x.reply || "(ok)").trim());
      setConsoleLogs((p) => ({ ...p, [map]: [...(p[map] || []), ...lines].slice(-120) }));
    } catch (e: any) {
      setConsoleLogs((p) => ({ ...p, [map]: [...(p[map] || []), `! ${e.message}`].slice(-120) }));
    }
  };

  const approveFriend = async (e: React.FormEvent) => {
    e.preventDefault();
    const em = inviteEmail.trim().toLowerCase();
    if (!em.includes("@")) return notify.err("Enter a Gmail address");
    const list = [...new Set([...(cfg?.friend_emails || []), em])];
    const ok = await track(
      `Approving ${em}…`,
      async () => {
        await post("/api/access", { friend_emails: list });
        await onRefreshSettings();
        return true;
      },
      `Approved ${em}`,
    );
    if (ok) {
      setInviteEmail("");
      setShowInvite(false);
    }
  };

  const activeJobs = status.jobs.filter((j) => j.running || !j.ok);

  return (
    <div className="space-y-4">
      <Card>
        <div className="flex flex-wrap items-center justify-between gap-3 px-4 py-3.5">
          <div className="min-w-0">
            <div className="text-sm font-semibold text-fg">{status.join.name}</div>
            <div className="mt-0.5 text-xs text-muted">
              {running.length} of {status.maps.length} maps running · {totalPlayers} playing · CPU {totalCpu.toFixed(0)}% · {formatGb(totalRam)}
              {latestPayloadVer > 0 ? ` · JonsPatch v${latestPayloadVer}` : ""}
            </div>
            {primaryMap && (
              <div className="mt-1 flex flex-wrap items-center gap-x-3 gap-y-1 font-mono text-xs text-subtle">
                <span>{primaryMap.address}</span>
                {pw && (
                  <button
                    type="button"
                    onClick={() => copyText("pw", pw, "join password")}
                    className="inline-flex items-center gap-1 text-muted hover:text-fg"
                  >
                    {copiedKey === "pw" ? <Check className="h-3 w-3" /> : <Copy className="h-3 w-3" />}
                    password {pw}
                  </button>
                )}
              </div>
            )}
          </div>
          <div className="flex flex-wrap items-center gap-2">
            {primaryMap && primaryMap.state === "online" && (
              hasPack ? (
                <>
                  <LinkButton
                    variant="primary"
                    href={fastJoin(primaryMap)}
                    title="Launches patched ARK (No BattlEye) or switches maps if already running"
                  >
                    <Play className="h-3.5 w-3.5 fill-current" />
                    Join {primaryMap.title}
                  </LinkButton>
                  <LinkButton href={steamLink(primaryMap)} title="Connect through Steam (works with ARK closed or open)">
                    Steam
                  </LinkButton>
                </>
              ) : (
                <>
                  <LinkButton
                    variant="primary"
                    href={steamLink(primaryMap)}
                    title="Connect through Steam without installing anything"
                  >
                    <Play className="h-3.5 w-3.5 fill-current" />
                    Join via Steam
                  </LinkButton>
                  <Button
                    onClick={() => copyText("primary-addr", steamQueryAddr(primaryMap), "Steam Favorites address")}
                    title="Copy IPv4:QueryPort for Steam → View → Game Servers → Favorites"
                  >
                    {copiedKey === "primary-addr" ? <Check className="h-3.5 w-3.5" /> : <Copy className="h-3.5 w-3.5" />}
                    Copy address
                  </Button>
                </>
              )
            )}
            {clientInfo?.available && (
              <Button aria-expanded={showPack} onClick={() => setShowPack((v) => !v)}>
                <Download className="h-3.5 w-3.5" />
                JonsPatch
              </Button>
            )}
            {status.me.owner && (
              <Button aria-expanded={showInvite} onClick={() => setShowInvite((v) => !v)}>
                <UserPlus className="h-3.5 w-3.5" />
                Invite
              </Button>
            )}
          </div>
        </div>

        {showPack && clientInfo?.available && (
          <div className="space-y-2.5 border-t border-line px-4 py-3 text-xs">
            <div className="flex flex-wrap items-center justify-between gap-3">
              <div className="min-w-0 space-y-1">
                <p className="text-fg-2">
                  One-time loader (<span className="font-mono">d3d11.dll</span> v{clientInfo.loader_version ?? 1},{" "}
                  {clientInfo.size_mb?.toFixed(2)} MB): install once, never reinstall again. Signed updates
                  {clientInfo.payload ? ` (active v${clientInfo.payload.version}${clientInfo.payload.note ? ` — ${clientInfo.payload.note}` : ""})` : ""}{" "}
                  hot-reload automatically in-game within ~5 seconds with zero disconnect or restart.
                </p>
                {clientInfo.sha256 && <p className="truncate font-mono text-[11px] text-subtle">Loader SHA-256 {clientInfo.sha256}</p>}
                <label className="inline-flex cursor-pointer items-center gap-2 pt-1 text-fg-2">
                  <Switch checked={hasPack} onChange={toggleHasPack} label="JonsPatch installed on this PC" />
                  <span>JonsPatch loader installed on this PC (use 1-click Join)</span>
                </label>
              </div>
              <div className="flex items-center gap-2">
                <LinkButton variant="primary" href="/api/client/jonspatch.zip" onClick={() => toggleHasPack(true)}>
                  <Download className="h-3.5 w-3.5" />
                  Download Loader (JonsPatch.zip)
                </LinkButton>
                <LinkButton variant="ghost" href="/api/client/dll" onClick={() => toggleHasPack(true)}>
                  d3d11.dll only
                </LinkButton>
              </div>
            </div>
            {clientInfo.players && clientInfo.players.length > 0 && (
              <div className="border-t border-line pt-2 space-y-1">
                <div className="text-[11px] font-medium text-subtle">
                  Player payload versions{latestPayloadVer > 0 ? ` (latest v${latestPayloadVer})` : ""}
                </div>
                <div className="divide-y divide-line rounded border border-line bg-bg/50">
                  {clientInfo.players.map((p) => {
                    const who = p.player || p.machine || "Unknown";
                    const behind = latestPayloadVer > 0 && p.payload_version < latestPayloadVer;
                    const warn = p.event === "rollback" || p.event === "refused" || behind;
                    const state =
                      p.event === "rollback"
                        ? "rolled back"
                        : p.event === "refused"
                          ? "refused bad signature"
                          : !behind
                            ? "up to date"
                            : p.online_map
                              ? `behind v${latestPayloadVer} · reloading (~5 s)`
                              : `behind v${latestPayloadVer}`;
                    return (
                      <div key={`${p.player}-${p.machine}`} className="flex flex-wrap items-center justify-between gap-2 px-3 py-1.5 text-[11px]">
                        <span className="text-fg">
                          {who}
                          {p.online_map ? <span className="text-muted"> · on {p.online_map}</span> : null}
                        </span>
                        <span className={`font-mono ${warn ? "text-amber-300" : "text-fg-2"}`}>
                          v{p.payload_version} · {state}
                        </span>
                      </div>
                    );
                  })}
                </div>
              </div>
            )}
          </div>
        )}

        {showInvite && status.me.owner && (
          <form onSubmit={approveFriend} className="flex flex-wrap items-center gap-2 border-t border-line px-4 py-3">
            <Input
              type="email"
              value={inviteEmail}
              onChange={(e) => setInviteEmail(e.target.value)}
              placeholder="friend@gmail.com"
              className="min-w-[200px] flex-1"
            />
            <Button type="submit" variant="primary">
              Approve
            </Button>
            <Button
              variant="ghost"
              onClick={() =>
                copyText(
                  "invite",
                  `Join our ARK server: ${window.location.origin} (sign in with Google; server password: ${pw || "none"})`,
                  "invite message",
                )
              }
            >
              Copy invite message
            </Button>
          </form>
        )}
      </Card>

      {activeJobs.length > 0 && (
        <Card className="divide-y divide-line">
          {activeJobs.map((j) => (
            <div key={j.id} className="flex items-center gap-2.5 px-4 py-2.5 text-xs">
              {j.running ? <Loader2 className="h-3.5 w-3.5 shrink-0 animate-spin text-amber-300" /> : null}
              <div className="min-w-0">
                <div className="text-fg">
                  {j.name}
                  <span className="text-subtle"> · {j.running ? "running" : "failed"} · {j.by}</span>
                </div>
                {j.log.length > 0 && <div className="truncate font-mono text-[11px] text-subtle">{j.log[j.log.length - 1]}</div>}
              </div>
            </div>
          ))}
        </Card>
      )}

      <Card className="overflow-hidden">
        <CardHeader
          title="Maps"
          description="Start a map when someone wants to play there; everything travels between running maps."
          actions={
            <>
              {running.length < status.maps.length && (
                <Button size="sm" disabled={busyAll || !status.installed} onClick={() => void runClusterAction("start-all", "Starting every map")}>
                  Start all
                </Button>
              )}
              {running.length > 0 && (
                <>
                  <Button size="sm" disabled={busyAll} onClick={() => void runClusterAction("restart-running", "Restarting running maps")}>
                    Restart running
                  </Button>
                  <Button size="sm" variant="danger" disabled={busyAll} onClick={() => void runClusterAction("stop-all", "Stopping every map")}>
                    Stop all
                  </Button>
                </>
              )}
            </>
          }
        />
        <div className="divide-y divide-line">
          {status.maps.map((m) => {
            const open = expandedMap === m.map;
            const busy = busyMap(m.map);
            const ovCount = Object.keys(cfg?.map_settings?.[m.map] || {}).length;
            const mapLog = logs?.server.find((x) => x.map === m.title)?.lines || [];
            const conLines = consoleLogs[m.map] || [];
            const needConfirmStop = confirmStop === `${m.map}:stop`;
            const needConfirmRestart = confirmStop === `${m.map}:restart`;
            const behindCount =
              latestPayloadVer > 0
                ? m.players.filter((pl) => {
                    const cp = playerVersions.get(pl.name.toLowerCase());
                    return cp && cp.payload_version > 0 && cp.payload_version < latestPayloadVer;
                  }).length
                : 0;

            return (
              <div key={m.map}>
                <div
                  onClick={() => setExpandedMap(open ? null : m.map)}
                  className="flex cursor-pointer items-center justify-between gap-3 px-4 py-3 transition-colors hover:bg-hover/50"
                >
                  <div className="flex min-w-0 items-center gap-3">
                    {open ? (
                      <ChevronDown className="h-4 w-4 shrink-0 text-subtle" />
                    ) : (
                      <ChevronRight className="h-4 w-4 shrink-0 text-subtle" />
                    )}
                    <MapThumb map={m.map} title={m.title} />
                    <div className="min-w-0">
                      <div className="truncate text-sm font-medium text-fg">{m.title}</div>
                      <div className="mt-0.5 flex flex-wrap items-center gap-x-2 text-xs text-muted">
                        <MapState state={m.state} />
                        {m.state !== "stopped" && <span>· {m.players.length} playing</span>}
                        {behindCount > 0 && (
                          <span className="text-amber-300">
                            · {behindCount} behind v{latestPayloadVer}
                          </span>
                        )}
                        {m.stats && (
                          <span className="hidden sm:inline">
                            · {formatGb(m.stats.ram_mb)} · CPU {m.stats.cpu_percent.toFixed(0)}% · up {durSec(m.stats.uptime_s)}
                          </span>
                        )}
                        {ovCount > 0 && (
                          <span>
                            · {ovCount} own setting{ovCount > 1 ? "s" : ""}
                          </span>
                        )}
                      </div>
                    </div>
                  </div>

                  <div className="flex shrink-0 items-center gap-1.5" onClick={(e) => e.stopPropagation()}>
                    {m.state === "online" && (
                      <LinkButton
                        size="sm"
                        href={joinLink(m)}
                        title={hasPack ? "1-click patched join / live map switch" : "Connect through Steam"}
                        className="hidden sm:inline-flex"
                      >
                        Join
                      </LinkButton>
                    )}
                    {m.state === "stopped" ? (
                      <Button size="sm" variant="primary" disabled={busy || !status.installed} onClick={() => void runMapAction(m, "start")}>
                        <Play className="h-3 w-3 fill-current" />
                        Start
                      </Button>
                    ) : (
                      <Button
                        size="sm"
                        variant={needConfirmStop ? "danger-solid" : "danger"}
                        disabled={busy}
                        onClick={() => void runMapAction(m, "stop")}
                      >
                        <Square className="h-3 w-3 fill-current" />
                        {needConfirmStop ? `Kick ${m.players.length} and stop` : "Stop"}
                      </Button>
                    )}
                  </div>
                </div>

                {open && (
                  <div className="space-y-3 border-t border-line bg-surface-2 px-4 pb-4 pt-3">
                    <div className="flex flex-wrap items-center gap-1.5">
                      {m.state === "online" && (
                        <>
                          <LinkButton size="sm" href={steamLink(m)} title="Connect through Steam">
                            Steam
                          </LinkButton>
                          <Button size="sm" onClick={() => void runMapAction(m, "save")}>
                            <Save className="h-3 w-3" />
                            Save world
                          </Button>
                          <Button
                            size="sm"
                            onClick={() =>
                              void track(`Wiping wild dinos on ${m.title}…`, () => post("/api/console", { text: "DestroyWildDinos", map: m.map }), `Wiped wild dinos on ${m.title}`)
                            }
                          >
                            Wipe wild dinos
                          </Button>
                        </>
                      )}
                      {m.state !== "stopped" && (
                        <Button
                          size="sm"
                          variant={needConfirmRestart ? "warn-solid" : "secondary"}
                          disabled={busy}
                          onClick={() => void runMapAction(m, "restart")}
                        >
                          <RotateCw className="h-3 w-3" />
                          {needConfirmRestart ? `Restart with ${m.players.length} on` : "Restart"}
                        </Button>
                      )}
                      <Button size="sm" onClick={() => copyText(m.map, steamQueryAddr(m), "Steam Favorites address")} className="font-mono">
                        {copiedKey === m.map ? <Check className="h-3 w-3" /> : <Copy className="h-3 w-3" />}
                        {steamQueryAddr(m)}
                      </Button>
                      <Button size="sm" onClick={() => onJumpMapOverrides(m.map)}>
                        <SlidersHorizontal className="h-3 w-3" />
                        Settings for this map{ovCount ? ` (${ovCount})` : ""}
                      </Button>
                    </div>
                    {m.players.length > 0 && (
                      <div className="space-y-1 text-xs">
                        <div className="text-muted">
                          Playing{latestPayloadVer > 0 ? ` · latest client v${latestPayloadVer}` : ""}
                        </div>
                        <div className="divide-y divide-line rounded-md border border-line bg-bg/60">
                          {m.players.map((pl) => {
                            const cp = playerVersions.get(pl.name.toLowerCase());
                            const ver = cp?.payload_version ?? 0;
                            const behind = latestPayloadVer > 0 && ver > 0 && ver < latestPayloadVer;
                            const warn = cp?.event === "rollback" || cp?.event === "refused" || behind;
                            const verLabel =
                              !cp || ver === 0
                                ? "stock client"
                                : cp.event === "rollback"
                                  ? `v${ver} · rolled back`
                                  : behind
                                    ? `v${ver} · behind v${latestPayloadVer}`
                                    : `v${ver} · current`;
                            return (
                              <div key={pl.id || pl.name} className="flex items-center justify-between gap-3 px-3 py-1.5">
                                <span className="truncate text-fg">{pl.name}</span>
                                <span className={`shrink-0 font-mono text-[11px] ${warn ? "text-amber-300" : "text-muted"}`}>
                                  {verLabel}
                                </span>
                              </div>
                            );
                          })}
                        </div>
                      </div>
                    )}

                    {status.me.console && m.state === "online" && (
                      <div className="overflow-hidden rounded-md border border-line bg-bg">
                        <div className="border-b border-line px-3 py-1.5 text-xs text-muted">Admin console · {m.title}</div>
                        <pre className="max-h-44 overflow-y-auto whitespace-pre-wrap p-3 font-mono text-xs text-fg-2">
                          {conLines.length > 0 ? conLines.join("\n") : "Type an admin command, e.g. ListPlayers or SetTimeOfDay 12:00."}
                        </pre>
                        <form
                          onSubmit={(e) => {
                            e.preventDefault();
                            void runRcon(m.map, consoleInputs[m.map] || "");
                          }}
                          className="flex border-t border-line"
                        >
                          <input
                            value={consoleInputs[m.map] || ""}
                            onChange={(e) => setConsoleInputs((p) => ({ ...p, [m.map]: e.target.value }))}
                            placeholder="Command"
                            aria-label="Admin command"
                            className="flex-1 bg-transparent px-3 py-2 font-mono text-xs text-fg placeholder:text-subtle focus:outline-none"
                          />
                          <button type="submit" className="border-l border-line px-4 text-xs font-medium text-fg-2 hover:bg-hover">
                            Run
                          </button>
                        </form>
                      </div>
                    )}

                    {m.state !== "stopped" && (
                      <details className="text-xs">
                        <summary className="cursor-pointer text-muted hover:text-fg">Server log ({mapLog.length} lines)</summary>
                        <pre className="mt-2 max-h-48 overflow-auto whitespace-pre-wrap rounded-md border border-line bg-bg p-2.5 font-mono text-[11px] text-muted">
                          {mapLog.length > 0 ? mapLog.slice(-50).join("\n") : "(waiting for server output…)"}
                        </pre>
                      </details>
                    )}
                  </div>
                )}
              </div>
            );
          })}
        </div>
      </Card>
    </div>
  );
}
