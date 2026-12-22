// Interactive visualizers driven exclusively by exact ShooterGameServer formulas (settingsMath.ts).
// Every diagram renders NOW (current saved server value) and AFTER (draft value) together and
// updates live as sliders drag. Unverified settings never render a diagram.
import { useMemo, useState } from "react";
import { AlertTriangle, Check, Info } from "lucide-react";
import type { BaseFootprint } from "../lib/types";
import {
  FALL_ZERO_DAMAGE_MULT,
  RESOURCE_REGROW_PRESETS,
  type StrengthPreset,
  TERMINAL_VELOCITY_HEIGHT_M,
  babyClockProfile,
  damageCompareProfile,
  dayCycleProfile,
  decayTimerSamples,
  fallProfile,
  fmtMeters,
  fmtMinutes,
  fmtWalls,
  isNodeBlockedByBase,
  regrowProfile,
  wildCapProfile,
} from "../lib/settingsMath";
import { Button } from "./ui";

// Clean demo base footprint (used offline or when no live base snapshot is loaded).
// Real player base data is fetched live only via authenticated server routes and never baked into the repo.
export const DEMO_BASE_FOOTPRINT: BaseFootprint = {
  map: "TheIsland",
  label: "Sample 4×3 stone base with courtyard",
  structures: [
    // 4×3 core foundations (3 m spacing = 1 ARK foundation)
    { x: -4.5, y: -3, isCore: true },
    { x: -1.5, y: -3, isCore: true },
    { x: 1.5, y: -3, isCore: true },
    { x: 4.5, y: -3, isCore: true },
    { x: -4.5, y: 0, isCore: true },
    { x: -1.5, y: 0, isCore: true },
    { x: 1.5, y: 0, isCore: true },
    { x: 4.5, y: 0, isCore: true },
    { x: -4.5, y: 3, isCore: true },
    { x: -1.5, y: 3, isCore: true },
    { x: 1.5, y: 3, isCore: true },
    { x: 4.5, y: 3, isCore: true },
    // Non-core outer pieces (campfire, smithy shed, dino pen gate posts)
    { x: -11, y: 2, isCore: false },
    { x: 12, y: -5, isCore: false },
    { x: 0, y: 11, isCore: false },
  ],
  nodes: [
    // Close ring (5–16 m from base center)
    { x: -12, y: -9, kind: "tree" },
    { x: 14, y: 9, kind: "tree" },
    { x: 9, y: -13, kind: "rock" },
    { x: -14, y: 11, kind: "rock" },
    { x: 3, y: 14, kind: "bush" },
    { x: -8, y: -15, kind: "bush" },
    // Mid ring (17–34 m)
    { x: -24, y: -16, kind: "tree" },
    { x: -21, y: 18, kind: "tree" },
    { x: 25, y: -19, kind: "tree" },
    { x: 22, y: 21, kind: "tree" },
    { x: 19, y: -5, kind: "rock" },
    { x: -26, y: 3, kind: "rock" },
    { x: -6, y: 25, kind: "rock" },
    { x: 28, y: 8, kind: "metal" },
    { x: -28, y: -22, kind: "metal" },
    { x: 12, y: 26, kind: "bush" },
    // Outer ring (35–58 m)
    { x: -42, y: -28, kind: "tree" },
    { x: -38, y: 34, kind: "tree" },
    { x: 44, y: -32, kind: "tree" },
    { x: 41, y: 36, kind: "tree" },
    { x: 5, y: -44, kind: "tree" },
    { x: -46, y: 6, kind: "rock" },
    { x: 48, y: 12, kind: "rock" },
    { x: -14, y: 45, kind: "rock" },
    { x: 36, y: -40, kind: "metal" },
    { x: -58, y: -14, kind: "tree" },
    { x: 60, y: 24, kind: "tree" },
    { x: 56, y: -28, kind: "rock" },
    { x: -55, y: 40, kind: "rock" },
    // Very close / porch edge (4 m) — triggers base-clip warning at tiny radius
    { x: 2, y: -5.5, kind: "tree" },
    { x: -6.5, y: 1, kind: "rock" },
  ],
};

// === 1. CLIFF FALL-DAMAGE VISUALIZER ===

const HP_PRESETS = [
  { label: "100 HP (Fresh)", hp: 100 },
  { label: "300 HP (Leveled)", hp: 300 },
  { label: "500 HP (Tank)", hp: 500 },
];

export function CliffFallVisualizer({
  nowFallMult,
  afterFallMult,
  nowResist = 1.0,
  afterResist = 1.0,
  defaultHp = 100,
}: {
  nowFallMult: number;
  afterFallMult: number;
  nowResist?: number;
  afterResist?: number;
  defaultHp?: number;
}) {
  const [hp, setHp] = useState(defaultHp);
  const nowP = useMemo(() => fallProfile(nowFallMult, hp, nowResist), [nowFallMult, hp, nowResist]);
  const afterP = useMemo(() => fallProfile(afterFallMult, hp, afterResist), [afterFallMult, hp, afterResist]);
  const changed = Math.abs(nowFallMult - afterFallMult) > 0.001 || Math.abs(nowResist - afterResist) > 0.001;

  // Dynamic cliff height ceiling so short drops (e.g. 0.5x = 4m fatal) zoom in cleanly while tall drops fit up to 85 m.
  const maxHeightM = useMemo(() => {
    const vals = [nowP.safeHeightM, nowP.fatalHeightM ?? 0, afterP.safeHeightM, afterP.fatalHeightM ?? 0].filter((x) =>
      Number.isFinite(x),
    );
    const peak = Math.max(24, ...vals);
    return Math.min(85, Math.ceil((peak * 1.18) / 5) * 5);
  }, [nowP, afterP]);

  // SVG coordinate system: 560 × 270
  const svgW = 560;
  const svgH = 270;
  const groundY = 236;
  const topY = 24;
  const yOf = (meters: number) => {
    const clamped = Math.max(0, Math.min(maxHeightM, meters));
    return groundY - (clamped / maxHeightM) * (groundY - topY);
  };

  const rulerSteps = useMemo(() => {
    const step = maxHeightM <= 30 ? 6 : maxHeightM <= 60 ? 12 : 15;
    const list: number[] = [];
    for (let m = 0; m <= maxHeightM; m += step) list.push(m);
    return list;
  }, [maxHeightM]);

  const verdict = afterP.invalidZeroMult
    ? "Dangerous: 0 or negative fall speed breaks fall damage calculation (instant death / divide by zero)."
    : afterP.zeroFallDamage
      ? `Zero fall damage from any height (at ${afterFallMult.toFixed(2)}×, safe speed passes terminal velocity).`
      : afterP.fatalHeightM === null
        ? `Damage starts at ${fmtMeters(afterP.safeHeightM)} (${fmtWalls(afterP.safeHeightWalls)}). With ${hp} HP you survive any height (max ${Math.round(afterP.maxPossibleDamage)} dmg).`
        : `Damage starts at ${fmtMeters(afterP.safeHeightM)} (${fmtWalls(afterP.safeHeightWalls)}), half HP at ${fmtMeters(afterP.halfHpHeightM ?? 0)}, fatal at ${fmtMeters(afterP.fatalHeightM)} (${fmtWalls(afterP.fatalHeightWalls ?? 0)}).`;

  const renderColumn = (
    p: ReturnType<typeof fallProfile>,
    colX: number,
    colW: number,
    title: string,
    isAfter: boolean,
  ) => {
    const safeY = p.zeroFallDamage ? topY : yOf(p.safeHeightM);
    const halfY = p.halfHpHeightM === null ? topY : yOf(p.halfHpHeightM);
    const fatalY = p.fatalHeightM === null ? topY : yOf(p.fatalHeightM);
    const opacity = isAfter ? 1 : 0.65;

    return (
      <g opacity={opacity}>
        {/* Column header */}
        <text x={colX + colW / 2} y={14} textAnchor="middle" fill={isAfter ? "var(--color-fg)" : "var(--color-muted)"} fontSize="11" fontWeight="600">
          {title} ({p.fallSpeedMult.toFixed(2)}×)
        </text>
        {/* Safe band (green) */}
        <rect
          x={colX}
          y={safeY}
          width={colW}
          height={Math.max(0, groundY - safeY)}
          fill="#1b4332"
          fillOpacity={isAfter ? 0.55 : 0.3}
          rx={3}
        />
        {/* Hurt band (amber) */}
        {!p.zeroFallDamage && safeY > topY && (
          <rect
            x={colX}
            y={p.fatalHeightM === null ? topY : fatalY}
            width={colW}
            height={Math.max(0, safeY - (p.fatalHeightM === null ? topY : fatalY))}
            fill="#92400e"
            fillOpacity={isAfter ? 0.45 : 0.25}
          />
        )}
        {/* Fatal band (red) */}
        {!p.zeroFallDamage && p.fatalHeightM !== null && fatalY > topY && (
          <rect
            x={colX}
            y={topY}
            width={colW}
            height={Math.max(0, fatalY - topY)}
            fill="#7f1d1d"
            fillOpacity={isAfter ? 0.55 : 0.28}
            rx={3}
          />
        )}

        {/* Column border */}
        <rect
          x={colX}
          y={topY}
          width={colW}
          height={groundY - topY}
          fill="none"
          stroke={isAfter ? "var(--color-accent)" : "var(--color-line-strong)"}
          strokeWidth={isAfter ? 1.5 : 1}
          strokeDasharray={isAfter ? undefined : "4 3"}
          rx={3}
        />

        {/* Marker lines & labels */}
        {p.zeroFallDamage ? (
          <text x={colX + colW / 2} y={(topY + groundY) / 2} textAnchor="middle" fill="#6ee7b7" fontSize="12" fontWeight="600">
            NO FALL DAMAGE
          </text>
        ) : (
          <>
            {/* Safe threshold line */}
            <line
              x1={colX}
              y1={safeY}
              x2={colX + colW}
              y2={safeY}
              stroke="rgb(52 211 153)"
              strokeWidth={2}
            />
            <text x={colX + 6} y={Math.min(groundY - 4, safeY - 4)} fill="#6ee7b7" fontSize="10" fontWeight="600">
              No dmg ≤ {fmtMeters(p.safeHeightM)} ({fmtWalls(p.safeHeightWalls)})
            </text>

            {/* Half HP line */}
            {p.halfHpHeightM !== null && Math.abs(halfY - safeY) > 16 && (
              <>
                <line
                  x1={colX}
                  y1={halfY}
                  x2={colX + colW}
                  y2={halfY}
                  stroke="rgb(251 191 36)"
                  strokeWidth={1.5}
                  strokeDasharray="3 2"
                />
                <text x={colX + 6} y={Math.max(topY + 12, halfY - 4)} fill="#fcd34d" fontSize="10">
                  Half HP: {fmtMeters(p.halfHpHeightM)}
                </text>
              </>
            )}

            {/* Fatal line */}
            {p.fatalHeightM !== null ? (
              <>
                <line
                  x1={colX}
                  y1={fatalY}
                  x2={colX + colW}
                  y2={fatalY}
                  stroke="rgb(248 113 113)"
                  strokeWidth={2}
                />
                <text x={colX + 6} y={Math.max(topY + 12, fatalY - 4)} fill="#fca5a5" fontSize="10" fontWeight="700">
                  Dead: {fmtMeters(p.fatalHeightM)} ({fmtWalls(p.fatalHeightWalls ?? 0)})
                </text>
              </>
            ) : (
              <text x={colX + colW / 2} y={topY + 16} textAnchor="middle" fill="#fcd34d" fontSize="10" fontWeight="600">
                Survives any height (max {Math.round(p.maxPossibleDamage)} dmg)
              </text>
            )}
          </>
        )}
      </g>
    );
  };

  return (
    <div className="space-y-3 border-t border-line bg-surface-2 px-4 py-3.5">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div className="min-w-0">
          <div className="text-xs font-semibold text-fg">Fall damage by drop height</div>
          <div className="text-xs text-muted">{verdict}</div>
        </div>
        <div className="flex flex-wrap items-center gap-1">
          {HP_PRESETS.map((opt) => (
            <button
              key={opt.hp}
              type="button"
              onClick={() => setHp(opt.hp)}
              className={`rounded-md border px-2 py-1 text-[11px] font-medium transition ${
                hp === opt.hp
                  ? "border-accent bg-accent/15 text-fg"
                  : "border-line bg-surface text-muted hover:text-fg"
              }`}
            >
              {opt.label}
            </button>
          ))}
        </div>
      </div>

      <svg
        viewBox={`0 0 ${svgW} ${svgH}`}
        className="w-full max-w-2xl rounded-lg border border-line bg-bg"
        role="img"
        aria-label={`Cliff fall damage comparison: current ${nowFallMult}x versus ${afterFallMult}x for a ${hp} HP survivor`}
      >
        {/* Cliff silhouette on the left */}
        <path
          d={`M 0 ${topY} L 96 ${topY} L 104 ${topY + 26} L 98 ${topY + 75} L 106 ${topY + 130} L 100 ${groundY} L ${svgW} ${groundY} L ${svgW} ${svgH} L 0 ${svgH} Z`}
          fill="#151c24"
        />
        {/* Ground line */}
        <line x1={0} y1={groundY} x2={svgW} y2={groundY} stroke="var(--color-line-strong)" strokeWidth={1.5} />
        <text x={12} y={groundY + 18} fill="#8794a5" fontSize="10">
          Ground (0 m) · 1 ARK wall = 3 m · Terminal velocity at {Math.round(TERMINAL_VELOCITY_HEIGHT_M)} m
        </text>

        {/* Height & wall ruler */}
        {rulerSteps.map((m) => {
          const y = yOf(m);
          return (
            <g key={m}>
              <line x1={104} y1={y} x2={svgW - 12} y2={y} stroke="var(--color-line)" strokeWidth={0.75} />
              <text x={92} y={y + 3} textAnchor="end" fill="#8794a5" fontSize="10">
                {m}m
              </text>
              {m > 0 && (
                <text x={14} y={y + 3} fill="#5b6878" fontSize="9">
                  {Math.round(m / 3)}w
                </text>
              )}
            </g>
          );
        })}

        {/* Survivor icon at top of cliff */}
        <circle cx={90} cy={topY - 12} r={4} fill="#2fc6dc" />
        <line x1={90} y1={topY - 8} x2={90} y2={topY - 1} stroke="var(--color-accent)" strokeWidth={2} />

        {/* NOW vs AFTER columns */}
        {changed ? (
          <>
            {renderColumn(nowP, 124, 198, "NOW", false)}
            {renderColumn(afterP, 342, 204, "AFTER", true)}
          </>
        ) : (
          renderColumn(afterP, 134, 392, "CURRENT", true)
        )}
      </svg>

      <div className="flex flex-wrap items-center gap-x-4 gap-y-1 text-xs text-muted">
        <span>
          Direction: <strong className="text-fg">Lower = MORE damage</strong> (shorter safe drop) ·{" "}
          <strong className="text-fg">Higher = SAFER</strong>
        </span>
        <span>Stops mattering at {FALL_ZERO_DAMAGE_MULT.toFixed(2)}× (0 fall damage)</span>
      </div>
    </div>
  );
}

// === 2. BASE RESOURCE REGROWTH VISUALIZER ===

export function BaseRegrowVisualizer({
  nowStructReplenish,
  afterStructReplenish,
  nowStructPrevent = 1.0,
  afterStructPrevent = 1.0,
  nowPlayerRadius = 1.0,
  afterPlayerRadius = 1.0,
  nowRespawnPeriod = 1.0,
  afterRespawnPeriod = 1.0,
  footprint: footprintProp,
  onPickPreset,
}: {
  nowStructReplenish: number;
  afterStructReplenish: number;
  nowStructPrevent?: number;
  afterStructPrevent?: number;
  nowPlayerRadius?: number;
  afterPlayerRadius?: number;
  nowRespawnPeriod?: number;
  afterRespawnPeriod?: number;
  footprint?: BaseFootprint;
  onPickPreset?: (preset: StrengthPreset) => void;
}) {
  const winFootprint =
    typeof window !== "undefined"
      ? (window as unknown as { __ARK_BASE_FOOTPRINT__?: BaseFootprint }).__ARK_BASE_FOOTPRINT__
      : undefined;
  const footprint: BaseFootprint = footprintProp ?? winFootprint ?? DEMO_BASE_FOOTPRINT;
  const [showPlayerZone, setShowPlayerZone] = useState(false);

  const nowP = useMemo(
    () => regrowProfile(nowStructReplenish, nowStructPrevent, nowPlayerRadius, nowRespawnPeriod),
    [nowStructReplenish, nowStructPrevent, nowPlayerRadius, nowRespawnPeriod],
  );
  const afterP = useMemo(
    () => regrowProfile(afterStructReplenish, afterStructPrevent, afterPlayerRadius, afterRespawnPeriod),
    [afterStructReplenish, afterStructPrevent, afterPlayerRadius, afterRespawnPeriod],
  );

  // Compute node regrowth transitions (blocked now -> regrows after!)
  const nodeStates = useMemo(() => {
    let regrowingTrees = 0;
    let regrowingRocks = 0;
    let insideBaseCount = 0;
    const list = footprint.nodes.map((n) => {
      const before = isNodeBlockedByBase(n, footprint.structures, nowP);
      const after = isNodeBlockedByBase(n, footprint.structures, afterP);
      const newlyRegrowing = before.blocked && !after.blocked;
      const clippingBase = !after.blocked && after.insideFootprint;
      if (newlyRegrowing && n.kind === "tree") regrowingTrees++;
      if (newlyRegrowing && (n.kind === "rock" || n.kind === "metal")) regrowingRocks++;
      if (clippingBase) insideBaseCount++;
      return { ...n, beforeBlocked: before.blocked, afterBlocked: after.blocked, newlyRegrowing, clippingBase };
    });
    return { list, regrowingTrees, regrowingRocks, insideBaseCount };
  }, [footprint, nowP, afterP]);

  // Compute bounding box of core structures to draw the exact axis-aligned server block square
  const coreBounds = useMemo(() => {
    const cores = footprint.structures.filter((s) => s.isCore);
    if (!cores.length) return { minX: -3, maxX: 3, minY: -3, maxY: 3 };
    return {
      minX: Math.min(...cores.map((s) => s.x)),
      maxX: Math.max(...cores.map((s) => s.x)),
      minY: Math.min(...cores.map((s) => s.y)),
      maxY: Math.max(...cores.map((s) => s.y)),
    };
  }, [footprint]);

  // SVG top-down view auto-fitted to real base size + NOW block radius
  const svgW = 440;
  const svgH = 310;
  const baseHalf = Math.max(
    Math.abs(coreBounds.minX),
    Math.abs(coreBounds.maxX),
    Math.abs(coreBounds.minY),
    Math.abs(coreBounds.maxY),
    10,
  );
  const maxBoxSpan = baseHalf + Math.max(nowP.nodes.tree.coreRadiusM, afterP.nodes.tree.coreRadiusM, 30) + 12;
  const spanM = showPlayerZone
    ? Math.max(maxBoxSpan, baseHalf + Math.min(115, afterP.nodes.tree.playerRadiusM + 15))
    : Math.max(72, maxBoxSpan);
  const cx = svgW / 2;
  const cy = svgH / 2;
  const scale = (Math.min(svgW, svgH) * 0.44) / spanM;
  const sx = (m: number) => cx + m * scale;
  const sy = (m: number) => cy - m * scale;

  const boxRect = (radiusM: number) => {
    const x1 = sx(coreBounds.minX - radiusM);
    const x2 = sx(coreBounds.maxX + radiusM);
    const y1 = sy(coreBounds.maxY + radiusM);
    const y2 = sy(coreBounds.minY - radiusM);
    return { x: x1, y: y1, w: Math.max(2, x2 - x1), h: Math.max(2, y2 - y1) };
  };

  const nowBox = boxRect(nowP.nodes.tree.coreRadiusM);
  const afterBox = boxRect(afterP.nodes.tree.coreRadiusM);
  const playerBox = boxRect(afterP.nodes.tree.playerRadiusM);

  const radiusChanged = Math.abs(nowP.nodes.tree.coreRadiusM - afterP.nodes.tree.coreRadiusM) > 0.2;

  return (
    <div className="space-y-3 border-t border-line bg-surface-2 px-4 py-3.5">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div>
          <div className="text-xs font-semibold text-fg">Resource regrowth around base ({footprint.label})</div>
          <div className="text-xs text-muted">
            Trees & rocks blocked within{" "}
            <strong className="text-fg">
              {fmtMeters(afterP.nodes.tree.coreRadiusM)} ({afterP.nodes.tree.coreFoundations.toFixed(1)} foundations)
            </strong>
            {radiusChanged && (
              <>
                {" "}
                (was {fmtMeters(nowP.nodes.tree.coreRadiusM)})
              </>
            )}
            {nodeStates.regrowingTrees + nodeStates.regrowingRocks > 0 && (
              <>
                {" "}
                · <strong className="text-fg">+{nodeStates.regrowingTrees} trees, +{nodeStates.regrowingRocks} rocks</strong> return
              </>
            )}
          </div>
        </div>
        <button
          type="button"
          onClick={() => setShowPlayerZone((v) => !v)}
          className={`rounded-md border px-2.5 py-1 text-[11px] font-medium transition ${
            showPlayerZone
              ? "border-accent bg-accent/15 text-fg"
              : "border-line bg-surface text-muted hover:text-fg"
          }`}
        >
          {showPlayerZone ? "Hide" : "Show"} player zone ({fmtMeters(afterP.nodes.tree.playerRadiusM)})
        </button>
      </div>

      <div className="grid gap-3 md:grid-cols-[minmax(0,1.25fr)_minmax(0,1fr)]">
        {/* Top-down base & regrowth map */}
        <svg
          viewBox={`0 0 ${svgW} ${svgH}`}
          className="w-full rounded-lg border border-line bg-bg"
          role="img"
          aria-label={`Top-down base map showing no-regrow zone changing from ${fmtMeters(nowP.nodes.tree.coreRadiusM)} to ${fmtMeters(afterP.nodes.tree.coreRadiusM)}`}
        >
          {/* 25m grid lines */}
          {[-50, -25, 0, 25, 50].map((m) => (
            <g key={m}>
              <line x1={sx(m)} y1={0} x2={sx(m)} y2={svgH} stroke="var(--color-line)" strokeWidth={0.6} />
              <line x1={0} y1={sy(m)} x2={svgW} y2={sy(m)} stroke="var(--color-line)" strokeWidth={0.6} />
            </g>
          ))}

          {/* Player proximity no-regrow box (when toggled on) */}
          {showPlayerZone && afterP.nodes.tree.playerRadiusM > 0 && (
            <rect
              x={playerBox.x}
              y={playerBox.y}
              width={playerBox.w}
              height={playerBox.h}
              fill="#f59e0b"
              fillOpacity={0.05}
              stroke="rgb(245 158 11)"
              strokeWidth={1.2}
              strokeDasharray="6 4"
              rx={4}
            />
          )}

          {/* NOW no-regrow square (exact server axis-aligned cube) */}
          {radiusChanged && (
            <rect
              x={nowBox.x}
              y={nowBox.y}
              width={nowBox.w}
              height={nowBox.h}
              fill="#64748b"
              fillOpacity={0.07}
              stroke="rgb(135 148 165)"
              strokeWidth={1.4}
              strokeDasharray="5 4"
              rx={3}
            />
          )}

          {/* AFTER no-regrow square */}
          <rect
            x={afterBox.x}
            y={afterBox.y}
            width={afterBox.w}
            height={afterBox.h}
            fill={afterP.treesInsideBaseRisk ? "rgb(239 68 68)" : "var(--color-accent)"}
            fillOpacity={0.11}
            stroke={afterP.treesInsideBaseRisk ? "rgb(248 113 113)" : "var(--color-accent)"}
            strokeWidth={2}
            rx={3}
          />

          {/* Base structures */}
          {footprint.structures.map((s, idx) => (
            <rect
              key={idx}
              x={sx(s.x) - (s.isCore ? 4.5 : 3)}
              y={sy(s.y) - (s.isCore ? 4.5 : 3)}
              width={s.isCore ? 9 : 6}
              height={s.isCore ? 9 : 6}
              fill={s.isCore ? "var(--color-fg-2)" : "var(--color-subtle)"}
              rx={1}
            />
          ))}

          {/* Trees, rocks, metal, bushes */}
          {nodeStates.list.map((n, idx) => {
            const x = sx(n.x);
            const y = sy(n.y);
            const fill = n.clippingBase
              ? "rgb(248 113 113)"
              : n.afterBlocked
                ? "rgb(51 65 85)"
                : n.newlyRegrowing
                  ? n.kind === "tree"
                    ? "rgb(52 211 153)"
                    : n.kind === "metal"
                      ? "rgb(251 191 36)"
                      : "rgb(96 165 250)"
                  : n.kind === "tree"
                    ? "rgb(21 128 61)"
                    : n.kind === "metal"
                      ? "rgb(161 98 7)"
                      : "rgb(71 85 105)";
            const r = n.kind === "tree" ? 5.2 : n.kind === "bush" ? 3.2 : 4.2;
            return n.kind === "tree" ? (
              <circle
                key={idx}
                cx={x}
                cy={y}
                r={r}
                fill={fill}
                stroke={n.newlyRegrowing ? "rgb(230 237 243)" : "none"}
                strokeWidth={n.newlyRegrowing ? 1.2 : 0}
              />
            ) : (
              <rect
                key={idx}
                x={x - r}
                y={y - r}
                width={r * 2}
                height={r * 2}
                fill={fill}
                stroke={n.newlyRegrowing ? "rgb(230 237 243)" : "none"}
                strokeWidth={n.newlyRegrowing ? 1.1 : 0}
                rx={1.5}
              />
            );
          })}

          {/* Scale legend inside bottom bar */}
          <rect x={8} y={svgH - 26} width={svgW - 16} height={20} fill="#0a0d11" fillOpacity={0.82} rx={4} />
          <text x={16} y={svgH - 13} fill="#c3ceda" fontSize="10">
            Square = block zone · Green = trees · Blue = rocks · Gold = metal · Gray = blocked
          </text>
          {radiusChanged && (
            <text x={nowBox.x + 5} y={Math.max(14, nowBox.y + 12)} fill="#8794a5" fontSize="9.5">
              NOW ({fmtMeters(nowP.nodes.tree.coreRadiusM)})
            </text>
          )}
          <text x={afterBox.x + 3} y={Math.max(14, afterBox.y - 5)} fill="#2fc6dc" fontSize="10" fontWeight="600">
            AFTER ({fmtMeters(afterP.nodes.tree.coreRadiusM)})
          </text>
        </svg>

        {/* Regrowth timers & warnings column */}
        <div className="flex flex-col justify-between gap-2.5 text-xs">
          <div className="space-y-2 rounded-lg border border-line bg-surface p-3">
            <div className="font-semibold text-fg">Regrowth times (now → after)</div>
            {(["tree", "rock", "metal", "bush"] as const).map((k) => {
              const a = nowP.nodes[k];
              const b = afterP.nodes[k];
              const same = Math.abs(a.respawnAvgMinutes - b.respawnAvgMinutes) < 0.5;
              return (
                <div key={k} className="flex items-center justify-between gap-2 border-t border-line/60 pt-1.5 first:border-0 first:pt-0">
                  <div>
                    <div className="text-fg">{b.label}</div>
                    <div className="text-[11px] text-subtle">
                      Blocks {fmtMeters(b.coreRadiusM)} (player {fmtMeters(b.playerRadiusM)})
                    </div>
                  </div>
                  <div className="text-right font-mono text-[11px]">
                    {same ? (
                      <span className="text-fg-2">
                        {fmtMinutes(b.respawnMinMinutes)}–{fmtMinutes(b.respawnMaxMinutes)}
                      </span>
                    ) : (
                      <span>
                        <span className="text-subtle line-through">
                          {fmtMinutes(a.respawnMinMinutes)}–{fmtMinutes(a.respawnMaxMinutes)}
                        </span>{" "}
                        <span className="font-semibold text-accent">
                          {fmtMinutes(b.respawnMinMinutes)}–{fmtMinutes(b.respawnMaxMinutes)}
                        </span>
                      </span>
                    )}
                  </div>
                </div>
              );
            })}
          </div>

          {afterP.treesInsideBaseRisk && (
            <div className="flex items-start gap-2 rounded-lg border border-red-500/40 bg-red-500/10 p-2.5 text-red-200">
              <AlertTriangle className="mt-0.5 h-3.5 w-3.5 shrink-0 text-red-400" />
              <span>Under 4.5 m (~1.5 foundations), trees and boulders can regrow right through your floors.</span>
            </div>
          )}
          {afterP.playerBlocksCloserThanStruct && (
            <div className="flex items-start gap-2 rounded-lg border border-amber-500/35 bg-amber-500/10 p-2.5 text-amber-200">
              <Info className="mt-0.5 h-3.5 w-3.5 shrink-0 text-amber-400" />
              <span>
                Player distance is still {fmtMeters(afterP.nodes.tree.playerRadiusM)} — standing at base blocks regrowth until you leave or lower Player Radius too.
              </span>
            </div>
          )}
          {afterP.highServerLoadRisk && (
            <div className="flex items-start gap-2 rounded-lg border border-amber-500/35 bg-amber-500/10 p-2.5 text-amber-200">
              <AlertTriangle className="mt-0.5 h-3.5 w-3.5 shrink-0 text-amber-400" />
              <span>Very low respawn period increases server foliage-check CPU load.</span>
            </div>
          )}
        </div>
      </div>

      {/* Optional 3 strength options (First Real Use) */}
      {onPickPreset && (
        <div className="space-y-1.5 pt-1">
          <div className="text-xs font-medium text-muted">Try a strength (previews immediately, never applies until you tap Apply live or Save):</div>
          <div className="grid gap-2 sm:grid-cols-3">
            {RESOURCE_REGROW_PRESETS.map((p) => {
              const active =
                Math.abs(afterStructReplenish - Number(p.changes.ResourceNoReplenishRadiusStructures)) < 0.01 &&
                Math.abs(afterRespawnPeriod - Number(p.changes.ResourcesRespawnPeriodMultiplier)) < 0.01;
              return (
                <button
                  key={p.id}
                  type="button"
                  onClick={() => onPickPreset(p)}
                  className={`rounded-lg border p-2.5 text-left transition ${
                    active ? "border-accent bg-accent/10" : "border-line bg-surface hover:bg-hover"
                  }`}
                >
                  <div className="flex items-center justify-between gap-1 text-xs font-semibold text-fg">
                    <span>{p.label}</span>
                    {active && <Check className="h-3.5 w-3.5 text-accent" />}
                  </div>
                  <div className="mt-0.5 text-[11px] text-fg-2">{p.tagline}</div>
                  <div className="mt-1 text-[11px] text-subtle">{p.tradeoff}</div>
                </button>
              );
            })}
          </div>
        </div>
      )}
    </div>
  );
}

// === 3. DAY & NIGHT DIAL VISUALIZER ===

export function DayNightDialVisualizer({
  nowCycle,
  nowDay,
  nowNight,
  afterCycle,
  afterDay,
  afterNight,
}: {
  nowCycle: number;
  nowDay: number;
  nowNight: number;
  afterCycle: number;
  afterDay: number;
  afterNight: number;
}) {
  const nowP = dayCycleProfile(nowCycle, nowDay, nowNight);
  const afterP = dayCycleProfile(afterCycle, afterDay, afterNight);
  const rOuter = 44;
  const rInner = 31;
  const cOuter = 2 * Math.PI * rOuter;
  const cInner = 2 * Math.PI * rInner;

  return (
    <div className="flex flex-wrap items-center gap-4 border-t border-line bg-surface-2 px-4 py-3">
      <svg viewBox="0 0 112 112" className="h-24 w-24 shrink-0" role="img" aria-label="Day and night cycle dial">
        {/* Outer ring: AFTER */}
        <circle cx={56} cy={56} r={rOuter} fill="none" stroke="rgb(30 41 59)" strokeWidth={9} />
        <circle
          cx={56}
          cy={56}
          r={rOuter}
          fill="none"
          stroke="rgb(251 191 36)"
          strokeWidth={9}
          strokeDasharray={`${cOuter * afterP.dayFraction} ${cOuter}`}
          transform="rotate(-90 56 56)"
        />
        {/* Inner ring: NOW */}
        <circle cx={56} cy={56} r={rInner} fill="none" stroke="rgb(51 65 85)" strokeWidth={5} />
        <circle
          cx={56}
          cy={56}
          r={rInner}
          fill="none"
          stroke="rgb(180 138 50)"
          strokeWidth={5}
          strokeDasharray={`${cInner * nowP.dayFraction} ${cInner}`}
          transform="rotate(-90 56 56)"
        />
        <text x={56} y={53} textAnchor="middle" fill="#e6edf3" fontSize="11" fontWeight="700">
          {Math.round(afterP.totalMinutes)}m
        </text>
        <text x={56} y={65} textAnchor="middle" fill="#8794a5" fontSize="9">
          full day
        </text>
      </svg>
      <div className="min-w-0 flex-1 space-y-1 text-xs">
        <div className="font-semibold text-fg">Real-time day & night dial (inner = now, outer = after)</div>
        <div className="text-fg-2">
          Daylight: <span className="font-mono text-muted">{fmtMinutes(nowP.dayMinutes)}</span> →{" "}
          <strong className="font-mono text-fg">{fmtMinutes(afterP.dayMinutes)}</strong> ({Math.round(afterP.dayFraction * 100)}%)
        </div>
        <div className="text-fg-2">
          Night: <span className="font-mono text-muted">{fmtMinutes(nowP.nightMinutes)}</span> →{" "}
          <strong className="font-mono text-fg">{fmtMinutes(afterP.nightMinutes)}</strong> ({Math.round(afterP.nightFraction * 100)}%)
        </div>
        <div className="text-[11px] text-subtle">Lower Day/Night Speed Scale = LONGER duration · Higher = SHORTER.</div>
      </div>
    </div>
  );
}

// === 4. BABY GROWTH & IMPRINT CLOCK VISUALIZER ===

export function BabyClockVisualizer({
  species,
  nowHatch,
  nowMature,
  nowCuddle,
  nowImprint,
  nowMating,
  nowSp,
  afterHatch,
  afterMature,
  afterCuddle,
  afterImprint,
  afterMating,
  afterSp,
}: {
  species: { name: string; hatchMin: number; matureMin: number };
  nowHatch: number;
  nowMature: number;
  nowCuddle: number;
  nowImprint: number;
  nowMating: number;
  nowSp: boolean;
  afterHatch: number;
  afterMature: number;
  afterCuddle: number;
  afterImprint: number;
  afterMating: number;
  afterSp: boolean;
}) {
  const nowP = babyClockProfile(species, nowHatch, nowMature, nowCuddle, nowImprint, nowMating, nowSp);
  const afterP = babyClockProfile(species, afterHatch, afterMature, afterCuddle, afterImprint, afterMating, afterSp);
  const maxMin = Math.max(10, nowP.matureMinutes, afterP.matureMinutes);

  const renderTrack = (p: ReturnType<typeof babyClockProfile>, y: number, label: string, isAfter: boolean) => {
    const w = Math.max(14, (p.matureMinutes / maxMin) * 340);
    return (
      <g>
        <text x={8} y={y + 11} fill={isAfter ? "var(--color-fg)" : "var(--color-muted)"} fontSize="10" fontWeight={isAfter ? "600" : "400"}>
          {label}
        </text>
        <rect
          x={68}
          y={y}
          width={w}
          height={16}
          rx={3}
          fill={isAfter ? (p.reachable100 ? "rgb(22 78 99)" : "rgb(127 29 29)") : "rgb(30 41 59)"}
          stroke={isAfter ? (p.reachable100 ? "var(--color-accent)" : "rgb(248 113 113)") : "var(--color-line-strong)"}
          strokeWidth={1.2}
        />
        {/* Cuddle ticks */}
        {p.cuddleTimestampsMin.map((t, i) => {
          const tx = 68 + (t / maxMin) * 340;
          return <line key={i} x1={tx} y1={y - 2} x2={tx} y2={y + 18} stroke="rgb(251 191 36)" strokeWidth={1.6} />;
        })}
        <text x={74 + w} y={y + 11} fill={isAfter ? "var(--color-fg)" : "var(--color-muted)"} fontSize="10">
          {fmtMinutes(p.matureMinutes)} ({p.cuddleCount}× cuddle · {p.maxImprintPct}%)
        </text>
      </g>
    );
  };

  return (
    <div className="space-y-2 border-t border-line bg-surface-2 px-4 py-3">
      <div className="flex flex-wrap items-center justify-between gap-2 text-xs">
        <span className="font-semibold text-fg">{species.name} growth & imprint clock</span>
        <span className={afterP.reachable100 ? "text-emerald-300" : "text-red-300"}>
          {afterP.reachable100 ? `100% imprint reachable (${afterP.cuddleCount} cuddles)` : `Only ${afterP.maxImprintPct}% imprint fits before adult`}
        </span>
      </div>
      <svg viewBox="0 0 540 62" className="w-full max-w-2xl rounded-lg border border-line bg-bg" role="img" aria-label="Baby growth timeline">
        {renderTrack(nowP, 10, "NOW", false)}
        {renderTrack(afterP, 36, "AFTER", true)}
      </svg>
      <div className="text-[11px] text-muted">
        Egg hatch: <strong className="text-fg">{fmtMinutes(afterP.hatchMinutes)}</strong> · Gold ticks = imprint cuddles (every{" "}
        <strong className="text-fg">{fmtMinutes(afterP.cuddleIntervalMinutes)}</strong>) · Mating cooldown:{" "}
        <strong className="text-fg">
          {fmtMinutes(afterP.matingCooldownMinHours * 60)}–{fmtMinutes(afterP.matingCooldownMaxHours * 60)}
        </strong>
      </div>
    </div>
  );
}

// === 5. COMPACT SHARED VISUALIZERS (DAMAGE, DECAY, HARVEST, WILD CAP) ===

export function DamageCompareVisualizer({
  settingName,
  nowVal,
  afterVal,
}: {
  settingName: string;
  nowVal: number;
  afterVal: number;
}) {
  const a = damageCompareProfile(settingName, nowVal);
  const b = damageCompareProfile(settingName, afterVal);
  const cap = Math.max(200, a.actualHit, b.actualHit);
  return (
    <div className="space-y-2 border-t border-line bg-surface-2 px-4 py-3 text-xs">
      <div className="flex items-center justify-between">
        <span className="font-semibold text-fg">{b.label}</span>
        <span className="font-mono text-accent">
          {Math.round(a.actualHit)} → {Math.round(b.actualHit)} dmg ({Math.round(b.pctOfOfficial)}%)
        </span>
      </div>
      <div className="space-y-1.5">
        <div className="flex items-center gap-2">
          <span className="w-12 text-[11px] text-muted">NOW</span>
          <div className="h-2.5 flex-1 overflow-hidden rounded bg-bg">
            <div className="h-full bg-subtle" style={{ width: `${Math.min(100, (a.actualHit / cap) * 100)}%` }} />
          </div>
        </div>
        <div className="flex items-center gap-2">
          <span className="w-12 text-[11px] font-semibold text-fg">AFTER</span>
          <div className="h-2.5 flex-1 overflow-hidden rounded bg-bg">
            <div className="h-full bg-accent" style={{ width: `${Math.min(100, (b.actualHit / cap) * 100)}%` }} />
          </div>
        </div>
      </div>
      {b.isIncoming && (
        <div className="text-[11px] text-muted">Lower Resistance Multiplier = LESS damage taken (0.5× = half damage).</div>
      )}
    </div>
  );
}

export function DecayTimerVisualizer({
  settingName,
  nowVal,
  afterVal,
}: {
  settingName: string;
  nowVal: number;
  afterVal: number;
}) {
  const before = decayTimerSamples(settingName, nowVal);
  const after = decayTimerSamples(settingName, afterVal);
  return (
    <div className="space-y-1.5 border-t border-line bg-surface-2 px-4 py-3 text-xs">
      <div className="font-semibold text-fg">Real durations (now → after)</div>
      <div className="grid gap-1.5 sm:grid-cols-2">
        {after.map((row, idx) => (
          <div key={row.item} className="flex items-center justify-between rounded border border-line bg-surface px-2.5 py-1.5">
            <span className="text-fg-2">{row.item}</span>
            <span className="font-mono text-[11px]">
              <span className="text-subtle">{fmtMinutes(before[idx]?.actualMinutes ?? row.officialMinutes)}</span> →{" "}
              <strong className="text-accent">{fmtMinutes(row.actualMinutes)}</strong>
            </span>
          </div>
        ))}
      </div>
    </div>
  );
}

export function WildCapVisualizer({
  nowOverride,
  nowOffset,
  afterOverride,
  afterOffset,
}: {
  nowOverride: number;
  nowOffset: number;
  afterOverride: number;
  afterOffset: number;
}) {
  const a = wildCapProfile(nowOverride, nowOffset);
  const b = wildCapProfile(afterOverride, afterOffset);
  return (
    <div className="grid grid-cols-2 gap-2 border-t border-line bg-surface-2 px-4 py-3 text-xs sm:grid-cols-4">
      {[
        ["Max wild", a.maxWildLevel, b.maxWildLevel],
        ["Max Tek", a.maxTekLevel, b.maxTekLevel],
        ["Max Wyvern", a.maxWyvernLevel, b.maxWyvernLevel],
        ["Perfect tame", a.perfectTameLevel, b.perfectTameLevel],
      ].map(([lbl, v0, v1]) => (
        <div key={String(lbl)} className="rounded border border-line bg-surface px-2.5 py-1.5">
          <div className="text-[11px] text-muted">{lbl}</div>
          <div className="font-mono text-sm font-semibold text-fg">
            {v0 !== v1 ? (
              <>
                <span className="text-xs text-subtle">{v0}</span> → <span className="text-accent">{v1}</span>
              </>
            ) : (
              v1
            )}
          </div>
        </div>
      ))}
    </div>
  );
}

export function UnverifiedSettingNotice({ name }: { name: string }) {
  return (
    <div className="flex items-center gap-2 border-t border-line/60 bg-surface-2 px-4 py-2 text-[11px] text-subtle">
      <Info className="h-3.5 w-3.5 shrink-0" />
      <span>{name} hasn&apos;t been verified against the server code yet — showing raw value only (no visual preview).</span>
    </div>
  );
}

export function QuickVisualizerActions({ onApply, disabled }: { onApply: () => void; disabled?: boolean }) {
  return (
    <Button variant="primary" size="sm" onClick={onApply} disabled={disabled}>
      Apply live
    </Button>
  );
}
