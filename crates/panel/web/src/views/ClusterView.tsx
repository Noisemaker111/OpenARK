import { useState } from "react";
import {
  Play,
  Square,
  RotateCw,
  Save,
  Copy,
  Download,
  UserPlus,
  Terminal,
  ChevronDown,
  ChevronRight,
  ExternalLink,
  SlidersHorizontal,
  Sparkles,
  Check,
} from "lucide-react";
import type { ClientInfo, JobInfo, LogsResp, MapStatus, SettingsResp, StatusResp } from "../lib/types";
import { durSec, formatGb, post } from "../lib/api";
import { MapThumb } from "../components/ArkIcon";

interface Props {
  status: StatusResp;
  cfg: SettingsResp | null;
  clientInfo: ClientInfo | null;
  logs: LogsResp | null;
  onRefresh: () => Promise<void>;
  onRefreshSettings: () => Promise<void>;
  onToast: (msg: string, bad?: boolean) => void;
  onJumpMapOverrides: (map: string) => void;
  expandedMap: string | null;
  setExpandedMap: (map: string | null) => void;
}

export function ClusterView({
  status,
  cfg,
  clientInfo,
  logs,
  onRefresh,
  onRefreshSettings,
  onToast,
  onJumpMapOverrides,
  expandedMap,
  setExpandedMap,
}: Props) {
  const [showPack, setShowPack] = useState(false);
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
  const pw = status.join.password || "";
  const steamLink = (m: MapStatus) => (pw ? `${m.steam}/${encodeURIComponent(pw)}` : m.steam);

  const copyText = (key: string, val: string, label: string) => {
    navigator.clipboard.writeText(val).then(() => {
      setCopiedKey(key);
      onToast(`Copied ${label}`);
      setTimeout(() => setCopiedKey(null), 1600);
    });
  };

  const runMapAction = async (m: MapStatus, what: string) => {
    if ((what === "stop" || what === "restart") && m.players.length > 0 && confirmStop !== `${m.map}:${what}`) {
      setConfirmStop(`${m.map}:${what}`);
      return;
    }
    setConfirmStop(null);
    try {
      const r = await post<{ reply?: string }>(`/api/map/${m.map}/${what}`);
      onToast(r.reply ? `${m.title}: ${r.reply}` : `${what[0].toUpperCase() + what.slice(1)} ${m.title}`);
      await onRefresh();
    } catch (e: any) {
      onToast(e.message, true);
    }
  };

  const runClusterAction = async (what: string) => {
    try {
      await post(`/api/cluster/${what}`);
      onToast(`Started: ${what.replace(/-/g, " ")}`);
      await onRefresh();
    } catch (e: any) {
      onToast(e.message, true);
    }
  };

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
    if (!em.includes("@")) return onToast("Enter a valid Gmail address", true);
    const list = [...(cfg?.friend_emails || [])];
    if (!list.includes(em)) list.push(em);
    try {
      await post("/api/access", { friend_emails: list });
      setInviteEmail("");
      setShowInvite(false);
      await onRefreshSettings();
      onToast(`Approved ${em}`);
    } catch (err: any) {
      onToast(err.message, true);
    }
  };

  const activeJobs = status.jobs.filter((j: JobInfo) => j.running || !j.ok);

  return (
    <div className="space-y-4">
      {/* Compact Quick-Join & Action Bar */}
      <div className="bg-[#10151c] border border-[#212b38] rounded-lg p-3.5">
        <div className="flex flex-wrap items-center justify-between gap-3">
          <div className="flex items-center gap-3 min-w-0">
            <span className="relative flex h-2.5 w-2.5 shrink-0">
              {online.length > 0 && (
                <span className="animate-ping absolute inline-flex h-full w-full rounded-full bg-emerald-400 opacity-60" />
              )}
              <span
                className={`relative inline-flex rounded-full h-2.5 w-2.5 ${
                  online.length > 0 ? "bg-emerald-400" : "bg-[#5e6d80]"
                }`}
              />
            </span>
            <div className="min-w-0">
              <div className="flex items-center gap-2 flex-wrap">
                <span className="font-semibold text-[#e6edf3] text-sm">
                  {status.join.name} Cluster
                </span>
                <span className="text-xs font-mono text-[#8b99ab]">
                  {running.length}/{status.maps.length} maps · {totalPlayers} playing · CPU {totalCpu.toFixed(0)}% · {formatGb(totalRam)}
                </span>
              </div>
              {primaryMap && (
                <div className="flex items-center gap-2 mt-0.5 text-xs font-mono text-[#6d7e93] flex-wrap">
                  <span>{primaryMap.title}: {primaryMap.address}</span>
                  {pw && (
                    <button
                      type="button"
                      onClick={() => copyText("pw", pw, "join password")}
                      className="inline-flex items-center gap-1 text-cyan-400 hover:text-cyan-300"
                    >
                      {copiedKey === "pw" ? <Check className="w-3 h-3" /> : <Copy className="w-3 h-3" />}
                      pw: {pw}
                    </button>
                  )}
                </div>
              )}
            </div>
          </div>

          <div className="flex items-center gap-2 flex-wrap">
            {primaryMap && primaryMap.state === "online" && (
              <a
                href={steamLink(primaryMap)}
                className="inline-flex items-center gap-1.5 px-3 py-1.5 rounded-md bg-cyan-400 text-[#090c10] font-semibold text-xs hover:bg-cyan-300 transition-colors"
              >
                <Play className="w-3.5 h-3.5 fill-current" />
                Join {primaryMap.title}
              </a>
            )}
            {clientInfo?.available && (
              <button
                type="button"
                onClick={() => setShowPack((v) => !v)}
                className={`inline-flex items-center gap-1.5 px-2.5 py-1.5 rounded-md border text-xs font-medium transition-colors ${
                  showPack
                    ? "border-cyan-400/60 bg-cyan-400/10 text-cyan-300"
                    : "border-[#263242] bg-[#151c25] text-[#cdd7e3] hover:border-[#37475c]"
                }`}
              >
                <Download className="w-3.5 h-3.5" />
                Client Speedup ({clientInfo.size_mb?.toFixed(1)} MB)
              </button>
            )}
            {status.me.owner && (
              <button
                type="button"
                onClick={() => setShowInvite((v) => !v)}
                className={`inline-flex items-center gap-1.5 px-2.5 py-1.5 rounded-md border text-xs font-medium transition-colors ${
                  showInvite
                    ? "border-cyan-400/60 bg-cyan-400/10 text-cyan-300"
                    : "border-[#263242] bg-[#151c25] text-[#cdd7e3] hover:border-[#37475c]"
                }`}
              >
                <UserPlus className="w-3.5 h-3.5" />
                Invite
              </button>
            )}
          </div>
        </div>

        {/* Inline Client Speedup Pack Drawer */}
        {showPack && clientInfo?.available && (
          <div className="mt-3 pt-3 border-t border-[#1e2734] flex flex-wrap items-center justify-between gap-3 text-xs">
            <div className="space-y-1 min-w-0">
              <div className="text-[#cdd7e3]">
                Optional Windows patch (<span className="font-mono text-cyan-300">d3d11.dll</span>) — 2.16× base FPS, zero modified game files, No-BattlEye launch. Run <span className="font-mono">Uninstall-ARK-Speedup.bat</span> to revert anytime.
              </div>
              {clientInfo.sha256 && (
                <div className="font-mono text-[11px] text-[#5e6d80] truncate">
                  SHA-256: {clientInfo.sha256}
                </div>
              )}
            </div>
            <div className="flex items-center gap-2 shrink-0">
              <a
                href="/api/client/pack.zip"
                className="inline-flex items-center gap-1.5 px-3 py-1.5 rounded-md bg-cyan-400 text-[#090c10] font-semibold hover:bg-cyan-300"
              >
                <Download className="w-3.5 h-3.5" />
                Download 1-Click ZIP
              </a>
              <a
                href="/api/client/dll"
                className="inline-flex items-center gap-1 px-2.5 py-1.5 rounded-md border border-[#263242] text-[#8b99ab] hover:text-[#e6edf3]"
              >
                DLL only
              </a>
            </div>
          </div>
        )}

        {/* Inline Owner Friend Invite Drawer */}
        {showInvite && status.me.owner && (
          <form onSubmit={approveFriend} className="mt-3 pt-3 border-t border-[#1e2734] flex flex-wrap items-center gap-2">
            <input
              type="email"
              value={inviteEmail}
              onChange={(e) => setInviteEmail(e.target.value)}
              placeholder="friend@gmail.com"
              className="flex-1 min-w-[200px] bg-[#0b0e12] border border-[#263242] rounded-md px-3 py-1.5 text-xs text-[#e6edf3] placeholder-[#5e6d80] focus:border-cyan-400 focus:outline-none"
            />
            <button
              type="submit"
              className="px-3 py-1.5 rounded-md bg-cyan-400 text-[#090c10] font-semibold text-xs hover:bg-cyan-300"
            >
              Approve Google login
            </button>
            <button
              type="button"
              onClick={() =>
                copyText(
                  "invite",
                  `Join our ARK server: ${window.location.origin} (sign in with Google; server password: ${pw || "none"})`,
                  "invite message",
                )
              }
              className="px-2.5 py-1.5 rounded-md border border-[#263242] text-xs text-[#cdd7e3] hover:border-[#37475c]"
            >
              Copy invite link
            </button>
          </form>
        )}
      </div>

      {/* Active Jobs Strip */}
      {activeJobs.length > 0 && (
        <div className="space-y-2">
          {activeJobs.map((j) => (
            <div
              key={j.id}
              className={`bg-[#10151c] border rounded-lg px-3.5 py-2.5 text-xs ${
                j.running
                  ? "border-amber-500/40"
                  : j.ok
                    ? "border-emerald-500/40"
                    : "border-red-500/40"
              }`}
            >
              <div className="flex items-center justify-between gap-2">
                <span className="font-medium text-[#e6edf3]">
                  {j.name} <span className="text-[#6d7e93] font-mono">· {j.running ? "running" : j.ok ? "done" : "failed"} · {j.by}</span>
                </span>
              </div>
              {j.log.length > 0 && (
                <div className="font-mono text-[11px] text-[#8b99ab] mt-1 truncate">
                  {j.log[j.log.length - 1]}
                </div>
              )}
            </div>
          ))}
        </div>
      )}

      {/* Map List Header + Bulk Actions */}
      <div className="flex items-center justify-between gap-2 flex-wrap pt-1">
        <div className="text-xs font-mono uppercase tracking-wider text-[#6d7e93]">
          Cluster Maps ({status.maps.length})
        </div>
        <div className="flex items-center gap-1.5">
          {running.length < status.maps.length && (
            <button
              type="button"
              disabled={busyAll || !status.installed}
              onClick={() => runClusterAction("start-all")}
              className="px-2.5 py-1 rounded border border-[#263242] bg-[#10151c] text-xs text-[#cdd7e3] hover:border-[#37475c] disabled:opacity-40"
            >
              Start all
            </button>
          )}
          {running.length > 0 && (
            <>
              <button
                type="button"
                disabled={busyAll}
                onClick={() => runClusterAction("restart-running")}
                className="px-2.5 py-1 rounded border border-[#263242] bg-[#10151c] text-xs text-[#8b99ab] hover:text-[#e6edf3] disabled:opacity-40"
              >
                Restart running
              </button>
              <button
                type="button"
                disabled={busyAll}
                onClick={() => runClusterAction("stop-all")}
                className="px-2.5 py-1 rounded border border-red-500/30 bg-[#10151c] text-xs text-red-400 hover:bg-red-500/10 disabled:opacity-40"
              >
                Stop all
              </button>
            </>
          )}
        </div>
      </div>

      {/* Pyrodactyl-style Operational Map Rows */}
      <div className="bg-[#10151c] border border-[#212b38] rounded-lg divide-y divide-[#1a222d] overflow-hidden">
        {status.maps.map((m) => {
          const open = expandedMap === m.map;
          const busy = busyMap(m.map);
          const ovCount = Object.keys(cfg?.map_settings?.[m.map] || {}).length;
          const mapLog = logs?.server.find((x) => x.map === m.title)?.lines || [];
          const conLines = consoleLogs[m.map] || [];
          const needConfirmStop = confirmStop === `${m.map}:stop`;
          const needConfirmRestart = confirmStop === `${m.map}:restart`;

          return (
            <div key={m.map}>
              <div
                onClick={() => setExpandedMap(open ? null : m.map)}
                className="px-3.5 py-3 flex items-center justify-between gap-3 hover:bg-[#141b24] cursor-pointer transition-colors"
              >
                <div className="flex items-center gap-3 min-w-0">
                  {open ? (
                    <ChevronDown className="w-4 h-4 text-[#6d7e93] shrink-0" />
                  ) : (
                    <ChevronRight className="w-4 h-4 text-[#6d7e93] shrink-0" />
                  )}
                  <MapThumb map={m.map} title={m.title} online={m.state === "online"} />
                  <div className="min-w-0">
                    <div className="flex items-center gap-2 flex-wrap">
                      <span className="font-semibold text-[#e6edf3] text-sm truncate">{m.title}</span>
                      <span
                        className={`inline-flex items-center gap-1.5 text-[11px] font-mono px-1.5 py-0.5 rounded ${
                          m.state === "online"
                            ? "bg-emerald-500/15 text-emerald-400"
                            : m.state === "starting"
                              ? "bg-amber-500/15 text-amber-400"
                              : "bg-[#19212c] text-[#6d7e93]"
                        }`}
                      >
                        <span
                          className={`w-1.5 h-1.5 rounded-full ${
                            m.state === "online"
                              ? "bg-emerald-400"
                              : m.state === "starting"
                                ? "bg-amber-400 animate-pulse"
                                : "bg-[#5e6d80]"
                          }`}
                        />
                        {m.state === "online" ? "Online" : m.state === "starting" ? "Loading" : "Offline"}
                      </span>
                      {ovCount > 0 && (
                        <span className="text-[11px] font-mono px-1.5 py-0.5 rounded bg-cyan-400/10 text-cyan-300">
                          {ovCount} override{ovCount > 1 ? "s" : ""}
                        </span>
                      )}
                    </div>
                    <div className="flex items-center gap-3 mt-1 text-xs font-mono text-[#7c8c9e] flex-wrap">
                      <span>{m.players.length} playing</span>
                      {m.stats && (
                        <>
                          <span>{formatGb(m.stats.ram_mb)}</span>
                          <span className="inline-flex items-center gap-1.5">
                            CPU {m.stats.cpu_percent.toFixed(0)}%
                            <span className="w-12 h-1.5 rounded-full bg-[#1d2633] overflow-hidden inline-block">
                              <span
                                className="block h-full bg-cyan-400/80"
                                style={{ width: `${Math.min(100, m.stats.cpu_percent)}%` }}
                              />
                            </span>
                          </span>
                          <span>up {durSec(m.stats.uptime_s)}</span>
                        </>
                      )}
                      <span className="hidden sm:inline text-[#5e6d80]">{m.address}</span>
                    </div>
                  </div>
                </div>

                <div
                  className="flex items-center gap-1.5 shrink-0"
                  onClick={(e) => e.stopPropagation()}
                >
                  {m.state === "online" && (
                    <a
                      href={steamLink(m)}
                      className="hidden sm:inline-flex items-center gap-1 px-2.5 py-1.5 rounded-md border border-[#263242] bg-[#151c25] text-xs text-cyan-300 hover:border-cyan-400/60"
                    >
                      <ExternalLink className="w-3 h-3" />
                      Join
                    </a>
                  )}
                  {m.state === "stopped" ? (
                    <button
                      type="button"
                      disabled={busy || !status.installed}
                      onClick={() => runMapAction(m, "start")}
                      className="inline-flex items-center gap-1.5 px-3 py-1.5 rounded-md bg-cyan-400 text-[#090c10] font-semibold text-xs hover:bg-cyan-300 disabled:opacity-40"
                    >
                      <Play className="w-3 h-3 fill-current" />
                      Start
                    </button>
                  ) : (
                    <button
                      type="button"
                      disabled={busy}
                      onClick={() => runMapAction(m, "stop")}
                      className={`inline-flex items-center gap-1.5 px-2.5 py-1.5 rounded-md border text-xs font-medium disabled:opacity-40 ${
                        needConfirmStop
                          ? "bg-red-500 border-red-500 text-white"
                          : "border-red-500/40 text-red-400 hover:bg-red-500/10"
                      }`}
                    >
                      <Square className="w-3 h-3 fill-current" />
                      {needConfirmStop ? `Kick ${m.players.length}?` : "Stop"}
                    </button>
                  )}
                </div>
              </div>

              {/* Expanded Operational Console + Logs + Map Actions */}
              {open && (
                <div className="px-4 pb-4 pt-2 bg-[#0c1016] border-t border-[#1a222d] space-y-3">
                  <div className="flex items-center justify-between gap-2 flex-wrap">
                    <div className="flex items-center gap-1.5 flex-wrap">
                      {m.state === "online" && (
                        <>
                          <button
                            type="button"
                            onClick={() => runMapAction(m, "save")}
                            className="inline-flex items-center gap-1 px-2.5 py-1 rounded border border-[#263242] bg-[#131922] text-xs text-[#cdd7e3] hover:border-[#37475c]"
                          >
                            <Save className="w-3 h-3" />
                            SaveWorld
                          </button>
                          <button
                            type="button"
                            onClick={() => runRcon(m.map, "DestroyWildDinos")}
                            className="inline-flex items-center gap-1 px-2.5 py-1 rounded border border-[#263242] bg-[#131922] text-xs text-amber-300 hover:border-amber-400/50"
                          >
                            <Sparkles className="w-3 h-3" />
                            Wipe wild dinos
                          </button>
                        </>
                      )}
                      {m.state !== "stopped" && (
                        <button
                          type="button"
                          disabled={busy}
                          onClick={() => runMapAction(m, "restart")}
                          className={`inline-flex items-center gap-1 px-2.5 py-1 rounded border text-xs disabled:opacity-40 ${
                            needConfirmRestart
                              ? "bg-amber-500 border-amber-500 text-[#090c10] font-semibold"
                              : "border-[#263242] bg-[#131922] text-[#cdd7e3] hover:border-[#37475c]"
                          }`}
                        >
                          <RotateCw className="w-3 h-3" />
                          {needConfirmRestart ? `Confirm restart (${m.players.length} on)` : "Restart"}
                        </button>
                      )}
                      <button
                        type="button"
                        onClick={() => copyText(m.map, m.address, m.address)}
                        className="inline-flex items-center gap-1 px-2.5 py-1 rounded border border-[#263242] bg-[#131922] text-xs font-mono text-[#8b99ab] hover:text-[#e6edf3]"
                      >
                        <Copy className="w-3 h-3" />
                        {m.address}
                      </button>
                      <button
                        type="button"
                        onClick={() => onJumpMapOverrides(m.map)}
                        className="inline-flex items-center gap-1 px-2.5 py-1 rounded border border-[#263242] bg-[#131922] text-xs text-cyan-300 hover:border-cyan-400/50"
                      >
                        <SlidersHorizontal className="w-3 h-3" />
                        Per-map overrides{ovCount ? ` (${ovCount})` : ""}
                      </button>
                    </div>
                    {m.players.length > 0 && (
                      <div className="text-xs text-[#8b99ab]">
                        Online: <span className="text-[#e6edf3]">{m.players.map((p) => p.name).join(", ")}</span>
                      </div>
                    )}
                  </div>

                  {/* Live RCON Terminal */}
                  {status.me.console && m.state === "online" && (
                    <div className="border border-[#212b38] rounded-md bg-[#080b0f] overflow-hidden">
                      <div className="px-3 py-1.5 bg-[#10151c] border-b border-[#1c2531] flex items-center justify-between text-[11px] font-mono text-[#6d7e93]">
                        <span className="inline-flex items-center gap-1.5">
                          <Terminal className="w-3 h-3 text-cyan-400" />
                          RCON Console · {m.title}
                        </span>
                        <span>ListPlayers · SetTimeOfDay 12:00 · DestroyWildDinos</span>
                      </div>
                      <pre className="p-3 max-h-44 overflow-y-auto font-mono text-xs text-[#a9b8ca] whitespace-pre-wrap">
                        {conLines.length > 0
                          ? conLines.join("\n")
                          : "Ready. Type an admin command below or click SaveWorld / Wipe wild dinos."}
                      </pre>
                      <form
                        onSubmit={(e) => {
                          e.preventDefault();
                          runRcon(m.map, consoleInputs[m.map] || "");
                        }}
                        className="flex border-t border-[#1c2531]"
                      >
                        <input
                          value={consoleInputs[m.map] || ""}
                          onChange={(e) => setConsoleInputs((p) => ({ ...p, [m.map]: e.target.value }))}
                          placeholder="Enter RCON command…"
                          className="flex-1 bg-transparent px-3 py-2 font-mono text-xs text-[#e6edf3] placeholder-[#4f5d6f] focus:outline-none"
                        />
                        <button
                          type="submit"
                          className="px-3.5 py-2 border-l border-[#1c2531] text-xs font-medium text-cyan-400 hover:bg-[#141c27]"
                        >
                          Run
                        </button>
                      </form>
                    </div>
                  )}

                  {/* Server Log Tail */}
                  {m.state !== "stopped" && (
                    <details className="text-xs">
                      <summary className="cursor-pointer text-[#6d7e93] hover:text-[#cdd7e3] font-mono">
                        Server log ({mapLog.length} lines)
                      </summary>
                      <pre className="mt-2 p-2.5 rounded-md border border-[#1e2734] bg-[#080b0f] max-h-48 overflow-auto font-mono text-[11px] text-[#8b99ab] whitespace-pre-wrap">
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
    </div>
  );
}
