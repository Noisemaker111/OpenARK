// Who plays when, what they do and don't do, and what makes the game slow for them.
// Data: GET /api/analytics (crates/panel/src/analytics.rs).
import { useEffect, useMemo, useState } from "react";
import { api, durSec } from "../lib/api";
import { Card, CardHeader, Empty, Segmented, Select } from "../components/ui";

type Named = { name: string; n: number };
type Player = {
  secs: number;
  level: number;
  maps: Record<string, number>;
  kills: Array<{ name: string; wild: boolean; n: number; max_level: number }>;
  deaths: Array<{ t: number; map: string; by: string; w: string; l: number; lat?: number; lon?: number }>;
  tames: Array<{ t: number; map: string; c: string; l: number }>;
  tame_deaths: Array<{ t: number; map: string; c: string; l: number; by: string }>;
  engrams: Array<{ t: number; c: string }>;
  levelups: Named[];
  crafts: Named[];
  builds: Named[];
  harvests: Named[];
  rides: Named[];
  dmg_out: Array<{ weapon: string; target: string; hits: number; dmg: number }>;
  dmg_in: Array<{ from: string; hits: number; dmg: number }>;
};
type Bucket = {
  t: number;
  s: number;
  map: string;
  phase: string;
  fps: number;
  p50: number;
  p95: number;
  p99: number;
  max: number;
  gt: number;
  rt: number;
  gpu: number;
  bound: string;
  hitches: number;
  read_mb: number;
  ram_mb: number;
  lat?: number;
  lon?: number;
  top_gt?: string[];
  top_rt?: string[];
};
type ClientSession = {
  id: string;
  machine: string;
  player: string;
  gpu: string;
  renderer: string;
  start: number;
  end: number;
  buckets: Bucket[];
  loads: Array<{ t: number; map: string; secs: number; read_mb: number }>;
};
type Resp = {
  days: number;
  maps: Array<{ map: string; title: string }>;
  players: Record<string, Player>;
  sessions: Array<{ p: string; map: string; start: number; end: number; secs: number }>;
  heat: Record<string, { cells: Array<[number, number, number]>; visited_cells: number }>;
  recent: Array<{ t: number; map: string; p: string; what: string }>;
  cost: Array<{ map: string; t: number; us_per_min: number; taps_per_min: number; players: number }>;
  never: {
    maps: string[];
    tamed: string[];
    killed: string[];
    engrams: string[];
    crafted: number;
    stats: string[];
    creatures_total: number;
    engrams_total: number;
    items_total: number;
  };
  clients: ClientSession[];
};

const TZ = "America/Detroit";
const clock = (ms: number) => new Date(ms).toLocaleString("en-US", { timeZone: TZ, month: "short", day: "numeric", hour: "numeric", minute: "2-digit", hour12: true });
const timeOnly = (ms: number) => new Date(ms).toLocaleTimeString("en-US", { timeZone: TZ, hour: "numeric", minute: "2-digit", hour12: true });
const detroit = (ms: number) => {
  const parts = new Intl.DateTimeFormat("en-US", { timeZone: TZ, year: "numeric", month: "2-digit", day: "2-digit", hour: "numeric", hour12: false }).formatToParts(new Date(ms));
  const get = (k: string) => parts.find((p) => p.type === k)?.value || "0";
  return { day: `${get("year")}-${get("month")}-${get("day")}`, hour: Number(get("hour")) % 24 };
};
const BOUND: Record<string, string> = {
  gpu: "graphics card",
  game_thread: "game thread (CPU)",
  render_thread: "render thread (CPU)",
  stalled_io_or_wait: "waiting (disk or loading)",
};

/** Minutes online per Detroit day and hour, from the sessions. */
function hourGrid(sessions: Resp["sessions"], who: string) {
  const grid = new Map<string, number[]>();
  for (const s of sessions) {
    if (who !== "all" && s.p !== who) continue;
    for (let t = s.start; t < s.end; ) {
      const next = Math.min(s.end, (Math.floor(t / 3_600_000) + 1) * 3_600_000);
      const { day, hour } = detroit(t);
      const row = grid.get(day) || new Array(24).fill(0);
      row[hour] += (next - t) / 60_000;
      grid.set(day, row);
      t = next;
    }
  }
  return grid;
}

function Bars({ rows, unit = "", max }: { rows: Array<{ label: string; value: number; note?: string }>; unit?: string; max?: number }) {
  if (!rows.length) return <div className="px-4 py-3 text-xs text-subtle">Nothing yet.</div>;
  const top = max ?? Math.max(...rows.map((r) => r.value));
  return (
    <div className="space-y-1.5 px-4 py-3">
      {rows.map((r) => (
        <div key={r.label} className="flex items-center gap-2" title={r.note}>
          <div className="w-36 shrink-0 truncate text-xs text-fg-2 sm:w-48">{r.label}</div>
          <div className="h-2 flex-1">
            <div className="h-2 rounded-r bg-accent" style={{ width: `${Math.max(1.5, (r.value / (top || 1)) * 100)}%` }} />
          </div>
          <div className="w-20 shrink-0 text-right text-xs text-muted">
            {unit === "time" ? durSec(r.value) : `${Math.round(r.value).toLocaleString()}${unit}`}
          </div>
        </div>
      ))}
    </div>
  );
}

function Calendar({ data, who }: { data: Resp; who: string }) {
  const grid = useMemo(() => hourGrid(data.sessions, who), [data.sessions, who]);
  const days: string[] = [];
  for (let i = data.days - 1; i >= 0; i--) days.push(detroit(Date.now() - i * 86_400_000).day);
  const max = Math.max(1, ...[...grid.values()].flat());
  const total = [...grid.values()].flat().reduce((a, b) => a + b, 0);
  const playedDays = days.filter((d) => (grid.get(d) || []).some((m) => m > 0)).length;
  return (
    <Card className="overflow-hidden">
      <CardHeader
        title="When you play"
        description={`${total ? `${durSec(total * 60)} on in the last ${data.days} days, on ${playedDays} of them.` : `Nobody was on in the last ${data.days} days.`} Each square is one hour (Detroit time); darker means more of that hour online.`}
      />
      <div className="px-4 py-3">
        <div>
          <div className="mb-1 flex pl-11 text-[10px] text-subtle">
            {Array.from({ length: 24 }, (_, h) => (
              <div key={h} className="flex-1 text-center">
                {h % 6 === 0 ? (h === 0 ? "12a" : h === 12 ? "12p" : h < 12 ? `${h}a` : `${h - 12}p`) : ""}
              </div>
            ))}
          </div>
          {days.map((d) => {
            const row = grid.get(d) || new Array(24).fill(0);
            const label = new Date(`${d}T12:00:00`).toLocaleDateString("en-US", { month: "short", day: "numeric" });
            return (
              <div key={d} className="flex items-center gap-0">
                <div className="w-11 shrink-0 text-[10px] text-subtle">{label}</div>
                {row.map((m, h) => (
                  <div key={h} className="flex-1 p-[1px]" title={`${label} ${h}:00 — ${Math.round(m)} min`}>
                    <div className="h-3 rounded-[2px] bg-line" style={m > 0 ? { background: `color-mix(in srgb, var(--color-accent) ${20 + (m / max) * 80}%, var(--color-line))` } : undefined} />
                  </div>
                ))}
              </div>
            );
          })}
        </div>
      </div>
    </Card>
  );
}

function PlayerCard({ name, p, titles }: { name: string; p: Player; titles: Map<string, string> }) {
  const kills = p.kills.reduce((a, k) => a + k.n, 0);
  const dealt = p.dmg_out.reduce((a, d) => a + d.dmg, 0);
  const weapons = new Map<string, number>();
  for (const d of p.dmg_out) weapons.set(d.weapon, (weapons.get(d.weapon) || 0) + d.dmg);
  const targets = new Map<string, number>();
  for (const d of p.dmg_out) targets.set(d.target, (targets.get(d.target) || 0) + d.dmg);
  const top = <T,>(m: Map<string, T>) => [...m.entries()].sort((a, b) => Number(b[1]) - Number(a[1])).slice(0, 8);
  const named = (rows: Named[], n = 8) => rows.slice(0, n).map((r) => ({ label: r.name, value: r.n }));
  return (
    <Card className="overflow-hidden">
      <CardHeader
        title={name}
        description={`${durSec(p.secs)} on · level ${p.level || "?"} · ${kills} kills · ${p.deaths.length} deaths · ${p.tames.length} tames · ${p.engrams.length} engrams learned · ${Math.round(dealt).toLocaleString()} damage dealt`}
      />
      <div className="grid divide-line md:grid-cols-2 md:divide-x">
        <div className="divide-y divide-line">
          <Section title="Time per map">
            <Bars rows={Object.entries(p.maps).map(([m, s]) => ({ label: titles.get(m) || m, value: s }))} unit="time" />
          </Section>
          <Section title="Kills">
            <Bars rows={p.kills.slice(0, 10).map((k) => ({ label: `${k.name}${k.wild ? "" : " (tamed)"}`, value: k.n, note: `highest level ${k.max_level}` }))} />
          </Section>
          <Section title="Damage dealt, by what they used">
            <Bars rows={top(weapons).map(([w, v]) => ({ label: w, value: v }))} />
          </Section>
          <Section title="Damage dealt, to what">
            <Bars rows={top(targets).map(([w, v]) => ({ label: w, value: v }))} />
          </Section>
          <Section title="Damage taken, from what">
            <Bars rows={p.dmg_in.slice(0, 8).map((d) => ({ label: d.from, value: d.dmg, note: `${d.hits} hits` }))} />
          </Section>
          <Section title="Creatures ridden">
            <Bars rows={named(p.rides)} unit="time" />
          </Section>
        </div>
        <div className="divide-y divide-line">
          <Section title="Deaths">
            {p.deaths.length ? (
              <div className="divide-y divide-line">
                {p.deaths
                  .slice(-8)
                  .reverse()
                  .map((d) => (
                    <div key={d.t} className="flex justify-between gap-3 px-4 py-1.5 text-xs">
                      <span className="text-fg-2">
                        {d.by || "unknown"} {d.w ? <span className="text-subtle">({d.w})</span> : null}
                      </span>
                      <span className="shrink-0 text-subtle">
                        {titles.get(d.map) || d.map}
                        {d.lat !== undefined ? ` ${d.lat}, ${d.lon}` : ""} · {clock(d.t)}
                      </span>
                    </div>
                  ))}
              </div>
            ) : (
              <div className="px-4 py-3 text-xs text-subtle">No deaths.</div>
            )}
          </Section>
          <Section title="Tames">
            <Bars rows={countBy(p.tames.map((t) => t.c)).map(([c, n]) => ({ label: c, value: n }))} />
          </Section>
          <Section title="Tames lost">
            <Bars rows={countBy(p.tame_deaths.map((t) => `${t.c} to ${t.by}`)).map(([c, n]) => ({ label: c, value: n }))} />
          </Section>
          <Section title="Crafted">
            <Bars rows={named(p.crafts)} />
          </Section>
          <Section title="Built">
            <Bars rows={named(p.builds)} />
          </Section>
          <Section title="Gathered from">
            <Bars rows={named(p.harvests)} unit=" hits" />
          </Section>
          <Section title="Level-up points spent">
            <Bars rows={named(p.levelups, 12)} />
          </Section>
          <Section title="Engrams learned (latest)">
            <div className="px-4 py-2 text-xs text-fg-2">
              {p.engrams.length
                ? p.engrams
                    .slice(-30)
                    .reverse()
                    .map((e) => e.c)
                    .join(", ")
                : "None yet."}
            </div>
          </Section>
        </div>
      </div>
    </Card>
  );
}

function countBy(xs: string[]): Array<[string, number]> {
  const m = new Map<string, number>();
  for (const x of xs) m.set(x, (m.get(x) || 0) + 1);
  return [...m.entries()].sort((a, b) => b[1] - a[1]).slice(0, 10);
}

function Section({ title, children }: { title: string; children: React.ReactNode }) {
  return (
    <div>
      <div className="px-4 pt-3 text-xs font-medium text-muted">{title}</div>
      {children}
    </div>
  );
}

function NeverDone({ data }: { data: Resp }) {
  const nv = data.never;
  const rows: Array<[string, string, string[]]> = [
    ["Maps never visited", `${nv.maps.length} of ${data.maps.length}`, nv.maps],
    ["Creatures never tamed", `${nv.tamed.length} of ${nv.creatures_total}`, nv.tamed],
    ["Creatures never killed", `${nv.killed.length} of ${nv.creatures_total}`, nv.killed],
    ["Engrams never learned", `${nv.engrams.length} of ${nv.engrams_total}`, nv.engrams],
    ["Stats never levelled", `${nv.stats.length} of 10`, nv.stats],
  ];
  return (
    <Card className="overflow-hidden">
      <CardHeader
        title="What you don't do"
        description={`Everything the game has that nobody touched in the last ${data.days} days. ${nv.crafted} of ${nv.items_total} craftable things were never crafted or built.`}
      />
      <div className="divide-y divide-line">
        {rows.map(([title, count, list]) => (
          <details key={title} className="group px-4 py-2.5">
            <summary className="flex cursor-pointer list-none items-baseline justify-between gap-3">
              <span className="text-sm text-fg">{title}</span>
              <span className="text-xs text-muted">{count}</span>
            </summary>
            <div className="mt-2 text-xs leading-relaxed text-fg-2">{list.length ? list.join(", ") : "Nothing: all done."}</div>
          </details>
        ))}
        {data.maps.map((m) => {
          const h = data.heat[m.map];
          if (!h) return null;
          return (
            <div key={m.map} className="flex items-baseline justify-between gap-3 px-4 py-2.5">
              <span className="text-sm text-fg">{m.title}: areas you've been</span>
              <span className="text-xs text-muted">{h.visited_cells} of 2,500 map squares</span>
            </div>
          );
        })}
      </div>
    </Card>
  );
}

function Heat({ data }: { data: Resp }) {
  const maps = Object.keys(data.heat);
  const [map, setMap] = useState(maps[0] || "");
  if (!maps.length) return null;
  const h = data.heat[map] || data.heat[maps[0]];
  const max = Math.max(1, ...h.cells.map((c) => c[2]));
  const title = (m: string) => data.maps.find((x) => x.map === m)?.title || m;
  return (
    <Card className="overflow-hidden">
      <CardHeader
        title="Where you spend time"
        description="Each square is 2° of the in-game map (latitude down, longitude across); darker is more time there."
        actions={
          <Select value={map} onChange={(e) => setMap(e.target.value)}>
            {maps.map((m) => (
              <option key={m} value={m}>
                {title(m)}
              </option>
            ))}
          </Select>
        }
      />
      <div className="px-4 py-3">
        <svg viewBox="0 0 100 100" className="mx-auto block w-full max-w-md rounded border border-line bg-surface-2">
          {[25, 50, 75].map((g) => (
            <g key={g} className="text-line">
              <line x1={g} y1={0} x2={g} y2={100} stroke="currentColor" strokeWidth={0.2} />
              <line x1={0} y1={g} x2={100} y2={g} stroke="currentColor" strokeWidth={0.2} />
            </g>
          ))}
          {h.cells.map(([lat, lon, c]) => (
            <rect key={`${lat},${lon}`} x={lon} y={lat} width={2} height={2} className="text-accent" fill="currentColor" opacity={0.25 + (0.75 * c) / max}>
              <title>{`${lat}–${lat + 2} lat, ${lon}–${lon + 2} lon: ${durSec(c * 10)}`}</title>
            </rect>
          ))}
        </svg>
      </div>
    </Card>
  );
}

/** Frames per second over one play session, with each slow stretch's cause. */
function Fps({ sessions, titles }: { sessions: ClientSession[]; titles: Map<string, string> }) {
  const [id, setId] = useState(sessions[0]?.id || "");
  const s = sessions.find((x) => x.id === id) || sessions[0];
  if (!s) {
    return (
      <Card>
        <CardHeader title="How the game ran" description="Frame rate over each play session and what held it back." />
        <Empty>No sessions yet. Players with the speedup pack send this while they play.</Empty>
      </Card>
    );
  }
  const b = s.buckets.filter((x) => x.phase !== "menu");
  const rows = b.length ? b : s.buckets;
  const fpsMax = Math.max(30, ...rows.map((x) => x.fps));
  const t0 = rows[0].t;
  const span = Math.max(1, rows[rows.length - 1].t - t0);
  const median = [...rows.map((x) => x.fps)].sort((a, c) => a - c)[Math.floor(rows.length / 2)] || 0;
  const slow = rows.filter((x) => x.fps < median * 0.7 || x.max >= 100).sort((a, c) => a.fps - c.fps).slice(0, 12);
  const bound = new Map<string, number>();
  for (const x of rows) bound.set(x.bound, (bound.get(x.bound) || 0) + x.s);
  const W = 600;
  const H = 140;
  const px = (t: number) => ((t - t0) / span) * W;
  const py = (f: number) => H - (f / fpsMax) * H;
  const line = rows.map((x, i) => `${i ? "L" : "M"}${px(x.t).toFixed(1)},${py(x.fps).toFixed(1)}`).join(" ");
  const low = rows.map((x, i) => `${i ? "L" : "M"}${px(x.t).toFixed(1)},${py(x.p95 ? 1000 / x.p95 : 0).toFixed(1)}`).join(" ");
  return (
    <Card className="overflow-hidden">
      <CardHeader
        title="How the game ran"
        description={`${s.player || s.machine} · ${s.gpu} · ${s.renderer} · ${clock(s.start)} to ${timeOnly(s.end)} · median ${Math.round(median)} fps`}
        actions={
          <Select value={s.id} onChange={(e) => setId(e.target.value)}>
            {sessions.map((x) => (
              <option key={x.id} value={x.id}>
                {(x.player || x.machine) + " · " + clock(x.start)}
              </option>
            ))}
          </Select>
        }
      />
      <div className="px-4 py-3">
        <svg viewBox={`0 0 ${W} ${H + 14}`} className="block w-full">
          {[0.25, 0.5, 0.75, 1].map((f) => (
            <g key={f}>
              <line x1={0} x2={W} y1={py(fpsMax * f)} y2={py(fpsMax * f)} className="text-line" stroke="currentColor" strokeWidth={0.5} />
              <text x={2} y={py(fpsMax * f) + 9} className="text-subtle" fill="currentColor" fontSize={8}>
                {Math.round(fpsMax * f)} fps
              </text>
            </g>
          ))}
          <path d={low} className="text-line-strong" stroke="currentColor" fill="none" strokeWidth={1} />
          <path d={line} className="text-accent" stroke="currentColor" fill="none" strokeWidth={1.5} />
          {slow.map((x) => (
            <circle key={x.t} cx={px(x.t)} cy={py(x.fps)} r={2.5} className="text-fg" fill="currentColor">
              <title>{`${timeOnly(x.t)}: ${Math.round(x.fps)} fps, limited by ${BOUND[x.bound] || x.bound}`}</title>
            </circle>
          ))}
          <text x={0} y={H + 12} className="text-subtle" fill="currentColor" fontSize={8}>
            {timeOnly(t0)}
          </text>
          <text x={W} y={H + 12} textAnchor="end" className="text-subtle" fill="currentColor" fontSize={8}>
            {timeOnly(rows[rows.length - 1].t)}
          </text>
        </svg>
        <div className="mt-1 text-xs text-subtle">Bright line: average fps per 10 seconds. Grey: the slowest 5% of frames in each stretch.</div>
      </div>
      <Section title="What held the frame rate back, over the whole session">
        <Bars rows={[...bound.entries()].sort((a, c) => c[1] - a[1]).map(([k, v]) => ({ label: BOUND[k] || k, value: v }))} unit="time" />
      </Section>
      <Section title="Slowest stretches and their cause">
        {slow.length ? (
          <div className="divide-y divide-line">
            {slow.map((x) => (
              <div key={x.t} className="px-4 py-2 text-xs">
                <div className="flex justify-between gap-3">
                  <span className="text-fg">
                    {timeOnly(x.t)} · {Math.round(x.fps)} fps (worst frame {x.max} ms) · {BOUND[x.bound] || x.bound}
                  </span>
                  <span className="shrink-0 text-subtle">
                    {titles.get(x.map) || x.map}
                    {x.lat !== undefined ? ` ${x.lat}, ${x.lon}` : ""}
                  </span>
                </div>
                <div className="mt-0.5 text-subtle">
                  game {x.gt.toFixed(1)} ms · render {x.rt.toFixed(1)} ms · GPU {x.gpu.toFixed(1)} ms
                  {x.read_mb ? ` · read ${x.read_mb.toFixed(0)} MB from disk` : ""}
                  {x.hitches ? ` · ${x.hitches} freezes` : ""}
                </div>
                {(x.top_gt?.length || x.top_rt?.length) && (
                  <div className="mt-0.5 font-mono text-[11px] text-fg-2">{[...(x.bound === "render_thread" ? x.top_rt || [] : x.top_gt || [])].slice(0, 3).join(" · ")}</div>
                )}
              </div>
            ))}
          </div>
        ) : (
          <div className="px-4 py-3 text-xs text-subtle">No slow stretches.</div>
        )}
      </Section>
      <Section title="Map loads">
        <Bars rows={s.loads.map((l) => ({ label: `${titles.get(l.map) || l.map} at ${timeOnly(l.t)}`, value: l.secs, note: `${l.read_mb} MB read` }))} unit="time" />
      </Section>
    </Card>
  );
}

export function AnalyticsView() {
  const [days, setDays] = useState<7 | 30 | 90>(30);
  const [who, setWho] = useState("all");
  const [data, setData] = useState<Resp | null>(null);
  const [error, setError] = useState<string | null>(null);
  const testmap = new URLSearchParams(window.location.search).get("testmap") || "";

  useEffect(() => {
    setError(null);
    api<Resp>(`/api/analytics?days=${days}${testmap ? `&testmap=${encodeURIComponent(testmap)}` : ""}`)
      .then(setData)
      .catch((e) => setError(String(e.message || e)));
  }, [days, testmap]);

  const titles = useMemo(() => new Map((data?.maps || []).map((m) => [m.map, m.title])), [data]);
  if (error) return <Empty>{error}</Empty>;
  if (!data) return <Empty>Loading…</Empty>;
  const names = Object.keys(data.players);
  const shown = who === "all" ? names : names.filter((n) => n === who);
  const costPct = data.cost.reduce((a, c) => a + c.us_per_min, 0) / 60_000_000 * 100;

  return (
    <div className="space-y-4">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <p className="text-sm text-muted">
          {testmap ? `Test map "${testmap}". ` : ""}What everyone does on the servers, when, and what makes the game slow.
        </p>
        <div className="flex items-center gap-2">
          <Select value={who} onChange={(e) => setWho(e.target.value)}>
            <option value="all">Everyone</option>
            {names.map((n) => (
              <option key={n} value={n}>
                {n}
              </option>
            ))}
          </Select>
          <Segmented
            value={days}
            onChange={setDays}
            options={[
              [7, "7 days"],
              [30, "30 days"],
              [90, "90 days"],
            ]}
          />
        </div>
      </div>

      <Calendar data={data} who={who} />
      <Fps sessions={data.clients.filter((c) => who === "all" || !c.player || c.player === who)} titles={titles} />
      {shown.map((n) => (
        <PlayerCard key={n} name={n} p={data.players[n]} titles={titles} />
      ))}
      {!names.length && (
        <Card>
          <Empty>Nobody has played since tracking started.</Empty>
        </Card>
      )}
      <NeverDone data={data} />
      <Heat data={data} />

      <Card className="overflow-hidden">
        <CardHeader title="Latest" description="Tames, deaths, levels and engrams as they happened." />
        {data.recent.length ? (
          <div className="divide-y divide-line">
            {data.recent.slice(0, 40).map((r, i) => (
              <div key={i} className="flex justify-between gap-3 px-4 py-1.5 text-xs">
                <span className="text-fg-2">
                  <span className="text-fg">{r.p}</span> {r.what}
                </span>
                <span className="shrink-0 text-subtle">
                  {titles.get(r.map) || r.map} · {clock(r.t)}
                </span>
              </div>
            ))}
          </div>
        ) : (
          <Empty>Nothing yet.</Empty>
        )}
      </Card>

      <Card className="px-4 py-3">
        <div className="text-sm text-fg">Tracking cost on the server: {costPct < 0.01 ? "under 0.01" : costPct.toFixed(2)}% of one CPU core across all maps</div>
        <div className="mt-0.5 text-xs text-muted">
          {data.cost.map((c) => `${titles.get(c.map) || c.map} ${(c.us_per_min / 1000).toFixed(1)} ms per minute`).join(" · ") || "No readings yet."}
        </div>
      </Card>
    </div>
  );
}
