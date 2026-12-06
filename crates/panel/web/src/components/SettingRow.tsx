import { useState, type ReactNode } from "react";
import { RotateCcw } from "lucide-react";
import type { CatalogItem } from "../lib/types";
import { friendlyLabel } from "../lib/arkData";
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

/** Label and note on the left, the control on the right; every row in the editor uses it. */
export function ControlRow({
  label,
  note,
  title,
  dirty,
  children,
}: {
  label: ReactNode;
  note?: ReactNode;
  title?: string;
  dirty?: boolean;
  children: ReactNode;
}) {
  return (
    <div
      className={`flex flex-col gap-2 px-4 py-2.5 sm:flex-row sm:items-center sm:justify-between sm:gap-4 ${
        dirty ? "shadow-[inset_2px_0_0_var(--color-accent)] bg-accent/[0.03]" : ""
      }`}
    >
      <div className="min-w-0" title={title}>
        <div className="text-sm text-fg">{label}</div>
        {note && <div className="mt-0.5 text-xs text-subtle">{note}</div>}
      </div>
      <div className="flex w-full items-center gap-2 sm:w-[22rem] sm:shrink-0">{children}</div>
    </div>
  );
}

/** Text box for a number that keeps what you type until you leave it; accepts 150%, 1.5x or 1.5. */
export function NumberField({
  value,
  placeholder,
  unit,
  int,
  onChange,
  className = "w-24",
  label,
}: {
  value: number | null;
  placeholder?: string;
  unit: RateUnit | null;
  int?: boolean;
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
        className={`${inputClass} text-right font-mono ${suffix ? "pr-6" : ""}`}
      />
      {suffix && (
        <span className="pointer-events-none absolute right-2 top-1/2 -translate-y-1/2 text-xs text-subtle">{suffix}</span>
      )}
    </div>
  );
}

function sameValue(a: string, b: string): boolean {
  if (a.toLowerCase() === b.toLowerCase()) return true;
  const x = Number(a);
  const y = Number(b);
  return a !== "" && b !== "" && Number.isFinite(x) && Number.isFinite(y) && x === y;
}

export function SettingRow({
  item,
  value,
  dirty,
  unit,
  showKey,
  overrideOn,
  onChange,
}: {
  item: CatalogItem;
  value: string;
  dirty: boolean;
  unit: RateUnit;
  showKey?: boolean;
  overrideOn?: string;
  onChange: (raw: string) => void;
}) {
  const changed = value !== "" && !sameValue(value, item.default || "");
  const rate = isRate(item);
  const numeric = item.kind === "number" || item.kind === "int";

  const notes: string[] = [];
  if (item.apply_mode === "restart") notes.push("Needs a map restart");
  if (item.apply_mode === "dino_wipe") notes.push("Wipe wild dinos to see it");
  if (item.inverse) notes.push("Lower is faster");
  if (overrideOn) notes.push(`Set for ${overrideOn} only`);
  if (showKey) notes.push(item.name);

  const reset = (
    <Button
      variant="ghost"
      size="icon"
      title={`Reset to default (${item.default || "unset"})`}
      aria-label="Reset to default"
      onClick={() => onChange("")}
      className={changed ? "" : "invisible"}
    >
      <RotateCcw className="h-3.5 w-3.5" />
    </Button>
  );

  let control: ReactNode;
  if (item.kind === "bool") {
    const on = value === "" ? /^true$/i.test(item.default) : /^true$/i.test(value);
    control = (
      <>
        <div className="flex-1" />
        <span className="text-xs text-muted">{on ? "On" : "Off"}</span>
        <Switch checked={on} label={friendlyLabel(item.name)} onChange={(v) => onChange(v ? "True" : "False")} />
      </>
    );
  } else if (numeric) {
    const cur = value === "" ? Number(item.default) : Number(value);
    const curOk = Number.isFinite(cur);
    const { min, max } = rateRange(item.name);
    control = (
      <>
        {rate ? (
          <Slider
            label={friendlyLabel(item.name)}
            min={0}
            max={1000}
            value={toLogPos(curOk ? cur : 1, min, max)}
            onChange={(p) => onChange(iniNumber(roundRate(fromLogPos(p, min, max))))}
            className="min-w-0 flex-1"
          />
        ) : (
          <div className="flex-1" />
        )}
        {rate && curOk && (
          <span className="w-12 shrink-0 text-right font-mono text-[11px] text-subtle">
            {unit === "pct" ? `${fmtRate(cur, "x")}×` : `${fmtRate(cur, "pct")}%`}
          </span>
        )}
        <NumberField
          label={friendlyLabel(item.name)}
          value={value === "" || !Number.isFinite(Number(value)) ? null : Number(value)}
          placeholder={item.default ? (rate ? fmtRate(Number(item.default), unit) : item.default) : "default"}
          unit={rate ? unit : null}
          int={item.kind === "int"}
          onChange={(n) => onChange(n === null ? "" : iniNumber(n))}
        />
      </>
    );
  } else {
    control = (
      <input
        type="text"
        aria-label={friendlyLabel(item.name)}
        value={value}
        placeholder={item.default || "default"}
        onChange={(e) => onChange(e.target.value)}
        className={`${inputClass} flex-1 font-mono`}
      />
    );
  }

  return (
    <ControlRow
      label={friendlyLabel(item.name)}
      note={notes.length ? notes.join(" · ") : undefined}
      title={item.name}
      dirty={dirty}
    >
      {control}
      {reset}
    </ControlRow>
  );
}
