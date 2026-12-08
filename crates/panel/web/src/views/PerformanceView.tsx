import { useCallback, useEffect, useMemo, useState } from "react";
import { ChevronDown, ChevronRight, RefreshCw, Search } from "lucide-react";
import type {
  CatalogMetricEntry,
  ClientMatrixRun,
  CompareMetricRow,
  HumanOutcomeId,
  MetricsCatalogResp,
  MetricsCompareResp,
  PillarId,
  StatusResp,
} from "../lib/types";
import {
  CAPACITY_COMPARE,
  CLIENT_COMPARE,
  CLIENT_WINS,
  COMBAT_WINS,
  DAY30_COMPARE,
  ECONOMICS_COMPARE,
  ECONOMICS_WINS,
  TIMETOFUN_WINS,
  type Compare,
  type WinRow,
} from "../lib/perfData";
import { api, formatGb } from "../lib/api";
import { ScalingLadderChart } from "../components/Charts";
import { Button, Card, CardHeader, Empty, Input, Segmented, Select } from "../components/ui";

const OUTCOME_TABS: ReadonlyArray<{ id: HumanOutcomeId; num: string; short: string; title: string; question: string }> = [
  {
    id: "player_capacity",
    num: "1",
    short: "Capacity",
    title: "1. Player capacity cliff",
    question: "How many players before the map lags?",
  },
  {
    id: "hosting_economics",
    num: "2",
    short: "Economics",
    title: "2. Hosting economics",
    question: "What does a real cluster cost to run?",
  },
  {
    id: "client_smoothness",
    num: "3",
    short: "Client FPS",
    title: "3. Client smoothness & bases",
    question: "Does my game feel buttery or hitch constantly?",
  },
  {
    id: "combat_fairness",
    num: "4",
    short: "Combat",
    title: "4. Combat & hitreg fairness",
    question: "Do my shots actually land where I aim?",
  },
  {
    id: "day30_longevity",
    num: "5",
    short: "Day-30",
    title: "5. Day-30 longevity",
    question: "Does it stay fast after a month of megabases and breeding?",
  },
  {
    id: "time_to_fun",
    num: "6",
    short: "Time-to-Fun",
    title: "6. Time-to-fun & zero-downtime ops",
    question: "How fast do I get in and stay playing?",
  },
];

const fmt = (n: number) => (n >= 100 ? Math.round(n).toLocaleString() : String(Number(n.toFixed(n >= 10 ? 1 : 2))));

function gain(c: Compare) {
  const x = c.higherBetter ? c.ours / c.stock : c.stock / c.ours;
  const word = c.word || (c.higherBetter || c.unit === "ms" ? "faster" : "less");
  if (x >= 1.95) return `${x >= 10 ? Math.round(x) : x.toFixed(1).replace(/\.0$/, "")}× ${word}`;
  return c.higherBetter
    ? `+${Math.round((x - 1) * 100)}%`
    : `${Math.round((1 - c.ours / c.stock) * 100)}% ${c.unit === "ms" ? "less time" : "less"}`;
}

function Bars({ rows }: { rows: Compare[] }) {
  return (
    <div className="divide-y divide-line">
      {rows.map((c) => {
        const max = Math.max(c.stock, c.ours, 0.001);
        return (
          <div key={c.what} className="px-4 py-3" title={c.how}>
            <div className="flex items-baseline justify-between gap-3">
              <div className="text-sm text-fg min-w-0">{c.what}</div>
              <div className="shrink-0 text-sm font-semibold text-fg">{gain(c)}</div>
            </div>
            <div className="mt-2 space-y-1.5">
              {(
                [
                  ["Stock", c.stock, "bg-line-strong"],
                  ["Ours", c.ours, "bg-accent"],
                ] as const
              ).map(([label, v, color]) => (
                <div key={label} className="flex items-center gap-2">
                  <div className="w-10 shrink-0 text-xs text-muted">{label}</div>
                  <div className="h-2 flex-1 min-w-0">
                    <div className={`h-2 rounded-r ${color}`} style={{ width: `${Math.max(1.5, (v / max) * 100)}%` }} />
                  </div>
                  <div className="w-24 sm:w-28 shrink-0 text-right font-mono text-xs text-fg-2">
                    {fmt(v)}
                    {c.unit.startsWith("%") || c.unit === "×" ? "" : " "}
                    {c.unit}
                  </div>
                </div>
              ))}
            </div>
            <div className="mt-1.5 text-xs text-subtle">{c.how}</div>
          </div>
        );
      })}
    </div>
  );
}

function WinRows({ rows }: { rows: WinRow[] }) {
  return (
    <div className="divide-y divide-line">
      {rows.map((r) => (
        <div key={r.what} className="px-4 py-3">
          <div className="flex flex-col gap-1 sm:flex-row sm:items-baseline sm:justify-between sm:gap-4">
            <div className="text-sm font-medium text-fg">{r.what}</div>
            <div className="flex flex-wrap items-baseline gap-x-1.5 text-xs font-mono sm:shrink-0 sm:text-right">
              <span className="text-subtle">{r.before}</span>
              <span className="text-subtle">→</span>
              <span className="font-semibold text-accent">{r.after}</span>
            </div>
          </div>
          <div className="mt-1 text-xs text-muted">{r.outcome}</div>
        </div>
      ))}
    </div>
  );
}

function LiveStoreDeltaStrip({ rows, source }: { rows?: CompareMetricRow[]; source?: string }) {
  if (!rows || rows.length === 0 || source !== "store") return null;
  return (
    <div className="border-t border-line bg-surface-2 px-4 py-2.5 space-y-1.5">
      <div className="text-xs font-medium text-fg-2">Live ingested benchmark store deltas</div>
      <div className="divide-y divide-line/60">
        {rows.slice(0, 8).map((r) => (
          <div
            key={`${r.scenario}-${r.map}-${r.player_count}-${r.metric}`}
            className="flex flex-wrap items-baseline justify-between gap-2 py-1 text-xs"
          >
            <span className="text-fg-2 truncate">
              {r.label}{" "}
              <span className="font-mono text-[11px] text-subtle">
                ({r.map}
                {r.player_count > 0 ? ` · ${r.player_count}p` : ""})
              </span>
            </span>
            <span
              className={`font-mono text-[11px] shrink-0 ${
                r.status === "improved"
                  ? "text-emerald-400"
                  : r.status === "regressed"
                    ? "text-red-400"
                    : "text-muted"
              }`}
            >
              {r.summary}
            </span>
          </div>
        ))}
      </div>
    </div>
  );
}

function ClientGpuMatrix({ runs, source }: { runs: ClientMatrixRun[]; source?: string }) {
  const gpuRuns = runs.filter((r) => r.renderer === "d3d11" || r.renderer === "vulkan");
  return (
    <div className="border-t border-line bg-surface-2 px-4 py-3 space-y-2">
      <div className="flex flex-wrap items-baseline justify-between gap-2">
        <div className="text-xs font-semibold text-fg">GPU, VRAM &amp; 1% / 0.1% low matrix (D3D11 vs Vulkan)</div>
        <span className="font-mono text-[11px] text-subtle">
          {gpuRuns.length > 0
            ? `${gpuRuns.length} ${source === "store" ? "live store" : "baseline"} GPU run${gpuRuns.length === 1 ? "" : "s"}`
            : "Slots wired for Wave 3 GPU sweeps & live client reports"}
        </span>
      </div>
      {gpuRuns.length > 0 ? (
        <div className="overflow-x-auto">
          <table className="w-full text-left font-mono text-[11px] border-collapse">
            <thead>
              <tr className="border-b border-line text-subtle">
                <th className="py-1.5 pr-3 font-medium">Scene / Config</th>
                <th className="py-1.5 pr-3 font-medium">Build</th>
                <th className="py-1.5 pr-3 font-medium text-right">Avg FPS</th>
                <th className="py-1.5 pr-3 font-medium text-right">1% Low</th>
                <th className="py-1.5 pr-3 font-medium text-right">0.1% Low</th>
                <th className="py-1.5 pr-3 font-medium text-right">GPU ms</th>
                <th className="py-1.5 font-medium text-right">VRAM</th>
              </tr>
            </thead>
            <tbody className="divide-y divide-line/60 text-fg-2">
              {gpuRuns.map((r) => (
                <tr key={r.id}>
                  <td className="py-1.5 pr-3 text-fg">
                    {r.scenario}
                    <span className="text-subtle">
                      {" "}
                      · {r.renderer.toUpperCase()}
                      {r.resolution ? ` ${r.resolution}` : ""}
                      {r.quality ? ` ${r.quality}` : ""}
                    </span>
                  </td>
                  <td className={`py-1.5 pr-3 ${r.variant === "ours" ? "text-accent" : "text-muted"}`}>
                    {r.variant === "ours" ? "Ours" : "Stock"}
                  </td>
                  <td className="py-1.5 pr-3 text-right">{r.avg_fps != null ? r.avg_fps.toFixed(1) : "—"}</td>
                  <td className="py-1.5 pr-3 text-right">{r.one_pct_low_fps != null ? r.one_pct_low_fps.toFixed(1) : "—"}</td>
                  <td className="py-1.5 pr-3 text-right">
                    {r.point_one_pct_low_fps != null ? r.point_one_pct_low_fps.toFixed(1) : "—"}
                  </td>
                  <td className="py-1.5 pr-3 text-right">{r.gpu_ms != null ? r.gpu_ms.toFixed(2) : "—"}</td>
                  <td className="py-1.5 text-right">{r.vram_used_mb != null ? `${Math.round(r.vram_used_mb)} MB` : "—"}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      ) : (
        <div className="grid grid-cols-2 gap-2 sm:grid-cols-4 font-mono text-[11px]">
          {[
            ["Avg / 1% / 0.1% Low FPS", "D3D11 vs Vulkan"],
            ["Dedicated VRAM & Spill", "1080p / 1440p / 4K"],
            ["Megabase Fly-In Hitch", "3k → 50k pieces"],
            ["Shader / PSO Stalls", "DXGI + NVML"],
          ].map(([k, v]) => (
            <div key={k} className="rounded border border-line bg-bg px-2.5 py-2 min-w-0">
              <div className="text-fg-2 truncate">{k}</div>
              <div className="text-subtle truncate">{v} · ready</div>
            </div>
          ))}
        </div>
      )}
    </div>
  );
}

function metricStatusLabel(m: CatalogMetricEntry): { text: string; cls: string } {
  if (m.live_now) return { text: "Live now", cls: "text-emerald-400" };
  if (m.status === "live_server") return { text: "Live server", cls: "text-emerald-400" };
  if (m.status === "live_client") return { text: "Client collector", cls: "text-accent" };
  if (m.status === "benchmark") return { text: "Benchmark baseline", cls: "text-fg-2" };
  return { text: "Queued Waves 2–4", cls: "text-subtle" };
}

export function PerformanceView({ status }: { status: StatusResp }) {
  const [compare, setCompare] = useState<MetricsCompareResp | null>(null);
  const [catalog, setCatalog] = useState<MetricsCatalogResp | null>(null);
  const [scaleMetric, setScaleMetric] = useState<"p99_ms" | "achieved_hz">("p99_ms");

  // 158-metric catalog drawer / expandable matrix state
  const [catalogOpen, setCatalogOpen] = useState(false);
  const [pillarFilter, setPillarFilter] = useState<PillarId | "all">("all");
  const [outcomeFilter, setOutcomeFilter] = useState<HumanOutcomeId | "all">("all");
  const [statusFilter, setStatusFilter] = useState<"all" | "live" | "planned">("all");
  const [search, setSearch] = useState("");

  const loadMetrics = useCallback(async () => {
    try {
      const [cmp, cat] = await Promise.all([
        api<MetricsCompareResp>("/api/metrics/compare"),
        api<MetricsCatalogResp>("/api/metrics/catalog"),
      ]);
      setCompare(cmp);
      setCatalog(cat);
    } catch {}
  }, []);

  useEffect(() => {
    void loadMetrics();
  }, [loadMetrics]);

  const online = status.maps.filter((m) => m.state === "online");
  const ram = online.reduce((n, m) => n + (m.stats?.ram_mb || 0), 0);
  const cpu = online.reduce((n, m) => n + (m.stats?.cpu_percent || 0), 0);
  const players = online.reduce((n, m) => n + m.players.length, 0);

  const allMetrics = useMemo(() => {
    if (!catalog) return [];
    return catalog.outcomes.flatMap((o) => o.metrics);
  }, [catalog]);

  const filteredMetrics = useMemo(() => {
    const q = search.trim().toLowerCase();
    return allMetrics.filter((m) => {
      if (pillarFilter !== "all" && m.pillar !== pillarFilter) return false;
      if (outcomeFilter !== "all" && m.outcome !== outcomeFilter) return false;
      if (statusFilter === "live" && m.status === "planned") return false;
      if (statusFilter === "planned" && m.status !== "planned") return false;
      if (q) {
        return (
          m.label.toLowerCase().includes(q) ||
          m.key.toLowerCase().includes(q) ||
          m.why_it_matters.toLowerCase().includes(q) ||
          m.pillar_label.toLowerCase().includes(q)
        );
      }
      return true;
    });
  }, [allMetrics, pillarFilter, outcomeFilter, statusFilter, search]);

  const jumpTo = (id: HumanOutcomeId) => {
    document.getElementById(`outcome-${id}`)?.scrollIntoView({ behavior: "smooth", block: "start" });
  };

  const scaling = compare?.scaling;
  const stockCurve = scaling?.stock ?? [
    {
      player_count: 30,
      variant: "stock",
      achieved_hz: 30,
      tick_mean_ms: 5.44,
      tick_p99_ms: 171,
      rss_mb: 7697,
      net_kbps_per_player: 15,
      cpu_pct: 100,
    },
  ];
  const oursCurve = scaling?.ours ?? [
    {
      player_count: 30,
      variant: "ours",
      achieved_hz: 120,
      tick_mean_ms: 1.05,
      tick_p99_ms: 13.6,
      rss_mb: 3669,
      net_kbps_per_player: 0,
      cpu_pct: 38,
    },
  ];
  const cliffs = scaling?.cliffs;
  const totalMetrics = catalog?.total_metrics ?? 158;
  const liveReadyCount = catalog
    ? catalog.counts.live_server + catalog.counts.live_client + catalog.counts.benchmark
    : 0;

  return (
    <div className="space-y-4">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <p className="text-sm text-muted max-w-2xl">
          Every measurement below maps to one of six outcomes players and hosts feel directly. Stock vs Ours is measured on the same maps and hardware, with live scaling curves wired to the cluster metrics store.
        </p>
        <Button size="sm" variant="secondary" onClick={() => void loadMetrics()}>
          <RefreshCw className="h-3.5 w-3.5" />
          Refresh
        </Button>
      </div>

      {/* Live cluster right-now bar + store status */}
      <Card className="px-4 py-3 space-y-2">
        {online.length > 0 ? (
          <div>
            <div className="text-sm text-fg">
              Right now: {online.length} map{online.length === 1 ? "" : "s"} online in {formatGb(ram)} of memory, using{" "}
              {Math.round(cpu)}% of one CPU core
              {players ? ` with ${players} player${players === 1 ? "" : "s"} on` : ""}.
            </div>
            <div className="mt-0.5 text-xs text-muted">
              Stock ARK needs about 5.7 GB and 72% of a core for one empty map.
            </div>
          </div>
        ) : (
          <div className="text-sm text-fg">No maps online right now — showing verified Stock-vs-Ours benchmarks.</div>
        )}
        <div className="flex flex-wrap items-center justify-between gap-2 pt-2 border-t border-line text-xs">
          <div className="flex flex-wrap items-center gap-1.5">
            {OUTCOME_TABS.map((o) => (
              <Button key={o.id} size="sm" variant="ghost" onClick={() => jumpTo(o.id)}>
                <span className="font-mono text-subtle">{o.num}.</span>
                {o.short}
              </Button>
            ))}
          </div>
          <span className="font-mono text-[11px] text-subtle">
            {compare?.source === "store"
              ? `${compare.store.total_runs} runs in metrics store`
              : "Verified baseline (live store ready)"}
            {" · "}
            {totalMetrics} metrics cataloged
          </span>
        </div>
      </Card>

      {/* Outcome 1: Player Capacity Cliff */}
      <div id="outcome-player_capacity">
        <Card className="overflow-hidden">
          <CardHeader
            title="1. Player capacity cliff"
            description="How many players before the map lags? Locked 30 / 60 / 120 Hz scaling from 1 to 1,000 players."
            actions={
              <Segmented
                size="xs"
                value={scaleMetric}
                onChange={setScaleMetric}
                options={[
                  ["p99_ms", "p99 Tick (ms)"],
                  ["achieved_hz", "Tick Rate (Hz)"],
                ]}
              />
            }
          />
          <div className="px-4 py-3 space-y-3 border-b border-line">
            <ScalingLadderChart
              ladderTargets={scaling?.ladder_targets ?? [1, 10, 30, 70, 100, 250, 500, 1000]}
              stock={stockCurve}
              ours={oursCurve}
              metric={scaleMetric}
            />
            <div className="grid grid-cols-1 gap-2 sm:grid-cols-3 text-xs font-mono">
              {(
                [
                  ["30 Hz official floor (<=33.3 ms)", cliffs?.stock.hz30, cliffs?.ours.hz30],
                  ["60 Hz smooth PvP (<=16.7 ms)", cliffs?.stock.hz60, cliffs?.ours.hz60],
                  ["120 Hz esports (<=8.3 ms)", cliffs?.stock.hz120, cliffs?.ours.hz120],
                ] as const
              ).map(([label, sVal, oVal]) => (
                <div key={label} className="rounded border border-line bg-surface-2 px-3 py-2">
                  <div className="text-[11px] text-muted font-sans">{label}</div>
                  <div className="mt-1 flex items-baseline justify-between gap-2">
                    <span className="text-subtle">Stock: {sVal != null ? `${sVal}p` : "<30p"}</span>
                    <span className="font-semibold text-accent">
                      Ours: {oVal != null ? `${oVal}p+` : scaling?.source === "store" ? "measured" : "1.05 ms mean"}
                    </span>
                  </div>
                </div>
              ))}
            </div>
            <div className="text-xs text-subtle">
              {scaling?.source === "store"
                ? `Live scaling curve from /srv/ark/metrics (${stockCurve.length} Stock, ${oursCurve.length} Ours points).`
                : "Today's verified 30-player Stock-vs-Ours point is plotted above; 70 → 1,000 player steps populate automatically once Wave 2 arkswarm sweeps are ingested."}
            </div>
          </div>
          <Bars rows={CAPACITY_COMPARE} />
          <LiveStoreDeltaStrip rows={compare?.by_outcome.player_capacity} source={compare?.source} />
        </Card>
      </div>

      {/* Outcome 2: Hosting Economics */}
      <div id="outcome-hosting_economics">
        <Card className="overflow-hidden">
          <CardHeader
            title="2. Hosting economics"
            description="What does a real cluster cost to run? Memory density, idle CPU draw, and players per core."
          />
          <Bars rows={ECONOMICS_COMPARE} />
          <div className="border-t border-line">
            <WinRows rows={ECONOMICS_WINS} />
          </div>
          <LiveStoreDeltaStrip rows={compare?.by_outcome.hosting_economics} source={compare?.source} />
        </Card>
      </div>

      {/* Outcome 3: Client Smoothness & Bases */}
      <div id="outcome-client_smoothness">
        <Card className="overflow-hidden">
          <CardHeader
            title="3. Client smoothness & bases"
            description="Does my game feel buttery or hitch constantly? Base chunk collapse, CPU FPS, tame render time, and GPU/VRAM pacing."
          />
          <Bars rows={CLIENT_COMPARE} />
          <div className="border-t border-line">
            <WinRows rows={CLIENT_WINS} />
          </div>
          <ClientGpuMatrix runs={compare?.client_matrix ?? []} source={compare?.source} />
          <LiveStoreDeltaStrip rows={compare?.by_outcome.client_smoothness} source={compare?.source} />
        </Card>
      </div>

      {/* Outcome 4: Combat & Hitreg Fairness */}
      <div id="outcome-combat_fairness">
        <Card className="overflow-hidden">
          <CardHeader
            title="4. Combat & hitreg fairness"
            description="Do my shots actually land where I aim? High-rate sync, live animated hitboxes, 0 ms hitreg settle, and 0% reload lock."
          />
          <WinRows rows={COMBAT_WINS} />
          <LiveStoreDeltaStrip rows={compare?.by_outcome.combat_fairness} source={compare?.source} />
        </Card>
      </div>

      {/* Outcome 5: Day-30 Longevity */}
      <div id="outcome-day30_longevity">
        <Card className="overflow-hidden">
          <CardHeader
            title="5. Day-30 longevity"
            description="Does it stay fast after a month of megabases and breeding? Autosave pauses, adaptive tick, zero-poll mods, and zswap."
          />
          <Bars rows={DAY30_COMPARE} />
          <LiveStoreDeltaStrip rows={compare?.by_outcome.day30_longevity} source={compare?.source} />
        </Card>
      </div>

      {/* Outcome 6: Time-to-Fun & Zero-Downtime Ops */}
      <div id="outcome-time_to_fun">
        <Card className="overflow-hidden">
          <CardHeader
            title="6. Time-to-fun & zero-downtime ops"
            description="How fast do I get in and stay playing? Fast server browser, 0 s crash rejoin, 2.7× cold load, and 9.7 s live cluster rollouts."
          />
          <WinRows rows={TIMETOFUN_WINS} />
          <LiveStoreDeltaStrip rows={compare?.by_outcome.time_to_fun} source={compare?.source} />
        </Card>
      </div>

      {/* 158-Metric Compiler-Checked Catalog Drawer / Expandable Matrix */}
      <Card className="overflow-hidden">
        <CardHeader
          title={`Metric catalog (${totalMetrics} metrics across 7 pillars)`}
          description={
            catalog
              ? `${catalog.counts.live_server} live server · ${catalog.counts.live_client} client collector · ${catalog.counts.benchmark} benchmark baseline · ${catalog.counts.planned} queued in Waves 2–4${catalog.live_now_count > 0 ? ` · ${catalog.live_now_count} streaming live right now` : ""}`
              : "Compiler-checked registry from crates/ark-metrics covering all 7 pillars and 6 outcomes."
          }
          actions={
            <Button
              size="sm"
              variant={catalogOpen ? "primary" : "secondary"}
              onClick={() => setCatalogOpen((v) => !v)}
            >
              {catalogOpen ? <ChevronDown className="h-3.5 w-3.5" /> : <ChevronRight className="h-3.5 w-3.5" />}
              {catalogOpen ? "Hide matrix" : `Inspect all ${totalMetrics} metrics`}
            </Button>
          }
        />

        {catalog && (
          <div className="px-4 py-3 grid grid-cols-2 gap-2 sm:grid-cols-4 lg:grid-cols-7 border-b border-line bg-surface-2 text-xs">
            {catalog.pillars.map((p) => {
              const active = pillarFilter === p.id && catalogOpen;
              return (
                <button
                  key={p.id}
                  type="button"
                  onClick={() => {
                    setCatalogOpen(true);
                    setPillarFilter((cur) => (cur === p.id ? "all" : p.id));
                  }}
                  className={`rounded-md border px-2.5 py-2 text-left transition-colors min-w-0 ${
                    active
                      ? "border-accent bg-hover text-fg"
                      : "border-line bg-bg text-fg-2 hover:border-line-strong hover:bg-hover/60"
                  }`}
                >
                  <div className="text-[11px] font-medium truncate">{p.label.split("&")[0].trim()}</div>
                  <div className="mt-0.5 font-mono text-[11px] text-subtle">
                    <span className="text-fg">{p.live_count}</span>/{p.metric_count} ready
                  </div>
                </button>
              );
            })}
          </div>
        )}

        {catalogOpen && (
          <div>
            {!catalog ? (
              <Empty>Loading 158-metric catalog…</Empty>
            ) : (
              <>
                <div className="flex flex-wrap items-center gap-2 border-b border-line px-4 py-2.5 bg-surface">
                  <div className="relative flex-1 min-w-[180px]">
                    <Search className="pointer-events-none absolute left-2.5 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-subtle" />
                    <Input
                      value={search}
                      onChange={(e) => setSearch(e.target.value)}
                      placeholder="Filter metric name, key, or why it matters…"
                      className="pl-8"
                    />
                  </div>
                  <Select
                    value={pillarFilter}
                    onChange={(e) => setPillarFilter(e.target.value as PillarId | "all")}
                    aria-label="Filter by pillar"
                    className="w-44"
                  >
                    <option value="all">All 7 pillars</option>
                    {catalog.pillars.map((p) => (
                      <option key={p.id} value={p.id}>
                        {p.label} ({p.metric_count})
                      </option>
                    ))}
                  </Select>
                  <Select
                    value={outcomeFilter}
                    onChange={(e) => setOutcomeFilter(e.target.value as HumanOutcomeId | "all")}
                    aria-label="Filter by outcome"
                    className="w-44"
                  >
                    <option value="all">All 6 outcomes</option>
                    {catalog.outcomes.map((o) => (
                      <option key={o.id} value={o.id}>
                        {o.label} ({o.metric_count})
                      </option>
                    ))}
                  </Select>
                  <Segmented
                    size="xs"
                    value={statusFilter}
                    onChange={setStatusFilter}
                    options={[
                      ["all", `All (${totalMetrics})`],
                      ["live", `Wired (${liveReadyCount})`],
                      ["planned", `Waves 2–4 (${catalog.counts.planned})`],
                    ]}
                  />
                </div>

                <div className="px-4 py-1.5 border-b border-line bg-surface-2 text-[11px] font-mono text-subtle">
                  Showing {filteredMetrics.length} of {totalMetrics} metrics
                </div>

                {filteredMetrics.length === 0 ? (
                  <Empty>No metrics match the current filter.</Empty>
                ) : (
                  <div className="max-h-[460px] overflow-y-auto divide-y divide-line text-xs">
                    {filteredMetrics.map((m) => {
                      const st = metricStatusLabel(m);
                      const dirTxt =
                        m.direction === "higher_better"
                          ? "higher better"
                          : m.direction === "lower_better"
                            ? "lower better"
                            : "parity";
                      return (
                        <div key={m.key} className="px-4 py-2.5 space-y-0.5">
                          <div className="flex flex-col gap-0.5 sm:flex-row sm:items-baseline sm:justify-between sm:gap-3">
                            <div className="min-w-0">
                              <span className="font-medium text-fg">{m.label}</span>{" "}
                              <span className="font-mono text-[11px] text-subtle">{m.key}</span>
                            </div>
                            <div className="flex flex-wrap items-baseline gap-x-2.5 gap-y-0.5 shrink-0 font-mono text-[11px]">
                              <span className="text-muted">
                                {m.unit_suffix || m.unit} · {dirTxt}
                              </span>
                              <span className={`font-medium ${st.cls}`}>{st.text}</span>
                            </div>
                          </div>
                          <div className="text-xs text-muted">{m.why_it_matters}</div>
                          <div className="text-[11px] text-subtle">
                            {m.pillar_label} · {m.outcome_label}
                          </div>
                        </div>
                      );
                    })}
                  </div>
                )}
              </>
            )}
          </div>
        )}
      </Card>
    </div>
  );
}
