#!/usr/bin/env bun
// Account for wall time across Claude and Antigravity (Neon) ARK sub-threads from their transcripts.
/**
 * Measures where every minute went across Claude Code and Antigravity/Neon transcripts
 * for ark-render, plus lists the longest individual waits/loops so bottlenecks are obvious.
 *
 *   bun tools/timeacct.ts [--since today|6h|24h|<ISO>] [--top 15] [--json] [files...]
 */
import { existsSync, readdirSync, readFileSync, statSync } from "node:fs";
import { homedir } from "node:os";
import { basename, join } from "node:path";
import { parseSince } from "../../tools/usage.ts";

interface Span {
  thread: string;
  provider: "claude" | "neon";
  cat: string;
  ms: number;
  start: number;
  detail: string;
}

interface ThreadSummary {
  label: string;
  provider: "claude" | "neon";
  file: string;
  first: number;
  last: number;
  wallMs: number;
  totals: Record<string, number>;
  spans: Span[];
}

function parseArgs(argv: string[]) {
  let sinceSpec = "18h";
  let top = 15;
  let asJson = false;
  const files: string[] = [];
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    if (a === "--since" && i + 1 < argv.length) sinceSpec = argv[++i];
    else if (a === "--top" && i + 1 < argv.length) top = Number(argv[++i]) || 15;
    else if (a === "--json") asJson = true;
    else if (!a.startsWith("-")) files.push(a);
  }
  let since: number;
  try {
    since = parseSince(sinceSpec);
  } catch (err) {
    console.error(`timeacct: ${(err as Error).message}`);
    process.exit(2);
  }
  return { since, sinceIso: new Date(since).toISOString(), top, asJson, files };
}

function catCommand(cmd: string, resultSnippet = ""): string {
  const c = cmd.toLowerCase();
  const r = resultSnippet.toLowerCase();
  if (/ark promote|vps\.ts promote|watch_canary|canary/.test(c)) return "promote/canary";
  if (/waiting for the run in pid|ark-bench\.queue|ark-bench\.lock|warm client ready/.test(r) || (/--wait/.test(c) && /run\.ts/.test(c))) {
    if (/waiting for the run in pid|waiting for ark|ark-bench\.queue/.test(r)) return "pc-lock-queue";
  }
  if (/run\.ts|run-attack\.sh/.test(c)) return "pc-ark-run";
  if (/warm-exec\.ts|vps\.ts (warm|prove)/.test(c)) return "warm-prove";
  if (/vps\.ts (client|stage)|ark stage|winclient|testmap up|--crash-rejoin|wait-pawn/.test(c)) return "vps-test/stage";
  if (/watch-run|ark wait|until |tail -f|monitor/.test(c)) {
    if (/warm client|ark-bench|run\.ts|fight\.txt|proof/.test(c + " " + r)) return "pc-lock-queue";
    if (/promote|canary|handover|ragho|ragnarok/.test(c + " " + r)) return "promote/canary";
    return "waiting-events";
  }
  if (/cargo|vps\.ts build|rustc|bun run check|tsc|xwin/.test(c)) return "build/check";
  if (/pdbscan|disasm|objdump|gdb/.test(c)) return "binary-analysis";
  if (/git /.test(c)) return "git";
  if (/ssh |vps\.ts (cmd|exec|run|testmap|gate|deploy)/.test(c)) return "ssh/vps-other";
  return "other-shell";
}

function shortCmd(s: string): string {
  return s.replace(/\s+/g, " ").trim().slice(0, 110);
}

function extractTitle(firstUserText: string, fallback: string): string {
  const m =
    firstUserText.match(/title["']?\s*[:=]\s*["']([^"'\n]{6,80})/) ||
    firstUserText.match(/#+\s*([^\n]{6,80})/) ||
    firstUserText.match(/Handoff from[^\n]{0,80}/);
  if (m) return (m[1] || m[0]).trim().slice(0, 56);
  const cleaned = firstUserText
    .replace(/<t3_code_instructions>[\s\S]*?<\/t3_code_instructions>/g, "")
    .replace(/<USER_REQUEST>|<\/USER_REQUEST>|<user_request>|<\/user_request>/g, "")
    .replace(/\s+/g, " ")
    .trim();
  return cleaned ? cleaned.slice(0, 56) : fallback;
}

/** The home dir as Claude names transcript folders after it (`C:\Users\me` -> `C--Users-me`). */
const HOME_DIR_KEY = homedir().replace(/[^A-Za-z0-9]/g, "-");

/** Transcript directories and payloads that belong to OpenARK or its two engine folders. */
const OPENARK_PATH = /OpenARK|ark-render|asa-render/;

function parseClaude(file: string, since: number): ThreadSummary | null {
  const raw = readFileSync(file, "utf8");
  const lines = raw.split("\n").filter(Boolean);
  const dirName = basename(join(file, ".."));
  const shortDir = dirName
    .replace(new RegExp(`^${HOME_DIR_KEY}--t3-worktrees-(?:OpenARK|ark-render|asa-render)-`), "wt:")
    .replace(new RegExp(`^${HOME_DIR_KEY}-Projects-`), "");
  const pending = new Map<string, { t: number; cat: string; detail: string; cmd: string }>();
  const totals: Record<string, number> = {};
  const spans: Span[] = [];
  const add = (k: string, ms: number, start: number, detail = "") => {
    if (ms <= 0) return;
    totals[k] = (totals[k] ?? 0) + ms;
    if (ms >= 60_000 && k !== "idle/paused") {
      spans.push({ thread: label, provider: "claude", cat: k, ms, start, detail });
    }
  };

  let first = 0;
  let last = 0;
  let prevT = 0;
  let prevKind = "";
  let firstUser = "";
  let label = `${shortDir}/${basename(file, ".jsonl").slice(0, 8)}`;

  for (const line of lines) {
    let j: any;
    try {
      j = JSON.parse(line);
    } catch {
      continue;
    }
    if (!firstUser && j.type === "user") {
      const c = j.message?.content;
      if (typeof c === "string") firstUser = c;
      else if (Array.isArray(c)) {
        const t = c.find((x: any) => x.type === "text")?.text;
        if (t) firstUser = t;
      }
      if (firstUser) label = `${shortDir} | ${extractTitle(firstUser, basename(file, ".jsonl").slice(0, 8))}`;
    }
    const t = Date.parse(j.timestamp ?? "");
    if (!t || t < since) continue;
    if (!first) first = t;
    last = t;
    const content = j.message?.content;
    if (j.type === "assistant" && Array.isArray(content)) {
      if (prevT) {
        const dt = t - prevT;
        add(prevKind === "turn-end" ? "idle/paused" : "model-think", dt, prevT, prevKind === "turn-end" ? "between turns" : "model turn");
      }
      let kind = "assistant";
      for (const c of content) {
        if (c.type === "tool_use") {
          const cmd = String(c.input?.command ?? "");
          const isBash = c.name === "Bash" || c.name?.endsWith("Bash");
          const cat = isBash
            ? catCommand(cmd)
            : /t3_background_wait|TaskOutput|Monitor/.test(c.name)
              ? "waiting-events"
              : /Read|Grep|Glob|Edit|Write/.test(c.name)
                ? "read/edit"
                : `tool:${String(c.name).replace(/^mcp__[^_]+__/, "")}`;
          pending.set(c.id, { t, cat, detail: isBash ? shortCmd(cmd) : `${c.name}`, cmd });
          kind = "tool";
        }
      }
      if (kind === "assistant" && j.message?.stop_reason === "end_turn") kind = "turn-end";
      prevT = t;
      prevKind = kind;
    } else if (j.type === "user" && Array.isArray(content)) {
      let handled = false;
      for (const c of content) {
        if (c.type === "tool_result" && pending.has(c.tool_use_id)) {
          const p = pending.get(c.tool_use_id)!;
          const resStr = typeof c.content === "string" ? c.content : JSON.stringify(c.content ?? "");
          const refinedCat = p.cmd ? catCommand(p.cmd, resStr.slice(0, 600)) : p.cat;
          add(refinedCat, t - Math.max(p.t, prevT), Math.max(p.t, prevT), p.detail);
          pending.delete(c.tool_use_id);
          handled = true;
        }
      }
      if (!handled && prevT) {
        add(prevKind === "turn-end" ? "idle/paused" : "other", t - prevT, prevT, "user event");
      }
      prevT = t;
      prevKind = handled ? "result" : "user";
    } else if (j.type === "user" && typeof content === "string") {
      if (prevT) add("idle/paused", t - prevT, prevT, "between turns");
      prevT = t;
      prevKind = "user";
    }
  }
  if (!first || last <= first) return null;
  return { label, provider: "claude", file, first, last, wallMs: last - first, totals, spans };
}

function parseNeon(file: string, since: number): ThreadSummary | null {
  const raw = readFileSync(file, "utf8");
  if (!OPENARK_PATH.test(raw) && !raw.includes("ShooterGame")) return null;
  const lines = raw.split("\n").filter(Boolean);
  const convId = basename(join(file, "..", "..", "..")).slice(0, 8);
  const totals: Record<string, number> = {};
  const spans: Span[] = [];
  let label = `neon:${convId}`;

  const add = (k: string, ms: number, start: number, detail = "") => {
    if (ms <= 0) return;
    totals[k] = (totals[k] ?? 0) + ms;
    if (ms >= 60_000 && k !== "idle/paused") {
      spans.push({ thread: label, provider: "neon", cat: k, ms, start, detail });
    }
  };

  let first = 0;
  let last = 0;
  let prevEnd = 0;
  let pendingTools: { name: string; cmd: string }[] = [];
  let pendingBgCmd = "";
  let prevWasUserWait = false;

  for (const line of lines) {
    let j: any;
    try {
      j = JSON.parse(line);
    } catch {
      continue;
    }
    if (j.type === "USER_INPUT" && label === `neon:${convId}` && typeof j.content === "string") {
      label = `neon:${convId} | ${extractTitle(j.content, convId)}`;
    }
    const created = Date.parse(j.created_at ?? "");
    if (!created || created < since) continue;

    // Extract exact Created At / Completed At from GENERIC tool output if present.
    let stepStart = created;
    let completed = created;
    if (typeof j.content === "string") {
      const ms = j.content.match(/Created At:\s*([^\r\n]+)/);
      if (ms) {
        const parsed = Date.parse(ms[1].trim());
        if (!Number.isNaN(parsed)) stepStart = parsed;
      }
      const mc = j.content.match(/Completed At:\s*([^\r\n]+)/);
      if (mc) {
        const parsed = Date.parse(mc[1].trim());
        if (!Number.isNaN(parsed) && parsed >= stepStart) completed = parsed;
      }
    }
    if (!first) first = stepStart;
    if (completed > last) last = completed;

    if (j.type === "PLANNER_RESPONSE") {
      if (prevEnd && stepStart > prevEnd) {
        const gap = stepStart - prevEnd;
        const gapCat = prevWasUserWait
          ? pendingBgCmd
            ? catCommand(pendingBgCmd)
            : "idle/paused"
          : "model-think";
        add(gapCat, gap, prevEnd, prevWasUserWait ? shortCmd(pendingBgCmd || "between turns") : "model think");
        if (prevWasUserWait) pendingBgCmd = "";
      }
      pendingTools = Array.isArray(j.tool_calls)
        ? j.tool_calls.map((tc: any) => ({
            name: String(tc.name ?? ""),
            cmd: String(tc.args?.CommandLine ?? tc.args?.command ?? "").replace(/^"|"$/g, ""),
          }))
        : [];
      prevWasUserWait = pendingTools.length === 0;
      prevEnd = stepStart;
    } else if (j.type === "GENERIC") {
      const tc = pendingTools.shift();
      // Model thinking happened between prevEnd (PLANNER_RESPONSE start) and first tool's stepStart.
      if (prevEnd && stepStart > prevEnd) {
        add("model-think", stepStart - prevEnd, prevEnd, "model think");
      }
      const dt = Math.max(0, completed - stepStart);
      const bodyStr = String(j.content ?? "");
      const isCmd = tc?.name === "run_command" || bodyStr.includes("Command exited") || bodyStr.includes("running in the background");
      if (isCmd && bodyStr.includes("running in the background") && tc?.cmd) {
        pendingBgCmd = tc.cmd;
      }
      const cat = isCmd
        ? catCommand(tc?.cmd || "", bodyStr.slice(0, 600))
        : /read_file|edit_file|write_file/.test(tc?.name || "")
          ? "read/edit"
          : /manage_task|schedule/.test(tc?.name || "")
            ? "waiting-events"
            : tc?.name
              ? `tool:${tc.name}`
              : "other-tool";
      add(cat, dt, stepStart, isCmd ? shortCmd(tc?.cmd || "run_command") : tc?.name || "tool");
      if (completed > prevEnd) prevEnd = completed;
      prevWasUserWait = false;
    } else if (j.type === "USER_INPUT") {
      if (prevEnd && stepStart > prevEnd) {
        const gapCat = pendingBgCmd ? catCommand(pendingBgCmd) : "idle/paused";
        add(gapCat, stepStart - prevEnd, prevEnd, shortCmd(pendingBgCmd || "user/background wakeup"));
        pendingBgCmd = "";
      }
      prevEnd = stepStart;
      prevWasUserWait = false;
    }
  }
  if (!first || last <= first) return null;
  return { label, provider: "neon", file, first, last, wallMs: last - first, totals, spans };
}

function discoverFiles(since: number): { path: string; kind: "claude" | "neon" }[] {
  const out: { path: string; kind: "claude" | "neon" }[] = [];
  const home = homedir();

  const claudeRoot = join(home, ".claude", "projects");
  if (existsSync(claudeRoot)) {
    for (const d of readdirSync(claudeRoot)) {
      if (!OPENARK_PATH.test(d)) continue;
      const fullDir = join(claudeRoot, d);
      try {
        if (!statSync(fullDir).isDirectory()) continue;
        for (const f of readdirSync(fullDir)) {
          if (!f.endsWith(".jsonl")) continue;
          const p = join(fullDir, f);
          if (statSync(p).mtimeMs >= since) out.push({ path: p, kind: "claude" });
        }
      } catch {}
    }
  }

  const agRoot = join(home, ".t3", "userdata", "providers", "antigravity");
  if (existsSync(agRoot)) {
    for (const hashDir of readdirSync(agRoot)) {
      const brainDir = join(agRoot, hashDir, "antigravity-acp", "brain");
      if (!existsSync(brainDir)) continue;
      for (const conv of readdirSync(brainDir)) {
        const p = join(brainDir, conv, ".system_generated", "logs", "transcript.jsonl");
        if (existsSync(p) && statSync(p).mtimeMs >= since) {
          out.push({ path: p, kind: "neon" });
        }
      }
    }
  }
  return out;
}

const { since, sinceIso, top, asJson, files } = parseArgs(process.argv.slice(2));
const inputs = files.length
  ? files.map((p) => ({ path: p, kind: (p.includes("antigravity") ? "neon" : "claude") as "claude" | "neon" }))
  : discoverFiles(since);

const summaries: ThreadSummary[] = [];
for (const inp of inputs) {
  try {
    const s = inp.kind === "claude" ? parseClaude(inp.path, since) : parseNeon(inp.path, since);
    if (s && s.wallMs >= 60_000) summaries.push(s);
  } catch {}
}
summaries.sort((a, b) => b.last - a.last);

const grand: Record<string, number> = {};
let totalWall = 0;
let totalActive = 0;
const allSpans: Span[] = [];
for (const s of summaries) {
  totalWall += s.wallMs;
  for (const [k, v] of Object.entries(s.totals)) {
    grand[k] = (grand[k] ?? 0) + v;
    if (k !== "idle/paused") totalActive += v;
  }
  allSpans.push(...s.spans);
}
allSpans.sort((a, b) => b.ms - a.ms);

if (asJson) {
  console.log(JSON.stringify({ since: sinceIso, threadCount: summaries.length, totalWallMin: +(totalWall / 60000).toFixed(1), totalActiveMin: +(totalActive / 60000).toFixed(1), grand, summaries, topSpans: allSpans.slice(0, top) }, null, 2));
  process.exit(0);
}

const fmtM = (ms: number) => (ms / 60000).toFixed(1).padStart(6);
console.log(`ARK time accounting since ${sinceIso}  (${summaries.length} threads: ${summaries.filter((s) => s.provider === "claude").length} Claude, ${summaries.filter((s) => s.provider === "neon").length} Neon)`);
console.log(`Total thread-wall: ${(totalWall / 60000).toFixed(0)} min   Active (excl. idle/paused): ${(totalActive / 60000).toFixed(0)} min\n`);

console.log("=== Aggregate by category ===");
for (const [k, v] of Object.entries(grand).sort((a, b) => b[1] - a[1])) {
  if (v < 30_000) continue;
  const pctWall = totalWall ? ((100 * v) / totalWall).toFixed(0).padStart(3) : "  0";
  const pctAct = k === "idle/paused" ? "  -" : totalActive ? ((100 * v) / totalActive).toFixed(0).padStart(3) : "  0";
  console.log(`  ${fmtM(v)} min  (${pctWall}% wall, ${pctAct}% active)  ${k}`);
}

console.log(`\n=== Top ${top} longest single waits/commands (non-idle) ===`);
for (const sp of allSpans.slice(0, top)) {
  const hhmm = new Date(sp.start).toISOString().slice(11, 16);
  console.log(`  ${fmtM(sp.ms)} min  ${hhmm}Z  [${sp.cat.padEnd(15)}]  ${sp.thread.slice(0, 34).padEnd(34)}  ${sp.detail}`);
}

console.log("\n=== Per-thread breakdown (newest first) ===");
for (const s of summaries) {
  const span = `${new Date(s.first).toISOString().slice(11, 16)}-${new Date(s.last).toISOString().slice(11, 16)}Z`;
  console.log(`\n[${s.provider}] ${s.label}  wall ${(s.wallMs / 60000).toFixed(0)} min (${span})`);
  for (const [k, v] of Object.entries(s.totals).sort((a, b) => b[1] - a[1])) {
    if (v < 30_000) continue;
    console.log(`  ${fmtM(v)} min  ${((100 * v) / s.wallMs).toFixed(0).padStart(3)}%  ${k}`);
  }
}
