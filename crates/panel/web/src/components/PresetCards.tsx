import { useState } from "react";
import { ArrowDown, ArrowUp, ChevronDown, ExternalLink, Trash2 } from "lucide-react";
import type { CatalogItem } from "../lib/types";
import { DERIVED, type Rates, SECTIONS, SECTION_IDS, type SectionId, friendlyLabel, ratesOf, sectionOf, wildLevelCap } from "../lib/arkData";
import { type RateUnit, isRate } from "../lib/rates";
import { Button } from "./ui";

/** A preset or saved template: full ini keys, and the sections it holds values for. */
export interface PresetCardData {
  id: string;
  name: string;
  tag: string;
  sourceLabel?: string;
  sourceUrl?: string;
  values: Record<string, string>;
  covers: SectionId[];
  templateId?: string;
}

/** Multi-pick of editor sections; "All" picks every one. */
export function SectionToggles({ value, onChange, only }: { value: SectionId[]; onChange: (v: SectionId[]) => void; only?: SectionId[] }) {
  const shown = SECTIONS.filter((s) => !only || only.includes(s.id));
  const all = shown.every((s) => value.includes(s.id));
  const btn = (on: boolean) =>
    `h-7 rounded px-2.5 text-xs font-medium whitespace-nowrap transition-colors ${
      on ? "bg-hover text-fg shadow-sm ring-1 ring-line-strong" : "text-muted hover:text-fg"
    }`;
  return (
    <div className="inline-flex max-w-full flex-wrap rounded-md border border-line-strong bg-surface-2 p-0.5">
      <button type="button" aria-pressed={all} className={btn(all)} onClick={() => onChange(shown.map((s) => s.id))}>
        All
      </button>
      {shown.map((s) => {
        const on = value.includes(s.id);
        return (
          <button
            key={s.id}
            type="button"
            aria-pressed={on}
            className={btn(on && !all)}
            onClick={() => onChange(all ? [s.id] : on ? value.filter((v) => v !== s.id) : SECTION_IDS.filter((id) => id === s.id || value.includes(id)))}
          >
            {s.label}
          </button>
        );
      })}
    </div>
  );
}

export function sectionsLabel(ids: SectionId[]): string {
  if (ids.length === 0) return "nothing";
  if (ids.length === SECTION_IDS.length) return "all sections";
  if (ids.length <= 2) return ids.map((id) => SECTIONS.find((s) => s.id === id)!.label).join(" + ");
  return `${ids.length} sections`;
}

function sameValue(a: string, b: string): boolean {
  if (a.toLowerCase() === b.toLowerCase()) return true;
  const x = Number(a);
  const y = Number(b);
  return a !== "" && b !== "" && Number.isFinite(x) && Number.isFinite(y) && Math.abs(x - y) < 1e-9;
}

export interface Change {
  key: string;
  label: string;
  from: string;
  to: string;
}

/** Values this patch would actually change, in section order. */
export function changesOf(patch: Record<string, string>, current: (k: string) => string, item: (k: string) => CatalogItem | undefined): Change[] {
  const out: Change[] = [];
  for (const [k, to] of Object.entries(patch)) {
    const it = item(k);
    const def = it?.default ?? "";
    const now = current(k) || def;
    const next = to || def;
    if (!sameValue(now, next)) out.push({ key: k, label: friendlyLabel(it?.name ?? k), from: now, to: next });
  }
  return out.sort((a, b) => SECTION_IDS.indexOf(sectionOf(a.key)) - SECTION_IDS.indexOf(sectionOf(b.key)));
}

export function fmtSetting(it: CatalogItem | undefined, raw: string, unit: RateUnit): string {
  if (raw === "") return "–";
  if (it?.kind === "bool") return /^true$/i.test(raw) ? "On" : "Off";
  const n = Number(raw);
  if (it && isRate(it) && Number.isFinite(n)) return unit === "pct" ? `${+(n * 100).toFixed(1)}%` : `${+n.toFixed(3)}×`;
  return raw;
}

interface Props {
  cards: PresetCardData[];
  headlines: ReadonlyArray<readonly [string, string]>;
  applyTo: SectionId[];
  onApplyTo: (v: SectionId[]) => void;
  plan: (card: PresetCardData) => Record<string, string>;
  current: (k: string) => string;
  keyOf: (name: string) => string | undefined;
  item: (k: string) => CatalogItem | undefined;
  unit: RateUnit;
  saving: boolean;
  onApply: (card: PresetCardData, patch: Record<string, string>) => void;
  onDelete: (card: PresetCardData) => void;
}

function loadOpen(): boolean {
  try {
    return localStorage.getItem("ark-presets-open") !== "0";
  } catch {
    return true;
  }
}

export function PresetCards({ cards, headlines, applyTo, onApplyTo, plan, current, keyOf, item, unit, saving, onApply, onDelete }: Props) {
  const [open, setOpenState] = useState(loadOpen);
  const [expanded, setExpanded] = useState<string | null>(null);
  const setOpen = (v: boolean) => {
    setOpenState(v);
    try {
      localStorage.setItem("ark-presets-open", v ? "1" : "0");
    } catch {}
  };
  const yours = cards.filter((c) => c.templateId).length;

  // A card's value for a headline: its own, the official default where it covers the section, or nothing.
  const cardRaw = (card: PresetCardData, name: string): string | null => {
    const k = keyOf(name);
    if (!k) return null;
    if (k in card.values) return card.values[k] || item(k)?.default || "";
    return card.covers.includes(sectionOf(name)) ? item(k)?.default ?? "" : null;
  };
  const nowRaw = (name: string): string => {
    const k = keyOf(name);
    return k ? current(k) || item(k)?.default || "" : "";
  };
  const wild = (raw: (n: string) => string | null): number | null => {
    const o = raw("OverrideOfficialDifficulty");
    const d = raw("DifficultyOffset");
    if (o === null && d === null) return null;
    return wildLevelCap(Number(o || 0), Number(d || 1));
  };
  const ratesFrom = (raw: (n: string) => string | null): Rates =>
    ratesOf(
      (n, d) => {
        const r = raw(n);
        const x = Number(r);
        return r === null || r === "" || !Number.isFinite(x) ? d : x;
      },
      (n, d) => {
        const r = raw(n);
        return r === null || r === "" ? d : /^true$/i.test(r);
      },
    );
  const nowRates = ratesFrom(nowRaw);

  return (
    <section className="rounded-lg border border-line bg-surface">
      <div className="flex flex-wrap items-center justify-between gap-2 px-4 py-2.5">
        <button type="button" onClick={() => setOpen(!open)} className="inline-flex items-center gap-1.5 text-sm font-semibold text-fg" aria-expanded={open}>
          <ChevronDown className={`h-4 w-4 text-subtle transition-transform ${open ? "" : "-rotate-90"}`} />
          Presets & templates
          <span className="text-xs font-normal text-muted">
            {cards.length - yours} presets{yours ? ` · ${yours} yours` : ""}
          </span>
        </button>
        {open && (
          <div className="flex min-w-0 flex-wrap items-center gap-2">
            <span className="text-xs text-muted">Apply to</span>
            <SectionToggles value={applyTo} onChange={onApplyTo} />
          </div>
        )}
      </div>

      {open && (
        <div className="space-y-2 border-t border-line p-2 sm:p-3">
          {[...cards.filter((c) => c.covers.some((s) => applyTo.includes(s))), ...cards.filter((c) => !c.covers.some((s) => applyTo.includes(s)))].map((card) => {
            const targets = applyTo.filter((s) => card.covers.includes(s));
            const changes = changesOf(plan(card), current, item);
            const bySection = SECTIONS.map((s) => [s.label, changes.filter((c) => sectionOf(c.key) === s.id).length] as const).filter(([, n]) => n > 0);
            const isOpen = expanded === card.id;
            // Gameplay results as they would be after Apply: the card's values in the picked sections, yours elsewhere.
            const after = ratesFrom((n) => (targets.includes(sectionOf(n)) ? cardRaw(card, n) ?? nowRaw(n) : nowRaw(n)));
            const summary = changes.length
              ? `${changes.length} change${changes.length > 1 ? "s" : ""}${bySection.length > 1 ? ` · ${bySection.map(([l, n]) => `${l} ${n}`).join(", ")}` : bySection.length ? ` in ${bySection[0][0]}` : ""}`
              : targets.length
                ? "Same as your settings here"
                : "Holds none of the picked sections";
            return (
              <div
                key={card.id}
                className={`grid min-w-0 gap-x-4 gap-y-2 rounded-md border bg-surface-2 px-3 py-3 sm:px-4 lg:grid-cols-[minmax(0,1fr)_minmax(0,2fr)_auto] lg:items-start ${targets.length ? "border-line" : "border-line/60 opacity-70"}`}
              >
                <div className="min-w-0">
                  <div className="flex flex-wrap items-baseline gap-x-2 gap-y-0.5">
                    <span className="break-words text-sm font-medium text-fg">{card.name}</span>
                    {card.templateId && <span className="text-[11px] text-subtle">your template</span>}
                    {card.sourceUrl && (
                      <a
                        href={card.sourceUrl}
                        target="_blank"
                        rel="noopener noreferrer"
                        title={`Source: ${card.sourceLabel}`}
                        className="self-center text-subtle hover:text-fg"
                      >
                        <ExternalLink className="h-3 w-3" />
                      </a>
                    )}
                  </div>
                  <div className="break-words text-xs text-subtle">{card.tag}</div>
                </div>

                {targets.length > 0 ? (
                  <div className="flex flex-wrap gap-x-5 gap-y-2 lg:border-l lg:border-line lg:pl-4">
                    {headlines.map(([label, name]) => {
                      let head = label;
                      let shown: string;
                      let nowShown: string;
                      let dir = 0;
                      let what = "";
                      const d = DERIVED[name];
                      if (d) {
                        const v = d.value(after);
                        const now = d.value(nowRates);
                        head = d.label?.(after) ?? label;
                        shown = d.fmt(v);
                        nowShown = d.fmt(now);
                        dir = shown === nowShown ? 0 : Math.sign(v - now);
                        what = `${d.what}. `;
                      } else if (name === "wild") {
                        const v = wild((n) => cardRaw(card, n));
                        const now = wild(nowRaw);
                        shown = v === null ? "–" : String(v);
                        nowShown = String(now);
                        dir = v === null || now === null ? 0 : Math.sign(v - now);
                      } else {
                        const k = keyOf(name);
                        if (!k) return null;
                        const raw = cardRaw(card, name);
                        shown = raw === null ? "–" : fmtSetting(item(k), raw, unit);
                        const now = nowRaw(name);
                        nowShown = fmtSetting(item(k), now, unit);
                        if (raw !== null && !sameValue(raw, now)) {
                          const a = Number(raw);
                          const b = Number(now);
                          dir = Number.isFinite(a) && Number.isFinite(b) ? Math.sign(a - b) : /^true$/i.test(raw) ? 1 : -1;
                        }
                      }
                      return (
                        <div key={name} className="min-w-0" title={`${what}${dir ? `Now ${nowShown}` : "Same as now"}`}>
                          <div className="text-[11px] text-subtle">{head}</div>
                          <div className={`inline-flex items-center gap-0.5 font-mono text-xs ${dir ? "text-fg" : "text-muted"}`}>
                            {shown}
                            {dir > 0 && <ArrowUp className="h-3 w-3 text-subtle" />}
                            {dir < 0 && <ArrowDown className="h-3 w-3 text-subtle" />}
                          </div>
                        </div>
                      );
                    })}
                  </div>
                ) : (
                  <div className="text-xs text-subtle lg:border-l lg:border-line lg:pl-4">Nothing for the picked sections</div>
                )}

                <div className="flex flex-wrap items-center justify-end gap-2">
                  {card.templateId && (
                    <Button variant="ghost" size="icon" title="Delete template" aria-label={`Delete ${card.name}`} onClick={() => onDelete(card)}>
                      <Trash2 className="h-3.5 w-3.5" />
                    </Button>
                  )}
                  <Button
                    size="sm"
                    variant={changes.length ? "secondary" : "ghost"}
                    disabled={saving || changes.length === 0}
                    title={targets.length ? `Apply ${sectionsLabel(targets)} from ${card.name}` : `${card.name} has nothing for the picked sections`}
                    onClick={() => onApply(card, plan(card))}
                  >
                    {changes.length === 0 ? (targets.length ? "Matches" : "—") : targets.length === SECTION_IDS.length ? "Apply" : `Apply ${sectionsLabel(targets)}`}
                  </Button>
                  {changes.length > 0 && (
                    <button
                      type="button"
                      onClick={() => setExpanded(isOpen ? null : card.id)}
                      aria-expanded={isOpen}
                      aria-label={`${summary} for ${card.name}`}
                      className="inline-flex max-w-full items-center gap-1 text-left text-xs text-muted hover:text-fg"
                    >
                      <ChevronDown className={`h-3 w-3 shrink-0 transition-transform ${isOpen ? "" : "-rotate-90"}`} />
                      <span className="break-words">{summary}</span>
                    </button>
                  )}
                </div>

                {isOpen && (
                  <div className="min-w-0 lg:col-span-3">
                    <div className="divide-y divide-line/60 rounded border border-line bg-bg">
                      {changes.map((c) => {
                        const it = item(c.key);
                        return (
                          <div key={c.key} className="flex flex-wrap items-center justify-between gap-x-3 gap-y-0.5 px-3 py-1.5 text-xs">
                            <span className="min-w-0 break-words text-fg-2">{c.label}</span>
                            <span className="shrink-0 font-mono">
                              <span className="text-subtle">{fmtSetting(it, c.from, unit)}</span>
                              <span className="text-subtle"> → </span>
                              <span className="text-fg">{fmtSetting(it, c.to, unit)}</span>
                            </span>
                          </div>
                        );
                      })}
                    </div>
                  </div>
                )}
              </div>
            );
          })}
        </div>
      )}
    </section>
  );
}
