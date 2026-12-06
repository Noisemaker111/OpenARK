import type { CatalogItem } from "./types";

export type RateUnit = "x" | "pct";

/** Settings whose value is a multiplier (1 = official), so they read as 1.5× or 150%. */
export function isRate(item: Pick<CatalogItem, "name" | "kind">): boolean {
  return item.kind === "number" && /Multiplier|Scale/.test(item.name);
}

export function rateRange(name: string): { min: number; max: number } {
  if (/Mature|Hatch/.test(name)) return { min: 0.1, max: 200 };
  if (/Cuddle|MatingInterval|LayEggInterval/.test(name)) return { min: 0.001, max: 10 };
  return { min: 0.05, max: 30 };
}

/** Fine but readable steps: 0.005, 0.05, 1.25, 12.5, 150. */
export function roundRate(n: number): number {
  const a = Math.abs(n);
  if (a < 0.1) return +n.toFixed(3);
  if (a < 10) return +n.toFixed(2);
  if (a < 100) return +n.toFixed(1);
  return Math.round(n);
}

export function fmtRate(n: number, unit: RateUnit): string {
  return unit === "pct" ? String(+(n * 100).toFixed(2)) : String(+n.toFixed(4));
}

/** Reads "150%", "1.5x", "1.5×", or a bare number in the shown unit. */
export function parseRate(text: string, unit: RateUnit): number | null {
  const m = text.trim().replace(",", ".").match(/^(-?\d*\.?\d+)\s*(%|x|×)?$/i);
  if (!m) return null;
  const n = Number(m[1]);
  if (!Number.isFinite(n)) return null;
  const u: RateUnit = m[2] ? (m[2] === "%" ? "pct" : "x") : unit;
  return u === "pct" ? n / 100 : n;
}

export function iniNumber(n: number): string {
  return String(+n.toFixed(4));
}

/** Log-scale slider position 0..1000 for a value in [min, max]. */
export function toLogPos(v: number, min: number, max: number): number {
  const n = Math.max(min, Math.min(max, v));
  return Math.round(((Math.log10(n) - Math.log10(min)) / (Math.log10(max) - Math.log10(min))) * 1000);
}

export function fromLogPos(p: number, min: number, max: number): number {
  return 10 ** (Math.log10(min) + (p / 1000) * (Math.log10(max) - Math.log10(min)));
}
