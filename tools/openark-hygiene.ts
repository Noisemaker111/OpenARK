// openark-hygiene.ts — fail-closed doc-drift + module line-limit gate (Stage U1).
// Two invariants: (a) no banned stale phrases in the living AGENTS/README/STATE
// docs, (b) no .rs/.ts file over HYGIENE_MAX_LINES inside enforced module dirs
// or enforced tool files. Split out of openark.ts (<= 1,000-line standard).
import { existsSync, readFileSync, readdirSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { commandError, wantsJson } from "./openark-shared";

export const HYGIENE_MAX_LINES = 1000;

export const HYGIENE_DOC_FILES = [
  "README.md",
  "AGENTS.md",
  "STATE.md",
  "asa-render/AGENTS.md",
  "asa-render/README.md",
  "ark-render/AGENTS.md",
  "ark-render/README.md",
] as const;

export const BANNED_DOC_PHRASES = [
  "Deleted legacy renderer",
  "live.wgsl / wgpu simulator crates were removed",
  "pass-by-pass Vulkan proof",
  "real-shader Vulkan path above is the only renderer",
  "never enforce arbitrary line-count caps",
] as const;

export const HYGIENE_ENFORCED_DIRS = [
  "asa-render/crates/ark-ue-bridge/src/live_mesh/nanite",
  "asa-render/crates/ark-ue-bridge/src/live_mesh/landscape",
  "asa-render/crates/ark-renderer-host/src/live/cache_tex",
] as const;

export const HYGIENE_ENFORCED_FILES = [
  "tools/openark.ts",
  "tools/check.ts",
  "tools/openark-ops.ts",
  "tools/openark-shared.ts",
  "tools/openark-hygiene.ts",
  "tools/openark-handoff.ts",
] as const;

export interface HygieneCheck {
  id: string;
  ok: boolean;
  detail: string;
}

export interface HygieneReport {
  ok: boolean;
  checks: HygieneCheck[];
  violations: string[];
}

function walkFiles(dir: string): string[] {
  const out: string[] = [];
  let entries: ReturnType<typeof readdirSync>;
  try {
    entries = readdirSync(dir, { withFileTypes: true });
  } catch {
    return out;
  }
  for (const e of entries) {
    const p = path.join(dir, e.name);
    if (e.isDirectory()) out.push(...walkFiles(p));
    else if (e.isFile()) out.push(p);
  }
  return out.sort();
}

export function countLines(text: string): number {
  return text.split(/\r?\n/).length;
}

/**
 * Pure-ish fail-closed lint: injectable exists/readFile/walk for tests.
 * Missing scanned docs and missing enforced files FAIL; enforced module
 * directories that do not exist yet are skipped (parallel Stage U1 tracks
 * land them later) — `generated/` SDK files are always skipped.
 */
export function checkHygiene(root: string, opts: {
  exists?: (p: string) => boolean;
  readFile?: (p: string) => string;
  walk?: (dir: string) => string[];
} = {}): HygieneReport {
  const exists = opts.exists ?? existsSync;
  const readFile = opts.readFile ?? ((p: string) => readFileSync(p, "utf8"));
  const walk = opts.walk ?? walkFiles;
  const checks: HygieneCheck[] = [];
  const add = (id: string, ok: boolean, detail: string) => checks.push({ id, ok, detail });
  const rel = (p: string) => path.relative(root, p).replace(/\\/g, "/");

  for (const doc of HYGIENE_DOC_FILES) {
    const p = path.join(root, doc);
    if (!exists(p)) {
      add(`doc-drift:${doc}`, false, `missing scanned doc ${doc}`);
      continue;
    }
    let text = "";
    try {
      text = readFile(p);
    } catch {
      add(`doc-drift:${doc}`, false, `unreadable scanned doc ${doc}`);
      continue;
    }
    const hits = BANNED_DOC_PHRASES.filter((s) => text.includes(s));
    add(
      `doc-drift:${doc}`,
      hits.length === 0,
      hits.length === 0 ? `${doc} free of banned stale phrases` : `${doc} contains banned stale phrase(s): ${hits.join("; ")}`,
    );
  }

  const checkFile = (p: string, id: string) => {
    let text = "";
    try {
      text = readFile(p);
    } catch {
      add(id, false, `unreadable enforced file ${rel(p)}`);
      return;
    }
    const n = countLines(text);
    add(id, n <= HYGIENE_MAX_LINES, n <= HYGIENE_MAX_LINES ? `${rel(p)}: ${n} lines <= ${HYGIENE_MAX_LINES}` : `${rel(p)}: ${n} lines exceeds ${HYGIENE_MAX_LINES}-line limit`);
  };

  for (const f of HYGIENE_ENFORCED_FILES) {
    const p = path.join(root, f);
    if (!exists(p)) add(`line-limit:${f}`, false, `missing enforced file ${f}`);
    else checkFile(p, `line-limit:${f}`);
  }

  for (const dir of HYGIENE_ENFORCED_DIRS) {
    const abs = path.join(root, dir);
    if (!exists(abs)) {
      add(`line-limit-dir:${dir}`, true, `${dir} not present yet (skipped)`);
      continue;
    }
    const files = walk(abs).filter((f) => /\.(rs|ts)$/.test(f) && !f.replace(/\\/g, "/").includes("/generated/"));
    if (!files.length) {
      add(`line-limit-dir:${dir}`, true, `${dir}: no .rs/.ts files yet`);
      continue;
    }
    for (const f of files) checkFile(f, `line-limit:${rel(f)}`);
  }

  const violations = checks.filter((c) => !c.ok).map((c) => `${c.id}: ${c.detail}`);
  return { ok: violations.length === 0, checks, violations };
}

export async function cmdHygieneCheck(args: string[]): Promise<number> {
  const json = wantsJson(args);
  for (const arg of args) {
    if (arg !== "--json") return commandError(`hygiene-check: unexpected argument "${arg}"`, json);
  }
  const root = fileURLToPath(new URL("../", import.meta.url));
  const report = checkHygiene(root);
  if (json) {
    console.log(JSON.stringify(report, null, 1));
  } else if (report.ok) {
    console.log("HYGIENE-CHECK PASS");
    for (const c of report.checks) console.log(`  ok ${c.id}: ${c.detail}`);
  } else {
    for (const c of report.checks) console.log(`  ${c.ok ? "ok" : "VIOLATION"} ${c.id}: ${c.detail}`);
    console.log("HYGIENE-CHECK FAIL");
  }
  return report.ok ? 0 : 1;
}
