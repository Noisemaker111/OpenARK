// Taming & knockout preview card for the Rates page, powered by the shared `simulateTaming` engine.
import type { ReactNode } from "react";
import type { CreatureSpec } from "../lib/types";
import { durMin } from "../lib/api";
import type { KnockoutResult, PanelTamingSummary } from "../lib/taming";
import { ArkIcon } from "./ArkIcon";

interface Props {
  creature: CreatureSpec;
  wildLvl: number;
  tame: PanelTamingSummary;
  ko: KnockoutResult;
  picker: ReactNode;
}

function Fact({ icon, children }: { icon?: string; children: ReactNode }) {
  return (
    <span className="inline-flex items-center gap-1.5">
      {icon && <ArkIcon slug={icon} size="sm" />}
      <span>{children}</span>
    </span>
  );
}

export function TamingPreview({ creature, wildLvl, tame, ko, picker }: Props) {
  const options = [tame.preferred, tame.secondary, tame.staple].filter((x) => x !== null);
  return (
    <div className="space-y-2.5 px-4 py-3">
      <div className="flex items-center justify-between gap-3">
        <div className="min-w-0 text-sm text-fg">
          Taming a level {wildLvl} {creature.name}
          {creature.passive && <span className="text-subtle"> · passive tame</span>}
        </div>
        {picker}
      </div>
      <div className="flex flex-wrap items-center gap-x-4 gap-y-1.5 text-xs text-fg-2">
        {!creature.violent && !creature.passive ? (
          <span className="text-muted">Special / egg-raised — not knockout or food tamed</span>
        ) : options.length > 0 ? (
          <>
            {options.map((opt) => (
              <Fact key={opt.food.name} icon={opt.icon}>
                {opt.count} {opt.label} · {durMin(opt.minutes)}
              </Fact>
            ))}
            {creature.violent && (
              <Fact icon="narcotic">
                {tame.minNarc === tame.maxNarc ? `${tame.minNarc}` : `${tame.minNarc} to ${tame.maxNarc}`} narcotics
              </Fact>
            )}
          </>
        ) : (
          <span className="text-muted">Special taming item (not standard kibble/meat/berries)</span>
        )}
      </div>
      {creature.violent && (
        <div className="flex flex-wrap items-center gap-x-4 gap-y-1.5 text-xs text-fg-2">
          <span className="text-muted">
            Knockout: {ko.torpor.toLocaleString()} torpor{creature.headMult !== 1 ? `, ${creature.headMult}× headshots` : ""}
          </span>
          <Fact icon="tranq_dart">{ko.darts} darts</Fact>
          <Fact icon="shocking_dart">{ko.shock} shocking</Fact>
          <Fact icon="tranq_arrow">
            <span className={ko.killRisk ? "text-red-400" : ""}>
              {ko.arrows} arrows{ko.killRisk ? ", may kill" : ""}
            </span>
          </Fact>
        </div>
      )}
    </div>
  );
}
