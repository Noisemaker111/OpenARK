#!/usr/bin/env bun
// diag-reports.ts — read opt-in diagnostics from OpenARK clients and the cluster's own servers.
//
//   openark diag-reports [--since 24h|7d|90m|<unix>] [--crash] [--limit N] [--json] [--file <jsonl>...]
//
// Default: runs `ark diag-reports --json` on the cluster host over SSH (the panel stores reports
// in /srv/ark/diag-reports/YYYY-MM-DD.jsonl; ingest is `POST /api/diag-report`, see
// ark-render/crates/panel/src/routes/diag_reports.rs). `--file` reads copied day files locally.
// Clients send with `OpenARK.exe diagnostics on` (installer/src/diagnostics).
import { readFileSync } from "node:fs";

export interface DiagEvent {
  kind: string;
  at: number;
  map?: string | null;
  summary: string;
  detail?: string | null;
  frames?: string[];
  stats?: Record<string, number>;
}
export interface DiagReport {
  schema: number;
  source: string;
  install_id: string;
  app_version: string;
  payload_version?: number | null;
  payload_sha?: string | null;
  mode: string;
  sent_at: number;
  events: DiagEvent[];
}
export interface Stored {
  received_at: number;
  report: DiagReport;
}
export interface Options {
  since: number;
  crash: boolean;
  limit: number;
  json: boolean;
  files: string[];
}

const USAGE = "usage: openark diag-reports [--since 24h|7d|90m|<unix>] [--crash] [--limit N] [--json] [--file <jsonl>...]";

/** `24h`, `7d`, `90m` or a unix time -> unix seconds (mirrors the panel's parse_since). */
export function parseSince(s: string, now: number): number {
  const m = /^(\d+)([mhd]?)$/.exec(s.trim());
  if (!m) throw new Error(`bad --since '${s}' (24h, 7d, 90m or unix seconds)`);
  const n = Number(m[1]);
  const unit = { "": 0, m: 60, h: 3600, d: 86_400 }[m[2] as "" | "m" | "h" | "d"];
  return unit === 0 ? n : Math.max(0, now - n * unit);
}

export function parseArgs(argv: string[], now: number): Options {
  const o: Options = { since: now - 86_400, crash: false, limit: 200, json: false, files: [] };
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    const next = () => {
      const v = argv[++i];
      if (v === undefined) throw new Error(`${a} needs a value\n${USAGE}`);
      return v;
    };
    if (a === "--since") o.since = parseSince(next(), now);
    else if (a.startsWith("--since=")) o.since = parseSince(a.slice(8), now);
    else if (a === "--crash") o.crash = true;
    else if (a === "--json") o.json = true;
    else if (a === "--limit") o.limit = Number(next());
    else if (a === "--file") o.files.push(next());
    else throw new Error(`unknown argument ${a}\n${USAGE}`);
  }
  if (!Number.isInteger(o.limit) || o.limit <= 0) throw new Error(`--limit must be a positive number\n${USAGE}`);
  return o;
}

export function isCrash(e: DiagEvent): boolean {
  return e.kind === "crash" || (e.kind === "server_restart" && e.detail === "crash");
}

/** Newest first, received at/after `since`, crash-only when asked, capped at `limit`. */
export function filterReports(rows: Stored[], o: Pick<Options, "since" | "crash" | "limit">): Stored[] {
  return rows
    .filter((r) => r.received_at >= o.since && (!o.crash || r.report.events.some(isCrash)))
    .sort((a, b) => b.received_at - a.received_at)
    .slice(0, o.limit);
}

export function parseJsonl(text: string): Stored[] {
  const out: Stored[] = [];
  for (const line of text.split("\n")) {
    if (!line.trim()) continue;
    try {
      const v = JSON.parse(line) as Stored;
      if (typeof v.received_at === "number" && v.report && Array.isArray(v.report.events)) out.push(v);
    } catch {
      // Skip a torn line (the panel appends; a copy may end mid-line).
    }
  }
  return out;
}

const iso = (unix: number) => new Date(unix * 1000).toISOString().replace("T", " ").slice(0, 16);

/** One block per report: header line, one line per event, top frames for crashes. */
export function formatReports(rows: Stored[]): string {
  if (rows.length === 0) return "no diagnostics reports in that window";
  const lines: string[] = [];
  const kinds = new Map<string, number>();
  for (const { received_at, report: r } of rows) {
    const pv = r.payload_version ? `payload v${r.payload_version}` : "payload -";
    lines.push(`${iso(received_at)}  ${r.source}/${r.mode}  ${r.install_id}  app ${r.app_version}  ${pv}`);
    for (const e of r.events) {
      kinds.set(e.kind, (kinds.get(e.kind) ?? 0) + 1);
      lines.push(`  ${e.kind.padEnd(14)} ${(e.map ?? "-").padEnd(12)} ${e.summary}`);
      if (isCrash(e)) for (const f of (e.frames ?? []).slice(0, 6)) lines.push(`      ${f}`);
    }
  }
  const totals = [...kinds].sort((a, b) => b[1] - a[1]).map(([k, n]) => `${k} ${n}`).join(", ");
  const installs = new Set(rows.map((r) => r.report.install_id)).size;
  lines.push(`${rows.length} report(s) from ${installs} install(s): ${totals}`);
  return lines.join("\n");
}

async function remote(o: Options): Promise<Stored[]> {
  const { sshRun, shQuote, ARK_BIN } = await import("../ark-render/tools/lib/ssh.ts");
  const args = [ARK_BIN, "diag-reports", "--json", "--since", String(o.since), "--limit", String(o.limit)];
  if (o.crash) args.push("--crash");
  const r = await sshRun(args.map(shQuote).join(" "), { capture: true });
  const out = String(r.stdout ?? "");
  if (r.status !== 0) throw new Error(`ark diag-reports failed (${r.status}): ${String(r.stderr ?? "").trim() || out.trim()}`);
  return JSON.parse(out.trim() || "[]") as Stored[];
}

export async function main(argv: string[]): Promise<number> {
  if (argv.includes("--help") || argv.includes("-h")) {
    console.log(USAGE);
    return 0;
  }
  let o: Options;
  try {
    o = parseArgs(argv, Math.floor(Date.now() / 1000));
  } catch (e) {
    console.error((e as Error).message);
    return 2;
  }
  const rows = o.files.length ? o.files.flatMap((f) => parseJsonl(readFileSync(f, "utf8"))) : await remote(o);
  const shown = filterReports(rows, o);
  console.log(o.json ? JSON.stringify(shown, null, 2) : formatReports(shown));
  return 0;
}

if (import.meta.main) process.exit(await main(process.argv.slice(2)));
