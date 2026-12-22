import { useCallback, useEffect, useState } from "react";
import { AlertTriangle, CheckCircle2, Clock, RefreshCw, ShieldAlert, Cpu, Users, Package } from "lucide-react";
import { api } from "../lib/api";
import { Button, Card, CardHeader } from "../components/ui";

interface DriftItem {
  kind: string;
  severity: "error" | "warn" | "info";
  scope: string;
  summary: string;
  wanted?: string;
  actual?: string;
}

interface LiveMap {
  map: string;
  title: string;
  running: boolean;
  pid: number | null;
  arkfix: { sha256: string | null; gen: number | null; ok: boolean; hot_swap: boolean };
  livemods: { sha256: string | null; gen: number | null; ok: boolean };
  mounted_mods: string[];
  players: Array<{ name: string; payload_version: number | null; status?: string | null }>;
  auto_engrams?: { mode: string; include_tek?: boolean; workshop_mod_active?: boolean; catalog_entries?: number } | null;
  tick_hz?: number | null;
  p99_ms?: number | null;
}

interface SwapEntry {
  ts?: string;
  map?: string;
  actor?: string;
  mode?: string;
  duration_ms?: number;
  ok?: boolean;
  to_livemods?: string | null;
  to_arkfix?: string | null;
  detail?: string;
}

interface LiveTruthResp {
  captured_at: string;
  capture_ms: number;
  maps: LiveMap[];
  panel: {
    running: boolean;
    running_exe_sha256: string | null;
    releases_current_sha: string | null;
    bin_arkfix_sha256: string | null;
    bin_livemods_sha256: string | null;
  };
  client_feed: { version: number | null; sha256: string | null; note: string | null };
  client_reports: Array<{ machine?: string; player?: string; payload_version?: number; updated_at?: string; event?: string }>;
  recent_swaps: SwapEntry[];
  active_sweep?: { id?: string; phase?: string; started_at?: string; target_sha?: string; detail?: string } | null;
  wanted?: { mods?: Array<{ id: string; name: string; status: string; replaced_by?: string | null }> };
  drifts: DriftItem[];
}

const short = (s?: string | null) => (s ? s.slice(0, 10) : "-");

export function LiveTruthView({ refreshTick }: { refreshTick?: number }) {
  const [data, setData] = useState<LiveTruthResp | null>(null);
  const [err, setErr] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);

  const load = useCallback(async () => {
    setLoading(true);
    try {
      const resp = await api<LiveTruthResp>("/api/live-truth");
      setData(resp);
      setErr(null);
    } catch (e) {
      setErr(e instanceof Error ? e.message : String(e));
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    void load();
  }, [load, refreshTick]);

  if (err) {
    return (
      <Card>
        <div className="p-4 flex items-center justify-between gap-3 text-sm text-red-400">
          <div className="flex items-center gap-2">
            <ShieldAlert className="w-4 h-4 shrink-0" />
            <span>Could not read live truth: {err}</span>
          </div>
          <Button size="sm" onClick={load}>
            Retry
          </Button>
        </div>
      </Card>
    );
  }

  if (!data) {
    return <div className="text-xs text-muted py-8">Reading live state from running servers…</div>;
  }

  const errors = data.drifts.filter((d) => d.severity === "error");
  const warns = data.drifts.filter((d) => d.severity === "warn");
  const modNames = new Map((data.wanted?.mods ?? []).map((m) => [m.id, m]));
  const onlinePlayers = data.maps.flatMap((m) => m.players.map((p) => ({ ...p, mapTitle: m.title })));

  return (
    <div className="space-y-4">
      <Card>
        <div className="p-4 flex flex-wrap items-center justify-between gap-3">
          <div className="flex items-center gap-3">
            {errors.length > 0 ? (
              <AlertTriangle className="w-5 h-5 text-red-400 shrink-0" />
            ) : warns.length > 0 ? (
              <AlertTriangle className="w-5 h-5 text-amber-400 shrink-0" />
            ) : (
              <CheckCircle2 className="w-5 h-5 text-emerald-400 shrink-0" />
            )}
            <div>
              <div className="text-sm font-medium text-fg">
                {errors.length === 0 && warns.length === 0
                  ? "Everything running matches wanted state"
                  : `${errors.length} error(s), ${warns.length} warning(s) between wanted and live`}
              </div>
              <div className="text-xs text-muted">
                Read directly from running processes in {data.capture_ms} ms · {data.captured_at}
              </div>
            </div>
          </div>
          <Button size="sm" onClick={load} disabled={loading}>
            <RefreshCw className={`w-3.5 h-3.5 mr-1.5 ${loading ? "animate-spin" : ""}`} />
            Refresh
          </Button>
        </div>
      </Card>

      {data.drifts.length > 0 && (
        <Card>
          <CardHeader title={`Drift Alerts (${data.drifts.length})`} description="Detected automatically against cluster/wanted.json" />
          <div className="divide-y divide-line">
            {data.drifts.map((d, i) => (
              <div key={`${d.kind}-${d.scope}-${i}`} className="px-4 py-2.5 flex flex-wrap items-start justify-between gap-2 text-xs">
                <div className="space-y-0.5">
                  <div className="flex items-center gap-2">
                    <span
                      className={`px-1.5 py-0.5 rounded font-mono uppercase text-[10px] ${
                        d.severity === "error"
                          ? "bg-red-500/20 text-red-300"
                          : d.severity === "warn"
                            ? "bg-amber-500/20 text-amber-300"
                            : "bg-sky-500/20 text-sky-300"
                      }`}
                    >
                      {d.severity}
                    </span>
                    <span className="font-mono text-subtle">{d.kind}</span>
                    <span className="text-fg-2 font-medium">{d.scope}</span>
                  </div>
                  <div className="text-fg">{d.summary}</div>
                </div>
                {(d.wanted || d.actual) && (
                  <div className="text-[11px] font-mono text-muted">
                    wanted: <span className="text-fg-2">{d.wanted ?? "-"}</span> · actual:{" "}
                    <span className="text-amber-300">{d.actual ?? "-"}</span>
                  </div>
                )}
              </div>
            ))}
          </div>
        </Card>
      )}

      {data.active_sweep && (
        <Card>
          <CardHeader title="Sweep In Progress" description="Rollout currently moving across servers and clients" />
          <div className="px-4 py-3 text-xs text-fg flex flex-wrap gap-4">
            <span>
              Phase: <strong className="text-accent">{data.active_sweep.phase ?? "running"}</strong>
            </span>
            <span>
              Target: <code className="font-mono">{short(data.active_sweep.target_sha)}</code>
            </span>
            {data.active_sweep.detail && <span className="text-muted">{data.active_sweep.detail}</span>}
          </div>
        </Card>
      )}

      <Card>
        <CardHeader
          title={`Running Maps (${data.maps.filter((m) => m.running).length}/${data.maps.length})`}
          description={`Panel ${short(data.panel.running_exe_sha256)} · Client feed v${data.client_feed.version ?? "?"} (${short(data.client_feed.sha256)})`}
        />
        <div className="overflow-x-auto">
          <table className="w-full text-xs text-left">
            <thead className="text-subtle border-b border-line">
              <tr>
                <th className="px-4 py-2 font-medium">Map</th>
                <th className="px-3 py-2 font-medium">arkfix / livemods</th>
                <th className="px-3 py-2 font-medium">Tick</th>
                <th className="px-3 py-2 font-medium">Mods</th>
                <th className="px-3 py-2 font-medium">Auto-Engrams</th>
                <th className="px-3 py-2 font-medium">Connected Clients</th>
              </tr>
            </thead>
            <tbody className="divide-y divide-line">
              {data.maps.map((m) => (
                <tr key={m.map}>
                  <td className="px-4 py-2.5 font-medium text-fg whitespace-nowrap">
                    <span className={`inline-block w-2 h-2 rounded-full mr-2 ${m.running ? "bg-emerald-400" : "bg-red-400"}`} />
                    {m.title}
                  </td>
                  <td className="px-3 py-2.5 font-mono text-[11px] text-fg-2 whitespace-nowrap">
                    {short(m.arkfix.sha256)} (g{m.arkfix.gen ?? "?"}) / {short(m.livemods.sha256)} (g{m.livemods.gen ?? "?"})
                  </td>
                  <td className="px-3 py-2.5 font-mono text-[11px] text-muted whitespace-nowrap">
                    {m.tick_hz ? `${m.tick_hz.toFixed(0)} Hz` : "-"} {m.p99_ms ? `(${m.p99_ms.toFixed(1)} ms)` : ""}
                  </td>
                  <td className="px-3 py-2.5 text-fg-2">
                    <span className="inline-flex items-center gap-1">
                      <Package className="w-3 h-3 text-subtle" />
                      {m.mounted_mods.length}
                    </span>
                  </td>
                  <td className="px-3 py-2.5 font-mono text-[11px] whitespace-nowrap">
                    {m.auto_engrams ? (
                      <span className={m.auto_engrams.workshop_mod_active ? "text-amber-300" : "text-emerald-300"}>
                        {m.auto_engrams.mode}
                        {m.auto_engrams.workshop_mod_active ? " (workshop)" : ""}
                      </span>
                    ) : (
                      "-"
                    )}
                  </td>
                  <td className="px-3 py-2.5 text-fg-2">
                    {m.players.length === 0 ? (
                      <span className="text-subtle">0 online</span>
                    ) : (
                      m.players.map((p) => (
                        <span key={p.name} className="inline-flex items-center gap-1 mr-2 font-mono text-[11px]">
                          <Users className="w-3 h-3 text-accent" />
                          {p.name} v{p.payload_version ?? "?"}
                        </span>
                      ))
                    )}
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      </Card>

      <div className="grid grid-cols-1 md:grid-cols-2 gap-4">
        <Card>
          <CardHeader title="Mounted Mods & Replacements" description="Read from running map live-mods.json" />
          <div className="p-4 flex flex-wrap gap-1.5">
            {Array.from(new Set(data.maps.flatMap((m) => m.mounted_mods))).map((id) => {
              const meta = modNames.get(id);
              const replacing = Boolean(meta?.replaced_by);
              return (
                <span
                  key={id}
                  className={`px-2 py-1 rounded text-[11px] border ${
                    !meta
                      ? "border-red-500/40 bg-red-500/10 text-red-300"
                      : replacing
                        ? "border-amber-500/40 bg-amber-500/10 text-amber-200"
                        : "border-line bg-surface-2 text-fg-2"
                  }`}
                >
                  {meta?.name ?? "UNDECLARED"} <span className="font-mono text-subtle">({id})</span>
                  {meta?.replaced_by ? ` -> ${meta.replaced_by}` : ""}
                </span>
              );
            })}
          </div>
        </Card>

        <Card>
          <CardHeader
            title="Client Versions"
            description={`Server feed: v${data.client_feed.version ?? "?"} · ${onlinePlayers.length} online`}
          />
          <div className="p-4 space-y-2 text-xs">
            <div className="flex items-center gap-2 text-muted">
              <Cpu className="w-3.5 h-3.5 shrink-0" />
              <span className="truncate">Feed note: {data.client_feed.note ?? "-"}</span>
            </div>
            {onlinePlayers.map((p) => (
              <div key={`${p.mapTitle}-${p.name}`} className="flex justify-between font-mono text-[11px]">
                <span className="text-fg">
                  {p.name} ({p.mapTitle})
                </span>
                <span className={p.payload_version === data.client_feed.version ? "text-emerald-400" : "text-amber-300"}>
                  v{p.payload_version ?? "?"}
                </span>
              </div>
            ))}
            {data.client_reports.map((r, i) => (
              <div key={`${r.machine ?? i}`} className="flex justify-between font-mono text-[11px] text-subtle">
                <span className="truncate">
                  {r.player || r.machine} ({r.event ?? "report"} {r.updated_at ?? "?"})
                </span>
                <span>v{r.payload_version ?? "?"}</span>
              </div>
            ))}
          </div>
        </Card>
      </div>

      <Card>
        <CardHeader title="What Changed & When" description="Recent swaps recorded by the production gate" />
        <div className="divide-y divide-line">
          {data.recent_swaps.length === 0 ? (
            <div className="p-4 text-xs text-subtle">No recent swaps logged.</div>
          ) : (
            [...data.recent_swaps]
              .reverse()
              .slice(0, 12)
              .map((sw, i) => (
                <div key={`${sw.ts}-${sw.map}-${i}`} className="px-4 py-2 flex flex-wrap items-center justify-between gap-2 text-xs">
                  <div className="flex items-center gap-2">
                    <Clock className="w-3.5 h-3.5 text-subtle shrink-0" />
                    <span className="font-mono text-subtle">{sw.ts}</span>
                    <span className="font-medium text-fg">{sw.map}</span>
                    <span className="font-mono text-[11px] text-muted">{sw.actor}</span>
                  </div>
                  <div className="flex items-center gap-3 font-mono text-[11px]">
                    <span className="text-fg-2">
                      {sw.mode} {sw.duration_ms ? `${sw.duration_ms}ms` : ""}
                    </span>
                    <span className={sw.ok ? "text-emerald-400" : "text-red-400"}>{sw.ok ? "ok" : "failed"}</span>
                  </div>
                </div>
              ))
          )}
        </div>
      </Card>
    </div>
  );
}
