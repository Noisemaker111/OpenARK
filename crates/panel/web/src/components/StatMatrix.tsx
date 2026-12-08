// The stat grid on Rates & Rules: one row per stat, one column per who it applies to, instead of 68 separate setting rows.
import { Fragment } from "react";
import type { CatalogItem } from "../lib/types";
import { STAT_COLUMNS, STAT_ROWS, type StatView } from "../lib/arkData";
import { type RateUnit, fmtRate, iniNumber } from "../lib/rates";
import { NumberField } from "./SettingRow";
import { Segmented } from "./ui";

const HELP: Record<StatView, string> = {
  level:
    "Tamed dino only scales the points you spend after taming, so a fresh tame doesn't jump. The levels it had in the wild use Wild dino, and what it gains when the tame finishes is under Tame bonus & base.",
  tame: "Tame bonus scales the flat stats a creature gets when taming finishes, Affinity scales the bonus from taming effectiveness, and Player base sets a survivor's stats on spawn and after a Mindwipe.",
};

interface Props {
  view: StatView;
  onView: (v: StatView) => void;
  unit: RateUnit;
  /** The catalog entry for an ini name, or undefined when the server has no such line. */
  item: (name: string) => CatalogItem | undefined;
  keyOf: (item: CatalogItem) => string;
  value: (key: string) => string;
  isDirty: (key: string) => boolean;
  onChange: (key: string, raw: string) => void;
}

export function StatMatrix({ view, onView, unit, item, keyOf, value, isDirty, onChange }: Props) {
  const cols = STAT_COLUMNS.filter((c) => c.view === view);
  const num = (raw: string, def: string): number => {
    const n = Number(raw === "" ? def : raw);
    return Number.isFinite(n) ? n : 1;
  };

  return (
    <div>
      <div className="flex flex-wrap items-center justify-between gap-x-3 gap-y-2 border-b border-line px-4 py-2.5">
        <h2 className="text-sm font-semibold text-fg">Stat multipliers</h2>
        <Segmented
          value={view}
          onChange={onView}
          options={[
            ["level", "Per level"],
            ["tame", "Tame bonus & base"],
          ]}
        />
      </div>
      <div className="px-4 py-3">
        <div className="grid grid-cols-[minmax(4.75rem,1fr)_repeat(3,minmax(0,5.5rem))] items-center gap-x-2 gap-y-1.5 @xl:grid-cols-[minmax(0,1fr)_repeat(3,8rem)] @xl:gap-x-3">
          <div />
          {cols.map((c) => (
            <div key={c.id} className="min-w-0 self-end pb-1 text-right">
              <div className="text-xs font-medium text-fg">{c.title}</div>
              <div className="text-[11px] leading-tight text-subtle">{c.hint}</div>
            </div>
          ))}
          {STAT_ROWS.map((row) => {
            const player = item(`PerLevelStatsMultiplier_Player[${row.index}]`);
            const gain = view === "level" && player ? row.perPoint[0] * num(value(keyOf(player)), player.default) : null;
            return (
              <Fragment key={row.index}>
                <div className="min-w-0">
                  <div className="text-sm text-fg">{row.label}</div>
                  {gain !== null && (
                    <div className="text-[11px] leading-tight text-subtle" title={`What one survivor point adds to ${row.label} at this setting`}>
                      +{+gain.toFixed(2)}
                      {row.perPoint[1]} / point
                    </div>
                  )}
                </div>
                {cols.map((c) => {
                  const it = c.dino && !row.dino ? undefined : item(`${c.prefix}[${row.index}]`);
                  if (!it) {
                    return (
                      <div key={c.id} className="pr-2 text-right text-xs text-subtle" aria-hidden>
                        –
                      </div>
                    );
                  }
                  const k = keyOf(it);
                  const raw = value(k);
                  const n = Number(raw);
                  return (
                    <NumberField
                      key={c.id}
                      label={`${c.title} ${row.label}`}
                      value={raw === "" || !Number.isFinite(n) ? null : n}
                      placeholder={fmtRate(num("", it.default), unit)}
                      unit={unit}
                      dirty={isDirty(k)}
                      onChange={(v) => onChange(k, v === null ? "" : iniNumber(v))}
                      className="w-full"
                    />
                  );
                })}
              </Fragment>
            );
          })}
        </div>
        <p className="mt-3 text-xs text-muted">{HELP[view]}</p>
      </div>
    </div>
  );
}
