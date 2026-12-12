// hidden-launch-guard.ts — Static visible-launch guard (scan/assert) for hidden-launch.ts.
import { existsSync, readFileSync } from "node:fs";
import path from "node:path";
import type { VisibleLaunchViolation } from "./hidden-launch-core.ts";

// ---- Static repo guard: assertNoVisibleAutomatedLaunchers ---------------------------------

const GAME_EXE_RE = /\b(ArkAscended(?:Server)?\.exe|ShooterGame(?:Server)?\.exe)\b/i;
const DIRECT_SPAWN_RE = /\b(?:Bun\.spawn|child_process|spawn)\s*\(/;
const HIDDEN_HELPER_RE = /\bspawnHidden\b/;
const VISIBILITY_RESOLVER_RE = /\bresolveLaunchVisibility\b/;

/** Strip single-line and block comments while preserving line count so line numbers remain exact. */
function stripCommentsPreserveLines(src: string): string {
  let out = "";
  let i = 0;
  let inSingle = false;
  let inDouble = false;
  let inTemplate = false;
  let inLineComment = false;
  let inBlockComment = false;
  while (i < src.length) {
    const c = src[i];
    const next = src[i + 1];
    if (inLineComment) {
      if (c === "\n") {
        inLineComment = false;
        out += "\n";
      } else {
        out += " ";
      }
      i++;
      continue;
    }
    if (inBlockComment) {
      if (c === "*" && next === "/") {
        inBlockComment = false;
        out += "  ";
        i += 2;
      } else {
        out += c === "\n" ? "\n" : " ";
        i++;
      }
      continue;
    }
    if (inSingle) {
      out += c;
      if (c === "\\" && i + 1 < src.length) {
        out += next;
        i += 2;
        continue;
      }
      if (c === "'") inSingle = false;
      i++;
      continue;
    }
    if (inDouble) {
      out += c;
      if (c === "\\" && i + 1 < src.length) {
        out += next;
        i += 2;
        continue;
      }
      if (c === '"') inDouble = false;
      i++;
      continue;
    }
    if (inTemplate) {
      out += c;
      if (c === "\\" && i + 1 < src.length) {
        out += next;
        i += 2;
        continue;
      }
      if (c === "`") inTemplate = false;
      i++;
      continue;
    }
    if (c === "/" && next === "/") {
      inLineComment = true;
      out += "  ";
      i += 2;
      continue;
    }
    if (c === "/" && next === "*") {
      inBlockComment = true;
      out += "  ";
      i += 2;
      continue;
    }
    if (c === "'") inSingle = true;
    else if (c === '"') inDouble = true;
    else if (c === "`") inTemplate = true;
    out += c;
    i++;
  }
  return out;
}

/**
 * Scan a launcher file's source code and report any automated launch of ArkAscended.exe,
 * ArkAscendedServer.exe, ShooterGame.exe, or ShooterGameServer.exe that spawns visibly by default.
 * `play.ts` and `hidden-launch.ts` are explicitly exempt.
 */
export function scanLauncherSourceForVisibleLaunch(filePath: string, source: string): VisibleLaunchViolation[] {
  const base = path.basename(filePath).toLowerCase();
  if (base === "play.ts" || base === "hidden-launch.ts") return [];

  const stripped = stripCommentsPreserveLines(source);
  const exeMatch = GAME_EXE_RE.exec(stripped);
  if (!exeMatch) return [];

  const hasHiddenHelper = HIDDEN_HELPER_RE.test(stripped);
  const hasVisibilityResolver = VISIBILITY_RESOLVER_RE.test(stripped);
  const lines = stripped.split(/\r?\n/);
  const rawLines = source.split(/\r?\n/);
  const violations: VisibleLaunchViolation[] = [];

  // Look for direct raw spawn calls (Bun.spawn / spawn) that launch a game/server binary
  const rawSpawnRe = /\b(?:Bun\.spawn|spawn)\s*\(/;
  const gameTargetHintRe =
    /(?:ArkAscended(?:Server)?\.exe|ShooterGame(?:Server)?\.exe|CLIENT_EXE|SERVER_EXE|EXE_PATH|launchArgs|cliArgs|srvArgs|\bexe\b|-Windowed|-windowed)/i;

  for (let idx = 0; idx < lines.length; idx++) {
    const line = lines[idx];
    if (!rawSpawnRe.test(line)) continue;
    // Ignore spawnSync / spawnHidden
    if (/\bspawnHidden\s*\(/.test(line) || /\bspawnSync\s*\(/.test(line)) continue;
    // Inspect the spawn call expression window (current line + next 8 lines, plus previous 2 lines)
    const windowText = lines.slice(Math.max(0, idx - 2), Math.min(lines.length, idx + 9)).join("\n");
    // Skip helper spawns like udp-probe.ts, watch-run, on-demand-cdn.ts, etc. unless they target a game exe
    if (!gameTargetHintRe.test(windowText)) continue;
    // Ignore helper spawns that explicitly launch non-game tools (watch-run, udp-probe, on-demand-cdn, bun)
    if (/(?:watch-run|udp-probe|on-demand-cdn\.ts|ORIGIN_SCRIPT|STREAM_EXE|asatool)/.test(line)) continue;

    violations.push({
      file: filePath,
      line: idx + 1,
      reason: `Direct visible spawn of ${exeMatch[1]} without spawnHidden()`,
      snippet: rawLines[idx].trim(),
    });
  }

  // Also fail if a launcher spawns with -Windowed / game exe and never imports/uses spawnHidden + resolveLaunchVisibility
  if (violations.length === 0 && DIRECT_SPAWN_RE.test(stripped) && (!hasHiddenHelper || !hasVisibilityResolver)) {
    const firstSpawnIdx = lines.findIndex((l) => rawSpawnRe.test(l) && !/\bspawnSync\s*\(/.test(l));
    if (firstSpawnIdx >= 0) {
      violations.push({
        file: filePath,
        line: firstSpawnIdx + 1,
        reason: `Launcher references ${exeMatch[1]} without both spawnHidden() and resolveLaunchVisibility()`,
        snippet: rawLines[firstSpawnIdx].trim(),
      });
    }
  }

  // Flag explicit hidden: false passed to spawnHidden() without using resolveLaunchVisibility()
  if (hasHiddenHelper) {
    for (let idx = 0; idx < lines.length; idx++) {
      if (/\bspawnHidden\s*\(/.test(lines[idx])) {
        const callWindow = lines.slice(idx, Math.min(lines.length, idx + 8)).join("\n");
        if (/\bhidden\s*:\s*false\b/.test(callWindow)) {
          violations.push({
            file: filePath,
            line: idx + 1,
            reason: `Hardcoded hidden: false in spawnHidden() for ${exeMatch[1]} (must default hidden unless --visible)`,
            snippet: rawLines[idx].trim(),
          });
        }
      }
    }
  }

  return violations;
}

/**
 * Static repo guard: scans every provided file and throws if any non-`play.ts` automated launcher
 * starts `ArkAscended.exe`, `ArkAscendedServer.exe`, `ShooterGame.exe`, or `ShooterGameServer.exe` visibly by default.
 */
export function assertNoVisibleAutomatedLaunchers(files: readonly string[]): void {
  const allViolations: VisibleLaunchViolation[] = [];
  for (const file of files) {
    if (!existsSync(file)) {
      throw new Error(`assertNoVisibleAutomatedLaunchers: file not found: ${file}`);
    }
    const src = readFileSync(file, "utf8");
    allViolations.push(...scanLauncherSourceForVisibleLaunch(file, src));
  }
  if (allViolations.length > 0) {
    const details = allViolations
      .map((v) => `  - ${v.file}:${v.line}: ${v.reason}\n      ${v.snippet}`)
      .join("\n");
    throw new Error(`Visible automated launcher(s) detected (violates hidden-by-default rule):\n${details}`);
  }
}
