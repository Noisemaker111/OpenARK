// The parity ledger (in Git so check.ts and CI read it): one record per A/B run, keyed by a hash of the
// files the case covers, with the world diff and the speed/RAM/disk numbers from the same run.
// Each record is its own file, tools/parity/records/<at>-<case>.json, so two branches that each add a
// record never touch the same file: a cherry-pick or rebase of a "Parity record" commit can't conflict
// (one shared ledger.json conflicted on every cherry-pick, Dec 14). ledger.json keeps only the
// hand-edited client_opts_unproven and client_opts_proven lists.
import { createHash } from "node:crypto";
import { existsSync, mkdirSync, readdirSync, readFileSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { ROOT, type Case, hex } from "./cases.ts";
import { normalizeSource } from "./normalize.ts";
import type { HostSnap } from "./steps.ts";

export const LEDGER = resolve(import.meta.dir, "ledger.json");
export const RECORDS = resolve(import.meta.dir, "records");

/** A side's boot, from process start to the moment it settled: its boot reclaim work over (sides that
 *  run one; `SETTLE_RULES` in run.ts) or at once. The empty window starts after every side settled. */
export interface Boot {
  /** Wall seconds from process start to settled. */
  secs: number | null;
  cpu_s: number;
  rss_mb: number;
  /** Every reclaim pass before it settled, summed as arkfix logged them (kernel_s estimated from wall time when not logged). */
  reclaim: { passes: number; out_mb: number; wall_s: number; kernel_s: number; kernel_logged: boolean; pauses: number } | null;
  /** False when a side's boot reclaim was not over within the wait: its boot cost leaks into the empty window. */
  settled: boolean;
}

export interface Resources {
  cpu_pct_empty: number | null;
  cpu_pct_route: number | null;
  /** Per-process CPU seconds consumed in the empty / route windows (independent of host wall skew). */
  cpu_s_empty?: number | null;
  cpu_s_route?: number | null;
  /** Per-testmap cgroup CPU PSI (% of the window this unit's own tasks waited for a CPU). */
  cpu_psi_some_pct_empty?: number | null;
  cpu_psi_some_pct_route?: number | null;
  /** Pinned CPU list verified from /proc/<pid>/status Cpus_allowed_list (e.g. "0", "1"). */
  cpu_pin?: string | null;
  rss_mb: number | null;
  pss_mb: number | null;
  save_mb: number | null;
  boot?: Boot;
}

export interface ParityRecord {
  case: string;
  at: string;
  commit: string;
  code_hash: string;
  /** How code_hash read the files: 2 = code only (normalize.ts); absent = version 1, every byte. */
  hash_v?: HashVersion;
  pass: boolean;
  expect: Case["expect"];
  a: { mask: string; idle: number; tick?: number; freeze_wild?: true };
  b: { mask: string; idle: number; tick?: number; freeze_wild?: true };
  bits?: string[];
  map: string;
  save_sha256: string;
  seconds: { empty: number; route: number };
  resources: { a: Resources; b: Resources };
  /** The host as the wave started and ended (load, swap, paging, every testmap up): numbers from a
   *  crowded host are read as such (records from before Dec 14 evening have none). */
  host?: { start: HostSnap; end: HostSnap | null };
  /** Whether stock's route moved enough dinos to judge movement at all. */
  exercised?: Exercised | null;
  problems: string[];
  failed: MetricDiff[];
  metrics: MetricDiff[];
}

export interface MetricDiff { phase: string; metric: string; a: number; b: number; ok: boolean; why: string }
export interface Exercised { ok: boolean; moving_s: number; awake_s: number; near_awake_s: number; near_moving_s?: number }

/** A client opt shown equal to stock some other way than a server A/B, such as a shader that writes the same bits in
 *  recorded frames. It holds only for the code it was shown on: `code_hash` is `codeHash(covers)`. */
export interface ClientProof { id: string; at: string; how: string; covers: string[]; code_hash: string }

export interface Ledger {
  /** Client opts on by default before the client view check existed; a new one needs a record. */
  client_opts_unproven: { why: string; opts: string[] };
  client_opts_proven: ClientProof[];
  records: ParityRecord[];
}

/** ledger.json's client_opts_unproven plus every record file, oldest first (`latest` takes the last). */
export function readLedger(path = LEDGER, dir = RECORDS): Ledger {
  const head = JSON.parse(readFileSync(path, "utf8")) as Partial<Ledger>;
  const files = existsSync(dir) ? readdirSync(dir).filter((f) => f.endsWith(".json")) : [];
  const records = [...(head.records ?? []), ...files.map((f) => JSON.parse(readFileSync(join(dir, f), "utf8")) as ParityRecord)];
  records.sort((a, b) => (a.at < b.at ? -1 : a.at > b.at ? 1 : 0));
  return { client_opts_unproven: head.client_opts_unproven ?? { why: "", opts: [] }, client_opts_proven: head.client_opts_proven ?? [], records };
}

/** The file one record lives in: unique per run and case, sorted by time. */
export function recordFile(r: Pick<ParityRecord, "at" | "case">, dir = RECORDS): string {
  return join(dir, `${r.at.replace(/[:.]/g, "-")}-${r.case}.json`);
}

/** Writes one new record as its own file (never rewrites another record). */
export function writeRecord(r: ParityRecord, dir = RECORDS): string {
  mkdirSync(dir, { recursive: true });
  const f = recordFile(r, dir);
  writeFileSync(f, JSON.stringify(r, null, 2) + "\n");
  return f;
}

export type HashVersion = 1 | 2;
/** The version new records are written with. */
export const HASH_V: HashVersion = 2;

/** sha256 over the tracked and new files under `covers`. Version 2 hashes code only (comments,
 *  whitespace, Cargo [lints]/metadata out: normalize.ts), so a comment fix never stales a record;
 *  version 1 (records from before Dec 14 evening) hashed every byte with CRLF folded. */
export function codeHash(covers: string[], v: HashVersion = HASH_V, root = ROOT): string {
  const p = Bun.spawnSync(["git", "ls-files", "-co", "--exclude-standard", "--", ...covers], { cwd: root, stdout: "pipe", stderr: "pipe" });
  if (p.exitCode !== 0) throw new Error(`git ls-files failed: ${p.stderr.toString()}`);
  const files = p.stdout.toString().split("\n").map((f) => f.trim()).filter(Boolean).sort();
  const h = createHash("sha256");
  for (const f of files) {
    let body: string;
    try {
      body = readFileSync(resolve(root, f), "utf8");
    } catch {
      continue; // deleted in the working tree
    }
    h.update(`${f}\0${v === 1 ? body.replace(/\r\n/g, "\n") : normalizeSource(f, body)}\0`);
  }
  return h.digest("hex").slice(0, 16);
}

export function latest(l: Ledger, caseId: string, pred: (r: ParityRecord) => boolean = () => true): ParityRecord | undefined {
  return l.records.filter((r) => r.case === caseId && pred(r)).at(-1);
}

export function sideOf(s: Case["a"]) {
  return { mask: hex(s.mask), idle: s.idle, ...(s.tick ? { tick: s.tick } : {}) };
}

/**
 * Moves any records still inside ledger.json (a branch made before the split, or a rebase that kept
 * its ledger.json) into their own files and leaves ledger.json with the two client lists only.
 * Idempotent: `bun tools/parity/ledger.ts migrate` after resolving a ledger.json conflict with either side.
 */
export function migrateLedger(path = LEDGER, dir = RECORDS): number {
  const head = JSON.parse(readFileSync(path, "utf8")) as Partial<Ledger>;
  let moved = 0;
  for (const r of head.records ?? []) {
    if (!existsSync(recordFile(r, dir))) moved++;
    writeRecord(r, dir);
  }
  writeFileSync(path, `${JSON.stringify({ client_opts_unproven: head.client_opts_unproven ?? { why: "", opts: [] }, client_opts_proven: head.client_opts_proven ?? [] }, null, 2)}\n`);
  return moved;
}

if (import.meta.main) {
  if (process.argv[2] !== "migrate") {
    console.error("usage: bun tools/parity/ledger.ts migrate");
    process.exit(2);
  }
  console.log(`moved ${migrateLedger()} record(s) into tools/parity/records/`);
}
