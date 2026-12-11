#!/usr/bin/env bun
// usage.ts — rank every tool call / shell command agents actually ran, from
// the transcripts in ~/.local/share/opencode/opencode.db (OpenCode sessions)
// and ~/.t3/userdata/statev2.sqlite (T3 threads incl. Antigravity/Codex).
//
//   bun tools/usage.ts [--since today|6h|24h|<ISO>] [--all] [--top N] [--json] [--out file.md]
//
// Default scope: today, ARK-tagged threads/sessions only. --all includes every
// project in the stores. Output: ranked patterns with calls, failures,
// failure %, and total seconds — plus exact-duplicate commands and most-read
// files. The point: build OpenARK commands for what agents really repeat.
import { existsSync } from "node:fs";
import os from "node:os";
import path from "node:path";

// ---------- pure core (tested) ----------

export interface UsageEvent {
  /** unified tool bucket, e.g. "shell", "read", "antigrav:Read" */
  tool: string;
  /** raw shell command text when the tool is a shell */
  command?: string;
  failed: boolean;
  durMs?: number;
  /** file basename for read/edit events */
  file?: string;
  failSample?: string;
}

export interface PatternStat {
  key: string;
  calls: number;
  fails: number;
  durMs: number;
  durN: number;
  samples: string[];
}

export function classifyCommand(raw: string): string {
  let s = raw.replace(/\s+/g, " ").trim();
  // Strip harness wrappers so the REAL command ranks, not its prefix:
  // `cd X; cargo test`, `Set-Location X; git status`, `$asatool = '...'; & $asatool ...`,
  // `watch-run ssh ...`, `pwsh -Command "rg ..."`.
  s = s.replace(/^&\s+/, "").replace(/^\(\s*/, "");
  s = s.replace(/^watch-run\s+/, "");
  const cmdIdx = s.indexOf("-Command ");
  if (cmdIdx > 0 && /pwsh/i.test(s.slice(0, cmdIdx))) {
    s = s.slice(cmdIdx + 9).replace(/^["']|["']$/g, "");
  }
  const segs = s.split(";").map((x) => x.trim()).filter(Boolean);
  const meaningful =
    segs.find(
      (seg) =>
        !/^(cd|Set-Location|sl)\b/i.test(seg) &&
        !/^\$[A-Za-z_][\w]*\s*=/.test(seg) &&
        !/^\$env:/i.test(seg) &&
        !/^Write-Host\b/.test(seg),
    ) ?? s;
  const firstSeg = meaningful.replace(/^&\s+/, "");
  const tok = firstSeg.split(" ");
  const prog = (tok[0] ?? "").replace(/\.exe$|\.cmd$/i, "").split(/[\\/]/).pop() ?? "";
  const arg = tok[1] ?? "";

  if (prog === "compute") {
    const inner = firstSeg;
    const cargoVerb = /\bcargo\s+(xwin\s+check|test|build|run|check|clippy)\b/.exec(inner)?.[1] ?? "";
    if (firstSeg.includes("status")) return "compute status";
    if (firstSeg.includes("--help") || firstSeg === "compute") return "compute --help";
    if (firstSeg.includes("queue")) return "compute queue";
    if (cargoVerb) return `compute → cargo ${cargoVerb}`;
    if (/\bbun\b/.test(inner)) return "compute → bun";
    return "compute other";
  }
  if (prog === "cargo") {
    if (arg === "xwin") return `cargo xwin ${tok[2] ?? ""}`.trim();
    return `cargo ${arg}`;
  }
  if (prog === "git") return `git ${arg}`;
  if (prog === "bun" || prog === "bun.exe") {
    const script = tok.find((t) => /^tools\//.test(t) && t.endsWith(".ts")) ?? tok.find((t) => t.endsWith(".ts")) ?? "";
    if (script) return `bun ${script.replace(/\\/g, "/")}`;
    if (arg === "test") return "bun test";
    return "bun other";
  }
  if (prog === "ssh" || prog === "ssh.exe") {
    const host = tok[1] ?? "?";
    if (/which|hostname|ls\b|uname/.test(firstSeg)) return `ssh ${host} probe`;
    return `ssh ${host} run`;
  }
  if (prog === "python" || prog === "python3" || prog.endsWith("python")) {
    return firstSeg.includes("-c") ? "python -c probe" : "python script";
  }
  if (prog === "rg" || prog === "grep") return "grep/rg";
  if (prog === "nvidia-smi") return "gpu probe";
  if (prog === "sqlite3") return "sqlite3 query";
  if (/^Get-ChildItem$/.test(prog)) return "ps Get-ChildItem";
  if (/^Get-Content$/.test(prog)) return "ps Get-Content";
  if (/^Select-String$/.test(prog)) return "ps Select-String";
  if (/^Get-Process$/.test(prog)) return "ps Get-Process";
  if (/^Get-Command$/.test(prog)) return "ps Get-Command";
  if (/^Test-Path$/.test(prog)) return "ps Test-Path";
  if (/^Measure-Object$/.test(prog)) return "ps Measure-Object";
  if (/^Where-Object$/.test(prog)) return "ps pipeline";
  if (prog === "where.exe" || prog === "where") return "where.exe probe";
  if (prog === "tasklist") return "tasklist probe";
  if (prog === "repo-check") return "repo-check";
  if (prog === "voltage") return "voltage build";
  if (prog === "kache" || prog === "sccache") return "compile cache";
  if (prog === "curl" || prog === "wget") return "http fetch";
  if (prog === "node") return "node other";
  if (prog.toLowerCase().startsWith("get-")) return `ps ${prog}`;
  if (prog === "Preparing") return "manage_task preamble";
  const cleanProg = prog.replace(/^"|"$/g, "");
  return cleanProg ? `${cleanProg} ${arg}`.trim() : "(empty)";
}

export interface UsageStats {
  events: number;
  toolStats: Map<string, PatternStat>;
  patternStats: Map<string, PatternStat>;
  exactDupes: Map<string, number>;
  readFiles: Map<string, number>;
  editFiles: Map<string, number>;
}

function bump(map: Map<string, PatternStat>, key: string, ev: UsageEvent): void {
  let s = map.get(key);
  if (!s) {
    s = { key, calls: 0, fails: 0, durMs: 0, durN: 0, samples: [] };
    map.set(key, s);
  }
  s.calls++;
  if (ev.failed) {
    s.fails++;
    if (ev.failSample && s.samples.length < 2 && !s.samples.includes(ev.failSample)) s.samples.push(ev.failSample);
  }
  if (ev.durMs !== undefined && ev.durMs >= 0) {
    s.durMs += ev.durMs;
    s.durN++;
  }
}

export function aggregateEvents(events: Iterable<UsageEvent>): UsageStats {
  const stats: UsageStats = {
    events: 0,
    toolStats: new Map(),
    patternStats: new Map(),
    exactDupes: new Map(),
    readFiles: new Map(),
    editFiles: new Map(),
  };
  for (const ev of events) {
    stats.events++;
    bump(stats.toolStats, ev.tool, ev);
    if (ev.command !== undefined) {
      bump(stats.patternStats, classifyCommand(ev.command), ev);
      const exact = ev.command.replace(/\s+/g, " ").trim().slice(0, 140);
      if (exact) stats.exactDupes.set(exact, (stats.exactDupes.get(exact) ?? 0) + 1);
    }
    if (ev.file) {
      const m = ev.tool.endsWith("read") || ev.tool === "Read" ? stats.readFiles : stats.editFiles;
      if (m === stats.readFiles || ev.tool.includes("edit") || ev.tool.toLowerCase().includes("change")) {
        m.set(ev.file, (m.get(ev.file) ?? 0) + 1);
      }
    }
  }
  return stats;
}

export function ranked(map: Map<string, PatternStat>): PatternStat[] {
  return [...map.values()].sort((a, b) => b.calls - a.calls);
}

export function rankedCounts(map: Map<string, number>, topN: number): Array<[string, number]> {
  return [...map.entries()].sort((a, b) => b[1] - a[1]).slice(0, topN);
}

// ---------- sources ----------

/** Shared `--since` dialect for OpenARK transcript tools: `today`, `<N>h`, or an ISO time. */
export function parseSince(spec: string): number {
  const hours = /^(\d+)h$/.exec(spec);
  if (hours) return Date.now() - Number(hours[1]) * 3600_000;
  if (spec === "today") {
    const d = new Date();
    d.setHours(0, 0, 0, 0);
    return d.getTime();
  }
  const t = Date.parse(spec);
  if (Number.isNaN(t)) throw new Error(`bad --since "${spec}" (use today, 6h, 24h, or ISO)`);
  return t;
}

const baseOf = (p: string) => (p.split(/[\\/]/).pop() ?? p).slice(0, 80);

async function* scanOpencode(dbPath: string, sinceMs: number, arkOnly: boolean): AsyncGenerator<UsageEvent> {
  const { Database } = await import("bun:sqlite");
  const db = new Database(dbPath, { readonly: true });
  const sessions = db
    .query("SELECT id, title, directory FROM session_v2 WHERE time_updated >= ?")
    .all(sinceMs) as Array<{ id: string; title: string; directory: string }>;
  const keep = new Set(
    sessions
      .filter((s) => !arkOnly || /ark-render|asa-render|ARK|OpenARK/i.test(`${s.title} ${s.directory}`))
      .map((s) => s.id),
  );
  const rows = db
    .query("SELECT session_id, type, data, time_created FROM session_part WHERE time_created >= ? ORDER BY time_created")
    .iterate(sinceMs) as Iterable<{ session_id: string; type: string; data: string; time_created: number }>;
  for (const r of rows) {
    if (!keep.has(r.session_id) || r.type !== "tool") continue;
    let d: any;
    try {
      d = JSON.parse(r.data);
    } catch {
      continue;
    }
    const st = d.state ?? {};
    const failed = st.status !== undefined && st.status !== "completed"
      ? true
      : /Exit code: [1-9]/.test(JSON.stringify(st).slice(0, 4000));
    const t0 = d.time?.created as number | undefined;
    const t1 = d.time?.completed as number | undefined;
    const ev: UsageEvent = {
      tool: `opencode:${d.name ?? "?"}`,
      failed,
      durMs: t0 !== undefined && t1 !== undefined ? t1 - t0 : undefined,
      failSample: failed ? String(st.input?.command ?? d.name ?? "").replace(/\s+/g, " ").slice(0, 140) : undefined,
    };
    if (d.name === "shell") ev.command = String(st.input?.command ?? "");
    if (d.name === "read" && st.input?.path) ev.file = baseOf(String(st.input.path));
    if ((d.name === "edit" || d.name === "write") && st.input?.path) ev.file = baseOf(String(st.input.path));
    yield ev;
  }
  db.close();
}

async function* scanT3(dbPath: string, sinceIso: string, arkOnly: boolean): AsyncGenerator<UsageEvent> {
  const { Database } = await import("bun:sqlite");
  const db = new Database(dbPath, { readonly: true });
  let keep: Set<string> | null = null;
  if (arkOnly) {
    keep = new Set();
    const umsgs = db
      .query(
        "SELECT provider_thread_id, payload_json FROM orchestration_v2_projection_turn_items WHERE type='user_message' AND updated_at >= ? AND provider_thread_id IS NOT NULL",
      )
      .all(sinceIso) as Array<{ provider_thread_id: string; payload_json: string }>;
    for (const u of umsgs) {
      if (/ark-render|asa-render|OpenARK|ARK Lead/i.test(u.payload_json.slice(0, 4000))) keep.add(u.provider_thread_id);
    }
  }
  const rows = db
    .query(
      "SELECT provider_thread_id, type, status, payload_json FROM orchestration_v2_projection_turn_items WHERE updated_at >= ? AND provider_thread_id IS NOT NULL ORDER BY updated_at",
    )
    .iterate(sinceIso) as Iterable<{ provider_thread_id: string; type: string; status: string; payload_json: string }>;
  for (const r of rows) {
    if (keep && !keep.has(r.provider_thread_id)) continue;
    if (!["dynamic_tool", "command_execution", "file_change", "file_search"].includes(r.type)) continue;
    let p: any;
    try {
      p = JSON.parse(r.payload_json);
    } catch {
      continue;
    }
    const failed = r.status === "failed" || (typeof p.exitCode === "number" && p.exitCode !== 0);
    const t0 = p.startedAt ? Date.parse(p.startedAt) : NaN;
    const t1 = p.completedAt ? Date.parse(p.completedAt) : NaN;
    const provider = r.provider_thread_id.includes("antigravity") ? "antigrav" : r.provider_thread_id.includes("codex") ? "codex" : "t3";
    const ev: UsageEvent = {
      tool: `${provider}:${r.type === "dynamic_tool" ? (p.toolName ?? "dynamic_tool") : r.type}`,
      failed,
      durMs: Number.isFinite(t0) && Number.isFinite(t1) && t1 >= t0 ? t1 - t0 : undefined,
      failSample: failed
        ? String(typeof p.input === "string" ? p.input : (p.title ?? "")).replace(/\s+/g, " ").slice(0, 140)
        : undefined,
    };
    if (r.type === "command_execution") ev.command = typeof p.input === "string" ? p.input : String(p.input?.command ?? "");
    if (r.type === "file_change" && p.fileName) ev.file = baseOf(String(p.fileName));
    if (r.type === "dynamic_tool" && p.toolName === "Read" && p.input?.path) ev.file = baseOf(String(p.input.path));
    yield ev;
  }
  db.close();
}

// ---------- report ----------

function fmtTable(title: string, rows: PatternStat[], topN: number): string {
  const lines = [`## ${title}`];
  for (const s of rows.slice(0, topN)) {
    const failPct = s.calls ? ((s.fails / s.calls) * 100).toFixed(0) : "0";
    const secs = s.durN ? `${(s.durMs / 1000).toFixed(0)}s/${s.durN}` : "-";
    lines.push(`  ${String(s.calls).padStart(5)}x  fail ${String(s.fails).padStart(4)} (${failPct}%)  ${secs.padStart(9)}  ${s.key}`);
    for (const sm of s.samples) lines.push(`           eg-fail: ${sm}`);
  }
  return lines.join("\n");
}

export function renderReport(stats: UsageStats, opts: { sinceLabel: string; arkOnly: boolean; topN: number }): string {
  const tools = ranked(stats.toolStats);
  const patterns = ranked(stats.patternStats);
  const totalFails = tools.reduce((a, s) => a + s.fails, 0);
  const out: string[] = [
    `# Agent tool/command usage — since ${opts.sinceLabel}${opts.arkOnly ? " (ARK threads only)" : " (all projects)"}`,
    ``,
    `events=${stats.events} tool-failures=${totalFails} (${stats.events ? ((totalFails / stats.events) * 100).toFixed(1) : 0}%)`,
    ``,
    fmtTable(`Tools ranked (${tools.length} kinds)`, tools, opts.topN),
    ``,
    fmtTable(`Shell command patterns ranked (${patterns.length} kinds)`, patterns, opts.topN),
    ``,
    `## Exact-duplicate commands`,
    ...rankedCounts(stats.exactDupes, 15).filter(([, n]) => n > 1).map(([c, n]) => `  ${n}x  ${c}`),
    ``,
    `## Most-read files`,
    ...rankedCounts(stats.readFiles, 15).map(([f, n]) => `  ${n}x  ${f}`),
    ``,
    `## Most-edited files`,
    ...rankedCounts(stats.editFiles, 15).map(([f, n]) => `  ${n}x  ${f}`),
  ];
  return out.join("\n");
}

const USAGE = `usage — rank agent tool/command usage + failures from transcripts
  bun tools/usage.ts [--since today|6h|24h|<ISO>] [--all] [--top N] [--json] [--out file.md]`;

export async function main(argv: string[]): Promise<number> {
  const get = (flag: string) => argv.find((a) => a.startsWith(flag + "="))?.slice(flag.length + 1);
  const sinceSpec = get("--since") ?? argv[argv.indexOf("--since") + 1] ?? "today";
  const topN = Number(get("--top") ?? 30);
  const arkOnly = !argv.includes("--all");
  const json = argv.includes("--json");
  const outFile = get("--out") ?? argv[argv.indexOf("--out") + 1];
  if (argv.includes("--help") || argv.includes("-h")) {
    console.log(USAGE);
    return 0;
  }
  let sinceMs: number;
  try {
    sinceMs = parseSince(sinceSpec.startsWith("--") ? "today" : sinceSpec);
  } catch (e) {
    console.log(`${USAGE}\n${(e as Error).message}`);
    return 2;
  }
  const sinceIso = new Date(sinceMs).toISOString();
  const events: UsageEvent[] = [];
  async function drain(gen: AsyncGenerator<UsageEvent>) {
    for await (const ev of gen) events.push(ev);
  }
  const ocPath = path.join(os.homedir(), ".local", "share", "opencode", "opencode.db");
  const t3Path = path.join(os.homedir(), ".t3", "userdata", "statev2.sqlite");
  if (existsSync(ocPath)) await drain(scanOpencode(ocPath, sinceMs, arkOnly));
  if (existsSync(t3Path)) await drain(scanT3(t3Path, sinceIso, arkOnly));
  const stats = aggregateEvents(events);
  const report = renderReport(stats, { sinceLabel: `${sinceSpec} (${sinceIso})`, arkOnly, topN });
  if (outFile && !outFile.startsWith("--")) await Bun.write(outFile, report + "\n");
  if (json) {
    console.log(JSON.stringify({
      since: sinceIso,
      arkOnly,
      events: stats.events,
      tools: ranked(stats.toolStats).slice(0, topN),
      patterns: ranked(stats.patternStats).slice(0, topN),
      exactDupes: rankedCounts(stats.exactDupes, 15).filter(([, n]) => n > 1),
      readFiles: rankedCounts(stats.readFiles, 15),
      editFiles: rankedCounts(stats.editFiles, 15),
    }, null, 1));
  } else {
    console.log(report);
  }
  return 0;
}

if (import.meta.main) {
  process.exit(await main(process.argv.slice(2)));
}
