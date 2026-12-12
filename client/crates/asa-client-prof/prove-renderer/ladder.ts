// prove-renderer pass ladder: progressive ShadowVerify rungs (Stage U2.4 untangle).
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import path from "node:path";
import { Failure } from "../../../../asa-render/lib/run";
import { formatCrashBreadcrumbDiagnosis, parseCrashBreadcrumb } from "./breadcrumb";
import type {
  PassLadderReceipt, PassLadderRung, PassLadderRungExecutorResult, PassLadderRungResult,
} from "./types";

function oneLine(text: string): string {
  return text.replace(/\r?\n/g, " ").replace(/\s+/g, " ").trim();
}

/**
 * Runs pass-ladder rungs in order via the injected executor, stopping immediately
 * on the first failing rung (executor throw counts as failure). Always writes the
 * single structured receipt to `outPath` when given; never throws for a rung failure.
 */
export function runPassLadder(opts: {
  rungs: PassLadderRung[];
  runRung: (rung: PassLadderRung) => PassLadderRungExecutorResult;
  outPath?: string;
}): PassLadderReceipt {
  const results: PassLadderRungResult[] = [];
  let failedRung: string | null = null;
  for (const rung of opts.rungs) {
    let outcome: PassLadderRungExecutorResult;
    try {
      outcome = opts.runRung(rung);
    } catch (err) {
      outcome = { passed: false, diagnosis: oneLine(err instanceof Error ? err.message : String(err)) };
    }
    const crashBreadcrumb = typeof outcome.crashBreadcrumb === "string"
      ? (outcome.crashBreadcrumb.trim() ? parseCrashBreadcrumb(outcome.crashBreadcrumb) : null)
      : (outcome.crashBreadcrumb ?? null);
    const exitCode = outcome.exitCode ?? null;
    let diagnosis = oneLine(outcome.diagnosis ?? "");
    if (!diagnosis) {
      diagnosis = outcome.passed
        ? `${rung.label}: passed`
        : formatCrashBreadcrumbDiagnosis(crashBreadcrumb, exitCode);
    }
    // Pre-launch failure (non-zero exit, no breadcrumb): surface the child's
    // FAIL/Error/missing/Win32 log tail directly instead of a bare
    // "crash breadcrumb: missing" line agents must chase through .runs/.
    if (!outcome.passed && !crashBreadcrumb) {
      let childLogText = outcome.childLog;
      if (!childLogText && outcome.childLogPath) {
        try { childLogText = readFileSync(outcome.childLogPath, "utf8"); } catch { childLogText = undefined; }
      }
      if (childLogText) {
        const tail = summarizeChildLogForDiagnosis(childLogText);
        if (tail && !diagnosis.includes(tail)) diagnosis = `${diagnosis} | child.log: ${tail}`;
      }
    }
    diagnosis = oneLine(diagnosis);
    results.push({
      ...rung,
      passed: outcome.passed,
      exitCode,
      diagnosis,
      crashBreadcrumb,
      ...(outcome.summary ? { summary: outcome.summary } : {}),
    });
    if (!outcome.passed) {
      failedRung = rung.label;
      break;
    }
  }
  const receipt: PassLadderReceipt = {
    schema_version: 1,
    mode: "pass-ladder",
    fps: 60,
    passed: failedRung === null && results.length === opts.rungs.length,
    failedRung,
    totalRungs: opts.rungs.length,
    completedRungs: results.length,
    rungs: results,
  };
  if (opts.outPath) {
    mkdirSync(path.dirname(path.resolve(opts.outPath)), { recursive: true });
    writeFileSync(opts.outPath, `${JSON.stringify(receipt, null, 2)}\n`);
  }
  return receipt;
}

/** Throws (unless `allowLintFail`) with the 1-line breadcrumb diagnosis on ladder failure. */
export function assertPassLadderPassed(receipt: PassLadderReceipt, allowLintFail = false): void {
  if (receipt.passed) return;
  const failed = receipt.rungs.find((r) => !r.passed);
  const message = `pass-ladder failed at rung ${receipt.failedRung ?? "?"}: ${failed?.diagnosis ?? "no diagnosis"}`;
  if (allowLintFail) {
    console.warn(`WARNING (--allow-lint-fail diagnostic override): ${message}`);
    return;
  }
  throw new Failure(message);
}

/**
 * `-FPS` game-arg cap for a live run. Visual-clarity proofs (legacy
 * `--cutover`, real-shader cutover and native baseline) default to
 * `-FPS=60` so they never monopolize the GPU (Jon's RTX 3070 stays quiet
 * while per-pass `gpu_ms` timestamps are still measured); `--uncapped`
 * (Phase 3 · Track 4 speed benchmarks) omits the cap entirely. D3D12
 * capture runs were never capped.
 */

export function summarizeChildLogForDiagnosis(logText: string, maxLines = 8): string {
  const lines = logText.split(/\r?\n/).map((l) => l.trim()).filter((l) => l.length > 0);
  if (lines.length === 0) return "";
  const interesting = lines.filter((l) => /FAIL|Error|missing|Win32/.test(l));
  const picked = (interesting.length > 0 ? interesting : lines).slice(-Math.max(1, maxLines));
  return picked.join(" | ");
}
