// The Presets & templates drawer on Rates & Rules: what each preset or saved template would change, Apply for everything or one page, and save-as-template.
import { useEffect, useState, type FormEvent } from "react";
import { ArrowDown, ArrowUp, ExternalLink, Trash2, X } from "lucide-react";
import type { CatalogItem } from "../lib/types";
import {
  DERIVED,
  HEADLINES,
  PAGES,
  type PageId,
  type Rates,
  type SectionId,
  ratesOf,
  sameSetting,
  sectionOf,
  sectionsOfPage,
  wildLevelCap,
} from "../lib/arkData";
import { type RateUnit, isRate } from "../lib/rates";
import { Button, Input, Select } from "./ui";

/** A preset or saved template: full ini keys, the sections it holds values for, and whether it holds every set value in them. */
export interface PresetCardData {
  id: string;
  name: string;
  tag: string;
  sourceLabel?: string;
  sourceUrl?: string;
  values: Record<string, string>;
  covers: SectionId[];
  exact: boolean;
  templateId?: string;
}

export type ApplyPage = PageId | "all";

/** Keys this patch would actually change. */
function changedKeys(patch: Record<string, string>, current: (k: string) => string, item: (k: string) => CatalogItem | undefined): string[] {
  return Object.entries(patch)
    .filter(([k, to]) => {
      const def = item(k)?.default ?? "";
      return !sameSetting(current(k) || def, to || def);
    })
    .map(([k]) => k);
}

function fmtSetting(it: CatalogItem | undefined, raw: string, unit: RateUnit): string {
  if (raw === "") return "–";
  if (it?.kind === "bool") return /^true$/i.test(raw) ? "On" : "Off";
  const n = Number(raw);
  if (it && isRate(it) && Number.isFinite(n)) return unit === "pct" ? `${+(n * 100).toFixed(1)}%` : `${+n.toFixed(3)}×`;
  return raw;
}

interface Props {
  open: boolean;
  onClose: () => void;
  cards: PresetCardData[];
  /** Everything, or only the settings of one page. */
  applyPage: ApplyPage;
  onApplyPage: (p: ApplyPage) => void;
  /** "every map" or "The Island only": where Apply saves. */
  scopeLabel: string;
  plan: (card: PresetCardData, targets: SectionId[]) => Record<string, string>;
  current: (k: string) => string;
  keyOf: (name: string) => string | undefined;
  item: (k: string) => CatalogItem | undefined;
  unit: RateUnit;
  saving: boolean;
  onApply: (card: PresetCardData, targets: SectionId[]) => void;
  onDelete: (card: PresetCardData) => void;
  /** Resolves true once the template is saved. */
  onSaveTemplate: (name: string, sections: SectionId[]) => Promise<boolean>;
}

export function PresetDrawer({
  open,
  onClose,
  cards,
  applyPage,
  onApplyPage,
  scopeLabel,
  plan,
  current,
  keyOf,
  item,
  unit,
  saving,
  onApply,
  onDelete,
  onSaveTemplate,
}: Props) {
  const [tplName, setTplName] = useState("");
  const [tplPage, setTplPage] = useState<ApplyPage>("all");

  useEffect(() => {
    if (!open) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") onClose();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [open, onClose]);

  if (!open) return null;

  const picked = sectionsOfPage(applyPage);
  const headlines = HEADLINES[applyPage];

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

  const submit = async (e: FormEvent) => {
    e.preventDefault();
    const name = tplName.trim();
    if (!name) return;
    if (await onSaveTemplate(name, sectionsOfPage(tplPage))) setTplName("");
  };

  const entry = (card: PresetCardData) => {
    const targets = picked.filter((s) => card.covers.includes(s));
    const changes = changedKeys(plan(card, targets), current, item);
    const byPage = PAGES.map((p) => [p.short, changes.filter((k) => p.sections.includes(sectionOf(k))).length] as const).filter(([, n]) => n > 0);
    // Gameplay results as they would be after Apply: the card's values in the picked sections, yours elsewhere.
    const after = ratesFrom((n) => (targets.includes(sectionOf(n)) ? cardRaw(card, n) ?? nowRaw(n) : nowRaw(n)));
    const summary = changes.length
      ? `${changes.length} change${changes.length > 1 ? "s" : ""}${byPage.length > 1 ? `: ${byPage.map(([l, n]) => `${l} ${n}`).join(", ")}` : ""}`
      : targets.length
        ? "Same as your settings"
        : "Holds nothing for this page";
    return (
      <div key={card.id} className={`space-y-2 px-4 py-3 ${targets.length ? "" : "opacity-60"}`}>
        <div className="flex items-start justify-between gap-3">
          <div className="min-w-0">
            <div className="flex flex-wrap items-center gap-x-2">
              <span className="break-words text-sm font-medium text-fg">{card.name}</span>
              {card.sourceUrl && (
                <a href={card.sourceUrl} target="_blank" rel="noopener noreferrer" title={`Source: ${card.sourceLabel}`} className="text-subtle hover:text-fg">
                  <ExternalLink className="h-3 w-3" />
                </a>
              )}
            </div>
            <div className="break-words text-xs text-subtle">{card.tag}</div>
          </div>
          <div className="flex shrink-0 items-center gap-1.5">
            {card.templateId && (
              <Button variant="ghost" size="icon" title="Delete template" aria-label={`Delete ${card.name}`} onClick={() => onDelete(card)}>
                <Trash2 className="h-3.5 w-3.5" />
              </Button>
            )}
            <Button size="sm" variant={changes.length ? "secondary" : "ghost"} disabled={saving || changes.length === 0} onClick={() => onApply(card, targets)}>
              {changes.length ? "Apply" : targets.length ? "Matches" : "Not here"}
            </Button>
          </div>
        </div>

        {targets.length > 0 && (
          <div className="flex flex-wrap gap-x-5 gap-y-2">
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
                if (raw !== null && !sameSetting(raw, now)) {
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
        )}

        <div className="text-[11px] text-muted">{summary}</div>
      </div>
    );
  };

  const covered = (c: PresetCardData) => c.covers.some((s) => picked.includes(s));
  const byFit = (list: PresetCardData[]) => [...list.filter(covered), ...list.filter((c) => !covered(c))];
  const templates = byFit(cards.filter((c) => c.templateId));
  const presets = byFit(cards.filter((c) => !c.templateId));
  const heading = "border-b border-line bg-surface-2/60 px-4 py-1.5 text-xs font-medium text-muted";

  return (
    <div className="fixed inset-0 z-50 flex justify-end bg-black/60" onClick={onClose}>
      <aside
        role="dialog"
        aria-label="Presets and templates"
        className="flex h-full w-full max-w-lg flex-col border-l border-line-strong bg-surface shadow-2xl shadow-black/60"
        onClick={(e) => e.stopPropagation()}
      >
        <div className="flex items-start justify-between gap-3 border-b border-line px-4 py-3">
          <div className="min-w-0">
            <h2 className="text-sm font-semibold text-fg">Presets & templates</h2>
            <p className="mt-0.5 text-xs text-muted">Apply saves to {scopeLabel} right away. Undo puts it back.</p>
          </div>
          <Button variant="ghost" size="icon" aria-label="Close" onClick={onClose}>
            <X className="h-4 w-4" />
          </Button>
        </div>

        <div className="flex items-center justify-between gap-3 border-b border-line px-4 py-2.5">
          <span className="text-sm text-fg">Apply</span>
          <Select aria-label="What Apply changes" value={applyPage} onChange={(e) => onApplyPage(e.target.value as ApplyPage)} className="w-56">
            <option value="all">Everything</option>
            {PAGES.map((p) => (
              <option key={p.id} value={p.id}>
                Only {p.label}
              </option>
            ))}
          </Select>
        </div>

        <div className="min-h-0 flex-1 overflow-y-auto overscroll-contain">
          <div className={heading}>Your templates</div>
          <form onSubmit={submit} className="flex flex-wrap items-center gap-2 border-b border-line px-4 py-3">
            <Input
              value={tplName}
              onChange={(e) => setTplName(e.target.value)}
              placeholder="Name your current settings, e.g. Our Island duo"
              aria-label="Template name"
              className="min-w-[12rem] flex-1"
            />
            <Select aria-label="What the template saves" value={tplPage} onChange={(e) => setTplPage(e.target.value as ApplyPage)} className="w-40">
              <option value="all">Everything</option>
              {PAGES.map((p) => (
                <option key={p.id} value={p.id}>
                  Only {p.label}
                </option>
              ))}
            </Select>
            <Button type="submit" variant="primary" disabled={!tplName.trim()}>
              Save
            </Button>
          </form>
          {templates.length > 0 && <div className="divide-y divide-line border-b border-line">{templates.map(entry)}</div>}

          <div className={heading}>Presets</div>
          <div className="divide-y divide-line">{presets.map(entry)}</div>
        </div>
      </aside>
    </div>
  );
}
