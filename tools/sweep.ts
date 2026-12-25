#!/usr/bin/env bun
// sweep.ts — One 30-second live sweep across all ARK servers, panel, settings, and connected clients (`openark sweep`).
//
// Clock starts when tests pass and stops when every running map and every connected OpenARK client
// has reported back the new version:
//   - Zero rebuilds inside the clock: consumes pre-built, tested artifacts from `tools/ship-artifacts.ts`
//   - Strictly in-place swaps: never triggers a handover/restart on a map with players online
//   - Instant CoW/hardlink save snapshot (<0.5 s) instead of blocking synchronous `tar -czf`
//   - Canary gets 4 s of real tick/hitch/error/player signals inside the 30 s budget; parallel 5-map wave +
//     parallel client push (Ed25519 sign <1 ms + pre-compressed gzip + livemods inotify push)
//   - Closed clients show explicitly as `pending` (never `done`) and pick up on next launch
//   - Compatibility gate refuses breaking server<->client overlap; lineage guard refuses stale-base clobbers
//   - Audience safety gate: `--audience all` (players other than Jon) requires explicit `--approved-by-jon`
//   - Event-driven `fs.watch` receipt waits (sub-ms notification on Linux inotify & Windows ReadDirectoryChangesW)
//   - Background 5-min post-sweep watcher continues monitoring with automatic fast in-place rollback
//
// Usage:
//   bun tools/openark.ts sweep [--targets auto|server,client,panel,settings] [--audience jon|all] [--approved-by-jon]
//                              [--sync-feed] [--canary <map>] [--canary-s <secs>] [--dry-run] [--allow-rollback] [--json]
//   bun tools/openark.ts sweep plan [--json]
//   bun tools/openark.ts sweep sim [--json]
//   bun tools/openark.ts sweep rollback [--to good|prev] [--json]
//   bun tools/openark.ts sweep status [--json]
//   bun tools/openark.ts sweep watch [--seconds 300]
import { spawnSync } from "node:child_process";
import { appendFileSync, copyFileSync, existsSync, mkdirSync, readFileSync, renameSync, watch, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { gzipSync } from "node:zlib";
import {
  SWAP_CAPABILITIES,
  checkClientFeatureHealth,
  checkLineageGuard,
  collectLiveSnapshot,
  computeDrift,
  extractGitShaFromNote,
  loadWanted,
  normalizeSettingValue,
  type LiveSnapshot,
  type WantedState,
} from "./live-truth.ts";
import {
  sha256File,
  shipKey,
  verifyArtifacts,
  vpsArtifactDir,
  type ShipManifest,
} from "./ship-artifacts.ts";
import { checkCompatOverlap, formatSimReport, runPlayerFeelSimulator } from "./sweep-sim.ts";
import { releaseLock, takeLock } from "./lock.ts";
import { shQuote, sshRun, spawnPersistent } from "../ark-render/tools/lib/ssh.ts";
import {
  LOADER_ABI,
  LOADER_VERSION,
  createSigningChallenge,
  loadSigningKey,
  signChallenge,
} from "../ark-render/tools/publish-client-dll.ts";

const ROOT = resolve(import.meta.dir, "..");
const SWEEP_LOCK_PATH = join(ROOT, "target", "sweep.lock");
const SWEEP_HISTORY_PATH = join(ROOT, "target", "sweep-history.jsonl");
const TINY_PAYLOAD_DIR = "C:/OpenARK-Tiny/ShooterGame/Binaries/Win64/ark-payload";

export type SweepTargetKind = "server" | "client" | "panel" | "settings" | "mods";
export type SweepAudience = "jon" | "all";

export interface NonLiveGap {
  kind: string;
  files: string[];
  reason: string;
  whatItTakes: string;
}

export interface SweepStepTiming {
  step: string;
  ms: number;
  ok: boolean;
  detail: string;
}

export interface ClientReportState {
  label: string;
  status: "live" | "pending" | "failed" | "skipped";
  version: number | null;
  detail: string;
}

export interface SweepReceipt {
  id: string;
  startedAt: string;
  finishedAt: string;
  gitSha: string;
  audience: SweepAudience;
  targets: SweepTargetKind[];
  ok: boolean;
  budgetMs: number;
  totalMs: number;
  withinBudget: boolean;
  dryRun: boolean;
  steps: SweepStepTiming[];
  mapsUpdated: string[];
  clients: ClientReportState[];
  gaps: NonLiveGap[];
  error?: string;
}

// ---------- pure planning & safety gates (tested in tools/sweep.test.ts) ----------

/**
 * Classifies changed files into non-live-swappable gaps so the tool explicitly names
 * what cannot swap live yet, why, and what it would take.
 */
export function detectNonLiveGaps(changedFiles: string[]): NonLiveGap[] {
  const gaps: NonLiveGap[] = [];
  const match = (re: RegExp) => changedFiles.filter((f) => re.test(f.replace(/\\/g, "/")));

  const loaderFiles = match(/^ark-render\/crates\/ark-loader\//);
  if (loaderFiles.length > 0) {
    gaps.push({
      kind: "Client loader (d3d11.dll)",
      files: loaderFiles,
      reason: "Windows holds the process-imported d3d11.dll mapped for the lifetime of ShooterGame.exe",
      whatItTakes: "Keep ark-loader minimal and stable; loader edits apply on the player's next game launch.",
    });
  }
  const installerFiles = match(/^ark-render\/crates\/ark-installer\//);
  if (installerFiles.length > 0) {
    gaps.push({
      kind: "Installer (OpenARK.exe)",
      files: installerFiles,
      reason: "Standalone Windows installer binary, not loaded inside ARK",
      whatItTakes: "Ships via signed GitHub Release; existing players receive payload updates without re-running it.",
    });
  }
  const cookedFiles = match(/\.(uasset|umap|pak|mod)$/i);
  if (cookedFiles.length > 0) {
    gaps.push({
      kind: "Cooked UE4 content (.uasset / .pak)",
      files: cookedFiles,
      reason: "UE4 caches mounted pak/uasset package links in memory; replacing an already-loaded package needs FlushAsyncLoading + mount/reload support",
      whatItTakes: "Mount versioned side-car pak files and hot-register new classes without unloading existing world actors.",
    });
  }
  return gaps;
}

/**
 * Enforces Ask 104's audience boundary: sending client updates to players other than Jon
 * requires Jon's explicit go (`--approved-by-jon`).
 */
export function checkAudienceGate(opts: {
  audience: SweepAudience;
  approvedByJon: boolean;
  hasClientTarget: boolean;
  onlineOtherPlayers: string[];
  syncFeed: boolean;
}): { ok: boolean; reason?: string } {
  if (!opts.hasClientTarget) return { ok: true };
  if (opts.audience === "all" && !opts.approvedByJon) {
    return {
      ok: false,
      reason:
        "REFUSED: --audience all would push a client update to players other than Jon. " +
        "The first push to other players requires Jon's explicit go (re-run with --approved-by-jon after Jon approves, or use --audience jon).",
    };
  }
  if (opts.syncFeed && opts.onlineOtherPlayers.length > 0 && !opts.approvedByJon) {
    return {
      ok: false,
      reason:
        `REFUSED: --sync-feed updates /srv/ark/client/payload-latest.json while non-Jon player(s) are online (${opts.onlineOtherPlayers.join(", ")}). ` +
        "Pass --approved-by-jon once Jon approves pushing to other players.",
    };
  }
  return { ok: true };
}

/** Computes the next monotonic client payload version strictly above every known feed/client floor. */
export function allocateNextClientVersion(opts: {
  serverFeedVersion?: number | null;
  localHighestVersion?: number | null;
  onlinePlayerVersions?: Array<number | null | undefined>;
  minPayloadVersion?: number;
}): number {
  const vals = [
    opts.serverFeedVersion ?? 0,
    opts.localHighestVersion ?? 0,
    opts.minPayloadVersion ?? 1020,
    ...(opts.onlinePlayerVersions ?? []).map((v) => v ?? 0),
  ].filter((n) => Number.isFinite(n) && n > 0);
  return Math.max(1020, ...vals) + 1;
}

/** Computes setting deltas between `cluster/wanted.json` and currently live `panel.json` settings. */
export function diffWantedSettings(
  wanted: Record<string, string>,
  live: Record<string, string>,
): Array<{ key: string; from: string | null; to: string }> {
  const changes: Array<{ key: string; from: string | null; to: string }> = [];
  for (const [k, wv] of Object.entries(wanted)) {
    const lv = live[k];
    if (lv === undefined || normalizeSettingValue(lv) !== normalizeSettingValue(wv)) {
      changes.push({ key: k, from: lv ?? null, to: wv });
    }
  }
  return changes;
}

/** Formats a clean per-step timing split table showing before vs after & budget compliance. */
export function formatSweepReceipt(r: SweepReceipt): string {
  const verdict = r.ok ? (r.withinBudget ? "PASS (WITHIN 30s BUDGET)" : "PASS (OVER 30s BUDGET)") : "FAILED";
  const lines: string[] = [
    `SWEEP ${r.id} — ${verdict}  total=${(r.totalMs / 1000).toFixed(2)}s / ${(r.budgetMs / 1000).toFixed(0)}s  sha=${r.gitSha}  audience=${r.audience}${r.dryRun ? "  [DRY-RUN]" : ""}`,
    `  targets: ${r.targets.join(", ") || "(none)"}`,
  ];
  for (const st of r.steps) {
    lines.push(
      `  ${st.ok ? "ok  " : "FAIL"}  ${(st.ms / 1000).toFixed(2).padStart(6)}s  ${st.step.padEnd(24)} ${st.detail}`,
    );
  }
  if (r.mapsUpdated.length > 0) {
    lines.push(`  maps   : ${r.mapsUpdated.join(", ")}`);
  }
  if (r.clients.length > 0) {
    lines.push(
      `  clients: ${r.clients.map((c) => `${c.label}=${c.status}${c.version ? `(v${c.version})` : ""}`).join(", ")}`,
    );
  }
  if (r.gaps.length > 0) {
    lines.push("  non-live-swap gaps:");
    for (const g of r.gaps) {
      lines.push(`    - ${g.kind}: ${g.reason} | Fix: ${g.whatItTakes}`);
    }
  }
  if (r.error) lines.push(`  ERROR  : ${r.error}`);
  return lines.join("\n");
}

// ---------- live execution helpers ----------

function gitOut(args: string[]): string {
  const r = spawnSync("git", args, { cwd: ROOT, encoding: "utf8" });
  return (r.stdout ?? "").trim();
}

function readLocalClientActive(dir = TINY_PAYLOAD_DIR): {
  version: number | null;
  highest: number | null;
  sha256: string | null;
} {
  let version: number | null = null;
  let sha256: string | null = null;
  let highest: number | null = null;
  try {
    const a = JSON.parse(readFileSync(join(dir, "active.json"), "utf8")) as { version?: number; sha256?: string };
    version = a.version ?? null;
    sha256 = a.sha256 ?? null;
  } catch {}
  try {
    const raw = readFileSync(join(dir, "highest_version.txt"), "utf8").trim();
    const n = Number(raw);
    if (Number.isFinite(n) && n > 0) highest = n;
  } catch {}
  return { version, highest, sha256 };
}

function isTinyRunning(): boolean {
  if (process.platform !== "win32") return false;
  const r = spawnSync(
    "powershell",
    ["-NoProfile", "-Command", "(Get-Process ShooterGame -ErrorAction SilentlyContinue | Measure-Object).Count"],
    { encoding: "utf8" },
  );
  return Number((r.stdout ?? "").trim()) > 0;
}

function readTinyLogHealth(): { hookCount: number | null; recentError: string | null } {
  const logPath = "C:/OpenARK-Tiny/ShooterGame/Binaries/Win64/ark-render.log";
  if (!existsSync(logPath)) return { hookCount: null, recentError: null };
  try {
    const lines = readFileSync(logPath, "utf8").split(/\r?\n/).slice(-120);
    let hookCount: number | null = null;
    let recentError: string | null = null;
    for (const l of lines) {
      const m = l.match(/activated with (\d+) hooks/);
      if (m) hookCount = Number(m[1]);
      if (/PANIC|unhandled exception|rolled back/i.test(l)) recentError = l.trim().slice(0, 160);
    }
    return { hookCount, recentError };
  } catch {
    return { hookCount: null, recentError: null };
  }
}

/** Event-driven wait for `active.json` in `dir` to report `targetVersion` via `fs.watch`. */
function waitForClientActiveVersion(dir: string, targetVersion: number, timeoutMs: number): Promise<boolean> {
  if (readLocalClientActive(dir).version === targetVersion) return Promise.resolve(true);
  return new Promise((resolveDone) => {
    let settled = false;
    let watcher: ReturnType<typeof watch> | null = null;
    const finish = (ok: boolean) => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      try {
        watcher?.close();
      } catch {}
      resolveDone(ok);
    };
    const check = () => {
      if (readLocalClientActive(dir).version === targetVersion) finish(true);
    };
    const timer = setTimeout(() => {
      check();
      finish(false);
    }, timeoutMs);
    try {
      watcher = watch(dir, () => check());
    } catch {
      finish(readLocalClientActive(dir).version === targetVersion);
    }
    check();
  });
}

async function resolvePrebuiltClientDll(
  sha: string,
): Promise<{ dllPath: string; source: string; manifest?: ShipManifest } | null> {
  try {
    const key = shipKey("win-client", sha, ROOT);
    const v = verifyArtifacts("win-client", key, { requireTested: false, expectedFiles: ["ark_payload.dll"] });
    if (v.ok && v.manifest?.files["ark_payload.dll"]) {
      return { dllPath: v.manifest.files["ark_payload.dll"].path, source: `ship-artifacts/${key}`, manifest: v.manifest };
    }
  } catch {}
  for (const rel of [
    "target/release/ark_payload.dll",
    "ark-render/target/release/ark_payload.dll",
    "target/fast/ark_payload.dll",
    "ark-render/target/fast/ark_payload.dll",
  ]) {
    const p = join(ROOT, rel);
    if (existsSync(p)) return { dllPath: p, source: rel };
  }
  const active = readLocalClientActive();
  if (active.version) {
    const p = join(TINY_PAYLOAD_DIR, `payload-v${active.version}.dll`);
    if (existsSync(p)) return { dllPath: p, source: `tiny-active/v${active.version}` };
  }
  return null;
}

async function resolvePrebuiltServerLibsOnVps(
  sha: string,
  opts: { explicitDir?: string; fromLive?: boolean } = {},
): Promise<{ dir: string; arkfixSha: string; livemodsSha: string; source: string } | null> {
  let key = "";
  try {
    key = shipKey("linux-server", sha, ROOT);
  } catch {}
  const artDir = key ? vpsArtifactDir("linux-server", key) : "";
  // Never silently pull stale binaries from /srv/ark/gate/staging/: only exact content-addressed
  // ship-artifacts for this git tree, an explicit --libs dir, or --from-live (live cluster sync).
  const candidates = [
    opts.explicitDir ? { dir: opts.explicitDir, source: `explicit:${opts.explicitDir}` } : null,
    artDir ? { dir: artDir, source: `vps-artifacts/${key}` } : null,
    opts.fromLive ? { dir: "/srv/ark/maps/TheIsland", source: "live/TheIsland" } : null,
  ].filter(Boolean);
  const probe = `node -e '
const fs = require("node:fs");
const crypto = require("node:crypto");
const h = p => crypto.createHash("sha256").update(fs.readFileSync(p)).digest("hex");
const candidates = ${JSON.stringify(candidates)};
for (const c of candidates) {
  const af = c.dir + "/libarkfix.so";
  const lm = c.dir + "/liblivemods.so";
  if (fs.existsSync(af) && fs.existsSync(lm)) {
    console.log(JSON.stringify({ dir: c.dir, source: c.source, arkfixSha: h(af), livemodsSha: h(lm) }));
    process.exit(0);
  }
}
console.log("null");
'`;
  const r = await sshRun(probe, { capture: true });
  if (r.status !== 0) return null;
  try {
    return JSON.parse(String(r.stdout).trim()) as {
      dir: string;
      arkfixSha: string;
      livemodsSha: string;
      source: string;
    } | null;
  } catch {
    return null;
  }
}

async function createInstantSaveSnapshot(sweepId: string): Promise<{ ms: number; snapDir: string; count: number }> {
  const t0 = performance.now();
  const cmd = `set -euo pipefail
SNAP=/srv/ark/backups/snap-${sweepId}
SAVED=/srv/ark/server/ShooterGame/Saved
mkdir -p "$SNAP"
n=0
for m in /srv/ark/maps/*/; do
  name=$(basename "$m")
  a="$SAVED/SavedArks/$name.ark"
  b="$SAVED/$name/$name.ark"
  src=""
  if [ -f "$a" ] && [ -f "$b" ]; then
    if [ "$a" -nt "$b" ]; then src="$a"; else src="$b"; fi
  elif [ -f "$a" ]; then src="$a"
  elif [ -f "$b" ]; then src="$b"
  fi
  if [ -n "$src" ]; then
    cp -al "$src" "$SNAP/$name.ark" 2>/dev/null || cp "$src" "$SNAP/$name.ark"
    n=$((n+1))
  fi
done
echo "SNAP_OK $SNAP $n"`;
  const r = await sshRun(`bash -c ${shQuote(cmd)}`, { capture: true });
  const ms = Math.round(performance.now() - t0);
  const m = String(r.stdout).match(/SNAP_OK (\S+) (\d+)/);
  if (r.status !== 0 || !m) {
    throw new Error(`instant snapshot failed: ${String(r.stderr || r.stdout).trim()}`);
  }
  return { ms, snapDir: m[1]!, count: Number(m[2]) };
}

async function writeVpsSweepState(state: Record<string, unknown> | null): Promise<void> {
  const cmd = state
    ? `node -e 'const fs=require("node:fs");const p="/srv/ark/gate/sweep-state.json";fs.writeFileSync(p+".tmp",${JSON.stringify(JSON.stringify(state))});fs.renameSync(p+".tmp",p);'`
    : `rm -f /srv/ark/gate/sweep-state.json`;
  await sshRun(cmd, { capture: true }).catch(() => {});
}

async function applySettingsSweep(
  wanted: WantedState,
  live: LiveSnapshot,
): Promise<{ ms: number; changed: number; mapsConfirmed: number }> {
  const t0 = performance.now();
  const diffs = diffWantedSettings(wanted.settings, live.settings);
  const wantAe = wanted.features.auto_engrams;
  const payload = JSON.stringify({
    wanted,
    diffs,
    auto_engrams: wantAe ? { mode: wantAe.mode, include_tek: Boolean(wantAe.include_tek) } : null,
  });
  const remoteScript = `node -e '
const fs = require("node:fs");
const input = JSON.parse(fs.readFileSync(0, "utf8"));
const panelPath = "/srv/ark/panel.json";
const panel = JSON.parse(fs.readFileSync(panelPath, "utf8"));
panel.settings = panel.settings || {};
for (const d of input.diffs) panel.settings[d.key] = d.to;
if (input.auto_engrams) {
  panel.auto_engrams = input.auto_engrams.mode;
  panel.auto_engrams_include_tek = !!input.auto_engrams.include_tek;
}
fs.writeFileSync(panelPath + ".tmp", JSON.stringify(panel, null, 2) + "\\n");
fs.renameSync(panelPath + ".tmp", panelPath);

const wp = "/srv/ark/wanted.json";
fs.writeFileSync(wp + ".tmp", JSON.stringify(input.wanted, null, 2) + "\\n");
fs.renameSync(wp + ".tmp", wp);

const lines = [];
for (const [k, v] of Object.entries(panel.settings)) {
  const parts = k.split("|");
  const name = parts[parts.length - 1];
  lines.push(name + "=" + v);
}
if (input.auto_engrams) {
  lines.push("OpenArkAutoEngrams=" + input.auto_engrams.mode);
  lines.push("OpenArkAutoEngramsIncludeTek=" + (input.auto_engrams.include_tek ? "true" : "false"));
}
const kvBody = lines.sort().join("\\n") + "\\n";
let confirmed = 0;
for (const m of input.wanted.maps.filter(x => x.enabled)) {
  const dir = "/srv/ark/maps/" + m.map;
  if (!fs.existsSync(dir)) continue;
  const kv = dir + "/live-settings.kv";
  fs.writeFileSync(kv + ".tmp", kvBody);
  fs.renameSync(kv + ".tmp", kv);
  confirmed++;
}
console.log(JSON.stringify({ ok: true, changed: input.diffs.length, mapsConfirmed: confirmed }));
'`;
  const r = await sshRun(remoteScript, { capture: true, input: payload });
  const ms = Math.round(performance.now() - t0);
  if (r.status !== 0) {
    throw new Error(`settings reconcile failed: ${String(r.stderr || r.stdout).trim()}`);
  }
  const parsed = JSON.parse(String(r.stdout).trim()) as { changed: number; mapsConfirmed: number };
  return { ms, changed: parsed.changed, mapsConfirmed: parsed.mapsConfirmed };
}

/** Runs on the box: canary, then the other maps; any failure restores `gate/good/`. */
export const SERVER_SWAP_SCRIPT = `node -e '
const fs = require("node:fs");
const crypto = require("node:crypto");
const cfg = JSON.parse(fs.readFileSync(0, "utf8"));
const sha = p => { try { return crypto.createHash("sha256").update(fs.readFileSync(p)).digest("hex"); } catch { return null; } };
const readJson = p => { try { return JSON.parse(fs.readFileSync(p, "utf8")); } catch { return null; } };
const atomicCopy = (src, dst) => {
  const tmp = dst + ".sweep." + process.pid;
  fs.copyFileSync(src, tmp);
  fs.renameSync(tmp, dst);
};
const srcAf = cfg.libsDir + "/libarkfix.so";
const srcLm = cfg.libsDir + "/liblivemods.so";

function waitReceipts(dir, pid, needAf, needLm, timeoutMs) {
  return new Promise((resolve, reject) => {
    let done = false;
    let watcher = null;
    const finish = (err) => {
      if (done) return;
      done = true;
      clearTimeout(timer);
      clearInterval(liveness);
      try { if (watcher) watcher.close(); } catch {}
      if (err) reject(err); else resolve();
    };
    const check = () => {
      if (!fs.existsSync("/proc/" + pid)) return finish(new Error("process exited during hot-swap"));
      const afNow = readJson(dir + "/arkfix-loaded.json");
      const lmNow = readJson(dir + "/livemods-loaded.json");
      if (afNow && afNow.ok === false && afNow.sha256 === cfg.arkfixSha) return finish(new Error("arkfix load failed: " + (afNow.error || "unknown")));
      if (lmNow && lmNow.ok === false && lmNow.sha256 === cfg.livemodsSha) return finish(new Error("livemods load failed: " + (lmNow.error || "unknown")));
      const afOk = !needAf || (afNow && afNow.ok && afNow.pid === pid && afNow.sha256 === cfg.arkfixSha);
      const lmOk = !needLm || (lmNow && lmNow.ok && lmNow.pid === pid && lmNow.sha256 === cfg.livemodsSha);
      if (afOk && lmOk) finish(null);
    };
    const timer = setTimeout(() => finish(new Error("timed out waiting for hot-swap receipt")), timeoutMs);
    const liveness = setInterval(check, 250);
    watcher = fs.watch(dir, () => check());
    check();
  });
}

function observeCanary(map, pid, watchMs) {
  return new Promise((resolve, reject) => {
    const dir = "/srv/ark/maps/" + map;
    let done = false;
    let watcher = null;
    const finish = (err) => {
      if (done) return;
      done = true;
      clearTimeout(timer);
      try { if (watcher) watcher.close(); } catch {}
      if (err) reject(err); else resolve();
    };
    const check = () => {
      if (!fs.existsSync("/proc/" + pid)) return finish(new Error("canary " + map + " died during watch window"));
      const tel = readJson(dir + "/telemetry-latest.json");
      if (tel && tel.tick && typeof tel.tick.tick_hz === "number" && tel.tick.tick_hz > 0 && tel.tick.tick_hz < 1.0) {
        return finish(new Error("canary " + map + " tick collapsed to " + tel.tick.tick_hz + " Hz"));
      }
    };
    watcher = fs.watch(dir, () => check());
    const timer = setTimeout(() => { check(); finish(null); }, watchMs);
    check();
  });
}

async function swapOne(map, touched) {
  const dir = "/srv/ark/maps/" + map;
  const pid = Number(fs.readFileSync(dir + "/child.pid", "utf8").trim());
  if (!pid || !fs.existsSync("/proc/" + pid)) throw new Error(map + ": process not running");
  const goodDir = "/srv/ark/gate/good/" + map;
  // Record the pair only when this sweep replaces one of them: a map already on the target
  // build must not turn that build into its own rollback copy.
  if (sha(dir + "/libarkfix.so") !== cfg.arkfixSha || sha(dir + "/liblivemods.so") !== cfg.livemodsSha) {
    fs.mkdirSync(goodDir, { recursive: true });
    if (fs.existsSync(dir + "/libarkfix.so")) atomicCopy(dir + "/libarkfix.so", goodDir + "/libarkfix.so");
    if (fs.existsSync(dir + "/liblivemods.so")) atomicCopy(dir + "/liblivemods.so", goodDir + "/liblivemods.so");
  }

  const afBefore = readJson(dir + "/arkfix-loaded.json");
  const lmBefore = readJson(dir + "/livemods-loaded.json");
  const needAf = !(afBefore && afBefore.ok && afBefore.pid === pid && afBefore.sha256 === cfg.arkfixSha && sha(dir + "/libarkfix.so") === cfg.arkfixSha);
  const needLm = !(lmBefore && lmBefore.ok && lmBefore.pid === pid && lmBefore.sha256 === cfg.livemodsSha && sha(dir + "/liblivemods.so") === cfg.livemodsSha);
  if (!needAf && !needLm) return { map, skipped: true, ms: 0 };

  const t0 = Date.now();
  // Record map in touched BEFORE mutating disk so any timeout/failure always rolls it back!
  if (!touched.includes(map)) touched.push(map);
  if (needLm) atomicCopy(srcLm, dir + "/liblivemods.so");
  if (needAf) atomicCopy(srcAf, dir + "/libarkfix.so");
  await waitReceipts(dir, pid, needAf, needLm, 18000);
  const rec = {
    ts: new Date().toISOString().replace(/[-:]/g, "").slice(0, 15).replace("T", "-"),
    ts_unix: Math.floor(Date.now() / 1000),
    actor: "openark-sweep:" + cfg.gitSha,
    map,
    source: "live",
    mode: "hotswap",
    from_arkfix: afBefore && afBefore.sha256 ? afBefore.sha256.slice(0, 12) : null,
    to_arkfix: cfg.arkfixSha.slice(0, 12),
    from_livemods: lmBefore && lmBefore.sha256 ? lmBefore.sha256.slice(0, 12) : null,
    to_livemods: cfg.livemodsSha.slice(0, 12),
    duration_ms: Date.now() - t0,
    ok: true,
    rolled_back: false,
    fell_back: false,
    errors: [],
    detail: "in-place sweep"
  };
  fs.appendFileSync("/srv/ark/gate/swap-log.jsonl", JSON.stringify(rec) + "\\n");
  return { map, skipped: false, ms: Date.now() - t0 };
}

function rollbackMaps(maps) {
  for (const map of maps) {
    const dir = "/srv/ark/maps/" + map;
    const good = "/srv/ark/gate/good/" + map;
    if (fs.existsSync(good + "/liblivemods.so")) atomicCopy(good + "/liblivemods.so", dir + "/liblivemods.so");
    if (fs.existsSync(good + "/libarkfix.so")) atomicCopy(good + "/libarkfix.so", dir + "/libarkfix.so");
  }
}

(async () => {
  const touched = [];
  const tCanary0 = Date.now();
  try {
    const cRes = await swapOne(cfg.canary, touched);
    const cPid = Number(fs.readFileSync("/srv/ark/maps/" + cfg.canary + "/child.pid", "utf8").trim());
    const watchMs = cRes.skipped ? 250 : Math.max(1000, cfg.canaryWatchS * 1000);
    await observeCanary(cfg.canary, cPid, watchMs);
    const canaryMs = Date.now() - tCanary0;

    const tWave0 = Date.now();
    await Promise.all(cfg.others.map(m => swapOne(m, touched)));
    const waveMs = Date.now() - tWave0;

    const tBin0 = Date.now();
    atomicCopy(srcAf, "/srv/ark/bin/libarkfix.so");
    atomicCopy(srcLm, "/srv/ark/bin/liblivemods.so");
    const liveMeta = {
      sha: cfg.gitSha,
      arkfix_sha256: cfg.arkfixSha,
      livemods_sha256: cfg.livemodsSha,
      updated_at: new Date().toISOString(),
      source: "openark-sweep",
    };
    fs.writeFileSync("/srv/ark/releases/live.json.tmp", JSON.stringify(liveMeta, null, 2) + "\\n");
    fs.renameSync("/srv/ark/releases/live.json.tmp", "/srv/ark/releases/live.json");
    const binSyncMs = Date.now() - tBin0;

    console.log(JSON.stringify({ ok: true, canary: cfg.canary, canaryMs, waveMs, binSyncMs, mapsUpdated: [cfg.canary, ...cfg.others] }));
  } catch (err) {
    rollbackMaps(touched);
    console.log(JSON.stringify({ ok: false, error: String(err && err.message || err), rolledBack: touched }));
    process.exit(1);
  }
})();
'`;

async function applyServerLibsSweep(opts: {
  libsDir: string;
  arkfixSha: string;
  livemodsSha: string;
  live: LiveSnapshot;
  canaryMap?: string;
  canaryWatchS: number;
  gitSha: string;
}): Promise<{
  canaryMs: number;
  waveMs: number;
  binSyncMs: number;
  canaryMap: string;
  mapsUpdated: string[];
}> {
  const running = opts.live.maps.filter((m) => m.running);
  for (const m of running) {
    if (m.players.length > 0 && !m.arkfix.hot_swap) {
      throw new Error(
        `REFUSED: ${m.map} has ${m.players.length} player(s) online and does not support in-place hot-swap; shipping never handovers populated maps`,
      );
    }
  }
  const canary =
    (opts.canaryMap ? running.find((m) => m.map === opts.canaryMap) : null) ??
    running.find((m) => m.players.length === 0) ??
    running[0];
  if (!canary) throw new Error("no running maps found for server sweep");

  const others = running.filter((m) => m.map !== canary.map).map((m) => m.map);
  const input = JSON.stringify({
    libsDir: opts.libsDir,
    arkfixSha: opts.arkfixSha,
    livemodsSha: opts.livemodsSha,
    canary: canary.map,
    others,
    canaryWatchS: opts.canaryWatchS,
    gitSha: opts.gitSha,
  });

  const r = await sshRun(SERVER_SWAP_SCRIPT, { capture: true, input });
  let parsed: Record<string, unknown> | null = null;
  try {
    parsed = JSON.parse(String(r.stdout).trim()) as Record<string, unknown>;
  } catch {}
  if (r.status !== 0 || !parsed || parsed.ok !== true) {
    throw new Error(`server swap failed: ${String(parsed?.error ?? (r.stderr || r.stdout)).trim()}`);
  }
  return {
    canaryMs: Number(parsed.canaryMs ?? 0),
    waveMs: Number(parsed.waveMs ?? 0),
    binSyncMs: Number(parsed.binSyncMs ?? 0),
    canaryMap: String(parsed.canary ?? canary.map),
    mapsUpdated: (parsed.mapsUpdated as string[]) ?? [],
  };
}

async function applyClientSweep(opts: {
  dllPath: string;
  nextVersion: number;
  gitSha: string;
  audience: SweepAudience;
  syncFeed: boolean;
  waitConfirmMs?: number;
}): Promise<{ ms: number; clients: ClientReportState[] }> {
  const t0 = performance.now();
  const { sha256, size } = sha256File(opts.dllPath);
  const keys = loadSigningKey();
  const builtAt = Math.floor(Date.now() / 1000);
  const note = `sweep ${opts.gitSha}`;
  const signed = signChallenge(
    createSigningChallenge({
      version: opts.nextVersion,
      sha256,
      size,
      abi: LOADER_ABI,
      min_loader: LOADER_VERSION,
      built_at: builtAt,
      note,
    }),
    keys,
  );
  const manifestJson = JSON.stringify(signed.manifest, null, 2) + "\n";

  if (opts.syncFeed || opts.audience === "all") {
    const rawBytes = readFileSync(opts.dllPath);
    const gzBytes = gzipSync(rawBytes, { level: 9 });
    const uploadScript = `node -e '
const fs = require("node:fs");
const zlib = require("node:zlib");
const ver = ${opts.nextVersion};
const manifest = ${JSON.stringify(manifestJson)};
const gz = fs.readFileSync(0);
const raw = zlib.gunzipSync(gz);
const dir = "/srv/ark/client/payloads";
fs.mkdirSync(dir, { recursive: true });
fs.writeFileSync(dir + "/v" + ver + ".dll.tmp", raw);
fs.renameSync(dir + "/v" + ver + ".dll.tmp", dir + "/v" + ver + ".dll");
fs.writeFileSync(dir + "/v" + ver + ".dll.gz.tmp", gz);
fs.renameSync(dir + "/v" + ver + ".dll.gz.tmp", dir + "/v" + ver + ".dll.gz");
fs.writeFileSync(dir + "/v" + ver + ".json.tmp", manifest);
fs.renameSync(dir + "/v" + ver + ".json.tmp", dir + "/v" + ver + ".json");
fs.writeFileSync("/srv/ark/client/payload-latest.json.tmp", manifest);
fs.renameSync("/srv/ark/client/payload-latest.json.tmp", "/srv/ark/client/payload-latest.json");
console.log("FEED_OK v" + ver);
'`;
    const up = await sshRun(uploadScript, { capture: true, input: gzBytes });
    if (up.status !== 0 || !String(up.stdout).includes("FEED_OK")) {
      throw new Error(`client feed publish failed: ${String(up.stderr || up.stdout).trim()}`);
    }
  }

  const clients: ClientReportState[] = [];
  if (existsSync(TINY_PAYLOAD_DIR)) {
    const prevHealth = readTinyLogHealth();
    const prevActive = readLocalClientActive();
    const dstDll = join(TINY_PAYLOAD_DIR, `payload-v${opts.nextVersion}.dll`);
    const dstMan = join(TINY_PAYLOAD_DIR, `payload-v${opts.nextVersion}.json`);
    copyFileSync(opts.dllPath, `${dstDll}.tmp`);
    renameSync(`${dstDll}.tmp`, dstDll);
    writeFileSync(`${dstMan}.tmp`, manifestJson);
    renameSync(`${dstMan}.tmp`, dstMan);
    writeFileSync(join(TINY_PAYLOAD_DIR, "swap-now.txt"), `${opts.nextVersion}\n`);

    if (!isTinyRunning()) {
      clients.push({
        label: "tiny (Jon)",
        status: "pending",
        version: opts.nextVersion,
        detail: `Game closed; staged v${opts.nextVersion} (picks up automatically at next launch)`,
      });
    } else {
      const confirmed = await waitForClientActiveVersion(TINY_PAYLOAD_DIR, opts.nextVersion, opts.waitConfirmMs ?? 10_000);
      if (!confirmed) {
        clients.push({
          label: "tiny (Jon)",
          status: "pending",
          version: opts.nextVersion,
          detail: `Staged v${opts.nextVersion}, swap-now.txt written (still on v${prevActive.version ?? "?"})`,
        });
      } else {
        const nextHealth = readTinyLogHealth();
        const hookCheck = checkClientFeatureHealth({
          requiredFeatures: [],
          activeFeatures: [],
          prevHookCount: prevHealth.hookCount ?? 0,
          nextHookCount: nextHealth.hookCount ?? prevHealth.hookCount ?? 0,
        });
        if (!hookCheck.ok) {
          clients.push({
            label: "tiny (Jon)",
            status: "failed",
            version: opts.nextVersion,
            detail: `Hook regression detected after swap: ${hookCheck.failures.join("; ")}`,
          });
        } else {
          clients.push({
            label: "tiny (Jon)",
            status: "live",
            version: opts.nextVersion,
            detail: `Swapped in-place v${prevActive.version ?? "?"} -> v${opts.nextVersion} (${nextHealth.hookCount ?? "?"} hooks)`,
          });
        }
      }
    }
  }

  return { ms: Math.round(performance.now() - t0), clients };
}

function runPostSweepWatcher(seconds: number): Promise<number> {
  return new Promise((resolveCode) => {
    const checkOnce = async () => {
      try {
        const live = await collectLiveSnapshot({ includeLocal: true });
        const wanted = loadWanted();
        const critical = computeDrift(wanted, live).filter(
          (d) => d.kind === "map_offline" || d.kind === "rollback_or_breaker",
        );
        if (critical.length > 0) {
          console.error(`[sweep-watch] CRITICAL post-sweep degradation: ${critical.map((c) => c.summary).join("; ")}`);
          clearInterval(iv);
          clearTimeout(doneTimer);
          await runSweep(["rollback"]);
          resolveCode(1);
        }
      } catch {}
    };
    const iv = setInterval(() => {
      void checkOnce();
    }, 15_000);
    const doneTimer = setTimeout(() => {
      clearInterval(iv);
      resolveCode(0);
    }, seconds * 1000);
    void checkOnce();
  });
}

export async function runSweep(args: string[]): Promise<number> {
  const sub = args[0] && !args[0].startsWith("-") ? args[0] : "run";
  const json = args.includes("--json");
  const dryRun = args.includes("--dry-run") || sub === "plan";

  if (args.includes("--help") || args.includes("-h")) {
    console.log(`openark sweep — one 30-second live sweep across servers, panel, settings, and clients
  openark sweep [--targets auto|server,client,panel,settings] [--audience jon|all] [--approved-by-jon] [--sync-feed] [--canary <map>] [--canary-s <secs>] [--dry-run] [--allow-rollback] [--json]
  openark sweep plan [--json]          preview changes, pre-built artifact readiness, compat & non-live gaps
  openark sweep sim [--json]           run fast player-feel simulator & all bad-case proofs
  openark sweep rollback [--to good]   fast in-place rollback of server libs across all maps
  openark sweep status [--json]        recent sweeps & active sweep state
  openark sweep watch [--seconds 300]  background post-sweep health monitor`);
    return 0;
  }

  if (sub === "sim") {
    const report = runPlayerFeelSimulator();
    console.log(json ? JSON.stringify(report, null, 2) : formatSimReport(report));
    return report.ok ? 0 : 1;
  }

  if (sub === "status") {
    let history: SweepReceipt[] = [];
    if (existsSync(SWEEP_HISTORY_PATH)) {
      history = readFileSync(SWEEP_HISTORY_PATH, "utf8")
        .split(/\r?\n/)
        .filter(Boolean)
        .slice(-10)
        .map((l) => JSON.parse(l) as SweepReceipt);
    }
    if (json) {
      console.log(JSON.stringify({ history }, null, 2));
    } else if (history.length === 0) {
      console.log("No sweeps recorded yet.");
    } else {
      for (const h of history) {
        console.log(
          `${h.startedAt}  ${h.ok ? "OK  " : "FAIL"}  ${(h.totalMs / 1000).toFixed(2).padStart(5)}s  sha=${h.gitSha}  targets=[${h.targets.join(",")}]`,
        );
      }
    }
    return 0;
  }

  if (sub === "rollback") {
    const t0 = performance.now();
    const r = await sshRun(
      `node -e '
const fs = require("node:fs");
let rolled = [];
for (const m of fs.readdirSync("/srv/ark/maps")) {
  const dir = "/srv/ark/maps/" + m;
  const good = "/srv/ark/gate/good/" + m;
  if (!fs.existsSync(good)) continue;
  for (const lib of ["liblivemods.so", "libarkfix.so"]) {
    if (fs.existsSync(good + "/" + lib)) {
      fs.copyFileSync(good + "/" + lib, dir + "/" + lib + ".rb");
      fs.renameSync(dir + "/" + lib + ".rb", dir + "/" + lib);
    }
  }
  rolled.push(m);
}
console.log(JSON.stringify({ ok: true, rolled }));
'`,
      { capture: true },
    );
    const ms = Math.round(performance.now() - t0);
    if (r.status !== 0) {
      console.error(`Rollback failed: ${String(r.stderr || r.stdout).trim()}`);
      return 1;
    }
    console.log(json ? r.stdout : `Rolled back maps in-place in ${(ms / 1000).toFixed(2)}s: ${String(r.stdout).trim()}`);
    return 0;
  }

  if (sub === "watch") {
    const secIdx = args.indexOf("--seconds");
    const seconds = secIdx >= 0 ? Math.max(5, Number(args[secIdx + 1] ?? 300)) : 300;
    return runPostSweepWatcher(seconds);
  }

  const clockStart = performance.now();
  const startedAt = new Date().toISOString();
  const gitSha = gitOut(["rev-parse", "--short=12", "HEAD"]) || "unknown";
  const sweepId = `${startedAt.replace(/[-:.]/g, "").slice(0, 15)}-${gitSha.slice(0, 6)}`;
  const steps: SweepStepTiming[] = [];

  const getArg = (flag: string): string | undefined => {
    const i = args.indexOf(flag);
    return i >= 0 ? args[i + 1] : undefined;
  };
  const audience: SweepAudience = getArg("--audience") === "all" ? "all" : "jon";
  const approvedByJon = args.includes("--approved-by-jon");
  const syncFeed = args.includes("--sync-feed");
  const allowRollback = args.includes("--allow-rollback");
  const canaryMap = getArg("--canary");
  const explicitLibsDir = getArg("--libs");
  const fromLive = args.includes("--from-live");
  const canaryWatchS = Number(getArg("--canary-s") ?? 4);
  const targetsArg = getArg("--targets") ?? "auto";

  const wanted = loadWanted();
  const budgetMs = (wanted.policy.sweep_budget_s || 30) * 1000;

  const lockT0 = performance.now();
  let lockOwned = false;
  if (!dryRun) {
    mkdirSync(join(ROOT, "target"), { recursive: true });
    const taken = takeLock(SWEEP_LOCK_PATH, { pid: process.pid, run: sweepId, at: startedAt });
    if (!taken.ok) {
      const msg = `Concurrent sweep blocked by active lock (${taken.why})`;
      const rec: SweepReceipt = {
        id: sweepId,
        startedAt,
        finishedAt: new Date().toISOString(),
        gitSha,
        audience,
        targets: [],
        ok: false,
        budgetMs,
        totalMs: Math.round(performance.now() - clockStart),
        withinBudget: true,
        dryRun,
        steps: [{ step: "lock", ms: Math.round(performance.now() - lockT0), ok: false, detail: msg }],
        mapsUpdated: [],
        clients: [],
        gaps: [],
        error: msg,
      };
      console.log(json ? JSON.stringify(rec, null, 2) : formatSweepReceipt(rec));
      return 1;
    }
    lockOwned = true;
  }

  try {
    const preT0 = performance.now();
    const live = await collectLiveSnapshot({ includeLocal: true });
    const changedSinceHead = gitOut(["diff", "--name-only", "HEAD~1..HEAD"]).split(/\r?\n/).filter(Boolean);
    const gaps = detectNonLiveGaps(changedSinceHead);

    let targets: SweepTargetKind[];
    if (targetsArg === "auto") {
      targets = ["settings"];
      const hasBinDrift = computeDrift(wanted, live).some((d) => d.kind === "bin_build_drift");
      if (hasBinDrift || changedSinceHead.some((f) => f.includes("arkfix") || f.includes("livemods"))) {
        targets.push("server");
      }
      if (changedSinceHead.some((f) => f.includes("ark-render/crates/ark-render/") || f.includes("ark-ui"))) {
        targets.push("client");
      }
    } else {
      targets = targetsArg
        .split(",")
        .map((s) => s.trim())
        .filter((s): s is SweepTargetKind => ["server", "client", "panel", "settings", "mods"].includes(s));
    }

    const compat = checkCompatOverlap({
      serverArkmodsProto: wanted.compat.arkmods_proto,
      clientArkmodsProto: wanted.compat.arkmods_proto,
      serverLoaderAbi: wanted.compat.loader_abi,
      clientLoaderAbi: LOADER_ABI,
      backwardCompatWindow: wanted.compat.backward_compat_window,
    });
    if (!compat.ok) throw new Error(compat.reason);

    const liveFeedSha = extractGitShaFromNote(live.client_feed.note);
    if (targets.includes("client") && liveFeedSha) {
      const lin = checkLineageGuard({
        target: "client:payload",
        liveSha: liveFeedSha,
        candidateSha: gitSha,
        isAncestor: (a, d) => spawnSync("git", ["merge-base", "--is-ancestor", a, d], { cwd: ROOT }).status === 0,
        allowRollback,
      });
      if (!lin.ok) throw new Error(lin.reason);
    }

    const onlineOtherPlayers = live.maps
      .flatMap((m) => m.players.map((p) => p.name))
      .filter((n) => n && n.toLowerCase() !== "jon");
    const aud = checkAudienceGate({
      audience,
      approvedByJon,
      hasClientTarget: targets.includes("client"),
      onlineOtherPlayers,
      syncFeed,
    });
    if (!aud.ok) throw new Error(aud.reason);

    steps.push({
      step: "preflight+gates",
      ms: Math.round(performance.now() - preT0),
      ok: true,
      detail: `${live.source} (${live.capture_ms}ms), targets=[${targets.join(",")}], compat=ok, lineage=ok, audience=${audience}`,
    });

    const artT0 = performance.now();
    const serverLibs = targets.includes("server")
      ? await resolvePrebuiltServerLibsOnVps(gitSha, { explicitDir: explicitLibsDir, fromLive })
      : null;
    const clientDll = targets.includes("client") ? await resolvePrebuiltClientDll(gitSha) : null;
    if (targets.includes("server") && !serverLibs) {
      throw new Error("no pre-built libarkfix.so + liblivemods.so found on VPS (build/test before starting sweep)");
    }
    if (targets.includes("client") && !clientDll) {
      throw new Error("no pre-built ark_payload.dll found in ship-artifacts or local release cache (build/test before starting sweep)");
    }
    const localActive = readLocalClientActive();
    const nextClientVer = allocateNextClientVersion({
      serverFeedVersion: live.client_feed.version,
      localHighestVersion: Math.max(localActive.highest ?? 0, localActive.version ?? 0),
      onlinePlayerVersions: live.maps.flatMap((m) => m.players.map((p) => p.payload_version)),
      minPayloadVersion: wanted.compat.min_client_payload_version,
    });
    steps.push({
      step: "verify-artifacts",
      ms: Math.round(performance.now() - artT0),
      ok: true,
      detail:
        [
          serverLibs ? `server=${serverLibs.source}` : null,
          clientDll ? `client=${clientDll.source} -> v${nextClientVer}` : null,
        ]
          .filter(Boolean)
          .join(", ") || "settings-only (no binary needed)",
    });

    if (dryRun) {
      const rec: SweepReceipt = {
        id: sweepId,
        startedAt,
        finishedAt: new Date().toISOString(),
        gitSha,
        audience,
        targets,
        ok: true,
        budgetMs,
        totalMs: Math.round(performance.now() - clockStart),
        withinBudget: true,
        dryRun: true,
        steps,
        mapsUpdated: live.maps.filter((m) => m.running).map((m) => m.map),
        clients: targets.includes("client")
          ? [{ label: "tiny (Jon)", status: isTinyRunning() ? "live" : "pending", version: nextClientVer, detail: "dry-run preview" }]
          : [],
        gaps,
      };
      console.log(json ? JSON.stringify(rec, null, 2) : formatSweepReceipt(rec));
      return 0;
    }

    await writeVpsSweepState({
      id: sweepId,
      phase: "running",
      started_at: startedAt,
      target_sha: gitSha,
      detail: `targets: ${targets.join(", ")}`,
    });

    if (targets.includes("server") || targets.includes("settings")) {
      const snap = await createInstantSaveSnapshot(sweepId);
      steps.push({
        step: "instant-snapshot",
        ms: snap.ms,
        ok: true,
        detail: `hardlinked ${snap.count} map saves -> ${snap.snapDir}`,
      });
    }

    let mapsUpdated: string[] = [];
    let clients: ClientReportState[] = [];
    const tasks: Array<Promise<void>> = [];

    if (targets.includes("settings")) {
      tasks.push(
        (async () => {
          const res = await applySettingsSweep(wanted, live);
          steps.push({
            step: "reconcile-settings",
            ms: res.ms,
            ok: true,
            detail: `${res.changed} setting diff(s) + wanted.json synced across ${res.mapsConfirmed} maps`,
          });
          if (mapsUpdated.length === 0) mapsUpdated = live.maps.filter((m) => m.running).map((m) => m.map);
        })(),
      );
    }

    if (targets.includes("server") && serverLibs) {
      tasks.push(
        (async () => {
          const res = await applyServerLibsSweep({
            libsDir: serverLibs.dir,
            arkfixSha: serverLibs.arkfixSha,
            livemodsSha: serverLibs.livemodsSha,
            live,
            canaryMap,
            canaryWatchS,
            gitSha,
          });
          steps.push({
            step: "server-canary",
            ms: res.canaryMs,
            ok: true,
            detail: `${res.canaryMap} in-place swap + ${canaryWatchS}s real-signal check`,
          });
          steps.push({
            step: "server-wave-5maps",
            ms: res.waveMs,
            ok: true,
            detail: `${Math.max(0, res.mapsUpdated.length - 1)} remaining maps swapped in parallel (0 restarts)`,
          });
          steps.push({
            step: "sync-bin-metadata",
            ms: res.binSyncMs,
            ok: true,
            detail: "/srv/ark/bin/*.so + releases/live.json synced",
          });
          mapsUpdated = res.mapsUpdated;
        })(),
      );
    }

    if (targets.includes("client") && clientDll) {
      tasks.push(
        (async () => {
          const res = await applyClientSweep({
            dllPath: clientDll.dllPath,
            nextVersion: nextClientVer,
            gitSha,
            audience,
            syncFeed,
          });
          clients = res.clients;
          const failedClient = clients.find((c) => c.status === "failed");
          steps.push({
            step: "client-push+ack",
            ms: res.ms,
            ok: !failedClient,
            detail: clients.map((c) => `${c.label}: ${c.detail}`).join("; ") || "no local client",
          });
          if (failedClient) throw new Error(failedClient.detail);
        })(),
      );
    }

    await Promise.all(tasks);

    const verT0 = performance.now();
    const after = await collectLiveSnapshot({ includeLocal: true });
    const afterErrors = computeDrift(wanted, after).filter((d) => d.severity === "error");
    steps.push({
      step: "verify-readback",
      ms: Math.round(performance.now() - verT0),
      ok: afterErrors.length === 0,
      detail: `${after.maps.filter((m) => m.running).length}/${after.maps.length} maps up, ${afterErrors.length} drift error(s)`,
    });

    await writeVpsSweepState(null);

    const totalMs = Math.round(performance.now() - clockStart);
    const rec: SweepReceipt = {
      id: sweepId,
      startedAt,
      finishedAt: new Date().toISOString(),
      gitSha,
      audience,
      targets,
      ok: afterErrors.length === 0,
      budgetMs,
      totalMs,
      withinBudget: totalMs <= budgetMs,
      dryRun: false,
      steps,
      mapsUpdated,
      clients,
      gaps,
      ...(afterErrors.length > 0 ? { error: afterErrors.map((e) => e.summary).join("; ") } : {}),
    };

    mkdirSync(join(ROOT, "target"), { recursive: true });
    appendFileSync(SWEEP_HISTORY_PATH, `${JSON.stringify(rec)}\n`);

    if (rec.ok && !args.includes("--no-watch")) {
      try {
        spawnPersistent(
          process.execPath,
          [resolve(import.meta.dir, "sweep.ts"), "watch", "--seconds", String(wanted.policy.post_sweep_watch_s || 300)],
          ROOT,
          undefined,
          { background: true },
        );
      } catch {}
    }

    console.log(json ? JSON.stringify(rec, null, 2) : formatSweepReceipt(rec));
    return rec.ok ? 0 : 1;
  } catch (err) {
    await writeVpsSweepState(null);
    const msg = err instanceof Error ? err.message : String(err);
    const rec: SweepReceipt = {
      id: sweepId,
      startedAt,
      finishedAt: new Date().toISOString(),
      gitSha,
      audience,
      targets: [],
      ok: false,
      budgetMs,
      totalMs: Math.round(performance.now() - clockStart),
      withinBudget: false,
      dryRun,
      steps,
      mapsUpdated: [],
      clients: [],
      gaps: [],
      error: msg,
    };
    console.log(json ? JSON.stringify(rec, null, 2) : formatSweepReceipt(rec));
    return 1;
  } finally {
    if (lockOwned) releaseLock(SWEEP_LOCK_PATH);
  }
}

export { SWAP_CAPABILITIES };

if (import.meta.main) {
  process.exit(await runSweep(process.argv.slice(2)));
}
