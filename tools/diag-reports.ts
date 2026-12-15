#!/usr/bin/env bun
// diag-reports.ts — read opt-in diagnostics from OpenARK clients and the cluster's own servers.
//
//   openark diag-reports [--since 24h|7d|90m|<unix>] [--install <id>] [--follow] [--crash] [--limit N] [--json] [--file <jsonl>...]
//
// Default: runs `ark diag-reports --json` on the cluster host over SSH (the panel stores reports
// in /srv/ark/diag-reports/YYYY-MM-DD.jsonl; ingest is `POST /api/diag-report`, see
// ark-render/crates/panel/src/routes/diag_reports.rs). `--file` reads copied day files locally.
// `--install <id>` merges all reports for that install into one chronological timeline;
// `--follow` tails new events as they arrive.
// Clients send with `OpenARK.exe diagnostics on` (installer/src/diagnostics).
import { readFileSync, watch } from "node:fs";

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
  install?: string;
  follow: boolean;
  crash: boolean;
  limit: number;
  json: boolean;
  files: string[];
}
export interface TimelineEntry {
  at: number;
  received_at: number;
  mode: string;
  source: string;
  install_id: string;
  app_version: string;
  payload_version?: number | null;
  event: DiagEvent;
  key: string;
}

const USAGE =
  "usage: openark diag-reports [--since 24h|7d|90m|<unix>] [--install <id>] [--follow] [--crash] [--limit N] [--json] [--file <jsonl>...]";

/** `24h`, `7d`, `90m` or a unix time -> unix seconds (mirrors the panel's parse_since). */
export function parseSince(s: string, now: number): number {
  const m = /^(\d+)([mhd]?)$/.exec(s.trim());
  if (!m) throw new Error(`bad --since '${s}' (24h, 7d, 90m or unix seconds)`);
  const n = Number(m[1]);
  const unit = { "": 0, m: 60, h: 3600, d: 86_400 }[m[2] as "" | "m" | "h" | "d"];
  return unit === 0 ? n : Math.max(0, now - n * unit);
}

export function parseArgs(argv: string[], now: number): Options {
  const o: Options = { since: now - 86_400, follow: false, crash: false, limit: 200, json: false, files: [] };
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    const next = () => {
      const v = argv[++i];
      if (v === undefined) throw new Error(`${a} needs a value\n${USAGE}`);
      return v;
    };
    if (a === "--since") o.since = parseSince(next(), now);
    else if (a.startsWith("--since=")) o.since = parseSince(a.slice(8), now);
    else if (a === "--install") o.install = next();
    else if (a.startsWith("--install=")) o.install = a.slice(10);
    else if (a === "--follow" || a === "-f") o.follow = true;
    else if (a === "--crash") o.crash = true;
    else if (a === "--json") o.json = true;
    else if (a === "--limit") o.limit = Number(next());
    else if (a.startsWith("--limit=")) o.limit = Number(a.slice(8));
    else if (a === "--file") o.files.push(next());
    else throw new Error(`unknown argument ${a}\n${USAGE}`);
  }
  if (!Number.isInteger(o.limit) || o.limit <= 0) throw new Error(`--limit must be a positive number\n${USAGE}`);
  return o;
}

export function isCrash(e: DiagEvent): boolean {
  return e.kind === "crash" || (e.kind === "server_restart" && e.detail === "crash");
}

/** Newest first, received at/after `since`, install/crash filtered when asked, capped at `limit`. */
export function filterReports(
  rows: Stored[],
  o: Pick<Options, "since" | "crash" | "limit"> & { install?: string },
): Stored[] {
  return rows
    .filter(
      (r) =>
        r.received_at >= o.since &&
        (!o.install || r.report.install_id === o.install) &&
        (!o.crash || r.report.events.some(isCrash)),
    )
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

const isoMin = (unix: number) => new Date(unix * 1000).toISOString().replace("T", " ").slice(0, 16);
const isoSec = (unix: number) => new Date(unix * 1000).toISOString().replace("T", " ").slice(0, 19);

const SHOW_STATS = [
  "elapsed_ms",
  "stage_ms",
  "prev_ms",
  "total_ms",
  "load_map_ms",
  "load_mods_ms",
  "blocked_ms",
  "ready",
  "total",
  "mb",
  "count",
  "max_ms",
  "wire_fetched_bytes",
  "files_opened",
  "bytes_read",
  "stream_rate_bps",
];

function compactStats(stats?: Record<string, number>): string {
  if (!stats) return "";
  const parts: string[] = [];
  for (const k of SHOW_STATS) {
    const v = stats[k];
    if (v === undefined || !Number.isFinite(v)) continue;
    if (k === "wire_fetched_bytes" || k === "bytes_read") {
      parts.push(`${k === "wire_fetched_bytes" ? "wire" : "read"}=${(v / 1_048_576).toFixed(1)}MB`);
    } else if (k === "stream_rate_bps") {
      parts.push(`rate=${(v / 1_048_576).toFixed(2)}MB/s`);
    } else {
      parts.push(`${k}=${Number.isInteger(v) ? v : v.toFixed(1)}`);
    }
    if (parts.length >= 5) break;
  }
  return parts.join(" ");
}

/** Flatten reports into one chronological timeline (oldest first). */
export function buildTimeline(rows: Stored[]): TimelineEntry[] {
  const out: TimelineEntry[] = [];
  rows.forEach((row) => {
    const r = row.report;
    r.events.forEach((e, ei) => {
      const at = e.at > 0 ? e.at : row.received_at;
      out.push({
        at,
        received_at: row.received_at,
        mode: r.mode,
        source: r.source,
        install_id: r.install_id,
        app_version: r.app_version,
        payload_version: r.payload_version,
        event: e,
        key: `${row.received_at}|${r.install_id}|${r.mode}|${e.kind}|${at}|${e.summary}|${ei}`,
      });
    });
  });
  out.sort((a, b) => a.at - b.at || a.received_at - b.received_at);
  return out;
}

export function formatTimelineEntry(entry: TimelineEntry): string[] {
  const e = entry.event;
  const detail = e.detail ? ` [${e.detail}]` : "";
  const stats = compactStats(e.stats);
  const tail = stats ? ` (${stats})` : "";
  const lines = [
    `${isoSec(entry.at)}  ${entry.mode.padEnd(5)} ${e.kind.padEnd(14)} ${(e.map ?? "-").padEnd(12)} ${e.summary}${detail}${tail}`,
  ];
  if (isCrash(e) || (e.frames && e.frames.length > 0)) {
    for (const f of (e.frames ?? []).slice(0, 6)) lines.push(`      ${f}`);
  }
  return lines;
}

/** One chronological timeline across every report for one install. */
export function formatTimeline(rows: Stored[], installId?: string): string {
  const entries = buildTimeline(rows);
  if (entries.length === 0) {
    return installId
      ? `no diagnostics events for ${installId} in that window`
      : "no diagnostics reports in that window";
  }
  const latest = rows.reduce((a, b) => (b.received_at > a.received_at ? b : a), rows[0]!);
  const pv = rows.find((r) => r.report.payload_version)?.report.payload_version;
  const id = installId ?? latest.report.install_id;
  const lines = [
    `Timeline for ${id} (app ${latest.report.app_version}, ${pv ? `payload v${pv}` : "payload -"}, ${entries.length} event(s) from ${rows.length} report(s))`,
  ];
  for (const entry of entries) lines.push(...formatTimelineEntry(entry));
  return lines.join("\n");
}

/** One block per report: header line, one line per event, top frames for crashes. */
export function formatReports(rows: Stored[]): string {
  if (rows.length === 0) return "no diagnostics reports in that window";
  const lines: string[] = [];
  const kinds = new Map<string, number>();
  for (const { received_at, report: r } of rows) {
    const pv = r.payload_version ? `payload v${r.payload_version}` : "payload -";
    lines.push(`${isoMin(received_at)}  ${r.source}/${r.mode}  ${r.install_id}  app ${r.app_version}  ${pv}`);
    for (const e of r.events) {
      kinds.set(e.kind, (kinds.get(e.kind) ?? 0) + 1);
      lines.push(`  ${e.kind.padEnd(14)} ${(e.map ?? "-").padEnd(12)} ${e.summary}`);
      if (isCrash(e)) for (const f of (e.frames ?? []).slice(0, 6)) lines.push(`      ${f}`);
    }
  }
  const totals = [...kinds]
    .sort((a, b) => b[1] - a[1])
    .map(([k, n]) => `${k} ${n}`)
    .join(", ");
  const installs = new Set(rows.map((r) => r.report.install_id)).size;
  lines.push(`${rows.length} report(s) from ${installs} install(s): ${totals}`);
  return lines.join("\n");
}

async function remote(o: Options, sinceOverride?: number): Promise<Stored[]> {
  const { sshRun, shQuote, ARK_BIN } = await import("../ark-render/tools/lib/ssh.ts");
  const since = sinceOverride ?? o.since;
  const run = async (withInstall: boolean) => {
    const args = [ARK_BIN, "diag-reports", "--json", "--since", String(since), "--limit", String(o.limit)];
    if (o.crash) args.push("--crash");
    if (withInstall && o.install) args.push("--install", o.install);
    return sshRun(args.map(shQuote).join(" "), { capture: true });
  };
  let r = await run(Boolean(o.install));
  if (r.status !== 0 && o.install && `${r.stderr ?? ""}${r.stdout ?? ""}`.includes("unknown argument --install")) {
    r = await run(false);
  }
  const out = String(r.stdout ?? "");
  if (r.status !== 0) {
    throw new Error(`ark diag-reports failed (${r.status}): ${String(r.stderr ?? "").trim() || out.trim()}`);
  }
  return JSON.parse(out.trim() || "[]") as Stored[];
}

async function loadRows(o: Options, sinceOverride?: number): Promise<Stored[]> {
  if (o.files.length) return o.files.flatMap((f) => parseJsonl(readFileSync(f, "utf8")));
  return remote(o, sinceOverride);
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
  const seen = new Set<string>();
  let lastReceived = o.since;
  let busy = false;
  const emitOnce = async (first: boolean) => {
    if (busy) return;
    busy = true;
    try {
      const raw = await loadRows(o, first ? o.since : Math.max(o.since, lastReceived - 5));
      const shown = filterReports(raw, o);
      for (const r of shown) if (r.received_at > lastReceived) lastReceived = r.received_at;
      if (first && !o.follow) {
        if (o.json) console.log(JSON.stringify(o.install ? buildTimeline(shown) : shown, null, 2));
        else console.log(o.install ? formatTimeline(shown, o.install) : formatReports(shown));
        return;
      }
      const entries = buildTimeline(shown).filter((e) => !seen.has(e.key));
      for (const e of entries) seen.add(e.key);
      if (first && entries.length === 0) {
        console.log(o.install ? `watching ${o.install} (no events yet)...` : "watching diagnostics (no events yet)...");
        return;
      }
      if (first && o.install && !o.json) {
        console.log(formatTimeline(shown, o.install));
        return;
      }
      for (const e of entries) {
        if (o.json) console.log(JSON.stringify(e));
        else for (const line of formatTimelineEntry(e)) console.log(line);
      }
    } finally {
      busy = false;
    }
  };
  await emitOnce(true);
  if (!o.follow) return 0;

  return new Promise<number>((resolve) => {
    const cleanups: Array<() => void> = [];
    const done = () => {
      for (const fn of cleanups) fn();
      resolve(0);
    };
    process.on("SIGINT", done);
    process.on("SIGTERM", done);
    if (o.files.length) {
      for (const f of o.files) {
        const w = watch(f, () => {
          emitOnce(false).catch((e) => console.error(`follow error: ${(e as Error).message}`));
        });
        cleanups.push(() => w.close());
      }
    } else {
      const timer = setInterval(() => {
        emitOnce(false).catch((e) => console.error(`follow error: ${(e as Error).message}`));
      }, 5_000);
      cleanups.push(() => clearInterval(timer));
    }
  });
}

if (import.meta.main) process.exit(await main(process.argv.slice(2)));
