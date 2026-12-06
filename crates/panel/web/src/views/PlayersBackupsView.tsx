import { useState } from "react";
import { Archive, RotateCcw, Trash2, Send, UserX } from "lucide-react";
import type { BackupItem, StatusResp } from "../lib/types";
import { extractWorkshopId, post } from "../lib/api";

interface Props {
  status: StatusResp;
  backups: BackupItem[];
  onRefresh: () => Promise<void>;
  onRefreshBackups: () => Promise<void>;
  onToast: (msg: string, bad?: boolean) => void;
}

export function PlayersBackupsView({
  status,
  backups,
  onRefresh,
  onRefreshBackups,
  onToast,
}: Props) {
  const [bmsg, setBmsg] = useState("");
  const [unbanId, setUnbanId] = useState("");
  const [confirmKey, setConfirmKey] = useState<string | null>(null);

  const onlineMaps = status.maps.filter((m) => m.state === "online");
  const players = onlineMaps.flatMap((m) => m.players.map((p) => ({ ...p, map: m.map, mapTitle: m.title })));
  const busyAll = status.jobs.some((j) => j.running);

  const playerAction = async (what: "kick" | "ban", id: string, name: string, map: string) => {
    const key = `${what}:${id}`;
    if (what === "ban" && confirmKey !== key) {
      setConfirmKey(key);
      return;
    }
    setConfirmKey(null);
    try {
      await post(`/api/player/${what}`, { text: id, map });
      onToast(`${what === "ban" ? "Banned" : "Kicked"} ${name}`);
      await onRefresh();
    } catch (e: any) {
      onToast(e.message, true);
    }
  };

  const backupAction = async (name: string, what: "restore" | "delete") => {
    const key = `${what}:${name}`;
    if (confirmKey !== key) {
      setConfirmKey(key);
      return;
    }
    setConfirmKey(null);
    try {
      await post(`/api/backups/${encodeURIComponent(name)}/${what}`);
      onToast(what === "restore" ? `Restoring ${name}` : `Deleted ${name}`);
      await onRefreshBackups();
      await onRefresh();
    } catch (e: any) {
      onToast(e.message, true);
    }
  };

  return (
    <div className="space-y-4">
      {/* Online Players */}
      <div className="bg-[#10151c] border border-[#212b38] rounded-lg overflow-hidden">
        <div className="px-3.5 py-2.5 border-b border-[#1c2531] flex items-center justify-between">
          <span className="text-xs font-mono uppercase tracking-wider text-[#6d7e93]">
            Online Players ({players.length})
          </span>
          <span className="text-[11px] font-mono text-[#5e6d80]">
            {onlineMaps.length} online map{onlineMaps.length === 1 ? "" : "s"}
          </span>
        </div>
        {players.length === 0 ? (
          <div className="px-4 py-6 text-center text-xs text-[#6d7e93]">Nobody online right now.</div>
        ) : (
          <div className="divide-y divide-[#1a222d]">
            {players.map((p) => (
              <div key={`${p.map}-${p.id}`} className="px-3.5 py-2.5 flex items-center justify-between gap-3">
                <div>
                  <div className="text-sm font-medium text-[#e6edf3]">{p.name}</div>
                  <div className="text-xs font-mono text-[#6d7e93]">
                    {p.mapTitle} · {p.id}
                  </div>
                </div>
                <div className="flex items-center gap-1.5">
                  <button
                    type="button"
                    onClick={() => playerAction("kick", p.id, p.name, p.map)}
                    className="px-2.5 py-1 rounded border border-[#263242] text-xs text-[#cdd7e3] hover:border-[#37475c]"
                  >
                    Kick
                  </button>
                  <button
                    type="button"
                    onClick={() => playerAction("ban", p.id, p.name, p.map)}
                    className={`px-2.5 py-1 rounded border text-xs ${
                      confirmKey === `ban:${p.id}`
                        ? "bg-red-500 border-red-500 text-white font-semibold"
                        : "border-red-500/30 text-red-400 hover:bg-red-500/10"
                    }`}
                  >
                    {confirmKey === `ban:${p.id}` ? "Confirm ban" : "Ban"}
                  </button>
                </div>
              </div>
            ))}
          </div>
        )}

        {/* Broadcast & Unban Strip */}
        <div className="p-3 bg-[#0c1016] border-t border-[#1c2531] grid grid-cols-1 md:grid-cols-2 gap-2.5">
          <form
            onSubmit={async (e) => {
              e.preventDefault();
              if (!bmsg.trim()) return;
              try {
                await post("/api/broadcast", { text: bmsg.trim() });
                setBmsg("");
                onToast("Broadcast sent");
              } catch (err: any) {
                onToast(err.message, true);
              }
            }}
            className="flex gap-1.5"
          >
            <input
              value={bmsg}
              onChange={(e) => setBmsg(e.target.value)}
              placeholder="Broadcast message to all maps…"
              className="flex-1 bg-[#090c10] border border-[#263242] rounded px-2.5 py-1.5 text-xs text-[#e6edf3] placeholder-[#5e6d80] focus:border-cyan-400 focus:outline-none"
            />
            <button
              type="submit"
              disabled={onlineMaps.length === 0}
              className="inline-flex items-center gap-1 px-2.5 py-1.5 rounded bg-[#151c25] border border-[#263242] text-xs text-cyan-300 hover:border-cyan-400/60 disabled:opacity-40"
            >
              <Send className="w-3 h-3" />
              Send
            </button>
          </form>

          <form
            onSubmit={async (e) => {
              e.preventDefault();
              const id = extractWorkshopId(unbanId);
              if (!id) return onToast("Enter a 17-digit Steam ID", true);
              try {
                await post("/api/player/unban", { text: id });
                setUnbanId("");
                onToast(`Unbanned ${id}`);
              } catch (err: any) {
                onToast(err.message, true);
              }
            }}
            className="flex gap-1.5"
          >
            <input
              value={unbanId}
              onChange={(e) => setUnbanId(e.target.value)}
              placeholder="Unban Steam ID (7656119…)"
              className="flex-1 bg-[#090c10] border border-[#263242] rounded px-2.5 py-1.5 font-mono text-xs text-[#e6edf3] placeholder-[#5e6d80] focus:border-cyan-400 focus:outline-none"
            />
            <button
              type="submit"
              className="inline-flex items-center gap-1 px-2.5 py-1.5 rounded bg-[#151c25] border border-[#263242] text-xs text-[#cdd7e3] hover:border-[#37475c]"
            >
              <UserX className="w-3 h-3" />
              Unban
            </button>
          </form>
        </div>
      </div>

      {/* Backups */}
      <div className="bg-[#10151c] border border-[#212b38] rounded-lg overflow-hidden">
        <div className="px-3.5 py-2.5 border-b border-[#1c2531] flex items-center justify-between gap-2">
          <div>
            <span className="text-xs font-mono uppercase tracking-wider text-[#6d7e93]">
              World Backups ({backups.length})
            </span>
            <span className="text-[11px] font-mono text-[#5e6d80] ml-2">Auto-prunes oldest after 10 auto backups</span>
          </div>
          <button
            type="button"
            disabled={busyAll}
            onClick={async () => {
              try {
                await post("/api/cluster/backup");
                onToast("Backup started");
                await onRefresh();
              } catch (e: any) {
                onToast(e.message, true);
              }
            }}
            className="inline-flex items-center gap-1.5 px-3 py-1 rounded bg-cyan-400 text-[#090c10] font-semibold text-xs hover:bg-cyan-300 disabled:opacity-40"
          >
            <Archive className="w-3.5 h-3.5" />
            Back up now
          </button>
        </div>

        {backups.length === 0 ? (
          <div className="px-4 py-6 text-center text-xs text-[#6d7e93]">No backups yet.</div>
        ) : (
          <div className="divide-y divide-[#1a222d]">
            {backups.map((b) => (
              <div key={b.name} className="px-3.5 py-2.5 flex items-center justify-between gap-3">
                <div className="min-w-0">
                  <div className="text-xs font-mono text-[#e6edf3] truncate">{b.name}</div>
                  <div className="text-[11px] font-mono text-[#6d7e93]">{b.size_mb.toFixed(1)} MB</div>
                </div>
                {status.me.owner && (
                  <div className="flex items-center gap-1.5 shrink-0">
                    <button
                      type="button"
                      disabled={busyAll}
                      onClick={() => backupAction(b.name, "restore")}
                      className={`inline-flex items-center gap-1 px-2.5 py-1 rounded border text-xs disabled:opacity-40 ${
                        confirmKey === `restore:${b.name}`
                          ? "bg-amber-400 border-amber-400 text-[#090c10] font-semibold"
                          : "border-[#263242] text-[#cdd7e3] hover:border-amber-400/50"
                      }`}
                    >
                      <RotateCcw className="w-3 h-3" />
                      {confirmKey === `restore:${b.name}` ? "Confirm restore" : "Restore"}
                    </button>
                    <button
                      type="button"
                      onClick={() => backupAction(b.name, "delete")}
                      className={`inline-flex items-center gap-1 px-2 py-1 rounded border text-xs ${
                        confirmKey === `delete:${b.name}`
                          ? "bg-red-500 border-red-500 text-white font-semibold"
                          : "border-red-500/30 text-red-400 hover:bg-red-500/10"
                      }`}
                    >
                      <Trash2 className="w-3 h-3" />
                      {confirmKey === `delete:${b.name}` ? "Confirm" : ""}
                    </button>
                  </div>
                )}
              </div>
            ))}
          </div>
        )}
      </div>
    </div>
  );
}
