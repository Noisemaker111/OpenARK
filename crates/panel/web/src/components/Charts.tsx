import type { ScalingPoint, TelemetryHistoryPoint } from "../lib/types";

const DETROIT_TIME_FMT: Intl.DateTimeFormatOptions = {
  timeZone: "America/Detroit",
  hour: "numeric",
  minute: "2-digit",
  second: "2-digit",
  hour12: true,
};

function fmtClock(ms: number): string {
  return new Date(ms).toLocaleTimeString("en-US", DETROIT_TIME_FMT);
}

/** Dual-series responsive SVG sparkline (p99 + mean tick ms) with budget reference line. */
export function TickSparkline({
  points,
  targetHz = 120,
}: {
  points: TelemetryHistoryPoint[];
  targetHz?: number;
}) {
  if (points.length === 0) {
    return (
      <div className="rounded-md border border-line bg-surface-2 px-3 py-4 text-xs text-subtle text-center">
        Waiting for rolling samples in today&apos;s telemetry log…
      </div>
    );
  }

  const budgetMs = targetHz > 0 ? 1000 / targetHz : 8.33;
  const w = 560;
  const h = 112;
  const padL = 36;
  const padR = 10;
  const padT = 10;
  const padB = 18;
  const innerW = w - padL - padR;
  const innerH = h - padT - padB;

  const maxObserved = Math.max(
    budgetMs * 1.25,
    ...points.map((p) => Math.max(p.p99_ms, p.mean_ms)),
  );
  const yMax = Math.max(10, Math.ceil(maxObserved * 1.1));

  const xAt = (i: number) =>
    points.length === 1 ? padL + innerW / 2 : padL + (i / (points.length - 1)) * innerW;
  const yAt = (v: number) => padT + innerH - Math.min(1, Math.max(0, v / yMax)) * innerH;

  const pathFor = (fn: (p: TelemetryHistoryPoint) => number) =>
    points.map((p, i) => `${i === 0 ? "M" : "L"}${xAt(i).toFixed(1)},${yAt(fn(p)).toFixed(1)}`).join(" ");

  const meanPath = pathFor((p) => p.mean_ms);
  const p99Path = pathFor((p) => p.p99_ms);
  const budgetY = yAt(budgetMs);
  const first = points[0];
  const last = points[points.length - 1];
  const peakP99 = Math.max(...points.map((p) => p.p99_ms));
  const avgMean = points.reduce((s, p) => s + p.mean_ms, 0) / points.length;

  return (
    <div className="rounded-md border border-line bg-surface-2 p-3 space-y-2">
      <div className="flex flex-wrap items-center justify-between gap-2 text-xs">
        <div className="flex flex-wrap items-center gap-x-3 gap-y-1">
          <span className="font-medium text-fg">Tick p99 &amp; mean ({points.length} frames)</span>
          <span className="inline-flex items-center gap-1.5 text-fg-2 font-mono text-[11px]">
            <span className="inline-block h-0.5 w-3 bg-accent" />
            p99 {last.p99_ms.toFixed(2)} ms (peak {peakP99.toFixed(1)})
          </span>
          <span className="inline-flex items-center gap-1.5 text-muted font-mono text-[11px]">
            <span className="inline-block h-0.5 w-3 bg-muted" />
            mean {last.mean_ms.toFixed(2)} ms (avg {avgMean.toFixed(2)})
          </span>
        </div>
        <span className="font-mono text-[11px] text-subtle">
          {Math.round(targetHz)} Hz budget {budgetMs.toFixed(1)} ms
        </span>
      </div>

      <svg
        viewBox={`0 0 ${w} ${h}`}
        className="w-full h-28 block overflow-visible"
        role="img"
        aria-label="Recent server tick p99 and mean milliseconds"
      >
        {[0, 0.5, 1].map((frac) => {
          const val = yMax * frac;
          const y = yAt(val);
          return (
            <g key={frac}>
              <line
                x1={padL}
                y1={y}
                x2={w - padR}
                y2={y}
                stroke="var(--color-line)"
                strokeWidth="1"
              />
              <text
                x={padL - 5}
                y={y + 3}
                textAnchor="end"
                fill="var(--color-subtle)"
                fontSize="9"
                fontFamily="var(--mono)"
              >
                {val >= 10 ? Math.round(val) : val.toFixed(1)}
              </text>
            </g>
          );
        })}

        {/* Target Hz budget reference line */}
        <line
          x1={padL}
          y1={budgetY}
          x2={w - padR}
          y2={budgetY}
          stroke="var(--color-line-strong)"
          strokeDasharray="4 3"
          strokeWidth="1"
        />

        {/* Mean series */}
        <path
          d={meanPath}
          fill="none"
          stroke="var(--color-muted)"
          strokeWidth="1.5"
          strokeLinejoin="round"
        />

        {/* p99 series */}
        <path
          d={p99Path}
          fill="none"
          stroke="var(--color-accent)"
          strokeWidth="2"
          strokeLinejoin="round"
        />

        {/* Latest markers */}
        <circle cx={xAt(points.length - 1)} cy={yAt(last.mean_ms)} r="2.5" fill="var(--color-muted)" />
        <circle cx={xAt(points.length - 1)} cy={yAt(last.p99_ms)} r="3" fill="var(--color-accent)" />

        <text
          x={padL}
          y={h - 3}
          textAnchor="start"
          fill="var(--color-subtle)"
          fontSize="9"
          fontFamily="var(--mono)"
        >
          {fmtClock(first.timestamp_ms)}
        </text>
        <text
          x={w - padR}
          y={h - 3}
          textAnchor="end"
          fill="var(--color-subtle)"
          fontSize="9"
          fontFamily="var(--mono)"
        >
          {fmtClock(last.timestamp_ms)}
        </text>
      </svg>
    </div>
  );
}

/** Interactive Stock-vs-Ours Player Capacity Cliff chart across the 1 -> 1,000 player ladder. */
export function ScalingLadderChart({
  ladderTargets,
  stock,
  ours,
  metric,
}: {
  ladderTargets: number[];
  stock: ScalingPoint[];
  ours: ScalingPoint[];
  metric: "p99_ms" | "achieved_hz";
}) {
  const targets = ladderTargets.length > 0 ? ladderTargets : [1, 10, 30, 70, 100, 250, 500, 1000];
  const w = 620;
  const h = 210;
  const padL = 44;
  const padR = 16;
  const padT = 16;
  const padB = 28;
  const innerW = w - padL - padR;
  const innerH = h - padT - padB;

  const logMin = Math.log10(Math.max(1, targets[0]));
  const logMax = Math.log10(Math.max(10, targets[targets.length - 1]));
  const xForPlayers = (p: number) => {
    const lp = Math.log10(Math.max(1, p));
    return padL + ((lp - logMin) / Math.max(0.01, logMax - logMin)) * innerW;
  };

  const allPts = [...stock, ...ours];
  const yMax =
    metric === "achieved_hz"
      ? 135
      : Math.max(40, ...allPts.map((p) => p.tick_p99_ms)) * 1.12;
  const yAt = (v: number) => padT + innerH - Math.min(1, Math.max(0, v / yMax)) * innerH;

  const valOf = (p: ScalingPoint) => (metric === "achieved_hz" ? p.achieved_hz : p.tick_p99_ms);

  const sortedStock = [...stock].sort((a, b) => a.player_count - b.player_count);
  const sortedOurs = [...ours].sort((a, b) => a.player_count - b.player_count);

  const linePath = (pts: ScalingPoint[]) =>
    pts.map((p, i) => `${i === 0 ? "M" : "L"}${xForPlayers(p.player_count).toFixed(1)},${yAt(valOf(p)).toFixed(1)}`).join(" ");

  const refs =
    metric === "achieved_hz"
      ? [
          { v: 120, label: "120 Hz" },
          { v: 60, label: "60 Hz" },
          { v: 30, label: "30 Hz floor" },
        ]
      : [
          { v: 8.33, label: "8.3 ms (120 Hz)" },
          { v: 16.67, label: "16.7 ms (60 Hz)" },
          { v: 33.33, label: "33.3 ms (30 Hz)" },
        ];

  const yTicks =
    metric === "achieved_hz"
      ? [0, 30, 60, 120]
      : [0, Math.round(yMax * 0.25), Math.round(yMax * 0.5), Math.round(yMax)];

  return (
    <div className="w-full overflow-x-auto">
      <svg
        viewBox={`0 0 ${w} ${h}`}
        className="w-full min-w-[320px] h-52 block"
        role="img"
        aria-label="Player capacity scaling curve Stock vs Ours"
      >
        {/* Horizontal grid ticks */}
        {yTicks.map((t) => {
          const y = yAt(t);
          return (
            <g key={t}>
              <line x1={padL} y1={y} x2={w - padR} y2={y} stroke="var(--color-line)" strokeWidth="1" />
              <text
                x={padL - 6}
                y={y + 3}
                textAnchor="end"
                fill="var(--color-subtle)"
                fontSize="9.5"
                fontFamily="var(--mono)"
              >
                {t}
              </text>
            </g>
          );
        })}

        {/* Vertical ladder ticks (1 -> 1,000 players) */}
        {targets.map((p) => {
          const x = xForPlayers(p);
          return (
            <g key={p}>
              <line
                x1={x}
                y1={padT}
                x2={x}
                y2={h - padB}
                stroke="var(--color-line)"
                strokeWidth="1"
                strokeOpacity="0.6"
              />
              <text
                x={x}
                y={h - 8}
                textAnchor="middle"
                fill="var(--color-muted)"
                fontSize="9.5"
                fontFamily="var(--mono)"
              >
                {p >= 1000 ? "1k" : `${p}p`}
              </text>
            </g>
          );
        })}

        {/* Threshold reference lines */}
        {refs
          .filter((r) => r.v <= yMax)
          .map((r) => {
            const y = yAt(r.v);
            return (
              <g key={r.label}>
                <line
                  x1={padL}
                  y1={y}
                  x2={w - padR}
                  y2={y}
                  stroke="var(--color-line-strong)"
                  strokeDasharray="4 3"
                  strokeWidth="1"
                />
                <text
                  x={w - padR - 2}
                  y={y - 3}
                  textAnchor="end"
                  fill="var(--color-subtle)"
                  fontSize="8.5"
                  fontFamily="var(--mono)"
                >
                  {r.label}
                </text>
              </g>
            );
          })}

        {/* Stock series */}
        {sortedStock.length >= 2 && (
          <path
            d={linePath(sortedStock)}
            fill="none"
            stroke="var(--color-muted)"
            strokeWidth="2"
            strokeDasharray="5 3"
          />
        )}
        {sortedStock.map((p) => {
          const cx = xForPlayers(p.player_count);
          const cy = yAt(valOf(p));
          return (
            <g key={`s-${p.player_count}`}>
              <circle cx={cx} cy={cy} r="4.5" fill="var(--color-bg)" stroke="var(--color-muted)" strokeWidth="2" />
              <text
                x={cx + 7}
                y={Math.max(padT + 10, cy - 5)}
                fill="var(--color-muted)"
                fontSize="9.5"
                fontFamily="var(--mono)"
              >
                Stock {metric === "achieved_hz" ? `${Math.round(p.achieved_hz)} Hz` : `${p.tick_p99_ms.toFixed(0)} ms`}
              </text>
            </g>
          );
        })}

        {/* Ours series */}
        {sortedOurs.length >= 2 && (
          <path d={linePath(sortedOurs)} fill="none" stroke="var(--color-accent)" strokeWidth="2.5" />
        )}
        {sortedOurs.map((p) => {
          const cx = xForPlayers(p.player_count);
          const cy = yAt(valOf(p));
          return (
            <g key={`o-${p.player_count}`}>
              <circle cx={cx} cy={cy} r="4.5" fill="var(--color-accent)" stroke="var(--color-bg)" strokeWidth="1.5" />
              <text
                x={cx + 7}
                y={Math.min(h - padB - 4, cy + 12)}
                fill="var(--color-accent)"
                fontSize="9.5"
                fontWeight="600"
                fontFamily="var(--mono)"
              >
                Ours {metric === "achieved_hz" ? `${Math.round(p.achieved_hz)} Hz` : `${p.tick_p99_ms.toFixed(1)} ms`}
              </text>
            </g>
          );
        })}
      </svg>
    </div>
  );
}
