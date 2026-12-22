#!/usr/bin/env bun
// mod-perf.ts — `openark mod perf`: seconds-fast, game-free performance & latency gate for EVERY
// OpenARK client and server feature (not just pings).
//
// Strips comments, strings, and `#[cfg(test)]` modules from Rust source, builds a lightweight
// intra/inter-module call graph, detects executable anti-patterns anchored to real measured costs
// on Jon's PC (e.g., `mod_disable` full `GUObjectArray` sweep = 74.93 ms / ~100 ms stutters;
// `pings` RTT = 99 ms p50; 60 FPS frame = 16.7 ms), and enforces hard budgets across all 6 axes:
//   1. inputMs          : button press -> pixels on screen (RTT wait, release wait, poll-after-draw)
//   2. gtAvgMs/SpikeMs  : game-thread per-frame & worst-frame spike (even every 60 frames!)
//   3. rtMs/batch       : drawing-thread cost & unbatched geometry/text loops
//   4. gpuMs/passes     : extra GPU passes (CustomDepth, SceneCapture, CircleGlow, light radius)
//   5. srvAvgMs/SpikeMs : dedicated server tick & actor-scan cost
//   6. netBps/netHz     : sustained bytes/s/player & update rate
//
// Note: static source-derived timings are calibrated model estimates (NOT live profiler runs).
// Pass `--gpu-replay <recording.zip.xml>` when a `frame-replay` capture exists to also report
// real GPU pass timings from Ask 96's offline frame replay tool.
import { existsSync, readdirSync, readFileSync, statSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { flagValue, wantsJson } from "./openark-shared.ts";

const defaultRoot = path.resolve(fileURLToPath(new URL("../", import.meta.url)));

export const PERF_BUDGETS = {
  /** Max input-to-screen latency for interactive player actions (one 60 FPS frame + margin). */
  inputMs: 20,
  /** Max steady game-thread cost per frame per client feature (60 FPS budget = 16.7 ms total). */
  gtAvgMs: 1.0,
  /** Max worst-frame game-thread spike (catches periodic N-frame freezes like Ask 96's 100 ms sweep). */
  gtSpikeMs: 4.0,
  /** Max drawing/render-thread cost per frame per feature. */
  rtMs: 1.0,
  /** Max GPU cost per frame per feature. */
  gpuMs: 1.0,
  /** Max server cost per tick / worst spike per feature. */
  srvAvgMs: 1.0,
  srvSpikeMs: 4.0,
  /** Max sustained bytes/s per player & entity refresh rate for network-replicated features. */
  netBpsPerPlayer: 512,
  netHz: 2.5,
} as const;

export type Side = "client" | "server" | "ui";
export type Cadence = "per-frame" | "periodic" | "event" | "idle";

export interface PerfFinding {
  axis: "input" | "gt" | "rt" | "gpu" | "server" | "net";
  severity: "fail" | "warn";
  code: string;
  at: string;
  msg: string;
}

export interface FeaturePerfRow {
  feature: string;
  side: Side;
  cadence: Cadence;
  inputMs: number | null;
  gtAvgMs: number;
  gtSpikeMs: number;
  rtMs: number;
  gpuMs: number;
  srvAvgMs: number;
  srvSpikeMs: number;
  netBps: number;
  netHz: number;
  score: number;
  ok: boolean;
  findings: PerfFinding[];
  files: string[];
}

export interface PerfReport {
  ok: boolean;
  mode: "strict" | "changed" | "report";
  ms: number;
  modelNote: string;
  gpuReplay: string | null;
  features: FeaturePerfRow[];
  failed: string[];
}

// ---------------------------------------------------------------- Rust source sanitization

/**
 * Strips `//` and `/* ... *\/` comments and replaces string literal contents with spaces while
 * keeping newlines intact (so line numbers stay accurate and doc comments never trigger false hits).
 */
export function stripCommentsAndStrings(src: string): string {
  const out: string[] = [];
  let i = 0;
  const n = src.length;
  const isIdent = (c: string | undefined) => c !== undefined && /[A-Za-z0-9_]/.test(c);
  while (i < n) {
    const c = src[i]!;
    if (c === "/" && src[i + 1] === "/") {
      while (i < n && src[i] !== "\n") {
        out.push(" ");
        i++;
      }
      continue;
    }
    if (c === "/" && src[i + 1] === "*") {
      let depth = 1;
      out.push(" ", " ");
      i += 2;
      while (i < n && depth > 0) {
        if (src[i] === "/" && src[i + 1] === "*") {
          depth++;
          out.push(" ", " ");
          i += 2;
          continue;
        }
        if (src[i] === "*" && src[i + 1] === "/") {
          depth--;
          out.push(" ", " ");
          i += 2;
          continue;
        }
        out.push(src[i] === "\n" ? "\n" : " ");
        i++;
      }
      continue;
    }
    if ((c === "r" || (c === "b" && src[i + 1] === "r")) && !isIdent(src[i - 1])) {
      let j = c === "b" ? i + 2 : i + 1;
      let hashes = 0;
      while (src[j] === "#") {
        hashes++;
        j++;
      }
      if (src[j] === '"') {
        const close = '"' + "#".repeat(hashes);
        const end = src.indexOf(close, j + 1);
        const stop = end < 0 ? n : end + close.length;
        for (let k = i; k < stop; k++) out.push(src[k] === "\n" ? "\n" : " ");
        i = stop;
        continue;
      }
    }
    if (c === '"') {
      out.push('"');
      i++;
      while (i < n && src[i] !== '"') {
        if (src[i] === "\\" && i + 1 < n) {
          out.push(src[i] === "\n" ? "\n" : " ");
          out.push(src[i + 1] === "\n" ? "\n" : " ");
          i += 2;
          continue;
        }
        out.push(src[i] === "\n" ? "\n" : " ");
        i++;
      }
      if (i < n) {
        out.push('"');
        i++;
      }
      continue;
    }
    if (c === "'") {
      if (src[i + 1] === "\\") {
        let j = i + 2;
        if (src[j] === "u" && src[j + 1] === "{") j = src.indexOf("}", j) + 1;
        else j++;
        if (src[j] === "'") {
          for (let k = i; k <= j; k++) out.push(" ");
          i = j + 1;
          continue;
        }
      } else if (src[i + 2] === "'") {
        out.push(" ", " ", " ");
        i += 3;
        continue;
      }
    }
    out.push(c);
    i++;
  }
  return out.join("");
}

/**
 * Strips `#[cfg(test)] mod tests { ... }` blocks and `#[test]` functions so unit test fixtures
 * never pollute production cost analysis.
 */
export function stripTestCode(clean: string): string {
  const chars = clean.split("");
  const blankRange = (from: number, to: number) => {
    for (let i = from; i < Math.min(to, chars.length); i++) {
      if (chars[i] !== "\n") chars[i] = " ";
    }
  };
  const findMatchingBrace = (openIdx: number): number => {
    let depth = 0;
    for (let i = openIdx; i < chars.length; i++) {
      if (chars[i] === "{") depth++;
      else if (chars[i] === "}") {
        depth--;
        if (depth === 0) return i;
      }
    }
    return chars.length - 1;
  };
  const testModRe = /#\[cfg\(test\)\]\s*(?:pub\s+)?mod\s+[A-Za-z0-9_]+\s*\{/g;
  for (const m of clean.matchAll(testModRe)) {
    const open = clean.indexOf("{", m.index!);
    if (open >= 0) blankRange(m.index!, findMatchingBrace(open) + 1);
  }
  // Also blank inline `#[cfg(test)] mod tests;` (already separate file handled by filename filter).
  return chars.join("");
}

export interface RustFn {
  name: string;
  startLine: number;
  body: string;
  rawBody: string;
}

/** Splits sanitized Rust source into top-level/impl functions with their exact bodies. */
export function extractFunctions(rawSrc: string): RustFn[] {
  const clean = stripTestCode(stripCommentsAndStrings(rawSrc));
  const fns: RustFn[] = [];
  const fnRe = /\b(?:pub(?:\s*\([^)]*\))?\s+)?(?:unsafe\s+)?(?:extern\s+"[^"]*"\s+)?fn\s+([A-Za-z0-9_]+)\s*(?:<[^>]*>)?\s*\(/g;
  const lineOf = (idx: number) => {
    let l = 1;
    for (let i = 0; i < idx; i++) if (rawSrc.charCodeAt(i) === 10) l++;
    return l;
  };
  let m: RegExpExecArray | null;
  while ((m = fnRe.exec(clean)) !== null) {
    const name = m[1]!;
    // Find matching ')' of parameter list.
    const openParen = clean.indexOf("(", m.index);
    if (openParen < 0) continue;
    let pDepth = 0;
    let afterParen = -1;
    for (let i = openParen; i < clean.length; i++) {
      if (clean[i] === "(") pDepth++;
      else if (clean[i] === ")") {
        pDepth--;
        if (pDepth === 0) {
          afterParen = i + 1;
          break;
        }
      }
    }
    if (afterParen < 0) continue;
    // Skip return type / where clause to first '{' or ';'.
    let brace = -1;
    for (let i = afterParen; i < clean.length; i++) {
      if (clean[i] === ";") break;
      if (clean[i] === "{") {
        brace = i;
        break;
      }
    }
    if (brace < 0) continue;
    let depth = 0;
    let end = clean.length - 1;
    for (let i = brace; i < clean.length; i++) {
      if (clean[i] === "{") depth++;
      else if (clean[i] === "}") {
        depth--;
        if (depth === 0) {
          end = i;
          break;
        }
      }
    }
    fns.push({
      name,
      startLine: lineOf(m.index),
      body: clean.slice(brace, end + 1),
      rawBody: rawSrc.slice(brace, end + 1),
    });
  }
  return fns;
}

// ---------------------------------------------------------------- File discovery & grouping

function walkRs(dir: string): string[] {
  if (!existsSync(dir)) return [];
  const out: string[] = [];
  for (const e of readdirSync(dir, { withFileTypes: true })) {
    if (e.name === "target" || e.name === "node_modules") continue;
    const full = path.join(dir, e.name);
    if (e.isDirectory()) out.push(...walkRs(full));
    else if (e.name.endsWith(".rs") && !e.name.endsWith("tests.rs") && !e.name.endsWith("_tests.rs") && e.name !== "test.rs") {
      out.push(full);
    }
  }
  return out;
}

function readGroup(files: string[], baseRoot: string): { rel: string; raw: string; clean: string; fns: RustFn[] }[] {
  return files.map((abs) => {
    const raw = readFileSync(abs, "utf8").replace(/\r\n/g, "\n");
    const clean = stripTestCode(stripCommentsAndStrings(raw));
    return {
      rel: path.relative(baseRoot, abs).replace(/\\/g, "/"),
      raw,
      clean,
      fns: extractFunctions(raw),
    };
  });
}

function groupByFeature(dir: string): Map<string, string[]> {
  const map = new Map<string, string[]>();
  if (!existsSync(dir)) return map;
  for (const f of walkRs(dir)) {
    const rel = path.relative(dir, f).replace(/\\/g, "/");
    if (rel === "lib.rs" || rel === "main.rs") continue;
    const seg = rel.split("/")[0]!;
    const feature = seg.endsWith(".rs") ? seg.slice(0, -3) : seg;
    if (feature === "game" || feature === "ue" || feature === "host" || feature === "diag" || feature === "bench" || feature === "opt_registry") {
      continue;
    }
    const list = map.get(feature) ?? [];
    list.push(f);
    map.set(feature, list);
  }
  return map;
}

// ---------------------------------------------------------------- Pattern analyzers

function hasCall(body: string, name: string): boolean {
  return new RegExp(`\\b${name}\\s*\\(`).test(body);
}

function hasAny(body: string, re: RegExp): boolean {
  return re.test(body);
}

function countMatches(body: string, re: RegExp): number {
  const flags = re.flags.includes("g") ? re.flags : `${re.flags}g`;
  return (body.match(new RegExp(re.source, flags)) ?? []).length;
}

function extractConstU64(raw: string, name: string): number | null {
  const m = new RegExp(`const\\s+${name}\\s*:\\s*u64\\s*=\\s*([0-9_]+)`).exec(raw);
  return m ? Number(m[1]!.replace(/_/g, "")) : null;
}

function reachableFns(roots: string[], byName: Map<string, RustFn[]>): Set<RustFn> {
  const seen = new Set<RustFn>();
  const queue = [...roots];
  const visitedNames = new Set<string>();
  while (queue.length) {
    const fnName = queue.shift()!;
    if (visitedNames.has(fnName)) continue;
    visitedNames.add(fnName);
    const matches = byName.get(fnName) ?? [];
    for (const fn of matches) {
      if (seen.has(fn)) continue;
      seen.add(fn);
      const syncBody = stripOffThreadAndOnceClosures(fn.body);
      for (const cm of syncBody.matchAll(/\b([a-z_][a-z0-9_]*)\s*\(/g)) {
        const callee = cm[1]!;
        if (byName.has(callee) && !visitedNames.has(callee)) queue.push(callee);
      }
    }
  }
  return seen;
}

/** Checks whether a `for` loop in `clean` emits both geometry/tris and text draws (breaks batching). */
function hasUnbatchedDrawLoop(clean: string): boolean {
  const loopRe = /\bfor\s+[^{]+\{/g;
  let m: RegExpExecArray | null;
  while ((m = loopRe.exec(clean)) !== null) {
    const open = clean.indexOf("{", m.index);
    if (open < 0) continue;
    let depth = 0;
    let close = open;
    for (let i = open; i < clean.length; i++) {
      if (clean[i] === "{") depth++;
      else if (clean[i] === "}") {
        depth--;
        if (depth === 0) {
          close = i;
          break;
        }
      }
    }
    const body = clean.slice(open, close + 1);
    const drawsGeo = /\b(draw_ping_arrow|draw_corner_brackets|fill_rect|draw_line|draw_chevron|draw_rect|draw_nine_slice|draw_textured_quad)\s*\(/.test(body);
    const drawsText = /\b(draw_styled_text|draw_text|draw_text_centered|draw_creature_taming_card)\s*\(/.test(body);
    if (drawsGeo && drawsText) return true;
  }
  return false;
}

/**
 * Blanks closures that do not run synchronously on every hot-path frame (`OnceLock::get_or_init`,
 * `std::thread::spawn`, `thread::Builder::...::spawn`) so background disk/network work and one-shot
 * boot reads never masquerade as per-frame game-thread stalls.
 */
function stripOffThreadAndOnceClosures(clean: string): string {
  const chars = clean.split("");
  const blankRange = (from: number, to: number) => {
    for (let i = from; i < Math.min(to, chars.length); i++) {
      if (chars[i] !== "\n") chars[i] = " ";
    }
  };
  const findMatchingBrace = (openIdx: number): number => {
    let depth = 0;
    for (let i = openIdx; i < chars.length; i++) {
      if (chars[i] === "{") depth++;
      else if (chars[i] === "}") {
        depth--;
        if (depth === 0) return i;
      }
    }
    return chars.length - 1;
  };
  const re = /\b(?:get_or_init|spawn)\s*\(\s*(?:move\s*)?\|[^|]*\|\s*\{/g;
  for (const m of clean.matchAll(re)) {
    const open = clean.indexOf("{", m.index!);
    if (open >= 0) blankRange(open, findMatchingBrace(open) + 1);
  }
  return chars.join("");
}

/** Checks whether a single function body performs a full `GUObjectArray` chunk sweep loop. */
function hasFullGuObjectScan(fnBody: string): boolean {
  const mentionsGuObj = /\b(guobject_array|GUObjectArray|SYM_GUOBJECT_ARRAY|ObjObjects)\b/.test(fnBody);
  if (!mentionsGuObj) return false;
  // Exclude incremental range scans (`last_num_elements` .. `num_elements`) or single-slot lookups (`GetObjectsOfClass`).
  const hasRangeLoop =
    /\bfor\s+\w+\s+in\s+0\s*\.\.\s*(?:\(\s*)?(?:num_elements|num_chunks|chunk_len|total|count)\b/.test(fnBody) ||
    /\bfor\s+\w+\s+in\s+.*<<\s*16/.test(fnBody) ||
    /\bwhile\s+[^{]*num_elements/.test(fnBody);
  const usesIncrementalCursor = /\blast_num_elements\b|\blast_uobject_num\b|\bstart_idx\b|\bcursor\b/.test(fnBody);
  const isPureSingleSlot = !hasRangeLoop && /\bget_objects_of_class\b/.test(fnBody);
  return hasRangeLoop && !usesIncrementalCursor && !isPureSingleSlot;
}

/** Returns true if every `token(` occurrence inside `fnBody` sits inside a one-shot startup guard (`if !st.done`). */
function isOneShotGuarded(fnBody: string, tokenRe: RegExp): boolean {
  const lines = fnBody.split("\n");
  let sawAny = false;
  let unguarded = false;
  for (let i = 0; i < lines.length; i++) {
    if (!tokenRe.test(lines[i]!)) continue;
    sawAny = true;
    const window = lines.slice(Math.max(0, i - 14), i + 1).join("\n");
    const oneShot =
      /\bif\s+!\s*(?:st\.)?(?:restore_done|initial_sweep_done|sweep_done|done|seeded|boot_done|ran_once)\b/.test(window) ||
      /\bif\s+full\b/.test(window) ||
      /\bstd::mem::take\b/.test(window);
    if (!oneShot) unguarded = true;
  }
  return sawAny && !unguarded;
}

/** True when a periodic scan runs on a frame-stride / timer cadence rather than every single frame. */
function isStridedSweep(fnBody: string): boolean {
  return /\b(suppression_sweep_due|SCAN_INTERVAL|last_sweep_frame|last_structure_scan|last_torch_scan|last_scan|last_refresh|Duration::from_millis)\b/.test(fnBody);
}

/** Checks if `hud/mod.rs` polls input (`wheel`) after drawing a feature it feeds (`pings`). */
function wheelPollsAfterPingsDraw(hudClean: string | null): boolean {
  if (!hudClean) return false;
  const pingsAt = hudClean.indexOf("pings::draw_on_hud");
  if (pingsAt < 0) return false;
  const pollAt = hudClean.indexOf("wheel::poll_on_hud");
  if (pollAt >= 0) return pollAt > pingsAt;
  const wheelDrawAt = hudClean.indexOf("wheel::draw_on_hud");
  return wheelDrawAt >= 0 && wheelDrawAt > pingsAt;
}

export interface AnalyzeOptions {
  root?: string;
  clientDir?: string;
  serverDir?: string;
  /** Restrict evaluation to specific feature names (used for isolated A/B proofs and changed-file checks). */
  onlyFeatures?: string[];
  mode?: "strict" | "changed" | "report";
  changedFiles?: string[];
  gpuReplayPath?: string;
}

/** Analyzes one client feature module group (pure, reusable for historical git snapshot proofs). */
export function analyzeClientFeature(
  feature: string,
  docs: { rel: string; raw: string; clean: string; fns: RustFn[] }[],
  context: { hudClean: string | null; wheelClean: string | null; livemodsClientClean: string | null; serverPingsRaw: string | null },
): FeaturePerfRow {
  const findings: PerfFinding[] = [];
  const allClean = docs.map((d) => d.clean).join("\n");
  const allRaw = docs.map((d) => d.raw).join("\n");
  const primaryRel = docs[0]?.rel ?? feature;

  const byName = new Map<string, RustFn[]>();
  for (const d of docs) {
    for (const f of d.fns) {
      const l = byName.get(f.name) ?? [];
      l.push(f);
      byName.set(f.name, l);
    }
  }

  const perFrameRoots = ["draw_on_hud", "poll_on_hud", "draw_overlay", "on_game_tick"].filter((n) => byName.has(n));
  const periodicRoots = ["tick", "tick_pending_disables", "tick_local", "tick_server"].filter((n) => byName.has(n));
  const perFrameSet = reachableFns(perFrameRoots, byName);
  const periodicSet = reachableFns(periodicRoots, byName);
  const hotSet = new Set<RustFn>([...perFrameSet, ...periodicSet]);
  const hotClean = [...hotSet].map((f) => f.body).join("\n");

  const cadence: Cadence = perFrameSet.size > 0
    ? "per-frame"
    : periodicSet.size > 0
      ? "periodic"
      : docs.some((d) => d.fns.length > 0)
        ? "event"
        : "idle";

  let gtAvgMs = 0;
  let gtSpikeMs = 0;
  let rtMs = 0;
  let gpuMs = 0;
  let inputMs: number | null = null;
  let netBps = 0;
  let netHz = 0;

  // --- 1. Full GUObjectArray scan (Ask 96 class of bug: ~75-100 ms freeze even every 60 frames!) ---
  // Check strictly per-function so an unrelated loop in the same file never smears `guobject_array`.
  const guInHot = [...hotSet].some((f) => hasFullGuObjectScan(f.body));
  const guInAnyFn = docs.some((d) => d.fns.some((f) => hasFullGuObjectScan(f.body)));
  if (guInHot) {
    const strided = [...hotSet].some((f) => isStridedSweep(f.body)) || /\bSTEADY_SUPPRESS_STRIDE\b/.test(allClean);
    const avg = strided ? 75.0 / 60.0 : 75.0;
    gtAvgMs += avg;
    gtSpikeMs = Math.max(gtSpikeMs, 75.0);
    findings.push({
      axis: "gt",
      severity: "fail",
      code: "full-guobject-scan",
      at: primaryRel,
      msg: `full GUObjectArray object-array scan in ${strided ? "periodic" : "hot"} path (~75 ms freeze per sweep; use GetObjectsOfClass or FWeakObjectPtr)`,
    });
  } else if (guInAnyFn) {
    findings.push({
      axis: "gt",
      severity: "warn",
      code: "event-guobject-scan",
      at: primaryRel,
      msg: "full GUObjectArray scan exists in an event/load-only path (~75 ms spike when invoked; never call from tick/HUD)",
    });
  } else if (/\bget_objects_of_class\b/.test(hotClean)) {
    const strided = [...hotSet].some((f) => isStridedSweep(f.body));
    gtAvgMs += strided ? 0.4 / 60.0 : 0.4;
    gtSpikeMs = Math.max(gtSpikeMs, 0.4);
  }

  // --- 2. GetAllActorsOfClass scans in hot paths ---
  const perFrameBody = [...perFrameSet].map((f) => f.body).join("\n");
  const periodicBody = [...periodicSet].map((f) => f.body).join("\n");

  const scanCost = (body: string): { cost: number; kind: string } | null => {
    if (!/\bget_all\s*\(|GetAllActorsOfClass/.test(body)) return null;
    if (/structure_class|APrimalStructure/.test(allClean)) return { cost: 4.0, kind: "APrimalStructure" };
    if (/dino_class|APrimalDinoCharacter/.test(allClean)) return { cost: 1.5, kind: "APrimalDinoCharacter" };
    if (/shooter_char_class|AShooterCharacter/.test(allClean)) return { cost: 0.15, kind: "AShooterCharacter" };
    return { cost: 0.8, kind: "AActor" };
  };

  const perFrameScan = scanCost(perFrameBody);
  // Check whether `get_all` sits strictly inside a lazy-backoff one-shot helper (`resolve_*_weak_ptr`).
  const onlyLazyWeakResolve =
    perFrameSet.size > 0 &&
    [...perFrameSet].every((f) => {
      if (!/\bget_all\s*\(|GetAllActorsOfClass/.test(f.body)) return true;
      return /\bresolve_.*weak_ptr\b/.test(f.name) && /\bnext_resolve_at\b|\bbackoff\b/.test(perFrameBody);
    });
  if (perFrameScan && !onlyLazyWeakResolve) {
    const isConditionalModal = /\bif\s+ui\.inspect\.open\b/.test(allClean);
    if (!isConditionalModal) {
      gtAvgMs += perFrameScan.cost;
      gtSpikeMs = Math.max(gtSpikeMs, perFrameScan.cost);
      findings.push({
        axis: "gt",
        severity: perFrameScan.cost >= PERF_BUDGETS.gtAvgMs ? "fail" : "warn",
        code: "per-frame-actor-scan",
        at: primaryRel,
        msg: `GetAllActorsOfClass(${perFrameScan.kind}) reachable every frame (~${perFrameScan.cost.toFixed(2)} ms/frame; cache FWeakObjectPtr once instead)`,
      });
    } else {
      gtAvgMs += 0.05;
      gtSpikeMs = Math.max(gtSpikeMs, perFrameScan.cost);
    }
  } else if (perFrameScan && onlyLazyWeakResolve) {
    // One-shot remote resolve with exponential backoff: 0 steady per-frame scan!
    gtAvgMs += 0.04;
    gtSpikeMs = Math.max(gtSpikeMs, 0.5);
  } else {
    const pScan = scanCost(periodicBody);
    if (pScan) {
      const strided = isStridedSweep(periodicBody) || /\bSCAN_INTERVAL\b|\bTORCH_SCAN_INTERVAL\b/.test(allClean);
      const divisor = strided ? 15 : 1; // ~250 ms at 60 FPS = 15 frames
      gtAvgMs += pScan.cost / divisor;
      gtSpikeMs = Math.max(gtSpikeMs, pScan.cost);
      if (pScan.cost > PERF_BUDGETS.gtSpikeMs * 0.99 || pScan.cost / divisor >= PERF_BUDGETS.gtAvgMs) {
        findings.push({
          axis: "gt",
          severity: pScan.cost >= PERF_BUDGETS.gtSpikeMs ? "fail" : "warn",
          code: "periodic-actor-scan",
          at: primaryRel,
          msg: `periodic GetAllActorsOfClass(${pScan.kind}) spike ~${pScan.cost.toFixed(1)} ms (budget ${PERF_BUDGETS.gtSpikeMs.toFixed(1)} ms)`,
        });
      }
    }
  }

  // --- 3. Uncached FName::ToString / FMemory::Free loops in hot paths ---
  for (const fn of hotSet) {
    const readsFname = /\b(read_fname|fname_string|name_to_string)\b/.test(fn.body);
    const hasLoop = /\bfor\s+/.test(fn.body);
    const hasCache = /\bCACHE\b|fetched_at|TTL_MS/.test(fn.body);
    if (readsFname && hasLoop && !hasCache && perFrameSet.has(fn)) {
      gtAvgMs += 0.5;
      gtSpikeMs = Math.max(gtSpikeMs, 0.5);
      findings.push({
        axis: "gt",
        severity: "fail",
        code: "uncached-fname-loop",
        at: `${primaryRel}:${fn.startLine}`,
        msg: `${fn.name}() calls FName::ToString/FMemory::Free inside a per-frame loop without caching (~0.5 ms/frame)`,
      });
    } else if (readsFname && hasLoop && !hasCache && periodicSet.has(fn)) {
      gtAvgMs += 0.12;
      gtSpikeMs = Math.max(gtSpikeMs, 0.45);
    }
  }

  // --- 4. Duplicate uncached gate checks inside wheel / HUD callers ---
  const wheelBlockedCalls = countMatches(perFrameBody, /\b(?:wheel_blocked|ammo_wheel_blocked|reload_key_vk)\s*\(/);
  if (wheelBlockedCalls >= 2) {
    const pingsCachesGate =
      /\bFRAME_GATE_CACHE\b/.test(allClean) ||
      (feature === "wheel" && context.hudClean !== null && context.wheelClean !== null && /\bACTION_MAPPINGS_CACHE\b/.test(allRaw));
    const hasGlobalActionCache = /\bACTION_MAPPINGS_CACHE\b/.test(allClean);
    if (!hasGlobalActionCache && !pingsCachesGate && feature === "wheel") {
      // Measured in context by caller via `externalPingsUncached` (set below).
    }
  }

  // --- 5. Synchronous file I/O in per-frame or periodic paths (ignoring off-thread spawns & OnceLock boot reads) ---
  for (const fn of hotSet) {
    const gtBody = stripOffThreadAndOnceClosures(fn.body);
    if (/\b(OpenOptions|std::fs::read|std::fs::write|File::create|File::open)\b/.test(gtBody)) {
      const mtimeThrottled = /\bPOLL_MS\b/.test(gtBody) && /\bmtime\b/.test(gtBody);
      const guarded =
        /\b(dirty|changed|once|OnceLock|last_save|persist|pending_save|st\.done|!st\.done)\b/.test(gtBody) ||
        isOneShotGuarded(gtBody, /\b(OpenOptions|std::fs::read|std::fs::write|File::create|File::open)\b/);
      if (mtimeThrottled) {
        gtAvgMs += 0.01;
        gtSpikeMs = Math.max(gtSpikeMs, 0.4);
        findings.push({
          axis: "gt",
          severity: "warn",
          code: "sync-mtime-poll",
          at: `${primaryRel}:${fn.startLine}`,
          msg: `${fn.name}() polls file mtime on game thread (throttled by POLL_MS; move to watcher thread if AV stalls appear)`,
        });
      } else if (!guarded) {
        gtAvgMs += perFrameSet.has(fn) ? 0.5 : 0.1;
        gtSpikeMs = Math.max(gtSpikeMs, 5.0);
        findings.push({
          axis: "gt",
          severity: "fail",
          code: "sync-io-hot-path",
          at: `${primaryRel}:${fn.startLine}`,
          msg: `${fn.name}() performs unguarded synchronous file I/O in a ${perFrameSet.has(fn) ? "per-frame" : "periodic"} path (disk/AV hitch risk ~5 ms+)`,
        });
      }
    }
  }

  // --- 6. Input-to-screen latency (detects waiting for server RTT, release-wait, poll-after-draw) ---
  const isInteractivePingLike =
    /\b(resolve_middle_action|capture_crosshair|PENDING_QUICK_PING|begin_local_preview|commit_local_preview)\b/.test(allClean);
  if (isInteractivePingLike) {
    let lat = 8.3; // best case: same-frame draw at 120 FPS (16.7 ms worst at 60 FPS)
    const hasOptimisticLocal = /\b(begin_local_preview|build_optimistic_entry|LOCAL_PING_ID_BIT)\b/.test(allClean);
    const sendsBeforeLocalDraw =
      !hasOptimisticLocal && /\bsend\s*\(/.test(allClean) && /\bon_message\s*\(/.test(allClean);
    if (sendsBeforeLocalDraw) {
      lat += 99; // Measured median RTT from Jon's log (63 paired pings: p50=101 ms, p95=323 ms)
      findings.push({
        axis: "input",
        severity: "fail",
        code: "input-waits-for-rtt",
        at: primaryRel,
        msg: "own ping waits for server round-trip before drawing locally (+99 ms median, +323 ms p95; add optimistic local draw)",
      });
    }
    const waitsForReleaseOnly =
      feature === "wheel" &&
      /\bHoldEvent::Tap\b/.test(allClean) &&
      !/\bbegin_local_preview\b/.test(allClean);
    if (waitsForReleaseOnly) {
      lat += 140; // Typical quick-click press-to-release duration before ping even starts
      findings.push({
        axis: "input",
        severity: "fail",
        code: "input-waits-for-release",
        at: primaryRel,
        msg: "quick click waits for button release before showing anything (+80–250 ms dead time; show local preview on press-down)",
      });
    }
    if ((feature === "pings" || feature === "wheel") && wheelPollsAfterPingsDraw(context.hudClean)) {
      lat += 16.7; // 1 extra frame at 60 FPS
      findings.push({
        axis: "input",
        severity: "fail",
        code: "poll-after-draw",
        at: "ark-render/crates/ark-render/src/hud/mod.rs",
        msg: "wheel input is polled AFTER pings::draw_on_hud (+1 frame = +16.7 ms lag at 60 FPS)",
      });
    }
    inputMs = Number(lat.toFixed(1));
  }

  // --- 7. Render thread cost & batching ---
  const textCalls = countMatches(allClean, /\b(draw_styled_text|draw_text|draw_text_centered)\s*\(/);
  const measureCalls = countMatches(allClean, /\b(measure_text|text_size)\s*\(/);
  const geoCalls = countMatches(allClean, /\b(draw_ping_arrow|draw_corner_brackets|fill_rect|draw_line|draw_chevron|draw_nine_slice|draw_textured_quad|draw_beam)\s*\(/);
  if (perFrameSet.size > 0 && (textCalls > 0 || geoCalls > 0)) {
    const unbatched = hasUnbatchedDrawLoop(allClean);
    rtMs += textCalls * 0.015 + measureCalls * 0.025 + geoCalls * 0.008 + (unbatched ? 0.45 : 0);
    if (unbatched) {
      findings.push({
        axis: "rt",
        severity: "fail",
        code: "unbatched-draw-loop",
        at: primaryRel,
        msg: "geometry + text interleaved inside one draw loop (breaks FCanvas batching: N draw calls instead of 1; emit geometry pass first)",
      });
    }
  }
  // `map` renders world waypoints + ESP + minimap + full map + activity pill.
  if (/\bsubmit_draw_list\s*\(/.test(perFrameBody) && rtMs < 0.05) {
    rtMs += 0.05;
  }

  // --- 8. GPU extra passes & overdraw ---
  if (/\bSetRenderCustomDepth|set_render_custom_depth|apply_custom_depth_outline\b/.test(allClean)) {
    const capped = /\bMAX_CUSTOM_DEPTH_OUTLINES\b/.test(allClean);
    gpuMs += capped ? 0.55 : 1.6;
    if (!capped) {
      findings.push({
        axis: "gpu",
        severity: "fail",
        code: "uncapped-custom-depth",
        at: primaryRel,
        msg: "CustomDepth 3D outline has no cap (triggers full-screen pass + extra skinned draw call per entity in crowded bases)",
      });
    }
  }
  if (/\bPreview3DHost|tick_inspect_3d_preview\b/.test(perFrameBody)) {
    gpuMs += 0.1; // 0 when closed, ~1.5 ms while Inspect 3D preview is open (warn only)
    findings.push({
      axis: "gpu",
      severity: "warn",
      code: "modal-3d-capture",
      at: primaryRel,
      msg: "live 3D preview scene renders an extra 3D pass while the Inspect modal is open",
    });
  }
  if (/ArkUiTex::CircleGlow/.test(allClean)) {
    gpuMs += 0.6;
    findings.push({
      axis: "gpu",
      severity: "warn",
      code: "circle-glow-overdraw",
      at: primaryRel,
      msg: "emits CircleGlow bloom texture (high alpha overdraw)",
    });
  }
  if (/\bTORCH_RADIUS_MULT\b|\bSetAttenuationRadius\b/.test(allClean)) {
    gpuMs += 0.45;
  }

  // --- 9. Client-side view of paired server ping stream cost (when evaluating pings) ---
  if (feature === "pings" && context.serverPingsRaw) {
    const intervalMs = extractConstU64(context.serverPingsRaw, "CREATURE_UPDATE_INTERVAL_MS");
    if (intervalMs && intervalMs > 0) {
      netHz = Number((1000 / intervalMs).toFixed(1));
      netBps = Math.round(125 * netHz); // ~125 B per extended creature ping string
      if (netHz > PERF_BUDGETS.netHz || netBps > PERF_BUDGETS.netBpsPerPlayer) {
        findings.push({
          axis: "net",
          severity: "fail",
          code: "high-wire-refresh-rate",
          at: "ark-render/crates/livemods/src/pings.rs",
          msg: `creature ping broadcasts ~${netBps} B/s/player at ${netHz} Hz (budget ${PERF_BUDGETS.netBpsPerPlayer} B/s, ${PERF_BUDGETS.netHz} Hz; rely on client FWeakObjectPtr)`,
        });
      }
    }
  }

  if (gtAvgMs > PERF_BUDGETS.gtAvgMs && !findings.some((f) => f.axis === "gt" && f.severity === "fail")) {
    findings.push({
      axis: "gt",
      severity: "fail",
      code: "gt-budget",
      at: primaryRel,
      msg: `game-thread cost ${gtAvgMs.toFixed(2)} ms/frame > ${PERF_BUDGETS.gtAvgMs.toFixed(2)} ms budget`,
    });
  }
  if (gtSpikeMs > PERF_BUDGETS.gtSpikeMs && cadence !== "event" && !findings.some((f) => f.axis === "gt" && f.severity === "fail")) {
    findings.push({
      axis: "gt",
      severity: "fail",
      code: "gt-spike-budget",
      at: primaryRel,
      msg: `worst game-thread spike ${gtSpikeMs.toFixed(1)} ms > ${PERF_BUDGETS.gtSpikeMs.toFixed(1)} ms budget`,
    });
  }
  if (rtMs > PERF_BUDGETS.rtMs && !findings.some((f) => f.axis === "rt" && f.severity === "fail")) {
    findings.push({
      axis: "rt",
      severity: "fail",
      code: "rt-budget",
      at: primaryRel,
      msg: `render-thread cost ${rtMs.toFixed(2)} ms/frame > ${PERF_BUDGETS.rtMs.toFixed(2)} ms budget`,
    });
  }
  if (gpuMs > PERF_BUDGETS.gpuMs && !findings.some((f) => f.axis === "gpu" && f.severity === "fail")) {
    findings.push({
      axis: "gpu",
      severity: "fail",
      code: "gpu-budget",
      at: primaryRel,
      msg: `GPU cost ${gpuMs.toFixed(2)} ms/frame > ${PERF_BUDGETS.gpuMs.toFixed(2)} ms budget`,
    });
  }

  const failCount = findings.filter((f) => f.severity === "fail").length;
  const score =
    (inputMs ?? 0) * 0.25 +
    gtAvgMs * 10 +
    gtSpikeMs * 1.5 +
    rtMs * 8 +
    gpuMs * 8 +
    netBps * 0.01;

  return {
    feature,
    side: "client",
    cadence,
    inputMs,
    gtAvgMs: Number(gtAvgMs.toFixed(2)),
    gtSpikeMs: Number(gtSpikeMs.toFixed(2)),
    rtMs: Number(rtMs.toFixed(2)),
    gpuMs: Number(gpuMs.toFixed(2)),
    srvAvgMs: 0,
    srvSpikeMs: 0,
    netBps,
    netHz,
    score: Number(score.toFixed(1)),
    ok: failCount === 0,
    findings,
    files: docs.map((d) => d.rel),
  };
}

/** Analyzes one server (`livemods`) feature module group. */
export function analyzeServerFeature(
  feature: string,
  docs: { rel: string; raw: string; clean: string; fns: RustFn[] }[],
): FeaturePerfRow {
  const findings: PerfFinding[] = [];
  const allClean = docs.map((d) => d.clean).join("\n");
  const allRaw = docs.map((d) => d.raw).join("\n");
  const primaryRel = docs[0]?.rel ?? feature;

  const byName = new Map<string, RustFn[]>();
  for (const d of docs) {
    for (const f of d.fns) {
      const l = byName.get(f.name) ?? [];
      l.push(f);
      byName.set(f.name, l);
    }
  }
  const tickSet = reachableFns(["tick", "frame", "settle_if_waiting", "step"], byName);
  const cmdSet = reachableFns(["client_command"], byName);
  const tickBody = [...tickSet].map((f) => f.body).join("\n");
  const cmdBody = [...cmdSet].map((f) => f.body).join("\n");
  const cadence: Cadence = tickSet.size > 0 ? "periodic" : cmdSet.size > 0 ? "event" : "idle";

  let srvAvgMs = 0;
  let srvSpikeMs = 0;
  let netBps = 0;
  let netHz = 0;

  // Full-world actor walks inside `tick()` (100 ms pass!) vs sliced vs one-shot startup guard vs one-shot command.
  const scanRe = /\b(for_each_actor|for_each_actor_while|collect_valid_actors)\s*\(/;
  const tickScanFns = [...tickSet].filter((f) => scanRe.test(f.body));
  const tickFullWalk = tickScanFns.length > 0;
  const tickOnlyOneShot = tickFullWalk && tickScanFns.every((f) => isOneShotGuarded(f.body, scanRe));
  const tickSliced = /\bfor_each_actor_slice\s*\(/.test(tickBody);
  if (tickFullWalk && !tickSliced && !tickOnlyOneShot) {
    srvAvgMs += 1.2;
    srvSpikeMs = Math.max(srvSpikeMs, 8.0);
    findings.push({
      axis: "server",
      severity: "fail",
      code: "server-full-world-scan",
      at: primaryRel,
      msg: "full-world actor scan reachable from server tick() (~8 ms spike on populated map; use for_each_actor_slice or WeakPtr cache)",
    });
  } else if (tickOnlyOneShot) {
    srvAvgMs += 0.02;
    srvSpikeMs = Math.max(srvSpikeMs, 2.5);
    findings.push({
      axis: "server",
      severity: "warn",
      code: "server-startup-world-scan",
      at: primaryRel,
      msg: "one-shot startup actor scan inside tick() (guarded after initial sweep)",
    });
  } else if (tickSliced) {
    srvAvgMs += 0.15;
    srvSpikeMs = Math.max(srvSpikeMs, 0.5);
  }
  if (/\b(for_each_actor|for_each_actor_while)\s*\(/.test(cmdBody) && !tickFullWalk) {
    srvSpikeMs = Math.max(srvSpikeMs, 2.5);
    findings.push({
      axis: "server",
      severity: "warn",
      code: "server-cmd-world-scan",
      at: primaryRel,
      msg: "client_command scans world actors (runs once per command; consider per-class index if called frequently)",
    });
  }

  // Un-gated file I/O inside periodic server tick.
  if (/\b(read_to_string|std::fs::read|std::fs::write|OpenOptions)\b/.test(tickBody)) {
    const gated = /\bch\.has\b|\bfile_mtime\b|\bDirWatch\b|\blast_poll\b|\bINTERVAL\b|\bDuration::from_secs\b/.test(tickBody);
    if (!gated) {
      srvAvgMs += 0.3;
      srvSpikeMs = Math.max(srvSpikeMs, 2.0);
      findings.push({
        axis: "server",
        severity: "warn",
        code: "server-ungated-io",
        at: primaryRel,
        msg: "file I/O inside 100 ms server pass() without DirWatch/ch.has() gating",
      });
    }
  }

  // Network streaming cadence (e.g. `CREATURE_UPDATE_INTERVAL_MS` or broadcast inside tick).
  const intervalMs = extractConstU64(allRaw, "CREATURE_UPDATE_INTERVAL_MS");
  if (intervalMs && intervalMs > 0) {
    netHz = Number((1000 / intervalMs).toFixed(1));
    netBps = Math.round(125 * netHz);
    if (netHz > PERF_BUDGETS.netHz || netBps > PERF_BUDGETS.netBpsPerPlayer) {
      findings.push({
        axis: "net",
        severity: "fail",
        code: "high-wire-refresh-rate",
        at: primaryRel,
        msg: `server broadcasts ~${netBps} B/s/player at ${netHz} Hz (budget ${PERF_BUDGETS.netBpsPerPlayer} B/s, ${PERF_BUDGETS.netHz} Hz)`,
      });
    }
  } else if (/\bplayers::send\s*\(/.test(tickBody)) {
    const throttled =
      /\bDuration::from_(?:secs|millis)\b|\bINTERVAL\b|\b_MS\b|\bshould_sync\b|\bdirty\b|\bchanged\b|\bexpire\b|\bsynced\.insert\b|\btold\.contains\b|\bsent\.contains\b|\bannounced\.contains\b|\bHashSet\b/.test(allClean);
    if (!throttled) {
      netHz = 10;
      netBps = 640;
      findings.push({
        axis: "net",
        severity: "fail",
        code: "server-unthrottled-send",
        at: primaryRel,
        msg: "players::send() inside server tick() without visible change-gate or rate limit (~10 Hz)",
      });
    } else {
      netHz = 1;
      netBps = 96;
    }
  }

  const failCount = findings.filter((f) => f.severity === "fail").length;
  const score = srvAvgMs * 10 + srvSpikeMs * 2 + netBps * 0.015;
  return {
    feature,
    side: "server",
    cadence,
    inputMs: null,
    gtAvgMs: 0,
    gtSpikeMs: 0,
    rtMs: 0,
    gpuMs: 0,
    srvAvgMs: Number(srvAvgMs.toFixed(2)),
    srvSpikeMs: Number(srvSpikeMs.toFixed(2)),
    netBps,
    netHz,
    score: Number(score.toFixed(1)),
    ok: failCount === 0,
    findings,
    files: docs.map((d) => d.rel),
  };
}

/** Runs the full performance gate across client (`ark-render`) and server (`livemods`) features. */
export function runModPerf(opts: AnalyzeOptions = {}): PerfReport {
  const t0 = performance.now();
  const baseRoot = opts.root ?? defaultRoot;
  const clientDir = opts.clientDir ?? path.join(baseRoot, "ark-render/crates/ark-render/src");
  const serverDir = opts.serverDir ?? path.join(baseRoot, "ark-render/crates/livemods/src");
  const mode = opts.mode ?? "report";
  const only = opts.onlyFeatures?.length ? new Set(opts.onlyFeatures) : null;

  const clientGroups = groupByFeature(clientDir);
  const serverGroups = groupByFeature(serverDir);

  const hudFile = path.join(clientDir, "hud/mod.rs");
  const hudClean = existsSync(hudFile) ? stripTestCode(stripCommentsAndStrings(readFileSync(hudFile, "utf8"))) : null;
  const wheelFile = path.join(clientDir, "wheel/mod.rs");
  const wheelClean = existsSync(wheelFile) ? stripTestCode(stripCommentsAndStrings(readFileSync(wheelFile, "utf8"))) : null;
  const lmFile = path.join(clientDir, "livemods.rs");
  const livemodsClientClean = existsSync(lmFile) ? stripTestCode(stripCommentsAndStrings(readFileSync(lmFile, "utf8"))) : null;
  const srvPingsFile = path.join(serverDir, "pings.rs");
  const serverPingsRaw = existsSync(srvPingsFile) ? readFileSync(srvPingsFile, "utf8") : null;

  const features: FeaturePerfRow[] = [];

  for (const [name, files] of clientGroups) {
    if (only && !only.has(name) && !only.has(`client:${name}`)) continue;
    const docs = readGroup(files, baseRoot);
    const row = analyzeClientFeature(name, docs, { hudClean, wheelClean, livemodsClientClean, serverPingsRaw });
    // Cross-module check: `wheel` calling `pings::wheel_blocked` / `reload_key_vk` when `pings` lacks caching.
    if (name === "wheel") {
      const pingsFile = path.join(clientDir, "pings.rs");
      if (existsSync(pingsFile)) {
        const pClean = stripTestCode(stripCommentsAndStrings(readFileSync(pingsFile, "utf8")));
        const wheelCalls = wheelClean ? countMatches(wheelClean, /\b(?:wheel_blocked|ammo_wheel_blocked|reload_key_vk)\s*\(/) : 0;
        if (wheelCalls >= 2 && !/\bACTION_MAPPINGS_CACHE\b/.test(pClean)) {
          row.gtAvgMs = Number((row.gtAvgMs + 1.0).toFixed(2));
          row.gtSpikeMs = Number(Math.max(row.gtSpikeMs, 1.0).toFixed(2));
          row.findings.push({
            axis: "gt",
            severity: "fail",
            code: "uncached-cross-module-input-map",
            at: "ark-render/crates/ark-render/src/wheel/mod.rs",
            msg: `calls pings::wheel_blocked/reload_key_vk ${wheelCalls}× per frame while pings.rs lacks ACTION_MAPPINGS_CACHE (~1.0 ms/frame)`,
          });
          row.ok = false;
          row.score = Number((row.score + 11.5).toFixed(1));
        }
      }
    }
    features.push(row);
  }

  for (const [name, files] of serverGroups) {
    if (only && !only.has(name) && !only.has(`server:${name}`)) continue;
    const docs = readGroup(files, baseRoot);
    features.push(analyzeServerFeature(name, docs));
  }

  // Worst first!
  features.sort((a, b) => Number(a.ok) - Number(b.ok) || b.score - a.score || a.feature.localeCompare(b.feature));

  // Optional real GPU frame replay hook (Ask 96).
  let gpuReplay: string | null = null;
  if (opts.gpuReplayPath && existsSync(opts.gpuReplayPath)) {
    const exe = path.join(baseRoot, "tools/frame-replay/bin/frame-replay.exe");
    if (existsSync(exe)) {
      const r = Bun.spawnSync([exe, opts.gpuReplayPath, "--runs", "5"], { stdout: "pipe", stderr: "pipe" });
      gpuReplay = r.exitCode === 0 ? new TextDecoder().decode(r.stdout).trim().split("\n").slice(0, 4).join(" | ") : `exit ${r.exitCode}`;
    } else {
      gpuReplay = "frame-replay binary not built";
    }
  }

  let checked: FeaturePerfRow[] = features;
  if (mode === "changed" && opts.changedFiles?.length) {
    const touched = new Set(opts.changedFiles.map((f) => f.replace(/\\/g, "/")));
    checked = features.filter((f) => f.files.some((rel) => touched.has(rel)));
  }

  const failed = mode === "report" ? [] : checked.filter((f) => !f.ok).map((f) => `${f.side}:${f.feature}`);
  return {
    ok: failed.length === 0,
    mode,
    ms: Math.round(performance.now() - t0),
    modelNote: "static call-graph + calibrated cost model (grounded in Jon's log: mod_disable 74.93 ms, ping RTT 99 ms p50)",
    gpuReplay,
    features,
    failed,
  };
}

export function formatPerfTable(report: PerfReport): string {
  const lines: string[] = [];
  lines.push(
    `${"st".padEnd(4)} ${"feature".padEnd(22)} ${"side".padEnd(6)} ${"cadence".padEnd(9)} ${"in(ms)".padStart(6)} ${"gtAvg".padStart(6)} ${"gtSpk".padStart(6)} ${"rt".padStart(5)} ${"gpu".padStart(5)} ${"srv".padStart(5)} ${"srvSp".padStart(6)} ${"netB/s".padStart(6)}`,
  );
  for (const r of report.features) {
    const st = r.ok ? "ok  " : "FAIL";
    const inp = r.inputMs === null ? "-" : r.inputMs.toFixed(0);
    lines.push(
      `${st} ${r.feature.padEnd(22)} ${r.side.padEnd(6)} ${r.cadence.padEnd(9)} ${inp.padStart(6)} ${r.gtAvgMs.toFixed(2).padStart(6)} ${r.gtSpikeMs.toFixed(1).padStart(6)} ${r.rtMs.toFixed(2).padStart(5)} ${r.gpuMs.toFixed(2).padStart(5)} ${r.srvAvgMs.toFixed(2).padStart(5)} ${r.srvSpikeMs.toFixed(1).padStart(6)} ${String(r.netBps).padStart(6)}`,
    );
    for (const f of r.findings.filter((x) => x.severity === "fail")) {
      lines.push(`     ! [${f.axis}/${f.code}] ${f.msg}`);
    }
  }
  const failingTotal = report.features.filter((f) => !f.ok).length;
  lines.push(
    `mod perf (${report.mode}): ${report.ok ? "PASS" : `FAIL (${report.failed.join(", ")})`} — ${report.features.length} features ranked worst-first (${failingTotal} over budget) in ${report.ms} ms — ${report.modelNote}`,
  );
  if (report.gpuReplay) lines.push(`gpu-replay: ${report.gpuReplay}`);
  return lines.join("\n");
}

if (import.meta.main) {
  const args = process.argv.slice(2);
  const json = wantsJson(args);
  const strict = args.includes("--strict");
  const mode = strict ? "strict" : args.includes("--changed") ? "changed" : "report";
  const only = flagValue(args, "--feature")?.split(",").map((s) => s.trim()).filter(Boolean);
  const clientDir = flagValue(args, "--client-dir");
  const serverDir = flagValue(args, "--server-dir");
  const gpuReplayPath = flagValue(args, "--gpu-replay");
  const changedFiles = mode === "changed" ? (flagValue(args, "--files")?.split(",").filter(Boolean) ?? []) : [];
  const report = runModPerf({
    mode,
    onlyFeatures: only,
    clientDir: clientDir && existsSync(clientDir) ? clientDir : undefined,
    serverDir: serverDir && existsSync(serverDir) ? serverDir : undefined,
    gpuReplayPath,
    changedFiles,
  });
  if (json) console.log(JSON.stringify(report, null, 2));
  else console.log(formatPerfTable(report));
  process.exit(report.ok ? 0 : 1);
}
