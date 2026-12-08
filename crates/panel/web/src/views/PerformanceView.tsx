import type { StatusResp } from "../lib/types";
import {
  CLIENT_CHANGES,
  CLIENT_COMPARE,
  COMBAT_WINS,
  JOIN_WINS,
  LIVE_UPDATE_WINS,
  SERVER_CHANGES,
  SERVER_COMPARE,
  type Compare,
  type WinRow,
} from "../lib/perfData";
import { formatGb } from "../lib/api";
import { Card, CardHeader } from "../components/ui";

const fmt = (n: number) => (n >= 100 ? Math.round(n).toLocaleString() : String(Number(n.toFixed(n >= 10 ? 1 : 2))));

function gain(c: Compare) {
  const x = c.higherBetter ? c.ours / c.stock : c.stock / c.ours;
  const word = c.word || (c.higherBetter || c.unit === "ms" ? "faster" : "less");
  if (x >= 1.95) return `${x >= 10 ? Math.round(x) : x.toFixed(1).replace(/\.0$/, "")}× ${word}`;
  return c.higherBetter ? `+${Math.round((x - 1) * 100)}%` : `${Math.round((1 - c.ours / c.stock) * 100)}% ${c.unit === "ms" ? "less time" : "less"}`;
}

function Bars({ rows }: { rows: Compare[] }) {
  return (
    <div className="divide-y divide-line">
      {rows.map((c) => {
        const max = Math.max(c.stock, c.ours);
        return (
          <div key={c.what} className="px-4 py-3" title={c.how}>
            <div className="flex items-baseline justify-between gap-3">
              <div className="text-sm text-fg">{c.what}</div>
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
                  <div className="h-2 flex-1">
                    <div className={`h-2 rounded-r ${color}`} style={{ width: `${Math.max(1.5, (v / max) * 100)}%` }} />
                  </div>
                  <div className="w-28 shrink-0 text-right text-xs text-fg-2">
                    {fmt(v)}
                    {c.unit.startsWith("%") ? "" : " "}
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

function Changes({ rows }: { rows: Array<[string, string]> }) {
  return (
    <div className="divide-y divide-line">
      {rows.map(([t, d]) => (
        <div key={t} className="px-4 py-2.5">
          <div className="text-xs font-medium text-fg">{t}</div>
          <div className="mt-0.5 text-xs text-muted">{d}</div>
        </div>
      ))}
    </div>
  );
}

export function PerformanceView({ status }: { status: StatusResp }) {
  const online = status.maps.filter((m) => m.state === "online");
  const ram = online.reduce((n, m) => n + (m.stats?.ram_mb || 0), 0);
  const cpu = online.reduce((n, m) => n + (m.stats?.cpu_percent || 0), 0);
  const players = online.reduce((n, m) => n + m.players.length, 0);

  return (
    <div className="space-y-4">
      <p className="text-sm text-muted">
        Every number below was measured stock against our build on the same maps and hardware. Same ARK rules and world clocks, rebuilt to run smooth at 120 Hz
        and update live without kicking players.
      </p>

      {online.length > 0 && (
        <Card className="px-4 py-3">
          <div className="text-sm text-fg">
            Right now: {online.length} map{online.length === 1 ? "" : "s"} online in {formatGb(ram)} of memory, using {Math.round(cpu)}% of one CPU core
            {players ? ` with ${players} player${players === 1 ? "" : "s"} on` : ""}.
          </div>
          <div className="mt-0.5 text-xs text-muted">Stock ARK needs about 5.7 GB and 72% of a core for one empty map.</div>
        </Card>
      )}

      <Card className="overflow-hidden">
        <CardHeader
          title="Server CPU & smooth ticks"
          description="Less game-thread work per tick, background autosaves, and zero-poll live mods keep 120 Hz smooth with all 6 maps up."
        />
        <Bars rows={SERVER_COMPARE} />
        <div className="border-t border-line">
          <Changes rows={SERVER_CHANGES} />
        </div>
      </Card>

      <Card className="overflow-hidden">
        <CardHeader
          title="Combat & hit registration"
          description="Shots, reloads, and creature hitboxes stay synced with what you see on screen."
        />
        <WinRows rows={COMBAT_WINS} />
      </Card>

      <Card className="overflow-hidden">
        <CardHeader
          title="Server list & joins"
          description="Fast server discovery, router-safe browsing, automatic mod installs, and instant crash recovery."
        />
        <WinRows rows={JOIN_WINS} />
      </Card>

      <Card className="overflow-hidden">
        <CardHeader
          title="Zero-downtime live updates"
          description="Server patches, client updates, and Workshop mods roll out while you play, backed by canary checks and instant rollback."
        />
        <WinRows rows={LIVE_UPDATE_WINS} />
      </Card>

      <Card className="overflow-hidden">
        <CardHeader
          title="Your game, with JonsPatch (CPU FPS)"
          description="Measured with the graphics card left out, so these are the frames your CPU can prepare. In play you get whichever is lower: this or what your GPU can draw."
        />
        <Bars rows={CLIENT_COMPARE} />
        <div className="border-t border-line">
          <Changes rows={CLIENT_CHANGES} />
        </div>
      </Card>
    </div>
  );
}
