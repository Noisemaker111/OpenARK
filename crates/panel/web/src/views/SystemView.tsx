import { useCallback, useEffect, useState, type ReactNode } from "react";
import { ArrowRight, DownloadCloud, RefreshCw, ShieldCheck } from "lucide-react";
import type { GateStatusResp, LogsResp, SettingsResp, StatusResp } from "../lib/types";
import { api, post, putSettings } from "../lib/api";
import { notify, track } from "../lib/notify";
import { MapThumb } from "../components/ArkIcon";
import { Button, Card, CardHeader, Empty, Input, Switch } from "../components/ui";

interface ServerTickSample {
  kind?: string;
  tick_hz?: number;
  mean_ms?: number;
  p95_ms?: number;
  max_ms?: number;
  tick_ms?: number;
  hottest_phase?: string;
  pre_phys_ms?: number;
  during_phys_ms?: number;
  post_phys_ms?: number;
  post_work_ms?: number;
  hitches?: number;
}

interface ClientPhaseSummary {
  approx_s?: number;
  p50_ms?: number;
  p95_ms?: number;
  max_ms?: number;
  gt_ms?: number;
  rt_ms?: number;
  gpu_ms?: number;
  bottleneck?: string;
  draws_pf?: number;
  mergeable_pf?: number;
  gt_chains?: string[];
  rt_chains?: string[];
}

interface ClientReport {
  session_id: string;
  received_at?: string;
  machine?: string;
  gpu?: string;
  cpu_cores?: number;
  total_ram_gb?: number;
  peak_ram_mb?: number;
  duration_s?: number;
  exit_reason?: string;
  renderer?: string;
  maps?: string[];
  overall?: {
    frames?: number;
    p50_ms?: number;
    p95_ms?: number;
    fps_median?: number;
    gt_ms?: number;
    rt_ms?: number;
    gpu_ms?: number;
    draws_pf?: number;
    hitches?: number;
  };
  phases?: {
    menu?: ClientPhaseSummary;
    loading?: ClientPhaseSummary;
    in_body?: ClientPhaseSummary;
  };
  errors?: string[];
}

interface DiagResp {
  host: { loadavg: string; mem_total_mb: number; mem_used_mb: number; swap_used_mb: number; disk_free_gb: number | null };
  maps: Array<{ map: string; title: string; running: boolean; rcon_ms: number | null; tick?: ServerTickSample | null; journal: string[] }>;
  client_reports?: ClientReport[];
}

interface Props {
  status: StatusResp;
  cfg: SettingsResp;
  logs: LogsResp | null;
  onRefresh: () => Promise<void>;
  onRefreshSettings: () => Promise<void>;
  onOpenAccess: () => void;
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

export function SystemView({ status, cfg, logs, onRefresh, onRefreshSettings, onOpenAccess }: Props) {
  const owner = status.me.owner;
  const activity = (logs?.activity ?? [])
    .slice(-40)
    .reverse()
    .map((line) => {
      const [time = "", who = "", , action = ""] = line.split("\t");
      return { time: activityTime(time), who, action };
    });
  const [sessionName, setSessionName] = useState(cfg.game.session_name);
  const [serverPw, setServerPw] = useState(cfg.game.server_password);
  const [maxPlayers, setMaxPlayers] = useState(String(cfg.game.max_players));
  const [tickRate, setTickRate] = useState(String(cfg.game.tick_rate));
  const [lowTick, setLowTick] = useState(cfg.game.low_tick_when_empty);
  const [friendsConsole, setFriendsConsole] = useState(cfg.friends_can_use_console);
  const [confirmUpdate, setConfirmUpdate] = useState(false);
  const [diag, setDiag] = useState<DiagResp | null>(null);
  const [gate, setGate] = useState<GateStatusResp | null>(null);
  const [diagMap, setDiagMap] = useState("TheIsland");

  const loadDiag = useCallback(async () => {
    try {
      const [r, g] = await Promise.all([api<DiagResp>("/api/diagnostics"), api<GateStatusResp>("/api/gate")]);
      setDiag(r);
      setGate(g);
    } catch {}
  }, []);

  useEffect(() => {
    void loadDiag();
  }, [loadDiag]);

  const busyAll = status.jobs.some((j) => j.running);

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

  const approvedAccounts = (cfg.owner_emails?.length || 0) + (cfg.friend_emails?.length || 0);

  return (
    <div className="space-y-4">
      <Card>
        <CardHeader
          title="Website access & Steam whitelist"
          description={`${approvedAccounts} approved Google ${approvedAccounts === 1 ? "account" : "accounts"} · managed in one place across all servers.`}
          actions={
            <Button variant="secondary" size="sm" onClick={onOpenAccess}>
              <ShieldCheck className="h-3.5 w-3.5" />
              Manage access
              <ArrowRight className="h-3.5 w-3.5" />
            </Button>
          }
        />
      </Card>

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
        <CardHeader
          title="Live map change audit & safety gate"
          description={
            gate
              ? `${gate.passes.length} staging pass${gate.passes.length === 1 ? "" : "es"} · ${gate.blocked.length} blocked artifact${gate.blocked.length === 1 ? "" : "s"}${gate.web_release?.prev_available ? " · website rollback ready" : ""}`
              : "Every change to a live map with actor, artifact hash, and result."
          }
          actions={
            <Button size="sm" variant="secondary" onClick={() => void loadDiag()}>
              <RefreshCw className="h-3.5 w-3.5" />
              Refresh
            </Button>
          }
        />
        {gate && gate.blocked.length > 0 && (
          <div className="border-b border-line bg-surface-2 px-4 py-2.5 text-xs space-y-1">
            <div className="font-medium text-warn">Blocked artifacts (refused on live maps until rebuilt &amp; re-staged)</div>
            {gate.blocked.map((b) => (
              <div key={b.hash} className="font-mono text-[11px] text-fg-2 truncate">
                {b.hash.slice(0, 12)} · {b.kind} ({b.map}): {b.reason}
              </div>
            ))}
          </div>
        )}
        <div className="max-h-80 divide-y divide-line overflow-y-auto text-xs">
          {(gate?.live_changes ?? logs?.live_changes ?? []).length === 0 ? (
            <Empty>No live map changes recorded yet.</Empty>
          ) : (
            (gate?.live_changes ?? logs?.live_changes ?? []).slice(0, 50).map((ch, i) => (
              <div key={`${ch.ts}-${i}`} className="flex flex-wrap items-baseline justify-between gap-2 px-4 py-2">
                <div className="min-w-0 space-y-0.5">
                  <div className="truncate">
                    <span className="font-medium text-fg">{ch.who}</span>{" "}
                    <span className="text-subtle">on {ch.map}</span>{" "}
                    <span className="text-fg-2">{ch.what}</span>
                  </div>
                  <div className="font-mono text-[11px] text-muted truncate">
                    {ch.hash ? `sha256 ${ch.hash.slice(0, 12)} · ` : ""}
                    <span className={ch.result.includes("refused") || ch.result.includes("blocked") || ch.result.includes("failed") ? "text-warn" : "text-fg-2"}>
                      {ch.result}
                    </span>
                    {ch.detail ? ` — ${ch.detail}` : ""}
                  </div>
                </div>
                <span className="shrink-0 text-subtle">{activityTime(ch.ts)}</span>
              </div>
            ))
          )}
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
            {(() => {
              const sel = diag.maps.find((m) => m.map === diagMap);
              const t = sel?.tick;
              return (
                <>
                  {t && (
                    <div className="rounded-md border border-line bg-surface-2 px-3 py-2 font-mono text-xs text-fg-2 flex flex-wrap gap-x-4 gap-y-1">
                      <span>{t.tick_hz != null ? `${t.tick_hz} Hz` : "hitch"}</span>
                      {t.mean_ms != null && <span>mean {t.mean_ms}ms · p95 {t.p95_ms}ms · max {t.max_ms}ms</span>}
                      {t.tick_ms != null && <span>hitch {t.tick_ms}ms</span>}
                      {t.hottest_phase && <span>hottest: {t.hottest_phase}</span>}
                      {t.pre_phys_ms != null && (
                        <span className="text-muted">
                          Pre {t.pre_phys_ms} · Phys {t.during_phys_ms} · Post {t.post_phys_ms} · Work {t.post_work_ms} ms
                        </span>
                      )}
                      {t.hitches != null && <span>hitches: {t.hitches}</span>}
                    </div>
                  )}
                  <pre className="max-h-72 overflow-auto rounded-md border border-line bg-bg p-3 font-mono text-[11px] leading-relaxed text-fg-2 whitespace-pre-wrap break-words">
                    {(sel?.journal || []).join("\n") || "No recent service log lines."}
                  </pre>
                </>
              );
            })()}
          </div>
        )}
      </Card>

      <Card className="overflow-hidden">
        <CardHeader
          title="Client session reports"
          description="Uploaded automatically when anyone using the speedup pack closes ARK (yours and friends' PCs)."
          actions={
            <Button size="sm" variant="secondary" onClick={() => void loadDiag()}>
              <RefreshCw className="h-3.5 w-3.5" />
              Refresh
            </Button>
          }
        />
        {!diag?.client_reports || diag.client_reports.length === 0 ? (
          <Empty>No client reports yet. Close ARK after installing the updated speedup pack to send one automatically.</Empty>
        ) : (
          <div className="divide-y divide-line">
            {diag.client_reports.map((r) => {
              const durMin = Math.floor((r.duration_s || 0) / 60);
              const durSec = (r.duration_s || 0) % 60;
              const phaseRows: Array<[string, ClientPhaseSummary | undefined]> = [
                ["In-game", r.phases?.in_body],
                ["Menu", r.phases?.menu],
                ["Loading", r.phases?.loading],
              ];
              return (
                <div key={r.session_id} className="space-y-2 px-4 py-3 text-xs">
                  <div className="flex flex-wrap items-baseline justify-between gap-2">
                    <div className="min-w-0">
                      <span className="font-medium text-fg">{r.machine || "PC"}</span>{" "}
                      <span className="text-fg-2">{r.gpu || "unknown GPU"}</span>{" "}
                      <span className="text-subtle">
                        · {r.cpu_cores || "?"}c · {r.total_ram_gb || "?"}GB · {durMin}m {durSec}s · {r.exit_reason || "?"}
                        {r.maps && r.maps.length > 0 ? ` · ${r.maps.join(", ")}` : ""}
                      </span>
                    </div>
                    <div className="flex items-center gap-2 shrink-0">
                      {r.received_at && <span className="text-subtle">{activityTime(r.received_at)}</span>}
                      <Button
                        size="sm"
                        variant="secondary"
                        onClick={() => {
                          void navigator.clipboard.writeText(JSON.stringify(r, null, 2));
                          notify.ok("Copied session report JSON");
                        }}
                      >
                        Copy JSON
                      </Button>
                    </div>
                  </div>
                  {r.overall && (
                    <div className="font-mono text-[11px] text-fg-2 flex flex-wrap gap-x-3 gap-y-0.5">
                      <span>p50 {r.overall.p50_ms}ms ({Math.round(r.overall.fps_median || 0)} FPS)</span>
                      <span>p95 {r.overall.p95_ms}ms</span>
                      <span>GT {r.overall.gt_ms} · RT {r.overall.rt_ms} · GPU {r.overall.gpu_ms} ms</span>
                      <span>{r.overall.draws_pf} draws/f</span>
                      <span>{r.overall.hitches || 0} hitches</span>
                    </div>
                  )}
                  <div className="space-y-1">
                    {phaseRows.map(([label, p]) => {
                      if (!p || !p.approx_s) return null;
                      const topChain = p.gt_chains?.[0] || p.rt_chains?.[0] || "";
                      return (
                        <div key={label} className="rounded border border-line bg-surface-2 px-2.5 py-1.5 font-mono text-[11px] text-fg-2">
                          <span className="font-medium text-fg">{label}</span>{" "}
                          <span className="text-subtle">(~{p.approx_s}s, {p.bottleneck})</span>:{" "}
                          p50 {p.p50_ms}ms / p95 {p.p95_ms}ms · GT {p.gt_ms} RT {p.rt_ms} GPU {p.gpu_ms}ms · {p.draws_pf} draws/f
                          {topChain && <div className="mt-0.5 truncate text-muted">{topChain}</div>}
                        </div>
                      );
                    })}
                  </div>
                  {r.errors && r.errors.length > 0 && (
                    <div className="font-mono text-[11px] text-warn">Errors: {r.errors.join(" | ")}</div>
                  )}
                </div>
              );
            })}
          </div>
        )}
      </Card>
    </div>
  );
}
