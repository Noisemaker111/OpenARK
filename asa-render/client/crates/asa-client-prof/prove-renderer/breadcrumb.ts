// prove-renderer crash breadcrumb: parse + one-line diagnosis (Stage U2.4 untangle).
import { existsSync, readFileSync } from "node:fs";
import { DEFAULT_PASS_LADDER_SPEC, type CrashBreadcrumb } from "./types";

export function parseCrashBreadcrumb(raw: string): CrashBreadcrumb {
  const values: Record<string, string> = {};
  for (const line of raw.split(/\r?\n/)) {
    const eq = line.indexOf("=");
    if (eq <= 0) continue;
    values[line.slice(0, eq).trim()] = line.slice(eq + 1).trim();
  }
  const num = (key: string): number | undefined => {
    const v = values[key];
    if (v === undefined || v === "") return undefined;
    const n = Number(v.startsWith("0x") || v.startsWith("0X") ? Number.parseInt(v, 16) : v);
    return Number.isFinite(n) ? n : undefined;
  };
  return {
    phase: values.phase,
    phase_id: num("phase_id"),
    pass_seq: num("pass_seq"),
    pso_hash_prefix: values.pso_hash_prefix,
    binding_count: num("binding_count"),
    resource_ptr: values.resource_ptr,
    free_vram_mb: num("free_vram_mb"),
    submits_so_far: num("submits_so_far"),
    exception_code: values.exception_code,
    exception_rip: values.exception_rip,
    raw,
    values,
  };
}

/** Reads and parses a breadcrumb file; `null` when missing/unreadable. */
export function readCrashBreadcrumb(breadcrumbPath: string): CrashBreadcrumb | null {
  try {
    if (!existsSync(breadcrumbPath)) return null;
    return parseCrashBreadcrumb(readFileSync(breadcrumbPath, "utf8"));
  } catch {
    return null;
  }
}

/** One-line crash diagnosis from a parsed breadcrumb (or its absence). */
export function formatCrashBreadcrumbDiagnosis(
  breadcrumb: CrashBreadcrumb | null | undefined,
  exitCode?: number | null,
): string {
  if (!breadcrumb || !breadcrumb.raw.trim()) {
    return `crash breadcrumb: missing (exit=${exitCode ?? "unknown"})`;
  }
  return [
    "crash breadcrumb:",
    `phase=${breadcrumb.phase ?? "?"}`,
    `pass_seq=${breadcrumb.pass_seq ?? "?"}`,
    `pso_hash=${breadcrumb.pso_hash_prefix ?? "?"}`,
    `binding_count=${breadcrumb.binding_count ?? "?"}`,
    `free_vram_mb=${breadcrumb.free_vram_mb ?? "?"}`,
    `submits_so_far=${breadcrumb.submits_so_far ?? "?"}`,
    `exception_code=${breadcrumb.exception_code ?? "none"}`,
    `exception_rip=${breadcrumb.exception_rip ?? "none"}`,
    `exit=${exitCode ?? "unknown"}`,
  ].join(" ");
}

/** Alias for `formatCrashBreadcrumbDiagnosis`. */
export function buildCrashBreadcrumbDiagnosis(
  breadcrumb: CrashBreadcrumb | null | undefined,
  exitCode?: number | null,
): string {
  return formatCrashBreadcrumbDiagnosis(breadcrumb, exitCode);
}

/**
 * Parses a `--pass-ladder` spec (`1,5,20,all`) into progressive ShadowVerify rungs.
 * A numeric rung `N` allows pass seqs `0..N` inclusive (`ASA_REAL_SHADER_PASS_ALLOWLIST=seq=0..N`);
 * `all` is the unbounded final rung. Bare/empty spec = `DEFAULT_PASS_LADDER_SPEC`.
 * Numeric rungs must be strictly increasing; `all` may only appear last.
 */
