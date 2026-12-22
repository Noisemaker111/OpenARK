// Rows of the settings editor: ControlRow (text left, control right), NumberField (a ×/% number box) and SettingRow (one catalog setting).
import { useState, type ReactNode } from "react";
import { RotateCcw } from "lucide-react";
import type { CatalogItem } from "../lib/types";
import { friendlyLabel, sameSetting } from "../lib/arkData";
import {
  type RateUnit,
  fmtRate,
  fromLogPos,
  iniNumber,
  isRate,
  parseRate,
  rateRange,
  roundRate,
  toLogPos,
} from "../lib/rates";
import { Button, Slider, Switch, inputClass } from "./ui";

/**
 * Label, note and in-game outcome on the left, the control on the right. Sizes follow the nearest `@container`, not the
 * window, so a row lays out the same in the page column, a drawer or a phone. `stack` puts a control that needs the
 * full width (a slider, a text box) on its own line when the row is narrow.
 */
export function ControlRow({
  label,
  note,
  outcome,
  title,
  dirty,
  stack,
  children,
}: {
  label: ReactNode;
  note?: ReactNode;
  outcome?: ReactNode;
  title?: string;
  dirty?: boolean;
  stack?: boolean;
  children: ReactNode;
}) {
  return (
    <div
      className={`flex justify-between gap-x-4 gap-y-2 px-4 py-2.5 ${stack ? "flex-col @xl:flex-row @xl:items-center" : "items-center"} ${
        dirty ? "bg-accent/[0.03] shadow-[inset_2px_0_0_var(--color-accent)]" : ""
      }`}
    >
      <div className={`min-w-0 ${stack ? "@xl:flex-1" : "flex-1"}`} title={title}>
        <div className="text-sm text-fg">{label}</div>
        {outcome && <div className="mt-1 flex flex-wrap items-center gap-x-3 gap-y-1 text-xs text-fg-2">{outcome}</div>}
        {note && <div className="mt-0.5 break-words text-xs text-subtle">{note}</div>}
      </div>
      <div className={`flex items-center gap-2 @xl:w-[22rem] @xl:shrink-0 ${stack ? "w-full" : "shrink-0 justify-end"}`}>{children}</div>
    </div>
  );
}

/** Text box for a number that keeps what you type until you leave it; accepts 150%, 1.5x or 1.5. */
export function NumberField({
  value,
  placeholder,
  unit,
  int,
  dirty,
  onChange,
  className = "w-24",
  label,
}: {
  value: number | null;
  placeholder?: string;
  unit: RateUnit | null;
  int?: boolean;
  dirty?: boolean;
  onChange: (n: number | null) => void;
  className?: string;
  label?: string;
}) {
  const [draft, setDraft] = useState<string | null>(null);
  const shown = draft ?? (value === null ? "" : unit ? fmtRate(value, unit) : String(+value.toFixed(4)));
  const suffix = unit === "pct" ? "%" : unit === "x" ? "×" : "";
  const step = (dir: 1 | -1, big: boolean) => {
    const cur = value ?? (placeholder ? parseRate(placeholder, unit ?? "x") ?? 0 : 0);
    const inc = int ? (big ? 10 : 1) : unit === "pct" ? (big ? 0.1 : 0.01) : big ? 0.1 : 0.01;
    const next = int ? Math.round(cur + dir * inc) : roundRate(cur + dir * inc);
    setDraft(null);
    onChange(Math.max(0, next));
  };
  return (
    <div className={`relative shrink-0 ${className}`}>
      <input
        type="text"
        inputMode="decimal"
        aria-label={label}
        value={shown}
        placeholder={placeholder}
        onFocus={(e) => e.currentTarget.select()}
        onChange={(e) => {
          const t = e.target.value;
          setDraft(t);
          if (t.trim() === "") return onChange(null);
          const n = parseRate(t, unit ?? "x");
          if (n !== null) onChange(int ? Math.round(n) : n);
        }}
        onBlur={() => setDraft(null)}
        onKeyDown={(e) => {
          if (e.key === "ArrowUp" || e.key === "ArrowDown") {
            e.preventDefault();
            step(e.key === "ArrowUp" ? 1 : -1, e.shiftKey);
          }
        }}
        className={`${inputClass} text-right font-mono ${suffix ? "pr-6" : ""} ${dirty ? "border-accent/70" : ""}`}
      />
      {suffix && (
        <span className="pointer-events-none absolute right-2 top-1/2 -translate-y-1/2 text-xs text-subtle">{suffix}</span>
      )}
    </div>
  );
}

export function SettingRow({
  item,
  value,
  dirty,
  unit,
  showKey,
  overrideOn,
  outcome,
  onChange,
}: {
  item: CatalogItem;
  value: string;
  dirty: boolean;
  unit: RateUnit;
  showKey?: boolean;
  overrideOn?: string;
  outcome?: ReactNode;
  onChange: (raw: string) => void;
}) {
  const changed = value !== "" && !sameSetting(value, item.default || "");
  const rate = isRate(item);
  const numeric = item.kind === "number" || item.kind === "int";
  const name = friendlyLabel(item.name);

  const notes: string[] = [];
  if (item.apply_mode === "restart") notes.push("Needs a map restart");
  if (item.apply_mode === "dino_wipe") notes.push("Wipe wild dinos to see it");
  if (item.verified === false) {
    notes.push("Not verified against server code yet — raw value only");
  } else if (item.summary && !outcome) {
    notes.push(item.summary);
  } else if (item.inverse && !outcome) {
    notes.push(/Resistance/.test(item.name) ? "Lower takes less damage" : "Lower is faster");
  }
  if (overrideOn) notes.push(`Set for ${overrideOn} only`);
  if (showKey) notes.push(item.name);

  // Always takes its space, so the controls of changed and unchanged rows line up.
  const reset = (
    <Button
      variant="ghost"
      size="icon"
      title={`Reset to default (${item.default || "unset"})`}
      aria-label={`Reset ${name} to default`}
      onClick={() => onChange("")}
      className={changed ? "" : "invisible"}
    >
      <RotateCcw className="h-3.5 w-3.5" />
    </Button>
  );

  let control: ReactNode;
  let stack = false;
  if (item.kind === "bool") {
    const on = value === "" ? /^true$/i.test(item.default) : /^true$/i.test(value);
    control = (
      <>
        <span className="text-xs text-muted">{on ? "On" : "Off"}</span>
        <Switch checked={on} label={name} onChange={(v) => onChange(v ? "True" : "False")} />
      </>
    );
  } else if (numeric) {
    const cur = value === "" ? Number(item.default) : Number(value);
    const curOk = Number.isFinite(cur);
    const fallbackRange = rateRange(item.name);
    const min = item.range ? Math.max(0.001, item.range.min) : fallbackRange.min;
    const max = item.range ? Math.max(min + 0.1, item.range.max) : fallbackRange.max;
    // The catalog holds defaults as the game prints them ("0.0099999998", "5000.0").
    const def = Number(item.default);
    const defShown = item.default === "" ? "default" : !Number.isFinite(def) ? item.default : rate ? fmtRate(def, unit) : String(+def.toFixed(4));
    const showSlider = rate || (item.verified && Boolean(item.range));
    control = (
      <>
        {/* A thumb can't land a log slider on 3×, so narrow rows keep just the number box. */}
        {showSlider && (
          <Slider
            label={name}
            min={0}
            max={1000}
            value={toLogPos(curOk ? cur : Math.max(min, 1), min, max)}
            onChange={(p) => onChange(iniNumber(roundRate(fromLogPos(p, min, max))))}
            className="hidden min-w-0 flex-1 @xl:block"
          />
        )}
        {rate && curOk && (
          <span className="hidden w-12 shrink-0 text-right font-mono text-[11px] text-subtle @xl:block">
            {unit === "pct" ? `${fmtRate(cur, "x")}×` : `${fmtRate(cur, "pct")}%`}
          </span>
        )}
        <NumberField
          label={name}
          value={value === "" || !Number.isFinite(Number(value)) ? null : Number(value)}
          placeholder={defShown}
          unit={rate ? unit : null}
          int={item.kind === "int"}
          onChange={(n) => onChange(n === null ? "" : iniNumber(n))}
        />
      </>
    );
  } else {
    stack = true;
    control = (
      <input
        type="text"
        aria-label={name}
        value={value}
        placeholder={item.default || "default"}
        onChange={(e) => onChange(e.target.value)}
        className={`${inputClass} min-w-0 flex-1 font-mono`}
      />
    );
  }

  return (
    <ControlRow label={name} note={notes.length ? notes.join(" · ") : undefined} outcome={outcome} title={item.name} dirty={dirty} stack={stack}>
      {control}
      {reset}
    </ControlRow>
  );
}
