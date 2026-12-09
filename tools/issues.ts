// issues.ts — Structured auto-issue ledger (.runs/issues.jsonl), log/crash scanner (with asatool enrichment), and zero-image headless DOM UI verifier.
import {
  existsSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  renameSync,
  rmSync,
  statSync,
  writeFileSync,
} from "node:fs";
import os from "node:os";
import path from "node:path";
import { pathToFileURL } from "node:url";

export const VALID_ISSUE_KINDS = [
  "exec-fail",
  "check-fail",
  "crash",
  "game-error",
  "ui-not-shown",
  "ui-overflow",
  "ui-truncated",
  "ui-console-error",
] as const;

export type IssueKind = (typeof VALID_ISSUE_KINDS)[number];
export type IssueStatus = "open" | "fixed";

export interface IssueRecord {
  id: string;
  fingerprint: string;
  kind: IssueKind;
  where: string;
  how: string;
  why: string;
  status: IssueStatus;
  count: number;
  firstSeen: string;
  lastSeen: string;
  fixedAt?: string;
  fixedBy?: string;
  fixNote?: string;
}

export interface RecordIssueInput {
  kind: IssueKind;
  where: string;
  how: string;
  why: string;
  file?: string;
  now?: string;
  enrich?: boolean;
}

export interface RecordIssueResult {
  issue: IssueRecord;
  created: boolean;
}

export interface CrashEnrichment {
  target: "client" | "server";
  rva: string;
  fnHeader: string | null;
  faultInsn: string | null;
  topCaller: string | null;
  topString: string | null;
  summary: string;
}

export interface ScanLogsResult {
  dir: string;
  filesScanned: number;
  findings: number;
  created: number;
  deduped: number;
  issues: IssueRecord[];
}

export interface UiViolation {
  kind: "ui-not-shown" | "ui-overflow" | "ui-truncated" | "ui-console-error";
  width: number;
  selector: string;
  why: string;
}

export interface CheckHtmlWidthResult {
  width: number;
  ok: boolean;
  ms: number;
  violations: UiViolation[];
}

export interface CheckHtmlResult {
  file: string;
  ok: boolean;
  totalMs: number;
  browser: string;
  widths: CheckHtmlWidthResult[];
  violations: UiViolation[];
  loggedIssues: IssueRecord[];
}

export interface OpenIssuesSummary {
  openCount: number;
  totalCount: number;
  topOpenIds: string[];
}

const REPO_ROOT = path.resolve(import.meta.dir, "..");
const DEFAULT_ASATOOL = path.join(REPO_ROOT, "target", "release", "asatool.exe");

export function defaultIssuesFile(): string {
  if (process.env.ASA_ISSUES_FILE) {
    return path.resolve(process.env.ASA_ISSUES_FILE);
  }
  return path.join(REPO_ROOT, ".runs", "issues.jsonl");
}

export function isIssueKind(value: string): value is IssueKind {
  return (VALID_ISSUE_KINDS as readonly string[]).includes(value);
}

export function normalizeWhere(where: string): string {
  return where
    .replace(/\\/g, "/")
    // Collapse timestamped run folders like 2026-12-09T02-57-20-330Z so identical crashes across runs dedupe
    .replace(/\b\d{4}-\d{2}-\d{2}T\d{2}[-:]\d{2}[-:]\d{2}(?:[.-]\d{1,6})?Z?\b/g, "<ts>")
    .replace(/\s+/g, " ")
    .trim();
}

export function normalizeWhy(why: string): string {
  return why
    .replace(/\b\d{4}-\d{2}-\d{2}T\d{2}[-:]\d{2}[-:]\d{2}(?:[.-]\d{1,6})?Z?\b/g, "<ts>")
    .replace(/\[\d{2}:\d{2}\.\d\]/g, "[<t>]")
    .replace(/\b(pid|tid)=\d+\b/gi, "$1=<n>")
    .replace(/\b(after|in)\s+\d+(?:\.\d+)?\s*(ms|s)\b/gi, "$1 <dur>")
    .replace(/\b\d+(?:\.\d+)?\s*ms\b/gi, "<ms>")
    // Normalize volatile 64-bit heap/stack addresses ("at 0x0000017682480008", "IP: 0x00007FFC...") while keeping +0xRVA, code=0x..., fn [0x...]
    .replace(/\b(at|IP:)\s+0x[0-9a-fA-F]{8,16}\b/g, "$1 <addr>")
    .replace(/\s+/g, " ")
    .trim();
}

export function computeFingerprint(kind: IssueKind, where: string, why: string): string {
  const hasher = new Bun.CryptoHasher("sha256");
  hasher.update(`${kind}\0${normalizeWhere(where)}\0${normalizeWhy(why)}`);
  return hasher.digest("hex").slice(0, 16);
}

export function loadIssues(filePath: string = defaultIssuesFile()): IssueRecord[] {
  if (!existsSync(filePath)) return [];
  const raw = readFileSync(filePath, "utf8");
  const out: IssueRecord[] = [];
  for (const line of raw.split(/\r?\n/)) {
    const trimmed = line.trim();
    if (!trimmed) continue;
    try {
      const parsed = JSON.parse(trimmed) as IssueRecord;
      if (parsed && typeof parsed.id === "string" && typeof parsed.fingerprint === "string") {
        out.push(parsed);
      }
    } catch {
      // Ignore partial/malformed trailing line
    }
  }
  return out;
}

export function saveIssues(issues: IssueRecord[], filePath: string = defaultIssuesFile()): void {
  const dir = path.dirname(filePath);
  mkdirSync(dir, { recursive: true });
  const body = issues.map((rec) => JSON.stringify(rec)).join("\n") + (issues.length > 0 ? "\n" : "");
  const tmp = `${filePath}.tmp.${process.pid}.${Date.now()}`;
  try {
    writeFileSync(tmp, body, "utf8");
    renameSync(tmp, filePath);
  } catch {
    rmSync(tmp, { force: true });
    writeFileSync(filePath, body, "utf8");
  }
}

function nextIssueId(existing: IssueRecord[]): string {
  let max = 0;
  for (const r of existing) {
    const m = /^ISS-(\d+)$/i.exec(r.id);
    if (m) {
      const n = Number.parseInt(m[1], 10);
      if (n > max) max = n;
    }
  }
  return `ISS-${String(max + 1).padStart(3, "0")}`;
}

export function getOpenIssuesSummary(
  filePath: string = defaultIssuesFile(),
  maxIds = 5,
): OpenIssuesSummary {
  const all = loadIssues(filePath);
  const open = all.filter((r) => r.status === "open");
  return {
    openCount: open.length,
    totalCount: all.length,
    topOpenIds: open.slice(0, maxIds).map((r) => r.id),
  };
}

export function parseAsatoolCrashOutput(
  output: string,
  target: "client" | "server",
  rva: string,
): CrashEnrichment | null {
  const lines = output.split(/\r?\n/);
  let fnHeader: string | null = null;
  let faultInsn: string | null = null;
  let topCaller: string | null = null;
  let topString: string | null = null;
  let section: "" | "strings" | "callers" = "";

  for (const raw of lines) {
    const line = raw.trim();
    if (!line) continue;
    const hdr = /in\s+(fn\s+\[0x[0-9a-fA-F]+\.\.0x[0-9a-fA-F]+\]\s*\([^)]+\))/.exec(line);
    if (hdr) {
      fnHeader = hdr[1];
      continue;
    }
    if (line.startsWith("strings (")) {
      section = "strings";
      continue;
    }
    if (line.startsWith("top callers (")) {
      section = "callers";
      continue;
    }
    if (line.startsWith("instructions (")) {
      section = "";
      continue;
    }
    if (section === "strings" && !topString) {
      topString = line.slice(0, 100);
      continue;
    }
    if (section === "callers" && !topCaller) {
      topCaller = line.slice(0, 80);
      continue;
    }
    // Faulting instruction line: ">>> 0x017FFC38  48 8B 07                    mov rax,[rdi]"
    const insnMatch = /^>>>\s+0x[0-9a-fA-F]+\s+(?:[0-9a-fA-F]{2}\s+)+(.+)$/.exec(line);
    if (insnMatch) {
      faultInsn = insnMatch[1].trim();
    }
  }

  if (!fnHeader && !faultInsn) return null;
  const parts: string[] = [];
  if (fnHeader) parts.push(fnHeader);
  if (faultInsn) parts.push(`insn: ${faultInsn}`);
  if (topCaller) parts.push(`caller: ${topCaller}`);
  if (topString) parts.push(`str: ${topString}`);
  return {
    target,
    rva,
    fnHeader,
    faultInsn,
    topCaller,
    topString,
    summary: parts.join(" | "),
  };
}

export function enrichCrashWithAsatool(
  target: "client" | "server",
  rvaHex: string,
  asatoolPath: string = process.env.ASA_TOOL_EXE ?? DEFAULT_ASATOOL,
): CrashEnrichment | null {
  if (process.env.ASA_DISABLE_ASATOOL === "1") return null;
  if (!existsSync(asatoolPath)) return null;
  const rva = rvaHex.startsWith("0x") || rvaHex.startsWith("0X") ? rvaHex : `0x${rvaHex}`;
  try {
    const proc = Bun.spawnSync([asatoolPath, "crash", target, rva], {
      stdout: "pipe",
      stderr: "pipe",
    });
    if (proc.exitCode !== 0) return null;
    const out = new TextDecoder().decode(proc.stdout);
    return parseAsatoolCrashOutput(out, target, rva);
  } catch {
    return null;
  }
}

export function extractCrashRva(text: string): { exe: string; target: "client" | "server"; rva: string } | null {
  const m = /\b(ArkAscended(?:Server)?\.exe)\+(0x[0-9a-fA-F]+)\b/i.exec(text);
  if (!m) return null;
  const exe = m[1];
  const target: "client" | "server" = /server/i.test(exe) ? "server" : "client";
  return { exe, target, rva: m[2] };
}

export function maybeEnrichCrashWhy(where: string, why: string): string {
  if (why.includes("insn:") && why.includes("fn [0x")) return why;
  const hit = extractCrashRva(`${where}\n${why}`);
  if (!hit) return why;
  const enriched = enrichCrashWithAsatool(hit.target, hit.rva);
  if (!enriched) return why;
  return `${why} | ${enriched.summary}`;
}

export function recordIssue(input: RecordIssueInput): RecordIssueResult {
  const filePath = input.file ?? defaultIssuesFile();
  const now = input.now ?? new Date().toISOString();
  const where = input.where.trim();
  const how = input.how.trim();
  let why = input.why.trim();

  if (
    input.enrich !== false &&
    (input.kind === "crash" || /\bArkAscended(?:Server)?\.exe\+0x[0-9a-fA-F]+\b/i.test(`${where}\n${why}`))
  ) {
    why = maybeEnrichCrashWhy(where, why);
  }

  const fingerprint = computeFingerprint(input.kind, where, why);
  const issues = loadIssues(filePath);
  const existing = issues.find((r) => r.fingerprint === fingerprint);

  if (existing) {
    existing.count += 1;
    existing.lastSeen = now;
    if (existing.status === "fixed") {
      existing.status = "open";
      delete existing.fixedAt;
      delete existing.fixedBy;
      delete existing.fixNote;
    }
    if (why.length > existing.why.length) {
      existing.why = why;
    }
    saveIssues(issues, filePath);
    return { issue: existing, created: false };
  }

  const issue: IssueRecord = {
    id: nextIssueId(issues),
    fingerprint,
    kind: input.kind,
    where,
    how,
    why,
    status: "open",
    count: 1,
    firstSeen: now,
    lastSeen: now,
  };
  issues.push(issue);
  saveIssues(issues, filePath);
  return { issue, created: true };
}

export function fixIssue(
  id: string,
  opts: { commit?: string; note?: string; file?: string; now?: string } = {},
): IssueRecord | null {
  const filePath = opts.file ?? defaultIssuesFile();
  const issues = loadIssues(filePath);
  const target = issues.find((r) => r.id.toLowerCase() === id.trim().toLowerCase());
  if (!target) return null;
  target.status = "fixed";
  target.fixedAt = opts.now ?? new Date().toISOString();
  if (opts.commit) target.fixedBy = opts.commit;
  if (opts.note) target.fixNote = opts.note;
  saveIssues(issues, filePath);
  return target;
}

export function findIssue(id: string, filePath: string = defaultIssuesFile()): IssueRecord | null {
  const issues = loadIssues(filePath);
  return issues.find((r) => r.id.toLowerCase() === id.trim().toLowerCase()) ?? null;
}

// ============================================================================
// Log & Crash Scanner (scan-logs)
// ============================================================================

const SKIP_SCAN_EXTS = new Set([
  ".png",
  ".jpg",
  ".jpeg",
  ".webp",
  ".gif",
  ".dmp",
  ".pdb",
  ".exe",
  ".dll",
  ".pak",
  ".ucas",
  ".utoc",
  ".zip",
  ".bin",
  ".ark",
  ".sqlite",
]);

function walkScanFiles(dir: string, issuesFileAbs: string): string[] {
  if (!existsSync(dir)) return [];
  const results: string[] = [];
  const stack = [dir];
  while (stack.length > 0) {
    const cur = stack.pop()!;
    let entries;
    try {
      entries = readdirSync(cur, { withFileTypes: true });
    } catch {
      continue;
    }
    for (const ent of entries) {
      const full = path.join(cur, ent.name);
      if (ent.isDirectory()) {
        stack.push(full);
      } else if (ent.isFile()) {
        if (path.resolve(full) === issuesFileAbs) continue;
        const ext = path.extname(ent.name).toLowerCase();
        if (SKIP_SCAN_EXTS.has(ext)) continue;
        if (ent.name === "last.json" || ext === ".log" || ext === ".txt") {
          results.push(full);
        }
      }
    }
  }
  results.sort();
  return results;
}

export interface ParsedLogFinding {
  kind: IssueKind;
  where: string;
  how: string;
  why: string;
}

export function parseLastJsonFailure(content: string, relPath: string): ParsedLogFinding | null {
  try {
    const obj = JSON.parse(content) as {
      name?: string;
      code?: number;
      steps?: Array<{ name?: string; ok?: boolean; s?: number }>;
    };
    if (typeof obj.code !== "number" || obj.code === 0) return null;
    const name = obj.name ?? path.basename(path.dirname(relPath));
    const failedSteps = Array.isArray(obj.steps)
      ? obj.steps.filter((s) => s && s.ok === false).map((s) => s.name ?? "?")
      : [];
    const stepSuffix = failedSteps.length > 0 ? ` step:${failedSteps.join(",")}` : "";
    return {
      kind: "exec-fail",
      where: `${relPath}${stepSuffix}`,
      how: `bun tools/${name}.ts # last run exited ${obj.code}`,
      why: `run ${name} failed with exit ${obj.code}${failedSteps.length > 0 ? ` at step ${failedSteps.join(", ")}` : ""}`,
    };
  } catch {
    return null;
  }
}

export function parseLogFileFindings(content: string, relPath: string): ParsedLogFinding[] {
  const findings: ParsedLogFinding[] = [];
  const lines = content.split(/\r?\n/);

  // 1. Check for VEH crash blocks or EXCEPTION_* / Unhandled Exception crashes
  const hasVeh = /===\s*ASA VEH FATAL EXCEPTION\b/i.test(content);
  const hasException = /\bEXCEPTION_[A-Z0-9_]+\b|Unhandled Exception:/i.test(content);
  const hasFatal = /\bFatal error:/i.test(content);
  const hasLogWinErr = /LogWindows:\s*Error:/i.test(content);

  if (hasVeh || hasException || hasFatal) {
    // Extract concise summary lines for the crash
    const summaryParts: string[] = [];
    for (const raw of lines) {
      const l = raw.trim();
      if (!l) continue;
      if (/===\s*ASA VEH FATAL EXCEPTION\b/i.test(l)) {
        summaryParts.push(l.replace(/^=+\s*|\s*=+$/g, ""));
      } else if (/^AccessViolation:/i.test(l)) {
        summaryParts.push(l);
      } else if (/\bEXCEPTION_[A-Z0-9_]+\b/i.test(l) || /Unhandled Exception:/i.test(l)) {
        summaryParts.push(l.replace(/^\[[^\]]+\]\[\s*\d+\]/, "").trim());
      } else if (/\bFatal error:/i.test(l)) {
        summaryParts.push(l.replace(/^\[[^\]]+\]\[\s*\d+\]/, "").trim());
      }
      if (summaryParts.length >= 3) break;
    }

    const rvaHit = extractCrashRva(content);
    const where = rvaHit ? `${relPath} @ ${rvaHit.exe}+${rvaHit.rva}` : relPath;
    const how = rvaHit
      ? `target/release/asatool.exe crash ${rvaHit.target} ${rvaHit.rva} # from ${relPath}`
      : `inspect ${relPath}`;
    const why =
      summaryParts.length > 0
        ? summaryParts.join(" | ").slice(0, 320)
        : rvaHit
          ? `crash at ${rvaHit.exe}+${rvaHit.rva}`
          : `crash detected in ${relPath}`;

    findings.push({ kind: "crash", where, how, why });
  }

  // 2. Check for LogWindows: Error: lines (if not already covered as a crash with identical content)
  if (hasLogWinErr) {
    const errLines: string[] = [];
    for (const raw of lines) {
      const m = /LogWindows:\s*Error:\s*(.+)$/i.exec(raw);
      if (!m) continue;
      const msg = m[1].trim();
      if (!msg || /^=+$/.test(msg) || /^=== Critical error: ===$/i.test(msg)) continue;
      if (/^\[Callstack\]/i.test(msg)) continue;
      errLines.push(msg);
      if (errLines.length >= 3) break;
    }
    if (errLines.length > 0) {
      const rvaHit = extractCrashRva(content);
      const joined = errLines.join(" | ").slice(0, 320);
      // Avoid duplicating if the exact same crash/RVA was already added above
      const alreadyCaptured = findings.some(
        (f) => f.kind === "crash" && rvaHit && f.where.includes(rvaHit.rva),
      );
      if (!alreadyCaptured) {
        findings.push({
          kind: rvaHit ? "crash" : "game-error",
          where: rvaHit ? `${relPath} @ ${rvaHit.exe}+${rvaHit.rva}` : `${relPath} @ LogWindows`,
          how: rvaHit
            ? `target/release/asatool.exe crash ${rvaHit.target} ${rvaHit.rva} # from ${relPath}`
            : `inspect ${relPath}`,
          why: `LogWindows: Error: ${joined}`,
        });
      }
    }
  }

  // 3. Fallback: crash-named log with an ArkAscended*.exe+0xRVA frame even without standard headers
  if (findings.length === 0 && /crash/i.test(path.basename(relPath))) {
    const rvaHit = extractCrashRva(content);
    if (rvaHit) {
      findings.push({
        kind: "crash",
        where: `${relPath} @ ${rvaHit.exe}+${rvaHit.rva}`,
        how: `target/release/asatool.exe crash ${rvaHit.target} ${rvaHit.rva} # from ${relPath}`,
        why: `crash frame at ${rvaHit.exe}+${rvaHit.rva}`,
      });
    }
  }

  return findings;
}

export function scanLogs(
  dir: string = path.join(REPO_ROOT, ".runs"),
  opts: { file?: string; repoRoot?: string } = {},
): ScanLogsResult {
  const issuesFile = opts.file ?? defaultIssuesFile();
  const root = opts.repoRoot ?? REPO_ROOT;
  const targetDir = path.resolve(dir);
  const files = walkScanFiles(targetDir, path.resolve(issuesFile));

  let findingsCount = 0;
  let created = 0;
  let deduped = 0;
  const touched: IssueRecord[] = [];
  const seenIds = new Set<string>();

  for (const absPath of files) {
    let size = 0;
    try {
      size = statSync(absPath).size;
    } catch {
      continue;
    }
    if (size === 0 || size > 10 * 1024 * 1024) continue;

    let content: string;
    try {
      content = readFileSync(absPath, "utf8");
    } catch {
      continue;
    }

    const rel = path.relative(root, absPath).replace(/\\/g, "/");
    const relDisplay = rel.startsWith("..") ? absPath.replace(/\\/g, "/") : rel;

    let fileFindings: ParsedLogFinding[] = [];
    if (path.basename(absPath) === "last.json") {
      const f = parseLastJsonFailure(content, relDisplay);
      if (f) fileFindings = [f];
    } else {
      fileFindings = parseLogFileFindings(content, relDisplay);
    }

    for (const f of fileFindings) {
      findingsCount++;
      const res = recordIssue({
        kind: f.kind,
        where: f.where,
        how: f.how,
        why: f.why,
        file: issuesFile,
      });
      if (res.created) created++;
      else deduped++;
      if (!seenIds.has(res.issue.id)) {
        seenIds.add(res.issue.id);
        touched.push(res.issue);
      }
    }
  }

  return {
    dir: targetDir,
    filesScanned: files.length,
    findings: findingsCount,
    created,
    deduped,
    issues: touched,
  };
}

// ============================================================================
// Zero-Image Headless DOM/Layout UI Verifier (check-html)
// ============================================================================

export function findHeadlessBrowser(override?: string): string {
  const candidates = [
    override,
    process.env.ASA_HEADLESS_BROWSER,
    "C:\\Program Files (x86)\\Microsoft\\Edge\\Application\\msedge.exe",
    "C:\\Program Files\\Microsoft\\Edge\\Application\\msedge.exe",
    "C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe",
    "C:\\Program Files (x86)\\Google\\Chrome\\Application\\chrome.exe",
    process.env.LOCALAPPDATA
      ? path.join(process.env.LOCALAPPDATA, "Google", "Chrome", "Application", "chrome.exe")
      : undefined,
    Bun.which("msedge") ?? undefined,
    Bun.which("chrome") ?? undefined,
    Bun.which("chromium") ?? undefined,
    Bun.which("google-chrome") ?? undefined,
  ];
  for (const c of candidates) {
    if (c && existsSync(c)) return c;
  }
  throw new Error(
    "No local Edge/Chrome browser found for zero-image check-html (set ASA_HEADLESS_BROWSER to override)",
  );
}

class CdpClient {
  private ws: WebSocket;
  private nextId = 1;
  private pending = new Map<number, { resolve: (v: unknown) => void; reject: (e: Error) => void }>();
  private eventListeners = new Map<string, Set<(params: Record<string, unknown>) => void>>();

  private constructor(ws: WebSocket) {
    this.ws = ws;
    ws.addEventListener("message", (ev) => {
      const msg = JSON.parse(String(ev.data)) as {
        id?: number;
        result?: unknown;
        error?: { message?: string };
        method?: string;
        params?: Record<string, unknown>;
      };
      if (typeof msg.id === "number") {
        const slot = this.pending.get(msg.id);
        if (slot) {
          this.pending.delete(msg.id);
          if (msg.error) slot.reject(new Error(msg.error.message ?? "CDP error"));
          else slot.resolve(msg.result);
        }
      } else if (msg.method) {
        const listeners = this.eventListeners.get(msg.method);
        if (listeners) {
          for (const fn of listeners) fn(msg.params ?? {});
        }
      }
    });
    ws.addEventListener("close", () => {
      for (const [, slot] of this.pending) {
        slot.reject(new Error("CDP WebSocket closed"));
      }
      this.pending.clear();
    });
  }

  static connect(wsUrl: string): Promise<CdpClient> {
    return new Promise((resolve, reject) => {
      const ws = new WebSocket(wsUrl);
      const onOpen = () => {
        ws.removeEventListener("error", onErr);
        resolve(new CdpClient(ws));
      };
      const onErr = () => {
        ws.removeEventListener("open", onOpen);
        reject(new Error(`Failed to connect CDP WebSocket: ${wsUrl}`));
      };
      ws.addEventListener("open", onOpen, { once: true });
      ws.addEventListener("error", onErr, { once: true });
    });
  }

  send<T = Record<string, unknown>>(
    method: string,
    params: Record<string, unknown> = {},
    sessionId?: string,
  ): Promise<T> {
    const id = this.nextId++;
    return new Promise((resolve, reject) => {
      this.pending.set(id, {
        resolve: (v) => resolve(v as T),
        reject,
      });
      const payload: Record<string, unknown> = { id, method, params };
      if (sessionId) payload.sessionId = sessionId;
      this.ws.send(JSON.stringify(payload));
    });
  }

  on(method: string, handler: (params: Record<string, unknown>) => void): () => void {
    let set = this.eventListeners.get(method);
    if (!set) {
      set = new Set();
      this.eventListeners.set(method, set);
    }
    set.add(handler);
    return () => set!.delete(handler);
  }

  once(method: string): Promise<Record<string, unknown>> {
    return new Promise((resolve) => {
      const off = this.on(method, (params) => {
        off();
        resolve(params);
      });
    });
  }

  close(): void {
    try {
      this.ws.close();
    } catch {
      // ignore
    }
  }
}

async function waitForDevToolsWsUrl(stderr: ReadableStream<Uint8Array>): Promise<string> {
  const reader = stderr.getReader();
  const dec = new TextDecoder();
  let buf = "";
  try {
    while (true) {
      const { value, done } = await reader.read();
      if (done) break;
      buf += dec.decode(value, { stream: true });
      const m = /DevTools listening on (ws:\/\/[^\s\r\n]+)/.exec(buf);
      if (m) return m[1];
    }
  } finally {
    reader.releaseLock();
  }
  throw new Error(`Headless browser exited before reporting DevTools WebSocket URL.\nStderr: ${buf.slice(-400)}`);
}

// In-page DOM + getComputedStyle + getBoundingClientRect audit (ZERO screenshots/images!)
function buildDomAuditExpression(viewportWidth: number): string {
  return `(async () => {
    if (document.fonts && document.fonts.ready) {
      try { await document.fonts.ready; } catch {}
    }
    await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));

    const vw = ${viewportWidth};
    const violations = [];

    const cssSelector = (el) => {
      if (!el || el === document.documentElement) return "html";
      if (el === document.body) return "body";
      if (el.id) return "#" + el.id;
      const parts = [];
      let cur = el;
      for (let depth = 0; cur && cur !== document.body && depth < 3; depth++) {
        let seg = cur.tagName.toLowerCase();
        if (cur.id) {
          parts.unshift("#" + cur.id);
          break;
        }
        const cls = typeof cur.className === "string"
          ? cur.className.trim().split(/\\s+/).filter((c) => c && !c.startsWith("js-")).slice(0, 2)
          : [];
        if (cls.length > 0) seg += "." + cls.join(".");
        parts.unshift(seg);
        cur = cur.parentElement;
      }
      return parts.join(" > ") || el.tagName.toLowerCase();
    };

    const isInClosedDetails = (el) => {
      let cur = el;
      while (cur && cur !== document.body) {
        if (cur.tagName === "SUMMARY") return false;
        if (cur.tagName === "DETAILS" && !cur.open) return true;
        cur = cur.parentElement;
      }
      return false;
    };

    const isVisuallyHiddenHelper = (cs, rect) => {
      if (rect.width <= 1 && rect.height <= 1) return true;
      if (cs.clip === "rect(0px, 0px, 0px, 0px)" || cs.clipPath === "inset(50%)") return true;
      return false;
    };

    const isScrollableOverflow = (val) => val === "auto" || val === "scroll";
    const isClippingOverflow = (val) => val === "hidden" || val === "clip";

    // 1. UI actually shown
    const body = document.body;
    if (!body) {
      violations.push({ kind: "ui-not-shown", selector: "body", why: "document.body is missing" });
      return violations;
    }

    const bodyStyle = getComputedStyle(body);
    const bodyRect = body.getBoundingClientRect();
    const bodyText = (body.innerText || "").trim();

    if (bodyStyle.display === "none" || bodyStyle.visibility === "hidden" || parseFloat(bodyStyle.opacity || "1") <= 0) {
      violations.push({
        kind: "ui-not-shown",
        selector: "body",
        why: "body is hidden (display=" + bodyStyle.display + ", visibility=" + bodyStyle.visibility + ", opacity=" + bodyStyle.opacity + ")",
      });
    } else {
      const contentChildren = Array.from(body.children).filter(
        (el) => !/^(SCRIPT|STYLE|LINK|META|NOSCRIPT|TEMPLATE)$/i.test(el.tagName)
      );
      const visibleRoots = contentChildren.filter((el) => {
        const cs = getComputedStyle(el);
        const r = el.getBoundingClientRect();
        return cs.display !== "none" && cs.visibility !== "hidden" && parseFloat(cs.opacity || "1") > 0 && r.width > 0 && r.height > 0;
      });
      const hasVisibleMedia = Array.from(body.querySelectorAll("svg, canvas, img")).some((el) => {
        const cs = getComputedStyle(el);
        const r = el.getBoundingClientRect();
        return cs.display !== "none" && cs.visibility !== "hidden" && parseFloat(cs.opacity || "1") > 0 && r.width > 0 && r.height > 0;
      });

      if (bodyText.length === 0 && !hasVisibleMedia) {
        const firstChild = contentChildren[0];
        if (firstChild) {
          const cs = getComputedStyle(firstChild);
          const r = firstChild.getBoundingClientRect();
          violations.push({
            kind: "ui-not-shown",
            selector: cssSelector(firstChild),
            why: "UI not shown: empty body text and root " + cssSelector(firstChild) + " has " + Math.round(r.width) + "x" + Math.round(r.height) + "px (display=" + cs.display + ", visibility=" + cs.visibility + ", opacity=" + cs.opacity + ")",
          });
        } else {
          violations.push({
            kind: "ui-not-shown",
            selector: "body",
            why: "UI not shown: body has 0 visible text and 0 rendered root elements (" + Math.round(bodyRect.width) + "x" + Math.round(bodyRect.height) + "px)",
          });
        }
      } else if (visibleRoots.length === 0 && contentChildren.length > 0) {
        const firstChild = contentChildren[0];
        const cs = getComputedStyle(firstChild);
        const r = firstChild.getBoundingClientRect();
        violations.push({
          kind: "ui-not-shown",
          selector: cssSelector(firstChild),
          why: "root element not rendered (" + Math.round(r.width) + "x" + Math.round(r.height) + "px, display=" + cs.display + ", visibility=" + cs.visibility + ", opacity=" + cs.opacity + ")",
        });
      }
    }

    // Check raw un-upgraded Voltage custom tags stuck empty or zero-sized
    const rawVoltage = document.querySelectorAll("v-reply, v-hud, v-bars, v-bar, v-group, v-rows, v-row, v-changes, v-code, v-diff, v-running, v-fold");
    for (const el of rawVoltage) {
      const r = el.getBoundingClientRect();
      const txt = (el.innerText || "").trim();
      if (r.width === 0 || r.height === 0 || txt.length === 0) {
        violations.push({
          kind: "ui-not-shown",
          selector: cssSelector(el),
          why: "un-upgraded/empty Voltage tag <" + el.tagName.toLowerCase() + "> (" + Math.round(r.width) + "x" + Math.round(r.height) + "px, textLen=" + txt.length + ")",
        });
      }
    }

    // Check broken images
    for (const img of document.querySelectorAll("img")) {
      const cs = getComputedStyle(img);
      if (cs.display === "none" || cs.visibility === "hidden" || isInClosedDetails(img)) continue;
      if (!img.complete || img.naturalWidth === 0) {
        violations.push({
          kind: "ui-not-shown",
          selector: cssSelector(img),
          why: "broken image (complete=" + img.complete + ", naturalWidth=" + img.naturalWidth + ", src=" + (img.getAttribute("src") || "<empty>") + ")",
        });
      }
    }

    // 2. Horizontal overflow check
    const docOverflow = document.documentElement.scrollWidth > document.documentElement.clientWidth + 1;
    const allEls = Array.from(body.querySelectorAll("*"));
    const overflowEls = [];

    for (const el of allEls) {
      if (/^(SCRIPT|STYLE|LINK|META|NOSCRIPT|TEMPLATE|BR|WBR)$/i.test(el.tagName)) continue;
      if (isInClosedDetails(el)) continue;
      const cs = getComputedStyle(el);
      if (cs.display === "none" || cs.visibility === "hidden" || parseFloat(cs.opacity || "1") <= 0) continue;
      const r = el.getBoundingClientRect();
      if (r.width <= 0 || r.height <= 0) continue;
      if (isVisuallyHiddenHelper(cs, r)) continue;

      if (r.right > vw + 2 || r.left < -2) {
        // Ignore if contained within an ancestor whose overflow-x handles scrolling/clipping AND fits inside viewport
        let containedByScrollOrClip = false;
        let p = el.parentElement;
        while (p && p !== document.documentElement) {
          const pcs = getComputedStyle(p);
          if (isScrollableOverflow(pcs.overflowX) || isClippingOverflow(pcs.overflowX)) {
            const pr = p.getBoundingClientRect();
            if (pr.right <= vw + 2 && pr.left >= -2) {
              containedByScrollOrClip = true;
              break;
            }
          }
          p = p.parentElement;
        }
        if (!containedByScrollOrClip) {
          overflowEls.push({ el, rect: r });
        }
      }
    }

    // Keep deepest offending elements so we report the exact selector causing overflow instead of every wrapper
    const overflowSet = new Set(overflowEls.map((x) => x.el));
    const deepestOverflow = overflowEls.filter(({ el }) => {
      for (const other of overflowSet) {
        if (other !== el && el.contains(other)) return false;
      }
      return true;
    });

    for (const { el, rect } of deepestOverflow.slice(0, 8)) {
      violations.push({
        kind: "ui-overflow",
        selector: cssSelector(el),
        why: "element overflows viewport " + vw + "px (left=" + Math.round(rect.left) + "px, right=" + Math.round(rect.right) + "px, docScrollWidth=" + document.documentElement.scrollWidth + "px)",
      });
    }
    if (docOverflow && deepestOverflow.length === 0) {
      violations.push({
        kind: "ui-overflow",
        selector: "html",
        why: "document horizontal overflow at " + vw + "px (scrollWidth=" + document.documentElement.scrollWidth + "px > clientWidth=" + document.documentElement.clientWidth + "px)",
      });
    }

    // 3. Truncated / clipped text check (ZERO images!)
    const reportedTruncated = new Set();
    for (const el of allEls) {
      if (/^(SCRIPT|STYLE|LINK|META|NOSCRIPT|TEMPLATE|SVG|PATH|G)$/i.test(el.tagName)) continue;
      if (isInClosedDetails(el)) continue;
      const cs = getComputedStyle(el);
      if (cs.display === "none" || cs.visibility === "hidden" || parseFloat(cs.opacity || "1") <= 0) continue;
      const r = el.getBoundingClientRect();
      if (r.width <= 1 || r.height <= 1) continue;
      if (isVisuallyHiddenHelper(cs, r)) continue;

      const hasDirectText = Array.from(el.childNodes).some(
        (n) => n.nodeType === Node.TEXT_NODE && (n.nodeValue || "").trim().length > 0
      );
      const txt = (el.innerText || "").trim().replace(/\\s+/g, " ");
      if (!txt) continue;

      const selfClips = isClippingOverflow(cs.overflowX) || isClippingOverflow(cs.overflow) || cs.textOverflow === "ellipsis";
      if (selfClips && (hasDirectText || cs.textOverflow === "ellipsis") && el.clientWidth > 0 && el.scrollWidth > el.clientWidth + 2) {
        const sel = cssSelector(el);
        const key = sel + "|" + txt.slice(0, 40);
        if (!reportedTruncated.has(key)) {
          reportedTruncated.add(key);
          violations.push({
            kind: "ui-truncated",
            selector: sel,
            why: "clipped/truncated text (scrollWidth=" + Math.round(el.scrollWidth) + "px > clientWidth=" + Math.round(el.clientWidth) + "px, overflowX=" + cs.overflowX + ", textOverflow=" + cs.textOverflow + "): " + JSON.stringify(txt.slice(0, 80)),
          });
        }
        continue;
      }

      // Check if a direct text element is clipped by an ancestor with overflow: hidden/clip
      if (hasDirectText) {
        let p = el.parentElement;
        while (p && p !== document.body) {
          const pcs = getComputedStyle(p);
          if (isScrollableOverflow(pcs.overflowX)) break;
          if (isClippingOverflow(pcs.overflowX)) {
            const pr = p.getBoundingClientRect();
            if (pr.width > 0 && r.right > pr.right + 2) {
              const sel = cssSelector(el);
              const key = sel + "|" + txt.slice(0, 40);
              if (!reportedTruncated.has(key)) {
                reportedTruncated.add(key);
                violations.push({
                  kind: "ui-truncated",
                  selector: sel,
                  why: "text clipped by " + cssSelector(p) + " (right=" + Math.round(r.right) + "px > clipParentRight=" + Math.round(pr.right) + "px): " + JSON.stringify(txt.slice(0, 80)),
                });
              }
            }
            break;
          }
          p = p.parentElement;
        }
      }
    }

    return violations;
  })()`;
}

export async function checkHtml(
  htmlPath: string,
  opts: {
    widths?: number[];
    file?: string;
    logIssues?: boolean;
    browserPath?: string;
    repoRoot?: string;
  } = {},
): Promise<CheckHtmlResult> {
  const t0 = performance.now();
  const absHtml = path.resolve(htmlPath);
  if (!existsSync(absHtml)) {
    throw new Error(`HTML file not found: ${absHtml}`);
  }
  const widths = opts.widths && opts.widths.length > 0 ? opts.widths : [728, 390];
  const browser = findHeadlessBrowser(opts.browserPath);
  const root = opts.repoRoot ?? REPO_ROOT;
  const relHtml = path.relative(root, absHtml).replace(/\\/g, "/");
  const displayPath = relHtml.startsWith("..") ? absHtml.replace(/\\/g, "/") : relHtml;
  const fileUrl = pathToFileURL(absHtml).href;

  const userDataDir = mkdtempSync(path.join(os.tmpdir(), "asa-check-html-"));
  const proc = Bun.spawn(
    [
      browser,
      "--headless=new",
      "--disable-gpu",
      "--no-first-run",
      "--no-default-browser-check",
      "--disable-extensions",
      "--disable-background-networking",
      "--disable-sync",
      "--mute-audio",
      "--remote-debugging-port=0",
      `--user-data-dir=${userDataDir}`,
    ],
    {
      stdout: "ignore",
      stderr: "pipe",
    },
  );

  let cdp: CdpClient | null = null;
  const widthResults: CheckHtmlWidthResult[] = [];
  const allViolations: UiViolation[] = [];
  const loggedIssues: IssueRecord[] = [];

  try {
    const wsUrl = await waitForDevToolsWsUrl(proc.stderr);
    cdp = await CdpClient.connect(wsUrl);

    const { targetId } = await cdp.send<{ targetId: string }>("Target.createTarget", {
      url: "about:blank",
    });
    const { sessionId } = await cdp.send<{ sessionId: string }>("Target.attachToTarget", {
      targetId,
      flatten: true,
    });

    await cdp.send("Page.enable", {}, sessionId);
    await cdp.send("Runtime.enable", {}, sessionId);
    await cdp.send("Log.enable", {}, sessionId);

    let currentErrors: Array<{ selector: string; why: string }> = [];

    const offConsole = cdp.on("Runtime.consoleAPICalled", (params) => {
      if (params.type !== "error") return;
      const args = Array.isArray(params.args)
        ? (params.args as Array<{ value?: unknown; description?: string }>)
            .map((a) => (a.value !== undefined ? String(a.value) : a.description ?? ""))
            .filter(Boolean)
            .join(" ")
        : "console.error";
      currentErrors.push({ selector: "console.error", why: `console.error: ${args.slice(0, 260)}` });
    });

    const offException = cdp.on("Runtime.exceptionThrown", (params) => {
      const details = params.exceptionDetails as
        | { text?: string; lineNumber?: number; columnNumber?: number; exception?: { description?: string } }
        | undefined;
      const desc = details?.exception?.description ?? details?.text ?? "uncaught pageerror";
      const loc =
        typeof details?.lineNumber === "number"
          ? ` (line ${details.lineNumber + 1}:${(details.columnNumber ?? 0) + 1})`
          : "";
      currentErrors.push({
        selector: "pageerror",
        why: `uncaught pageerror${loc}: ${desc.split(/\r?\n/)[0].slice(0, 260)}`,
      });
    });

    const offLog = cdp.on("Log.entryAdded", (params) => {
      const entry = params.entry as { level?: string; text?: string; url?: string } | undefined;
      if (entry?.level !== "error") return;
      currentErrors.push({
        selector: "browser.log",
        why: `browser error: ${(entry.text ?? "error").slice(0, 260)}`,
      });
    });

    try {
      for (const width of widths) {
        const wt0 = performance.now();
        currentErrors = [];

        await cdp.send(
          "Emulation.setDeviceMetricsOverride",
          {
            width,
            height: 900,
            deviceScaleFactor: 1,
            mobile: width <= 480,
          },
          sessionId,
        );

        // Navigate via about:blank first on subsequent widths so fresh scripts/console errors re-run cleanly
        if (widthResults.length > 0) {
          const blankLoaded = cdp.once("Page.loadEventFired");
          await cdp.send("Page.navigate", { url: "about:blank" }, sessionId);
          await blankLoaded;
          currentErrors = [];
        }
        const pageLoaded = cdp.once("Page.loadEventFired");
        await cdp.send("Page.navigate", { url: fileUrl }, sessionId);
        await pageLoaded;

        const evalRes = await cdp.send<{
          result?: { value?: Array<{ kind: UiViolation["kind"]; selector: string; why: string }> };
          exceptionDetails?: { text?: string };
        }>(
          "Runtime.evaluate",
          {
            expression: buildDomAuditExpression(width),
            awaitPromise: true,
            returnByValue: true,
          },
          sessionId,
        );

        const domViolations: UiViolation[] = (evalRes.result?.value ?? []).map((v) => ({
          kind: v.kind,
          width,
          selector: v.selector,
          why: v.why,
        }));

        for (const err of currentErrors) {
          domViolations.push({
            kind: "ui-console-error",
            width,
            selector: err.selector,
            why: err.why,
          });
        }

        const ms = Math.round(performance.now() - wt0);
        widthResults.push({
          width,
          ok: domViolations.length === 0,
          ms,
          violations: domViolations,
        });
        allViolations.push(...domViolations);
      }
    } finally {
      offConsole();
      offException();
      offLog();
    }

    try {
      await cdp.send("Browser.close");
    } catch {
      // ignore if already closing
    }
  } finally {
    cdp?.close();
    try {
      proc.kill();
    } catch {
      // ignore
    }
    try {
      await proc.exited;
    } catch {
      // ignore
    }
    try {
      rmSync(userDataDir, { recursive: true, force: true });
    } catch {
      // ignore locked temp cleanup on Windows
    }
  }

  const shouldLog = opts.logIssues !== false && process.env.ASA_NO_ISSUE_LOG !== "1";
  if (shouldLog) {
    const seenIds = new Set<string>();
    for (const v of allViolations) {
      const res = recordIssue({
        kind: v.kind,
        where: `${displayPath} @ ${v.width}px ${v.selector}`,
        how: `bun tools/issues.ts check-html ${displayPath} --widths ${v.width}`,
        why: v.why,
        file: opts.file,
      });
      if (!seenIds.has(res.issue.id)) {
        seenIds.add(res.issue.id);
        loggedIssues.push(res.issue);
      }
    }
  }

  return {
    file: displayPath,
    ok: allViolations.length === 0,
    totalMs: Math.round(performance.now() - t0),
    browser,
    widths: widthResults,
    violations: allViolations,
    loggedIssues,
  };
}

// ============================================================================
// Formatting & CLI
// ============================================================================

function truncateCell(s: string, max: number): string {
  const flat = s.replace(/\s+/g, " ").trim();
  return flat.length <= max ? flat : `${flat.slice(0, max - 3)}...`;
}

export function formatIssuesTable(issues: IssueRecord[], showStatus = false): string {
  if (issues.length === 0) return "No matching issues.";
  const headers = showStatus
    ? ["ID", "STATUS", "KIND", "CNT", "WHERE", "WHY"]
    : ["ID", "KIND", "CNT", "WHERE", "WHY"];
  const rows = issues.map((r) =>
    showStatus
      ? [r.id, r.status, r.kind, String(r.count), truncateCell(r.where, 46), truncateCell(r.why, 64)]
      : [r.id, r.kind, String(r.count), truncateCell(r.where, 48), truncateCell(r.why, 68)],
  );
  const widths = headers.map((h, i) => Math.max(h.length, ...rows.map((row) => row[i].length)));
  const fmt = (cols: string[]) => cols.map((c, i) => c.padEnd(widths[i])).join("  ").trimEnd();
  return [fmt(headers), fmt(widths.map((w) => "-".repeat(w))), ...rows.map(fmt)].join("\n");
}

function fixGuidance(issue: IssueRecord): string {
  switch (issue.kind) {
    case "crash": {
      const hit = extractCrashRva(`${issue.where}\n${issue.why}`);
      return hit
        ? `Inspect faulting fn with \`target/release/asatool.exe crash ${hit.target} ${hit.rva}\` and \`asatool fn ${hit.target} ${hit.rva} --disasm\`, fix root cause, add offline test, then run \`bun tools/issues.ts fix ${issue.id} --commit <sha>\`.`
        : `Inspect crash log in \`where\`, isolate root cause in unit test, then run \`bun tools/issues.ts fix ${issue.id}\`.`;
    }
    case "ui-not-shown":
      return `Ensure the root element is visible (display/visibility/opacity > 0, non-zero size), raw <v-*> tags are built with \`voltage build --embed\`, and images resolve. Re-verify with \`${issue.how}\`.`;
    case "ui-overflow":
      return `Fix layout/min-width/wrapping on the offending selector so rect.right <= viewportWidth without horizontal scroll. Re-verify with \`${issue.how}\`.`;
    case "ui-truncated":
      return `Allow wrapping (white-space: normal; overflow-wrap: anywhere) or widen the track so scrollWidth <= clientWidth with zero clipped/ellipsis text. Re-verify with \`${issue.how}\`.`;
    case "ui-console-error":
      return `Fix the script error or failed resource shown in \`why\`, then re-verify with \`${issue.how}\`.`;
    case "exec-fail":
    case "check-fail":
    case "game-error":
      return `Reproduce with \`${issue.how}\`, fix root cause + add regression test, then mark resolved via \`bun tools/issues.ts fix ${issue.id} --commit <sha>\`.`;
  }
}

export function formatIssueDetail(issue: IssueRecord): string {
  const lines = [
    `ID        : ${issue.id} (${issue.status}, seen ${issue.count}x)`,
    `Kind      : ${issue.kind}`,
    `FirstSeen : ${issue.firstSeen}`,
    `LastSeen  : ${issue.lastSeen}`,
    `Where     : ${issue.where}`,
    `How       : ${issue.how}`,
    `Why       : ${issue.why}`,
  ];
  if (issue.fixedAt) lines.push(`FixedAt   : ${issue.fixedAt}`);
  if (issue.fixedBy) lines.push(`FixedBy   : ${issue.fixedBy}`);
  if (issue.fixNote) lines.push(`FixNote   : ${issue.fixNote}`);
  lines.push(`Guidance  : ${fixGuidance(issue)}`);
  return lines.join("\n");
}

function getFlag(args: string[], flag: string): string | undefined {
  const idx = args.indexOf(flag);
  if (idx < 0 || idx + 1 >= args.length) return undefined;
  return args[idx + 1];
}

function firstPositional(args: string[], valueFlags: Set<string>): string | undefined {
  for (let i = 0; i < args.length; i++) {
    const a = args[i];
    if (valueFlags.has(a)) {
      i++;
      continue;
    }
    if (!a.startsWith("-")) return a;
  }
  return undefined;
}

function usage(): string {
  return [
    "Usage: bun tools/issues.ts <command> [options]",
    "",
    "Commands:",
    "  list [--all] [--json] [--file <path>]",
    "  show <id> [--json] [--file <path>]",
    "  log --kind <k> --where <w> --how <h> --why <y> [--file <path>] [--json]",
    "  fix <id> [--commit <sha>] [--note <text>] [--file <path>]",
    "  scan-logs [<dir>] [--file <path>] [--json]",
    "  check-html <file.html> [--widths 728,390] [--file <path>] [--no-log] [--json]",
    "",
    `Valid kinds: ${VALID_ISSUE_KINDS.join(", ")}`,
  ].join("\n");
}

async function runCli(argv: string[]): Promise<number> {
  const [cmd, ...rest] = argv;
  if (!cmd || cmd === "--help" || cmd === "-h") {
    console.log(usage());
    return 0;
  }

  const fileOpt = getFlag(rest, "--file");
  const json = rest.includes("--json");

  if (cmd === "list") {
    const allFlag = rest.includes("--all");
    const all = loadIssues(fileOpt);
    const items = allFlag ? all : all.filter((r) => r.status === "open");
    if (json) {
      console.log(JSON.stringify(items, null, 2));
    } else {
      console.log(formatIssuesTable(items, allFlag));
    }
    return 0;
  }

  if (cmd === "show") {
    const id = firstPositional(rest, new Set(["--file"]));
    if (!id) {
      console.error("Error: show requires an issue <id> (e.g. ISS-001)");
      return 2;
    }
    const found = findIssue(id, fileOpt);
    if (!found) {
      console.error(`Error: issue ${id} not found`);
      return 1;
    }
    if (json) {
      console.log(JSON.stringify(found, null, 2));
    } else {
      console.log(formatIssueDetail(found));
    }
    return 0;
  }

  if (cmd === "log") {
    const kind = getFlag(rest, "--kind");
    const where = getFlag(rest, "--where");
    const how = getFlag(rest, "--how");
    const why = getFlag(rest, "--why");
    if (!kind || !isIssueKind(kind)) {
      console.error(`Error: --kind must be one of: ${VALID_ISSUE_KINDS.join(", ")}`);
      return 2;
    }
    if (!where || !how || !why) {
      console.error("Error: log requires --kind, --where, --how, and --why");
      return 2;
    }
    const res = recordIssue({ kind, where, how, why, file: fileOpt });
    if (json) {
      console.log(JSON.stringify(res, null, 2));
    } else {
      console.log(
        `${res.created ? "logged" : "deduped"} ${res.issue.id} (count=${res.issue.count}) [${res.issue.kind}] ${res.issue.where}`,
      );
    }
    return 0;
  }

  if (cmd === "fix") {
    const id = firstPositional(rest, new Set(["--file", "--commit", "--note"]));
    if (!id) {
      console.error("Error: fix requires an issue <id>");
      return 2;
    }
    const commit = getFlag(rest, "--commit");
    const note = getFlag(rest, "--note");
    const updated = fixIssue(id, { commit, note, file: fileOpt });
    if (!updated) {
      console.error(`Error: issue ${id} not found`);
      return 1;
    }
    if (json) {
      console.log(JSON.stringify(updated, null, 2));
    } else {
      console.log(`fixed ${updated.id}${updated.fixedBy ? ` (${updated.fixedBy})` : ""}: ${updated.where}`);
    }
    return 0;
  }

  if (cmd === "scan-logs") {
    const dirArg = firstPositional(rest, new Set(["--file"]));
    const res = scanLogs(dirArg ?? path.join(REPO_ROOT, ".runs"), { file: fileOpt });
    if (json) {
      console.log(JSON.stringify(res, null, 2));
    } else {
      console.log(
        `scan-logs ${res.dir}: scanned ${res.filesScanned} files, ${res.findings} findings (${res.created} new, ${res.deduped} deduped)`,
      );
      if (res.issues.length > 0) {
        console.log(formatIssuesTable(res.issues, false));
      }
    }
    return 0;
  }

  if (cmd === "check-html") {
    const htmlArg = firstPositional(rest, new Set(["--widths", "--file"]));
    if (!htmlArg) {
      console.error("Error: check-html requires <file.html>");
      return 2;
    }
    const widthsRaw = getFlag(rest, "--widths");
    const widths = widthsRaw
      ? widthsRaw
          .split(",")
          .map((s) => Number.parseInt(s.trim(), 10))
          .filter((n) => Number.isFinite(n) && n > 0)
      : [728, 390];
    const noLog = rest.includes("--no-log");

    const res = await checkHtml(htmlArg, {
      widths,
      file: fileOpt,
      logIssues: !noLog,
    });

    if (json) {
      console.log(JSON.stringify(res, null, 2));
    } else {
      const perWidth = res.widths
        .map((w) => `${w.width}px:${w.ok ? "ok" : `${w.violations.length} fail`}(${w.ms}ms)`)
        .join(" ");
      console.log(
        `check-html ${res.file}: ${res.ok ? "PASS" : `FAIL (${res.violations.length} issues)`} in ${res.totalMs}ms [${perWidth}]`,
      );
      for (const v of res.violations) {
        console.log(`  [${v.kind}] @ ${v.width}px ${v.selector}: ${v.why}`);
      }
      if (res.loggedIssues.length > 0) {
        console.log(
          `  auto-logged: ${res.loggedIssues.map((i) => i.id).join(", ")} -> bun tools/issues.ts list`,
        );
      }
    }
    return res.ok ? 0 : 1;
  }

  console.error(`Unknown command: ${cmd}\n\n${usage()}`);
  return 2;
}

if (import.meta.main) {
  const code = await runCli(process.argv.slice(2));
  process.exit(code);
}
