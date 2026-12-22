import { useState } from "react";
import { Archive, RotateCcw, Trash2, Send } from "lucide-react";
import type { BackupItem, StatusResp } from "../lib/types";
import { extractWorkshopId, post } from "../lib/api";
import { notify, track } from "../lib/notify";
import { Button, Card, CardHeader, Empty, Input } from "../components/ui";

interface Props {
  show: "players" | "backups";
  status: StatusResp;
  backups: BackupItem[];
  onRefresh: () => Promise<void>;
  onRefreshBackups: () => Promise<void>;
}

export function PlayersBackupsView({ show, status, backups, onRefresh, onRefreshBackups }: Props) {
  const [bmsg, setBmsg] = useState("");
  const [unbanId, setUnbanId] = useState("");
  const [confirmKey, setConfirmKey] = useState<string | null>(null);

  const onlineMaps = status.maps.filter((m) => m.state === "online");
  const players = onlineMaps.flatMap((m) => m.players.map((p) => ({ ...p, map: m.map, mapTitle: m.title })));
  const busyAll = status.jobs.some((j) => j.running);

  const playerAction = async (what: "kick" | "ban", id: string, name: string, map: string) => {
    const key = `${what}:${id}`;
    if (what === "ban" && confirmKey !== key) return setConfirmKey(key);
    setConfirmKey(null);
    await track(
      `${what === "ban" ? "Banning" : "Kicking"} ${name}…`,
      async () => {
        await post(`/api/player/${what}`, { text: id, map });
        await onRefresh();
      },
      `${what === "ban" ? "Banned" : "Kicked"} ${name}`,
    );
  };

  const backupAction = async (name: string, what: "restore" | "delete") => {
    const key = `${what}:${name}`;
    if (confirmKey !== key) return setConfirmKey(key);
    setConfirmKey(null);
    await track(
      what === "restore" ? "Starting restore…" : "Deleting backup…",
      async () => {
        await post(`/api/backups/${encodeURIComponent(name)}/${what}`);
        await onRefreshBackups();
        await onRefresh();
      },
      what === "restore" ? { title: "Restore started", description: name } : { title: "Backup deleted", description: name },
    );
  };

  return (
    <div className="space-y-4">
      {show === "players" && (
        <Card className="overflow-hidden">
          <CardHeader
            title="Players online"
            description={`${players.length} on ${onlineMaps.length} running map${onlineMaps.length === 1 ? "" : "s"}`}
          />
          {players.length === 0 ? (
            <Empty>Nobody is online right now.</Empty>
          ) : (
            <div className="divide-y divide-line">
              {players.map((p) => (
                <div key={`${p.map}-${p.id}`} className="flex items-center justify-between gap-3 px-4 py-2.5">
                  <div className="min-w-0">
                    <div className="text-sm text-fg">{p.name}</div>
                    <div className="text-xs text-subtle">
                      {p.mapTitle} · <span className="font-mono">{p.id}</span>
                    </div>
                  </div>
                  <div className="flex items-center gap-1.5">
                    <Button size="sm" onClick={() => void playerAction("kick", p.id, p.name, p.map)}>
                      Kick
                    </Button>
                    {status.me.manage && (
                      <Button
                        size="sm"
                        variant={confirmKey === `ban:${p.id}` ? "danger-solid" : "danger"}
                        onClick={() => void playerAction("ban", p.id, p.name, p.map)}
                      >
                        {confirmKey === `ban:${p.id}` ? "Confirm ban" : "Ban"}
                      </Button>
                    )}
                  </div>
                </div>
              ))}
            </div>
          )}

          <div className="grid grid-cols-1 gap-2 border-t border-line px-4 py-3 md:grid-cols-2">
            <form
              onSubmit={async (e) => {
                e.preventDefault();
                const text = bmsg.trim();
                if (!text) return;
                const ok = await track("Sending message…", () => post("/api/broadcast", { text }).then(() => true), "Message sent to every map");
                if (ok) setBmsg("");
              }}
              className="flex gap-2"
            >
              <Input value={bmsg} onChange={(e) => setBmsg(e.target.value)} placeholder="Message everyone on every map" />
              <Button type="submit" disabled={onlineMaps.length === 0}>
                <Send className="h-3.5 w-3.5" />
                Send
              </Button>
            </form>
            {status.me.manage && <form
              onSubmit={async (e) => {
                e.preventDefault();
                const id = extractWorkshopId(unbanId);
                if (!id) return notify.err("Enter a 17-digit Steam ID");
                const ok = await track("Unbanning…", () => post("/api/player/unban", { text: id }).then(() => true), `Unbanned ${id}`);
                if (ok) setUnbanId("");
              }}
              className="flex gap-2"
            >
              <Input value={unbanId} onChange={(e) => setUnbanId(e.target.value)} placeholder="Steam ID to unban (7656119…)" className="font-mono" />
              <Button type="submit">Unban</Button>
            </form>}
          </div>
        </Card>
      )}

      {show === "backups" && (
        <Card className="overflow-hidden">
          <CardHeader
            title="World backups"
            description="The oldest automatic backup goes once there are ten."
            actions={
              status.me.manage && <Button
                variant="primary"
                size="sm"
                disabled={busyAll}
                onClick={() =>
                  void track(
                    "Starting backup…",
                    async () => {
                      await post("/api/cluster/backup");
                      await onRefresh();
                    },
                    "Backup started",
                  )
                }
              >
                <Archive className="h-3.5 w-3.5" />
                Back up now
              </Button>
            }
          />
          {backups.length === 0 ? (
            <Empty>No backups yet.</Empty>
          ) : (
            <div className="divide-y divide-line">
              {backups.map((b) => (
                <div key={b.name} className="flex items-center justify-between gap-3 px-4 py-2.5">
                  <div className="min-w-0">
                    <div className="truncate font-mono text-xs text-fg">{b.name}</div>
                    <div className="text-xs text-subtle">{b.size_mb.toFixed(1)} MB</div>
                  </div>
                  {status.me.owner && (
                    <div className="flex shrink-0 items-center gap-1.5">
                      <Button
                        size="sm"
                        variant={confirmKey === `restore:${b.name}` ? "warn-solid" : "secondary"}
                        disabled={busyAll}
                        onClick={() => void backupAction(b.name, "restore")}
                      >
                        <RotateCcw className="h-3 w-3" />
                        {confirmKey === `restore:${b.name}` ? "Confirm restore" : "Restore"}
                      </Button>
                      <Button
                        size={confirmKey === `delete:${b.name}` ? "sm" : "icon"}
                        variant={confirmKey === `delete:${b.name}` ? "danger-solid" : "ghost"}
                        aria-label="Delete backup"
                        className={confirmKey === `delete:${b.name}` ? "" : "hover:text-red-400"}
                        onClick={() => void backupAction(b.name, "delete")}
                      >
                        <Trash2 className="h-3.5 w-3.5" />
                        {confirmKey === `delete:${b.name}` ? "Confirm delete" : null}
                      </Button>
                    </div>
                  )}
                </div>
              ))}
            </div>
          )}
        </Card>
      )}
    </div>
  );
}
