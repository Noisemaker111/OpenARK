import { useCallback, useEffect, useState, type ReactNode } from "react";
import { Trash2, DownloadCloud, RefreshCw } from "lucide-react";
import type { LogsResp, SettingsResp, StatusResp } from "../lib/types";
import { api, post, putSettings } from "../lib/api";
import { notify, track } from "../lib/notify";
import { MapThumb } from "../components/ArkIcon";
import { Button, Card, CardHeader, Empty, Input, Select, Switch } from "../components/ui";

interface Props {
  status: StatusResp;
  cfg: SettingsResp;
  logs: LogsResp | null;
  onRefresh: () => Promise<void>;
  onRefreshSettings: () => Promise<void>;
}

function Field({ label, children }: { label: string; children: ReactNode }) {
  return (
    <label className="block space-y-1.5">
      <span className="text-xs font-medium text-fg-2">{label}</span>
      {children}
    </label>
  );
}

function SwitchRow({ label, note, checked, onChange }: { label: string; note?: string; checked: boolean; onChange: (v: boolean) => void }) {
  return (
    <div className="flex items-center justify-between gap-4">
      <div>
        <div className="text-sm text-fg">{label}</div>
        {note && <div className="text-xs text-subtle">{note}</div>}
      </div>
      <Switch checked={checked} onChange={onChange} label={label} />
    </div>
  );
}

function activityTime(stamp: string): string {
  const m = stamp.match(/^(\d{4})(\d{2})(\d{2})-(\d{2})(\d{2})(\d{2})$/);
  if (!m) return stamp;
  const d = new Date(Date.UTC(+m[1], +m[2] - 1, +m[3], +m[4], +m[5], +m[6]));
  return d.toLocaleString("en-US", { timeZone: "America/Detroit", month: "short", day: "numeric", hour: "numeric", minute: "2-digit" });
}

export function SystemView({ status, cfg, logs, onRefresh, onRefreshSettings }: Props) {
  const owner = status.me.owner;
  const activity = (logs?.activity ?? [])
    .slice(-40)
    .reverse()
    .map((line) => {
      const [time = "", who = "", , action = ""] = line.split("\t");
      return { time: activityTime(time), who, action };
    });
  const [newEmail, setNewEmail] = useState("");
  const [newRole, setNewRole] = useState<"friend" | "owner">("friend");
  const [sessionName, setSessionName] = useState(cfg.game.session_name);
  const [serverPw, setServerPw] = useState(cfg.game.server_password);
  const [maxPlayers, setMaxPlayers] = useState(String(cfg.game.max_players));
  const [tickRate, setTickRate] = useState(String(cfg.game.tick_rate));
  const [lowTick, setLowTick] = useState(cfg.game.low_tick_when_empty);
  const [friendsConsole, setFriendsConsole] = useState(cfg.friends_can_use_console);
  const [confirmUpdate, setConfirmUpdate] = useState(false);
  const [diag, setDiag] = useState<{
    host: { loadavg: string; mem_total_mb: number; mem_used_mb: number; swap_used_mb: number; disk_free_gb: number | null };
    maps: Array<{ map: string; title: string; running: boolean; rcon_ms: number | null; journal: string[] }>;
  } | null>(null);
  const [diagMap, setDiagMap] = useState("TheIsland");

  const loadDiag = useCallback(async () => {
    try {
      const r = await api<{
        host: { loadavg: string; mem_total_mb: number; mem_used_mb: number; swap_used_mb: number; disk_free_gb: number | null };
        maps: Array<{ map: string; title: string; running: boolean; rcon_ms: number | null; journal: string[] }>;
      }>("/api/diagnostics");
      setDiag(r);
    } catch {}
  }, []);

  useEffect(() => {
    void loadDiag();
  }, [loadDiag]);

  const busyAll = status.jobs.some((j) => j.running);

  const saveAccess = (patch: Record<string, unknown>, msg: string) =>
    track(
      "Saving access…",
      async () => {
        await post("/api/access", patch);
        await onRefreshSettings();
        return true;
      },
      msg,
    );

  const toggleMap = (map: string, title: string, on: boolean) => {
    const cur = cfg.official_maps.filter((m) => m.on).map((m) => m.map);
    const next = on ? [...new Set([...cur, map])] : cur.filter((x) => x !== map);
    if (next.length === 0) return notify.err("Keep at least one map in the cluster");
    return track(
      `${on ? "Adding" : "Removing"} ${title}…`,
      async () => {
        await putSettings({ maps: next });
        await onRefreshSettings();
        await onRefresh();
      },
      `${title} ${on ? "added to" : "removed from"} the cluster`,
    );
  };

  const saveBasics = (e: React.FormEvent) => {
    e.preventDefault();
    void track(
      "Saving server settings…",
      async () => {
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
        return r;
      },
      (r) => ({ title: "Server settings saved", description: r.note, warn: /restart/i.test(r.note) }),
    );
  };

  return (
    <div className="space-y-4">
      {owner && (
        <Card className="overflow-hidden">
          <CardHeader title="Who can sign in" description="Google accounts on this list can open the panel." />
          <div className="divide-y divide-line">
            {(cfg.owner_emails || []).map((em) => (
              <div key={em} className="flex h-11 items-center justify-between px-4 text-sm">
                <span className="truncate text-fg">{em}</span>
                <span className="text-xs text-muted">Owner</span>
              </div>
            ))}
            {(cfg.friend_emails || []).map((em) => (
              <div key={em} className="flex h-11 items-center justify-between px-4 text-sm">
                <span className="truncate text-fg-2">{em}</span>
                <div className="flex items-center gap-2">
                  <span className="text-xs text-muted">Friend</span>
                  <Button
                    variant="ghost"
                    size="icon"
                    aria-label={`Remove ${em}`}
                    className="hover:text-red-400"
                    onClick={() => void saveAccess({ friend_emails: (cfg.friend_emails || []).filter((x) => x !== em) }, `Removed ${em}`)}
                  >
                    <Trash2 className="h-3.5 w-3.5" />
                  </Button>
                </div>
              </div>
            ))}
          </div>
          <form
            onSubmit={async (e) => {
              e.preventDefault();
              const em = newEmail.trim().toLowerCase();
              if (!em.includes("@")) return notify.err("Enter a Gmail address");
              const ok =
                newRole === "owner"
                  ? await saveAccess({ owner_emails: [...new Set([...(cfg.owner_emails || []), em])] }, `${em} is now an owner`)
                  : await saveAccess({ friend_emails: [...new Set([...(cfg.friend_emails || []), em])] }, `Approved ${em}`);
              if (ok) setNewEmail("");
            }}
            className="flex flex-wrap gap-2 border-t border-line px-4 py-3"
          >
            <Input type="email" value={newEmail} onChange={(e) => setNewEmail(e.target.value)} placeholder="friend@gmail.com" className="min-w-[180px] flex-1" />
            <Select value={newRole} onChange={(e) => setNewRole(e.target.value as "friend" | "owner")} className="w-28" aria-label="Role">
              <option value="friend">Friend</option>
              <option value="owner">Owner</option>
            </Select>
            <Button type="submit" variant="primary">
              Approve
            </Button>
          </form>
          <div className="border-t border-line px-4 py-3">
            <SwitchRow
              label="Shared password sign-in"
              note="The old name-and-password login, for people without Google."
              checked={cfg.allow_password_login}
              onChange={(v) => void saveAccess({ allow_password_login: v }, v ? "Password sign-in turned on" : "Password sign-in turned off")}
            />
          </div>
        </Card>
      )}

      <Card className="overflow-hidden">
        <form onSubmit={saveBasics}>
          <CardHeader
            title="Server"
            description="Maps pick these up when they restart."
            actions={
              <Button type="submit" variant="primary" size="sm">
                Save
              </Button>
            }
          />
          <div className="grid grid-cols-1 gap-4 px-4 py-4 sm:grid-cols-2">
            <Field label="Cluster name">
              <Input value={sessionName} onChange={(e) => setSessionName(e.target.value)} />
            </Field>
            <Field label="Join password">
              <Input value={serverPw} onChange={(e) => setServerPw(e.target.value)} className="font-mono" />
            </Field>
            <Field label="Max players per map">
              <Input type="number" inputMode="numeric" value={maxPlayers} onChange={(e) => setMaxPlayers(e.target.value)} className="font-mono" />
            </Field>
            <Field label="Tick rate (Hz; stock is 30)">
              <Input type="number" inputMode="numeric" value={tickRate} onChange={(e) => setTickRate(e.target.value)} className="font-mono" />
            </Field>
          </div>
          <div className="space-y-3 border-t border-line px-4 py-3">
            <SwitchRow label="Save CPU on empty maps" note="Drops to 3 Hz while nobody is on." checked={lowTick} onChange={setLowTick} />
            {owner && <SwitchRow label="Friends can use the admin console" checked={friendsConsole} onChange={setFriendsConsole} />}
          </div>
        </form>
      </Card>

      <Card className="overflow-hidden">
        <CardHeader
          title="Maps in the cluster"
          description={`${cfg.official_maps.filter((m) => m.on).length} of ${cfg.official_maps.length} official maps`}
          actions={
            <Button
              size="sm"
              variant={confirmUpdate ? "warn-solid" : "secondary"}
              disabled={busyAll}
              onClick={() => {
                if (!confirmUpdate) return setConfirmUpdate(true);
                setConfirmUpdate(false);
                void track(
                  "Starting server update…",
                  async () => {
                    await post("/api/cluster/update");
                    await onRefresh();
                  },
                  { title: "Server update started", description: "Running maps stop, update and start again." },
                );
              }}
            >
              <DownloadCloud className="h-3.5 w-3.5" />
              {confirmUpdate ? "Stops running maps. Update?" : "Update ARK server"}
            </Button>
          }
        />
        <div className="divide-y divide-line">
          {cfg.official_maps.map((m) => (
            <div key={m.map} className="flex items-center justify-between gap-3 px-4 py-2.5">
              <div className="flex min-w-0 items-center gap-3">
                <MapThumb map={m.map} title={m.title} dim={!m.on} />
                <div className="min-w-0">
                  <div className={`truncate text-sm ${m.on ? "text-fg" : "text-muted"}`}>{m.title}</div>
                  <div className="text-xs text-subtle">{m.on ? "In the cluster" : "Not in the cluster"}</div>
                </div>
              </div>
              <Switch checked={m.on} label={m.title} onChange={(v) => void toggleMap(m.map, m.title, v)} />
            </div>
          ))}
        </div>
      </Card>

      <Card className="overflow-hidden">
        <CardHeader title="Activity" description="Everything people did in the panel, newest first." />
        <div className="max-h-72 divide-y divide-line overflow-y-auto text-xs">
          {activity.length === 0 ? (
            <Empty>Nothing yet.</Empty>
          ) : (
            activity.map((a, i) => (
              <div key={i} className="flex items-baseline justify-between gap-3 px-4 py-2">
                <div className="min-w-0 truncate">
                  <span className="font-medium text-fg">{a.who}</span> <span className="text-fg-2">{a.action}</span>
                </div>
                <span className="shrink-0 text-subtle">{a.time}</span>
              </div>
            ))
          )}
        </div>
      </Card>

      <Card className="overflow-hidden">
        <CardHeader
          title="Live server diagnostics"
          description={
            diag
              ? `Load ${diag.host.loadavg || "-"} · RAM ${(diag.host.mem_used_mb / 1024).toFixed(1)}/${(diag.host.mem_total_mb / 1024).toFixed(0)} GB · Swap ${(diag.host.swap_used_mb / 1024).toFixed(1)} GB${diag.host.disk_free_gb != null ? ` · Disk ${diag.host.disk_free_gb} GB free` : ""}`
              : "Live systemd journal, arkfix patch telemetry, and RCON latency."
          }
          actions={
            <Button size="sm" variant="secondary" onClick={() => void loadDiag()}>
              <RefreshCw className="h-3.5 w-3.5" />
              Refresh
            </Button>
          }
        />
        {!diag ? (
          <Empty>Loading server diagnostics…</Empty>
        ) : (
          <div className="p-4 space-y-3">
            <div className="flex flex-wrap items-center gap-1.5">
              {diag.maps.map((m) => (
                <Button
                  key={m.map}
                  size="sm"
                  variant={diagMap === m.map ? "primary" : "secondary"}
                  onClick={() => setDiagMap(m.map)}
                >
                  {m.title}
                  {m.rcon_ms != null ? ` · ${m.rcon_ms}ms` : m.running ? " · starting" : " · off"}
                </Button>
              ))}
            </div>
            <pre className="max-h-72 overflow-auto rounded-md border border-line bg-bg p-3 font-mono text-[11px] leading-relaxed text-fg-2 whitespace-pre-wrap break-words">
              {(diag.maps.find((m) => m.map === diagMap)?.journal || []).join("\n") || "No recent service log lines."}
            </pre>
          </div>
        )}
      </Card>
    </div>
  );
}
