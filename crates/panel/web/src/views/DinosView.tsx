import { useCallback, useEffect, useMemo, useState } from "react";
import { RefreshCw } from "lucide-react";
import type { DinoCensusResp, StatusResp } from "../lib/types";
import { api } from "../lib/api";
import { Button, Card, Input, Segmented, Select, Tabs } from "../components/ui";

type PanelTab = "species" | "zones";
type SpeciesFilter = "all" | "aggressive" | "passive";
type SpeciesSort = "count" | "avg" | "high" | "name";
type ZoneFilter = "below" | "activity" | "all";
type WindowChoice = "5m" | "10m";

function formatClock(unixSeconds: number): string {
  try {
    return new Date(unixSeconds * 1000).toLocaleTimeString("en-US", {
      timeZone: "America/Detroit",
      hour: "numeric",
      minute: "2-digit",
      second: "2-digit",
      hour12: true,
    });
  } catch {
    return "";
  }
}

function formatTracked(secs: number): string {
  if (secs < 60) return `${secs}s tracked`;
  const mins = Math.floor(secs / 60);
  if (mins < 60) return `${mins} min tracked`;
  return `${Math.floor(mins / 60)}h ${mins % 60}m tracked`;
}

export function DinosView({ status }: { status: StatusResp }) {
  const onlineMaps = useMemo(() => status.maps.filter((m) => m.state === "online"), [status.maps]);
  const [selectedMap, setSelectedMap] = useState<string>(() => {
    const island = status.maps.find((m) => m.map === "TheIsland" && m.state === "online");
    return island?.map || onlineMaps[0]?.map || status.maps[0]?.map || "TheIsland";
  });

  useEffect(() => {
    if (!onlineMaps.length) return;
    if (!onlineMaps.some((m) => m.map === selectedMap)) {
      const island = onlineMaps.find((m) => m.map === "TheIsland");
      setSelectedMap(island?.map || onlineMaps[0].map);
    }
  }, [onlineMaps, selectedMap]);

  const [data, setData] = useState<DinoCensusResp | null>(null);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const [subTab, setSubTab] = useState<PanelTab>("species");
  const [speciesQuery, setSpeciesQuery] = useState("");
  const [speciesFilter, setSpeciesFilter] = useState<SpeciesFilter>("all");
  const [speciesSort, setSpeciesSort] = useState<SpeciesSort>("count");

  const [zoneQuery, setZoneQuery] = useState("");
  const [zoneFilter, setZoneFilter] = useState<ZoneFilter>("below");
  const [zoneWindow, setZoneWindow] = useState<WindowChoice>("5m");

  const load = useCallback(async (map: string, forceRefresh: boolean) => {
    if (!map) return;
    setLoading(true);
    setError(null);
    try {
      const q = forceRefresh ? "?refresh=1" : "";
      const resp = await api<DinoCensusResp>(`/api/map/${encodeURIComponent(map)}/dinos${q}`);
      setData(resp);
    } catch (e) {
      setError(e instanceof Error ? e.message : "Could not load wild dino census.");
      setData(null);
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    if (onlineMaps.some((m) => m.map === selectedMap)) {
      void load(selectedMap, false);
    } else {
      setData(null);
      setError(null);
    }
  }, [selectedMap, onlineMaps, load]);

  const maxSpeciesCount = useMemo(() => {
    if (!data?.species.length) return 1;
    return Math.max(1, ...data.species.map((s) => s.count));
  }, [data]);

  const filteredSpecies = useMemo(() => {
    if (!data) return [];
    const q = speciesQuery.trim().toLowerCase();
    const list = data.species.filter((s) => {
      if (speciesFilter === "aggressive" && s.aggressive === 0) return false;
      if (speciesFilter === "passive" && s.aggressive > 0) return false;
      if (q && !s.species.toLowerCase().includes(q) && !s.class_name.toLowerCase().includes(q)) return false;
      return true;
    });
    return [...list].sort((a, b) => {
      switch (speciesSort) {
        case "avg":
          return b.avg_level - a.avg_level || b.count - a.count;
        case "high":
          return b.level_120_plus - a.level_120_plus || b.count - a.count;
        case "name":
          return a.species.localeCompare(b.species);
        case "count":
        default:
          return b.count - a.count || a.species.localeCompare(b.species);
      }
    });
  }, [data, speciesQuery, speciesFilter, speciesSort]);

  const filteredZones = useMemo(() => {
    if (!data) return [];
    const q = zoneQuery.trim().toLowerCase();
    return data.zones.filter((z) => {
      if (!z.enabled) return false;
      if (zoneFilter === "below" && !z.below_normal) return false;
      if (zoneFilter === "activity") {
        const sp = zoneWindow === "5m" ? z.spawns_5m : z.spawns_10m;
        const dt = zoneWindow === "5m" ? z.deaths_5m : z.deaths_10m;
        if (sp === 0 && dt === 0) return false;
      }
      if (q && !z.name.toLowerCase().includes(q) && !z.container.toLowerCase().includes(q)) return false;
      return true;
    });
  }, [data, zoneQuery, zoneFilter, zoneWindow]);

  const spawnsWin = data ? (zoneWindow === "5m" ? data.spawns_5m : data.spawns_10m) : 0;
  const deathsWin = data ? (zoneWindow === "5m" ? data.deaths_5m : data.deaths_10m) : 0;

  return (
    <div className="space-y-4">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div className="flex items-center gap-2 min-w-0 flex-1 sm:flex-initial">
          <Select
            aria-label="Choose map"
            value={selectedMap}
            onChange={(e) => setSelectedMap(e.target.value)}
            className="w-full sm:w-52"
          >
            {status.maps.map((m) => (
              <option key={m.map} value={m.map} disabled={m.state !== "online"}>
                {m.title}
                {m.state !== "online" ? ` (${m.state})` : ""}
              </option>
            ))}
          </Select>
          <Button
            variant="secondary"
            disabled={loading || !onlineMaps.some((m) => m.map === selectedMap)}
            onClick={() => void load(selectedMap, true)}
          >
            <RefreshCw className={`w-3.5 h-3.5 ${loading ? "animate-spin" : ""}`} />
            Refresh
          </Button>
        </div>
        {data && (
          <div className="text-xs text-subtle">
            Updated {formatClock(data.generated_at)} · scanned in {data.scan_ms.toFixed(0)} ms
            {data.stale ? " (cached)" : ""}
          </div>
        )}
      </div>

      {!onlineMaps.length ? (
        <Card className="px-4 py-6 text-sm text-muted">
          No maps are running right now. Start a map from Cluster to inspect its wild dinos.
        </Card>
      ) : error ? (
        <Card className="px-4 py-4 text-sm text-red-400">{error}</Card>
      ) : !data ? (
        <Card className="px-4 py-6 text-sm text-muted">
          {loading ? "Scanning wild dinos on the server…" : "Pick a running map to inspect its wild dinos."}
        </Card>
      ) : (
        <>
          <Card className="px-4 py-3.5 space-y-2.5">
            <div className="flex flex-wrap items-baseline justify-between gap-2">
              <div className="text-base font-semibold text-fg">
                {data.total_wild.toLocaleString()} wild dinos across {data.species_count} species
              </div>
              {data.total_tamed > 0 && (
                <div className="text-xs text-subtle">{data.total_tamed.toLocaleString()} tamed not counted</div>
              )}
            </div>

            <div className="grid gap-x-6 gap-y-2 pt-1 border-t border-line text-xs sm:grid-cols-3">
              <div>
                <div className="text-muted">Wild levels</div>
                <div className="mt-0.5 text-sm font-medium text-fg">
                  Avg {data.avg_level.toFixed(1)}{" "}
                  <span className="font-normal text-muted">
                    ({data.min_level}–{data.max_level})
                  </span>
                </div>
                <div className="text-subtle">{data.level_120_plus.toLocaleString()} at level 120+</div>
              </div>

              <div>
                <div className="text-muted">Aggressive</div>
                <div className="mt-0.5 text-sm font-medium text-fg">
                  {data.aggressive_pct.toFixed(1)}%{" "}
                  <span className="font-normal text-muted">({data.aggressive_count.toLocaleString()})</span>
                </div>
                <div className="text-subtle">Attack on sight (AI targeting)</div>
              </div>

              <div>
                <div className="text-muted">Spawn zones</div>
                <div className="mt-0.5 text-sm font-medium text-fg">
                  {data.zones_enabled} active ·{" "}
                  <span className={data.zones_below_normal > 0 ? "text-amber-400" : "text-emerald-400"}>
                    {data.zones_below_normal} below normal
                  </span>
                </div>
                <div className="text-subtle">
                  Last {zoneWindow === "5m" ? "5 min" : "10 min"}: +{spawnsWin} spawned, -{deathsWin} died (
                  {formatTracked(data.tracking_s)})
                </div>
              </div>
            </div>
          </Card>

          <Card className="overflow-hidden">
            <Tabs<PanelTab>
              value={subTab}
              onChange={setSubTab}
              tabs={[
                ["species", `Species (${data.species_count})`],
                [
                  "zones",
                  `Spawn zones (${data.zones_below_normal} below normal / ${data.zones_enabled})`,
                ],
              ]}
            />

            {subTab === "species" ? (
              <div>
                <div className="flex flex-wrap items-center gap-2 border-b border-line px-4 py-2.5">
                  <Input
                    value={speciesQuery}
                    onChange={(e) => setSpeciesQuery(e.target.value)}
                    placeholder="Filter species…"
                    className="flex-1 min-w-[140px]"
                  />
                  <Segmented<SpeciesFilter>
                    value={speciesFilter}
                    onChange={setSpeciesFilter}
                    size="xs"
                    options={[
                      ["all", "All"],
                      ["aggressive", "Aggressive"],
                      ["passive", "Passive"],
                    ]}
                  />
                  <Select
                    aria-label="Sort species"
                    value={speciesSort}
                    onChange={(e) => setSpeciesSort(e.target.value as SpeciesSort)}
                    className="w-32"
                  >
                    <option value="count">Sort: Count</option>
                    <option value="avg">Sort: Avg level</option>
                    <option value="high">Sort: 120+</option>
                    <option value="name">Sort: Name</option>
                  </Select>
                </div>

                {filteredSpecies.length === 0 ? (
                  <div className="px-4 py-6 text-xs text-muted">No species match this filter.</div>
                ) : (
                  <div className="divide-y divide-line">
                    {filteredSpecies.map((s) => {
                      const barPct = Math.max(1.5, (s.count / maxSpeciesCount) * 100);
                      const aggLabel =
                        s.aggressive === 0
                          ? "Passive"
                          : s.aggressive === s.count
                            ? "Aggressive"
                            : `${s.aggressive_pct.toFixed(0)}% aggressive`;
                      return (
                        <div key={s.species} className="px-4 py-2.5">
                          <div className="flex items-baseline justify-between gap-3">
                            <div className="min-w-0 flex items-baseline gap-2">
                              <span className="text-sm font-medium text-fg truncate">{s.species}</span>
                              <span className={`text-xs shrink-0 ${s.aggressive > 0 ? "text-amber-400" : "text-subtle"}`}>
                                {aggLabel}
                              </span>
                            </div>
                            <div className="text-sm font-semibold text-fg tabular-nums shrink-0">
                              {s.count.toLocaleString()}
                            </div>
                          </div>
                          <div className="mt-1.5 h-1.5 w-full rounded bg-surface-2 overflow-hidden">
                            <div
                              className={`h-full rounded ${s.aggressive > 0 ? "bg-amber-400" : "bg-accent"}`}
                              style={{ width: `${barPct}%` }}
                            />
                          </div>
                          <div className="mt-1.5 flex flex-wrap items-center gap-x-3 gap-y-0.5 text-xs text-muted">
                            <span>Avg lvl {s.avg_level.toFixed(1)}</span>
                            <span>
                              Range {s.min_level}–{s.max_level}
                            </span>
                            <span className={s.level_120_plus > 0 ? "text-fg-2" : "text-subtle"}>
                              {s.level_120_plus.toLocaleString()} at 120+
                            </span>
                          </div>
                        </div>
                      );
                    })}
                  </div>
                )}
              </div>
            ) : (
              <div>
                <div className="flex flex-wrap items-center gap-2 border-b border-line px-4 py-2.5">
                  <Input
                    value={zoneQuery}
                    onChange={(e) => setZoneQuery(e.target.value)}
                    placeholder="Filter spawn zone or biome…"
                    className="flex-1 min-w-[140px]"
                  />
                  <Segmented<ZoneFilter>
                    value={zoneFilter}
                    onChange={setZoneFilter}
                    size="xs"
                    options={[
                      ["below", `Below normal (${data.zones_below_normal})`],
                      ["activity", "Recent activity"],
                      ["all", `All (${data.zones_enabled})`],
                    ]}
                  />
                  <Segmented<WindowChoice>
                    value={zoneWindow}
                    onChange={setZoneWindow}
                    size="xs"
                    options={[
                      ["5m", "5 min"],
                      ["10m", "10 min"],
                    ]}
                  />
                </div>

                {filteredZones.length === 0 ? (
                  <div className="px-4 py-6 text-xs text-muted">
                    {zoneFilter === "below"
                      ? "Every active spawn zone is at or above normal."
                      : zoneFilter === "activity"
                        ? `No spawns or deaths recorded in the last ${zoneWindow === "5m" ? "5" : "10"} minutes yet (${formatTracked(data.tracking_s)}).`
                        : "No spawn zones match this filter."}
                  </div>
                ) : (
                  <div className="divide-y divide-line">
                    {filteredZones.slice(0, 200).map((z) => {
                      const sp = zoneWindow === "5m" ? z.spawns_5m : z.spawns_10m;
                      const dt = zoneWindow === "5m" ? z.deaths_5m : z.deaths_10m;
                      const fillBar = Math.min(100, Math.max(z.current > 0 ? 2 : 0, z.fill_pct));
                      const barColor =
                        z.below_normal && z.current === 0
                          ? "bg-red-500"
                          : z.below_normal
                            ? "bg-amber-400"
                            : "bg-accent";
                      return (
                        <div key={z.name} className="px-4 py-2.5">
                          <div className="flex items-baseline justify-between gap-3">
                            <div className="min-w-0">
                              <span className="text-sm font-medium text-fg">
                                {z.container || z.name}
                              </span>
                              {z.container && (
                                <span className="ml-2 text-xs text-subtle break-all">{z.name}</span>
                              )}
                            </div>
                            <div
                              className={`text-sm font-semibold tabular-nums shrink-0 ${
                                z.below_normal ? "text-amber-400" : "text-fg"
                              }`}
                            >
                              {z.current} / {z.desired}
                              <span className="ml-1.5 text-xs font-normal text-muted">
                                ({Math.round(z.fill_pct)}%)
                              </span>
                            </div>
                          </div>
                          <div className="mt-1.5 h-1.5 w-full rounded bg-surface-2 overflow-hidden">
                            <div className={`h-full rounded ${barColor}`} style={{ width: `${fillBar}%` }} />
                          </div>
                          <div className="mt-1.5 flex flex-wrap items-center gap-x-3 gap-y-0.5 text-xs text-muted">
                            <span>
                              {zoneWindow === "5m" ? "5m" : "10m"}: +{sp} spawned, -{dt} died
                            </span>
                            {z.live_dinos !== z.current && <span>{z.live_dinos} live in volume</span>}
                            {z.num_spawn_failures > 0 && (
                              <span className="text-amber-400">
                                {z.num_spawn_failures.toLocaleString()} spawn failures
                              </span>
                            )}
                            {z.below_normal && <span className="text-amber-400">Below normal</span>}
                          </div>
                        </div>
                      );
                    })}
                    {filteredZones.length > 200 && (
                      <div className="px-4 py-2.5 text-xs text-subtle">
                        Showing first 200 of {filteredZones.length} zones — filter by biome or zone name to narrow down.
                      </div>
                    )}
                  </div>
                )}
              </div>
            )}
          </Card>
        </>
      )}
    </div>
  );
}
