import { useState } from "react";
import { ShieldCheck, Trash2, DownloadCloud, Check } from "lucide-react";
import type { LogsResp, SettingsResp, StatusResp } from "../lib/types";
import { post, putSettings } from "../lib/api";
import { MapThumb } from "../components/ArkIcon";

interface Props {
  status: StatusResp;
  cfg: SettingsResp;
  logs: LogsResp | null;
  onRefresh: () => Promise<void>;
  onRefreshSettings: () => Promise<void>;
  onToast: (msg: string, bad?: boolean) => void;
}

export function SystemView({
  status,
  cfg,
  logs,
  onRefresh,
  onRefreshSettings,
  onToast,
}: Props) {
  const owner = status.me.owner;
  const [newEmail, setNewEmail] = useState("");
  const [newRole, setNewRole] = useState<"friend" | "owner">("friend");
  const [sessionName, setSessionName] = useState(cfg.game.session_name);
  const [serverPw, setServerPw] = useState(cfg.game.server_password);
  const [maxPlayers, setMaxPlayers] = useState(String(cfg.game.max_players));
  const [tickRate, setTickRate] = useState(String(cfg.game.tick_rate));
  const [lowTick, setLowTick] = useState(cfg.game.low_tick_when_empty);
  const [friendsConsole, setFriendsConsole] = useState(cfg.friends_can_use_console);
  const [confirmUpdate, setConfirmUpdate] = useState(false);

  const busyAll = status.jobs.some((j) => j.running);

  const saveAccess = async (patch: Record<string, unknown>, msg: string) => {
    try {
      await post("/api/access", patch);
      await onRefreshSettings();
      onToast(msg);
    } catch (e: any) {
      onToast(e.message, true);
    }
  };

  const toggleMap = async (map: string, on: boolean) => {
    const cur = cfg.official_maps.filter((m) => m.on).map((m) => m.map);
    const next = on ? [...new Set([...cur, map])] : cur.filter((x) => x !== map);
    if (next.length === 0) return onToast("Keep at least one map in the cluster", true);
    try {
      await putSettings({ maps: next });
      await onRefreshSettings();
      await onRefresh();
      onToast(`${on ? "Added" : "Removed"} ${map}`);
    } catch (e: any) {
      onToast(e.message, true);
    }
  };

  const saveBasics = async (e: React.FormEvent) => {
    e.preventDefault();
    try {
      const r = await putSettings<{ note: string }>({
        game: {
          session_name: sessionName.trim(),
          server_password: serverPw.trim(),
          max_players: Number(maxPlayers) || 10,
          tick_rate: Number(tickRate) || 120,
          low_tick_when_empty: lowTick,
        },
        ...(owner ? { friends_can_use_console: friendsConsole } : {}),
      });
      await onRefreshSettings();
      await onRefresh();
      onToast(r.note);
    } catch (err: any) {
      onToast(err.message, true);
    }
  };

  return (
    <div className="space-y-4">
      {/* Google Access Allowlist (Owner) */}
      {owner && (
        <div className="bg-[#10151c] border border-[#212b38] rounded-lg overflow-hidden">
          <div className="px-3.5 py-2.5 border-b border-[#1c2531] flex items-center justify-between gap-2">
            <span className="inline-flex items-center gap-1.5 text-xs font-mono uppercase tracking-wider text-[#6d7e93]">
              <ShieldCheck className="w-3.5 h-3.5 text-emerald-400" />
              Google Sign-In Allowlist
            </span>
            <button
              type="button"
              onClick={() =>
                saveAccess(
                  { allow_password_login: !cfg.allow_password_login },
                  cfg.allow_password_login ? "Disabled legacy password login" : "Enabled legacy password login",
                )
              }
              className="text-[11px] font-mono text-[#8b99ab] hover:text-cyan-300"
            >
              Legacy password login: {cfg.allow_password_login ? "ON" : "OFF"}
            </button>
          </div>

          <div className="divide-y divide-[#1a222d] text-xs">
            {(cfg.owner_emails || []).map((em) => (
              <div key={em} className="px-3.5 py-2 flex items-center justify-between">
                <span className="font-mono text-[#e6edf3]">{em}</span>
                <span className="text-[11px] font-mono px-1.5 py-0.5 rounded bg-cyan-400/15 text-cyan-300">owner</span>
              </div>
            ))}
            {(cfg.friend_emails || []).map((em) => (
              <div key={em} className="px-3.5 py-2 flex items-center justify-between">
                <span className="font-mono text-[#cdd7e3]">{em}</span>
                <div className="flex items-center gap-2">
                  <span className="text-[11px] font-mono px-1.5 py-0.5 rounded bg-[#1a2330] text-[#8b99ab]">friend</span>
                  <button
                    type="button"
                    onClick={() =>
                      saveAccess(
                        { friend_emails: (cfg.friend_emails || []).filter((x) => x !== em) },
                        `Removed ${em}`,
                      )
                    }
                    className="text-[#6d7e93] hover:text-red-400"
                  >
                    <Trash2 className="w-3.5 h-3.5" />
                  </button>
                </div>
              </div>
            ))}
          </div>

          <form
            onSubmit={(e) => {
              e.preventDefault();
              const em = newEmail.trim().toLowerCase();
              if (!em.includes("@")) return onToast("Enter a valid Gmail address", true);
              if (newRole === "owner") {
                const list = [...new Set([...(cfg.owner_emails || []), em])];
                saveAccess({ owner_emails: list }, `Added owner ${em}`);
              } else {
                const list = [...new Set([...(cfg.friend_emails || []), em])];
                saveAccess({ friend_emails: list }, `Approved ${em}`);
              }
              setNewEmail("");
            }}
            className="p-3 bg-[#0c1016] border-t border-[#1c2531] flex flex-wrap gap-2"
          >
            <input
              type="email"
              value={newEmail}
              onChange={(e) => setNewEmail(e.target.value)}
              placeholder="friend@gmail.com"
              className="flex-1 min-w-[180px] bg-[#090c10] border border-[#263242] rounded px-2.5 py-1.5 text-xs text-[#e6edf3] placeholder-[#5e6d80] focus:border-cyan-400 focus:outline-none"
            />
            <select
              value={newRole}
              onChange={(e) => setNewRole(e.target.value as "friend" | "owner")}
              className="bg-[#090c10] border border-[#263242] rounded px-2 py-1.5 text-xs text-[#cdd7e3]"
            >
              <option value="friend">Friend</option>
              <option value="owner">Owner</option>
            </select>
            <button type="submit" className="px-3 py-1.5 rounded bg-cyan-400 text-[#090c10] font-semibold text-xs">
              Approve
            </button>
          </form>
        </div>
      )}

      {/* Server Basics */}
      <form onSubmit={saveBasics} className="bg-[#10151c] border border-[#212b38] rounded-lg overflow-hidden">
        <div className="px-3.5 py-2.5 border-b border-[#1c2531] flex items-center justify-between">
          <span className="text-xs font-mono uppercase tracking-wider text-[#6d7e93]">Server Basics (Needs Restart)</span>
          <button
            type="submit"
            className="inline-flex items-center gap-1 px-2.5 py-1 rounded bg-cyan-400 text-[#090c10] font-semibold text-xs hover:bg-cyan-300"
          >
            <Check className="w-3.5 h-3.5" />
            Save
          </button>
        </div>
        <div className="p-3.5 grid grid-cols-1 sm:grid-cols-2 gap-3 text-xs">
          <label className="space-y-1">
            <span className="text-[#8b99ab]">Cluster name</span>
            <input
              value={sessionName}
              onChange={(e) => setSessionName(e.target.value)}
              className="w-full bg-[#090c10] border border-[#263242] rounded px-2.5 py-1.5 text-[#e6edf3] focus:border-cyan-400 focus:outline-none"
            />
          </label>
          <label className="space-y-1">
            <span className="text-[#8b99ab]">Join password</span>
            <input
              value={serverPw}
              onChange={(e) => setServerPw(e.target.value)}
              className="w-full bg-[#090c10] border border-[#263242] rounded px-2.5 py-1.5 font-mono text-[#e6edf3] focus:border-cyan-400 focus:outline-none"
            />
          </label>
          <label className="space-y-1">
            <span className="text-[#8b99ab]">Max players / map</span>
            <input
              type="number"
              value={maxPlayers}
              onChange={(e) => setMaxPlayers(e.target.value)}
              className="w-full bg-[#090c10] border border-[#263242] rounded px-2.5 py-1.5 font-mono text-[#e6edf3] focus:border-cyan-400 focus:outline-none"
            />
          </label>
          <label className="space-y-1">
            <span className="text-[#8b99ab]">Tick rate (Hz, stock 30, ours 120)</span>
            <input
              type="number"
              value={tickRate}
              onChange={(e) => setTickRate(e.target.value)}
              className="w-full bg-[#090c10] border border-[#263242] rounded px-2.5 py-1.5 font-mono text-[#e6edf3] focus:border-cyan-400 focus:outline-none"
            />
          </label>
          <label className="flex items-center gap-2 text-[#cdd7e3]">
            <input type="checkbox" checked={lowTick} onChange={(e) => setLowTick(e.target.checked)} className="accent-cyan-400" />
            Save CPU on empty maps (3 Hz idle)
          </label>
          {owner && (
            <label className="flex items-center gap-2 text-[#cdd7e3]">
              <input
                type="checkbox"
                checked={friendsConsole}
                onChange={(e) => setFriendsConsole(e.target.checked)}
                className="accent-cyan-400"
              />
              Friends can use RCON admin console
            </label>
          )}
        </div>
      </form>

      {/* Official Maps Membership (Real Steam Artwork) */}
      <div className="bg-[#10151c] border border-[#212b38] rounded-lg overflow-hidden">
        <div className="px-3.5 py-2.5 border-b border-[#1c2531] flex items-center justify-between gap-2">
          <span className="text-xs font-mono uppercase tracking-wider text-[#6d7e93]">Official Maps (12)</span>
          <button
            type="button"
            disabled={busyAll}
            onClick={async () => {
              if (!confirmUpdate) {
                setConfirmUpdate(true);
                return;
              }
              setConfirmUpdate(false);
              try {
                await post("/api/cluster/update");
                onToast("SteamCMD server update started");
                await onRefresh();
              } catch (e: any) {
                onToast(e.message, true);
              }
            }}
            className={`inline-flex items-center gap-1.5 px-2.5 py-1 rounded border text-xs disabled:opacity-40 ${
              confirmUpdate
                ? "bg-amber-400 border-amber-400 text-[#090c10] font-semibold"
                : "border-[#263242] text-[#cdd7e3] hover:border-cyan-400/50"
            }`}
          >
            <DownloadCloud className="w-3.5 h-3.5" />
            {confirmUpdate ? "Confirm SteamCMD update" : "Update ARK server"}
          </button>
        </div>
        <div className="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 gap-2 p-3">
          {cfg.official_maps.map((m) => (
            <button
              key={m.map}
              type="button"
              onClick={() => toggleMap(m.map, !m.on)}
              className={`p-2 rounded-md border flex items-center gap-2.5 text-left transition-colors ${
                m.on
                  ? "border-cyan-400/50 bg-cyan-400/[0.06]"
                  : "border-[#1f2936] bg-[#0c1016] opacity-65 hover:opacity-100"
              }`}
            >
              <MapThumb map={m.map} title={m.title} online={m.on} />
              <div className="min-w-0">
                <div className="text-xs font-semibold text-[#e6edf3] truncate">{m.title}</div>
                <div className="text-[11px] font-mono text-[#6d7e93]">
                  {m.on ? "In cluster" : "Disabled"}
                </div>
              </div>
            </button>
          ))}
        </div>
      </div>

      {/* Activity Audit Log */}
      <div className="bg-[#10151c] border border-[#212b38] rounded-lg overflow-hidden">
        <div className="px-3.5 py-2.5 border-b border-[#1c2531] text-xs font-mono uppercase tracking-wider text-[#6d7e93]">
          Activity Log
        </div>
        <div className="max-h-64 overflow-y-auto divide-y divide-[#1a222d] text-xs font-mono">
          {!logs || logs.audit.length === 0 ? (
            <div className="px-4 py-5 text-center text-[#6d7e93]">No activity recorded yet.</div>
          ) : (
            logs.audit.slice(0, 40).map((a, i) => (
              <div key={i} className="px-3.5 py-2 flex items-baseline justify-between gap-3">
                <div className="min-w-0 truncate">
                  <span className="text-cyan-300">{a.who}</span>{" "}
                  <span className="text-[#cdd7e3]">{a.action}</span>
                </div>
                <span className="text-[11px] text-[#5e6d80] shrink-0">{a.time}</span>
              </div>
            ))
          )}
        </div>
      </div>
    </div>
  );
}
