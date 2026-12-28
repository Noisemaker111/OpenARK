// `vps.ts panel`: put this checkout's panel (`openark-panel` Blood binary, plus `ark` and `arkswarm`
// and declared built-in server mods) live on the host without a full release. Maps are separate units
// (ark-map@*) and keep running; only the website/API restarts (~1 s).
//
//   bun tools/vps.ts panel [--dry-run] [--bin <host path to ark>] [--panel-bin <host path to openark-panel>] [--no-mod-reload]
//
// Steps, each one timed line:
//   live     what the box runs and from which commit (live-build.ts): a binary whose sources have not changed since is not
//            built again. Until Dec 26 every run built all three for 4 min, also when only a mod's texture had changed
//   build    Linux Blood `openark-panel` (via `blood-t3` on Linux compute, uploaded to an immutable
//            `live/panel-<hash12>/` dir, or reused via `--panel-bin`), plus `ark` + `arkswarm`
//            (`buildGateTools`, or reused via `--bin`)
//   install  keep the running binaries as /srv/ark/releases/{openark-panel,ark,arkswarm}.prev, atomic mv
//            into /srv/ark/bin, `systemctl restart ark-panel`, wait for /api/auth/info and verify
//            MainPID's /proc/$PID/exe matches the new `openark-panel`; on failure roll back all three
//   restore  `ark-restore` (the program behind `ark restore`) into /srv/ark/bin when its sources changed; nothing restarts
//   mods     sync declared built-in mod files (`BUILTIN_MODS_JSON` in `blood/panel/builtin_mods.blood`)
//            atomically into /srv/ark/server/ShooterGame/Content/Mods/ if missing or changed
//   reload   running maps that show older files of those mods take the new ones in place, players on
//            (mod-reload.ts). `openark ship` passes --no-mod-reload and does it once players can get the client
// The release pointer (releases/live.json) is not touched: `ark release` still owns full releases and
// their rollback.
import { spawn } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync, mkdirSync, readdirSync, readFileSync, rmSync, statSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { builtinModDirs, checkBuiltinCookedMods, parseManifest } from "../../../tools/mod-infra.ts";
import { checkPanelDistFreshness } from "../lib/panel-dist.ts";
import { packDeltaFiles, REPO, shQuote, sshRun, type SshResult } from "../lib/ssh.ts";
import { checkWithLiveGuard, parseRollbackFlags, recordWithLiveGuard } from "../lib/live-guard.ts";
import { PANEL_BLOOD_INPUTS, panelRustInputs, RESTORE_BLOOD_INPUTS } from "../../../tools/ship-inputs.ts";
import { buildGateTools, liveWorkspace } from "./live.ts";
import { changedFiles, panelCommit, readLiveBuild } from "./live-build.ts";
import { reloadMods, staleMods } from "./mod-reload.ts";

export const PANEL_BIN_NAME = "openark-panel";
export const RESTORE_BIN = "/srv/ark/bin/ark-restore";
export const REMOTE_MODS_ROOT = "/srv/ark/server/ShooterGame/Content/Mods";
const BLOOD_PANEL_REL = "blood";
const BLOOD_PANEL_ENTRY = "openark_panel.main";
const BLOOD_PANEL_TARGET = "x86_64-unknown-linux-gnu";
const BLOOD_PANEL_BUILD_TIMEOUT_MS = 600_000;

export interface PanelInstallResult {
  state: "installed" | "same" | "rolled-back" | "failed";
  oldHash: string;
  newHash: string;
  restartMs: number | null;
  detail: string;
}

export interface BuiltinModFile {
  rel: string;
  sha256: string;
}

export interface BuiltinModPayload {
  id: string;
  name: string;
  distDir: string;
  serverFiles: string[];
  files: BuiltinModFile[];
}

export interface BuiltinModSyncResult {
  state: "synced" | "same" | "dry-run" | "failed";
  modId: string;
  count: number;
  detail: string;
}

/** Parses the install script's last PANEL_* line. */
export function parsePanelInstall(out: string): PanelInstallResult {
  const m = out.match(/^PANEL_(OK|SAME|ROLLED_BACK) ([0-9a-f]{64}|-) ([0-9a-f]{64})(?: (\d+))?$/m);
  if (!m) return { state: "failed", oldHash: "", newHash: "", restartMs: null, detail: out.trim().split(/\r?\n/).slice(-15).join("\n") };
  const state = m[1] === "OK" ? "installed" : m[1] === "SAME" ? "same" : "rolled-back";
  const detail = state === "rolled-back" ? out.trim().split(/\r?\n/).slice(-15).join("\n") : "";
  return { state, oldHash: m[2]!, newHash: m[3]!, restartMs: m[4] ? Number(m[4]) : null, detail };
}

/** Parses the built-in mod sync script's BUILTIN_MOD_* line. */
export function parseBuiltinModSync(out: string): BuiltinModSyncResult {
  const m = out.match(/^BUILTIN_MOD_(SYNCED|SAME|DRY_RUN) (\S+) (\d+)$/m);
  if (!m) return { state: "failed", modId: "", count: 0, detail: out.trim().split(/\r?\n/).slice(-15).join("\n") };
  const state = m[1] === "SYNCED" ? "synced" : m[1] === "SAME" ? "same" : "dry-run";
  return { state, modId: m[2]!, count: Number(m[3]!), detail: "" };
}

/**
 * Restarts ark-panel as the `ark` user. The polkit rule from deploy/cpu-priority.sh lets `ark`
 * restart ark-panel (and ark-map@*) with no password, so plain `systemctl restart` is the path;
 * serve waits for running map jobs, then exits, and Restart=always starts the new binary 3 s later.
 * (The old SIGTERM-MainPID fallback existed only because that rule was missing on the box.)
 */
const PANEL_RESTART = `restart_panel() {
  systemctl --no-ask-password restart ark-panel
}`;

/**
 * The host-side install: backup `openark-panel`, `ark`, and `arkswarm`, atomically swap all three
 * into `/srv/ark/bin/`, restart `ark-panel`, wait for `/api/auth/info` and verify `MainPID`'s
 * `/proc/$PID/exe` matches the new `openark-panel` binary; roll back all three on failure.
 */
export function panelInstallScript(panelBin: string, ark: string, swarm: string, dryRun: boolean, gitSha = ""): string {
  return `set -uo pipefail
A=/srv/ark; new_panel=${shQuote(panelBin)}; new_ark=${shQuote(ark)}; sw=${shQuote(swarm)}; git_sha=${shQuote(gitSha)}
[ -x "$new_panel" ] && [ -x "$new_ark" ] && [ -x "$sw" ] || { echo "built panel missing: $new_panel $new_ark $sw"; exit 1; }
newh=$(sha256sum "$new_panel" | cut -c1-64)
oldh=$( [ -f "$A/bin/openark-panel" ] && sha256sum "$A/bin/openark-panel" | cut -c1-64 || echo -)
new_arkh=$(sha256sum "$new_ark" | cut -c1-64)
old_arkh=$( [ -f "$A/bin/ark" ] && sha256sum "$A/bin/ark" | cut -c1-64 || echo -)
new_swh=$(sha256sum "$sw" | cut -c1-64)
old_swh=$( [ -f "$A/bin/arkswarm" ] && sha256sum "$A/bin/arkswarm" | cut -c1-64 || echo -)
live_pid=$(systemctl show -p MainPID --value ark-panel 2>/dev/null || echo 0)
live_exeh=$( [ "\${live_pid:-0}" -gt 0 ] 2>/dev/null && sha256sum "/proc/$live_pid/exe" 2>/dev/null | cut -c1-64 || echo -)
if [ "$oldh" = "$newh" ] && [ "$old_arkh" = "$new_arkh" ] && [ "$old_swh" = "$new_swh" ] && [ "$live_exeh" = "$newh" ]; then echo "PANEL_SAME $oldh $newh"; exit 0; fi
${dryRun ? `echo "would install $new_panel over $A/bin/openark-panel, $new_ark over $A/bin/ark, $sw over $A/bin/arkswarm and restart ark-panel"; echo "PANEL_SAME $oldh $newh"; exit 0` : ""}
mkdir -p "$A/releases"
if [ -f "$A/bin/openark-panel" ]; then install -m 755 "$A/bin/openark-panel" "$A/releases/openark-panel.prev.tmp" && mv "$A/releases/openark-panel.prev.tmp" "$A/releases/openark-panel.prev"; fi
if [ -f "$A/bin/ark" ]; then install -m 755 "$A/bin/ark" "$A/releases/ark.prev.tmp" && mv "$A/releases/ark.prev.tmp" "$A/releases/ark.prev"; fi
if [ -f "$A/bin/arkswarm" ]; then install -m 755 "$A/bin/arkswarm" "$A/releases/arkswarm.prev.tmp" && mv "$A/releases/arkswarm.prev.tmp" "$A/releases/arkswarm.prev"; fi
install -m 755 "$new_panel" "$A/bin/openark-panel.new" && mv "$A/bin/openark-panel.new" "$A/bin/openark-panel"
install -m 755 "$new_ark" "$A/bin/ark.new" && mv "$A/bin/ark.new" "$A/bin/ark"
install -m 755 "$sw" "$A/bin/arkswarm.new" && mv "$A/bin/arkswarm.new" "$A/bin/arkswarm"
${PANEL_RESTART}
t0=$(date +%s%3N)
if restart_panel && watch-run wait --http http://127.0.0.1:8080/api/auth/info --stall 15 --quiet && systemctl is-active --quiet ark-panel \\
  && [ "$(sha256sum /proc/$(systemctl show -p MainPID --value ark-panel)/exe 2>/dev/null | cut -c1-64)" = "$newh" ]; then
  printf '{"sha":"%s","sha256":"%s","ark_sha256":"%s","installed_at":"%s","source":"vps-panel"}\\n' "\${git_sha:-unknown}" "$newh" "$new_arkh" "$(date -u +%Y-%m-%dT%H:%M:%SZ)" > "$A/releases/current.json.tmp" && mv "$A/releases/current.json.tmp" "$A/releases/current.json"
  echo "PANEL_OK $oldh $newh $(( $(date +%s%3N) - t0 ))"; exit 0
fi
journalctl -u ark-panel -n 20 --no-pager 2>&1 || true
if [ -f "$A/releases/openark-panel.prev" ] || [ -f "$A/releases/ark.prev" ] || [ -f "$A/releases/arkswarm.prev" ]; then
  [ -f "$A/releases/openark-panel.prev" ] && install -m 755 "$A/releases/openark-panel.prev" "$A/bin/openark-panel.rb" && mv "$A/bin/openark-panel.rb" "$A/bin/openark-panel"
  [ -f "$A/releases/ark.prev" ] && install -m 755 "$A/releases/ark.prev" "$A/bin/ark.rb" && mv "$A/bin/ark.rb" "$A/bin/ark"
  [ -f "$A/releases/arkswarm.prev" ] && install -m 755 "$A/releases/arkswarm.prev" "$A/bin/arkswarm.rb" && mv "$A/bin/arkswarm.rb" "$A/bin/arkswarm"
  restart_panel || true
fi
echo "PANEL_ROLLED_BACK $oldh $newh"; exit 1
`;
}

/** `arkswarm` sits beside the `ark` binary in a gate dir (`<dir>/arkswarm`). */
export function swarmFromBin(bin: string): string {
  const clean = bin.replace(/\/+$/, "");
  const slash = clean.lastIndexOf("/");
  if (slash < 0) throw new Error(`--bin ${bin}: expected a host path to the ark binary (e.g. <gate dir>/ark)`);
  return `${clean.slice(0, slash)}/arkswarm`;
}

/** Parses `panel [--dry-run] [--bin <host ark path>] [--panel-bin <host openark-panel path>]`. */
export function parsePanelArgs(args: string[]): { bin?: string; panelBin?: string; dryRun: boolean } {
  const i = args.indexOf("--bin");
  const bin = i >= 0 ? args[i + 1] : undefined;
  if (i >= 0 && (!bin || bin.startsWith("--"))) throw new Error("panel --bin: expected a host path to the ark binary built earlier in this run");
  if (bin) swarmFromBin(bin); // validates it is a path
  const p = args.indexOf("--panel-bin");
  const panelBin = p >= 0 ? args[p + 1] : undefined;
  if (p >= 0 && (!panelBin || panelBin.startsWith("--") || !panelBin.includes("/"))) {
    throw new Error("panel --panel-bin: expected a host path to the openark-panel binary");
  }
  const res: { bin?: string; panelBin?: string; dryRun: boolean } = { bin, dryRun: args.includes("--dry-run") };
  if (panelBin !== undefined) res.panelBin = panelBin;
  return res;
}

/** Bash uploading stdin as `remotePath` on the host (0755, atomic mv) and printing its SHA-256. */
export function panelUploadScript(remotePath: string): string {
  const dir = dirname(remotePath);
  const tmp = `${remotePath}.tmp.$$`;
  return `mkdir -p ${shQuote(dir)} && cat > ${shQuote(tmp)} && chmod 755 ${shQuote(tmp)} && mv -f ${shQuote(tmp)} ${shQuote(remotePath)} && sha256sum ${shQuote(remotePath)}`;
}

/** `blood-t3` argv that builds the Linux `openark-panel` binary on compute and pulls it to `localOutPath`. */
export function bloodPanelBuildArgs(localOutPath: string): string[] {
  return bloodBuildArgs(BLOOD_PANEL_REL, BLOOD_PANEL_ENTRY, PANEL_BIN_NAME, localOutPath);
}

function bloodBuildArgs(workspace: string, entry: string, name: string, localOutPath: string): string[] {
  return [
    workspace,
    "--pull",
    `build/${name}:${localOutPath}`,
    "--",
    "build",
    entry,
    "--release",
    "--target",
    BLOOD_PANEL_TARGET,
    "-o",
    `build/${name}`,
  ];
}

export type RunBloodT3 = (args: string[], cwd: string) => Promise<{ code: number; log: string }>;

const spawnBloodT3: RunBloodT3 = (args, cwd) =>
  new Promise((done) => {
    let out = "";
    let settled = false;
    const finish = (r: { code: number; log: string }) => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      done(r);
    };
    const p = spawn("blood-t3", args, { cwd, stdio: ["ignore", "pipe", "pipe"], windowsHide: true });
    const timer = setTimeout(() => {
      try {
        p.kill("SIGKILL");
      } catch {}
      finish({ code: 124, log: `${out}\n[panel] blood-t3 build timed out after ${BLOOD_PANEL_BUILD_TIMEOUT_MS / 1000}s` });
    }, BLOOD_PANEL_BUILD_TIMEOUT_MS);
    const pump = (d: Buffer) => {
      out += String(d);
    };
    p.stdout.on("data", pump);
    p.stderr.on("data", pump);
    p.on("error", (e) => finish({ code: 127, log: `${out}\n${e.message}` }));
    p.on("close", (c) => finish({ code: c ?? 1, log: out }));
  });

export interface BloodPanelBuildDeps {
  repoRoot?: string;
  runBloodT3?: RunBloodT3;
  runSsh?: typeof sshRun;
  say?: (s: string) => void;
  label?: () => string;
}

/**
 * Builds the Linux Blood `openark-panel` binary on compute via `blood-t3`, verifies it is a Linux
 * ELF executable, and uploads it atomically into an immutable `$WS/live/panel-<hash12>/openark-panel`
 * directory on the game host.
 */
export async function buildAndStageBloodPanel(deps: BloodPanelBuildDeps = {}): Promise<{ panelBin: string; sha256: string; sizeBytes: number; ms: number }> {
  const repoRoot = deps.repoRoot ?? join(REPO, "..");
  const runBloodT3 = deps.runBloodT3 ?? spawnBloodT3;
  const runSsh = deps.runSsh ?? sshRun;
  const say = deps.say ?? console.log;
  const label = deps.label?.() ?? `${process.pid}-${Date.now().toString(36)}`;
  const tmpDir = resolve(repoRoot, "target", "vps-panel-build", label);
  const localOut = join(tmpDir, PANEL_BIN_NAME);
  mkdirSync(tmpDir, { recursive: true });
  const t0 = performance.now();
  try {
    const { bytes, sha256 } = await builtProgram(runBloodT3, bloodPanelBuildArgs(localOut), localOut, repoRoot);
    const remotePath = `${liveWorkspace().ws}/live/panel-${sha256.slice(0, 12)}/${PANEL_BIN_NAME}`;
    const probe = await runSsh(`test -x ${shQuote(remotePath)} && sha256sum ${shQuote(remotePath)} 2>/dev/null || true`, { capture: true });
    const existingSha = String(probe.stdout).match(/([0-9a-f]{64})/)?.[1] ?? "";
    if (existingSha !== sha256) {
      say(`uploading ${PANEL_BIN_NAME} (${(bytes.length / 1_048_576).toFixed(2)} MiB) to ${remotePath}`);
      const up: SshResult = await runSsh(panelUploadScript(remotePath), { input: bytes, capture: true });
      const remoteSha = String(up.stdout).match(/([0-9a-f]{64})/)?.[1] ?? "";
      if (up.status !== 0 || remoteSha !== sha256) {
        throw new Error(`uploaded ${PANEL_BIN_NAME} SHA-256 mismatch for ${remotePath}: got ${remoteSha.slice(0, 12) || `exit ${up.status}`}, expected ${sha256.slice(0, 12)}`);
      }
    }
    const ms = Math.round(performance.now() - t0);
    return { panelBin: remotePath, sha256, sizeBytes: bytes.length, ms };
  } finally {
    rmSync(tmpDir, { recursive: true, force: true });
  }
}

/** Runs one `blood-t3` build and returns the Linux program it pulled to `localOut`. */
async function builtProgram(runBloodT3: RunBloodT3, args: string[], localOut: string, repoRoot: string): Promise<{ bytes: Buffer; sha256: string }> {
  const { code, log } = await runBloodT3(args, repoRoot);
  if (code !== 0 || !existsSync(localOut)) {
    const tail = log.trim().split(/\r?\n/).slice(-30).join("\n");
    throw new Error(`blood-t3 ${args[0]} build failed (exit ${code}):\n${tail}`);
  }
  const bytes = readFileSync(localOut);
  if (bytes.length < 4 || bytes[0] !== 0x7f || bytes[1] !== 0x45 || bytes[2] !== 0x4c || bytes[3] !== 0x46) {
    throw new Error(`built ${localOut.split(/[\\/]/).pop()} is not a Linux ELF executable (${bytes.length} bytes)`);
  }
  return { bytes, sha256: createHash("sha256").update(bytes).digest("hex") };
}

/** Builds `ark-restore` and puts it on the host in one move. It runs only when asked, so nothing restarts. */
export async function installRestoreTool(deps: BloodPanelBuildDeps = {}): Promise<{ sha256: string; sizeBytes: number }> {
  const repoRoot = deps.repoRoot ?? join(REPO, "..");
  const label = deps.label?.() ?? `${process.pid}-${Date.now().toString(36)}`;
  const tmpDir = resolve(repoRoot, "target", "vps-restore-build", label);
  const localOut = join(tmpDir, "ark-restore");
  mkdirSync(tmpDir, { recursive: true });
  try {
    const args = bloodBuildArgs(".", "blood_ark_restore.main", "ark-restore", localOut);
    const { bytes, sha256 } = await builtProgram(deps.runBloodT3 ?? spawnBloodT3, args, localOut, repoRoot);
    const up = await (deps.runSsh ?? sshRun)(panelUploadScript(RESTORE_BIN), { input: bytes, capture: true });
    if (up.status !== 0 || !String(up.stdout).includes(sha256)) throw new Error(`${RESTORE_BIN} was not installed: ${String(up.stderr || up.stdout).trim()}`);
    return { sha256, sizeBytes: bytes.length };
  } finally {
    rmSync(tmpDir, { recursive: true, force: true });
  }
}

function collectModFiles(distDir: string, relEntry: string, out: BuiltinModFile[]) {
  const abs = join(distDir, relEntry);
  const st = statSync(abs);
  if (st.isFile()) {
    const sha256 = createHash("sha256").update(readFileSync(abs)).digest("hex");
    out.push({ rel: relEntry.replace(/\\/g, "/"), sha256 });
    return;
  }
  if (!st.isDirectory()) throw new Error(`built-in mod entry is neither file nor directory: ${abs}`);
  for (const ent of readdirSync(abs, { withFileTypes: true }).sort((a, b) => a.name.localeCompare(b.name))) {
    collectModFiles(distDir, `${relEntry.replace(/\\/g, "/")}/${ent.name}`, out);
  }
}

/**
 * Discovers every built-in mod declared in `blood/panel/builtin_mods.blood` (`BUILTIN_MODS_JSON`)
 * and resolves its built `dist/` files under `ark-render/tools/mod/<name>/dist/`.
 */
export function discoverBuiltinMods(repoRoot = join(REPO, "..")): BuiltinModPayload[] {
  const manifestPath = join(repoRoot, "blood", "panel", "builtin_mods.blood");
  const mods = parseManifest(readFileSync(manifestPath, "utf8"));
  const check = checkBuiltinCookedMods(repoRoot, mods);
  if (!check.ok) throw new Error(check.detail);
  const byId = builtinModDirs(repoRoot);
  return mods.map((m) => {
    const distDir = byId.get(m.id)?.dist;
    if (!distDir || !existsSync(distDir)) {
      throw new Error(`built-in mod ${m.id} (${m.name}) has no dist/ directory under ark-render/tools/mod/*/dist`);
    }
    const files: BuiltinModFile[] = [];
    for (const entry of m.server_files) {
      const abs = join(distDir, entry);
      if (!existsSync(abs)) {
        throw new Error(`built-in mod ${m.id} (${m.name}) is missing ${entry} in ${distDir}`);
      }
      collectModFiles(distDir, entry, files);
    }
    files.sort((a, b) => a.rel.localeCompare(b.rel));
    return { id: m.id, name: m.name, distDir, serverFiles: [...m.server_files], files };
  });
}

/**
 * Host-side Bun script (receives `packDeltaFiles` output on stdin) that verifies a built-in mod's
 * files under `modsRoot` and atomically installs them if missing or changed.
 */
export function builtinModSyncScript(
  mod: Pick<BuiltinModPayload, "id" | "serverFiles" | "files">,
  dryRun: boolean,
  modsRoot = REMOTE_MODS_ROOT,
): string {
  const spec = JSON.stringify({
    modId: mod.id,
    modsRoot,
    serverFiles: mod.serverFiles,
    files: mod.files,
    dryRun,
  });
  const js = `
const fs = require("node:fs");
const path = require("node:path");
const crypto = require("node:crypto");
const zlib = require("node:zlib");
const spec = ${spec};
const shaOf = (p) => crypto.createHash("sha256").update(fs.readFileSync(p)).digest("hex");
const listFiles = (dir, prefix, out) => {
  for (const ent of fs.readdirSync(dir, { withFileTypes: true })) {
    const rel = prefix ? prefix + "/" + ent.name : ent.name;
    const abs = path.join(dir, ent.name);
    if (ent.isDirectory()) listFiles(abs, rel, out);
    else if (ent.isFile()) out.push(rel);
  }
};
const expected = new Map(spec.files.map((f) => [f.rel, f.sha256]));
let changed = 0;
for (const [rel, want] of expected) {
  const dst = path.join(spec.modsRoot, rel);
  if (!fs.existsSync(dst) || !fs.statSync(dst).isFile() || shaOf(dst) !== want) changed++;
}
for (const entry of spec.serverFiles) {
  const dst = path.join(spec.modsRoot, entry);
  if (fs.existsSync(dst) && fs.statSync(dst).isDirectory()) {
    const actual = [];
    listFiles(dst, entry, actual);
    for (const rel of actual) if (!expected.has(rel)) changed++;
  }
}
if (changed === 0) {
  console.log("BUILTIN_MOD_SAME " + spec.modId + " " + spec.files.length);
  process.exit(0);
}
if (spec.dryRun) {
  console.log("BUILTIN_MOD_DRY_RUN " + spec.modId + " " + changed);
  process.exit(0);
}
fs.mkdirSync(spec.modsRoot, { recursive: true });
const stage = path.join(spec.modsRoot, ".openark-builtin-" + spec.modId + "-" + process.pid);
fs.rmSync(stage, { recursive: true, force: true });
fs.mkdirSync(stage, { recursive: true });
try {
  const raw = zlib.inflateSync(fs.readFileSync(0));
  let off = 0;
  const rx = (n) => { const s = raw.subarray(off, off + n); off += n; return s; };
  while (off < raw.length) {
    const plen = rx(4).readUInt32LE(0);
    if (plen === 0) break;
    const rel = rx(plen).toString("utf8");
    const want = rx(32).toString("hex");
    const dlen = rx(4).readUInt32LE(0);
    const data = rx(dlen);
    const got = crypto.createHash("sha256").update(data).digest("hex");
    if (got !== want) throw new Error("checksum mismatch for " + rel);
    const dst = path.join(stage, rel);
    fs.mkdirSync(path.dirname(dst), { recursive: true });
    fs.writeFileSync(dst, data, { mode: 0o644 });
  }
  for (const entry of spec.serverFiles) {
    const src = path.join(stage, entry);
    const dst = path.join(spec.modsRoot, entry);
    const st = fs.statSync(src);
    if (st.isFile()) {
      fs.renameSync(src, dst);
    } else if (st.isDirectory()) {
      const backup = dst + ".old." + process.pid;
      fs.rmSync(backup, { recursive: true, force: true });
      const hadOld = fs.existsSync(dst);
      if (hadOld) fs.renameSync(dst, backup);
      try {
        fs.renameSync(src, dst);
      } catch (e) {
        if (hadOld && fs.existsSync(backup) && !fs.existsSync(dst)) fs.renameSync(backup, dst);
        throw e;
      }
      if (hadOld) fs.rmSync(backup, { recursive: true, force: true });
    }
  }
  for (const [rel, want] of expected) {
    const dst = path.join(spec.modsRoot, rel);
    if (!fs.existsSync(dst) || shaOf(dst) !== want) throw new Error("post-install verification failed for " + rel);
  }
  console.log("BUILTIN_MOD_SYNCED " + spec.modId + " " + spec.files.length);
} finally {
  fs.rmSync(stage, { recursive: true, force: true });
}
`;
  return `/usr/local/bin/bun -e ${shQuote(js)}`;
}

/** Syncs every declared built-in mod into `/srv/ark/server/ShooterGame/Content/Mods/` atomically. */
export async function syncBuiltinMods(
  dryRun: boolean,
  say: (s: string) => void,
  repoRoot = join(REPO, ".."),
  run: typeof sshRun = sshRun,
  mods = discoverBuiltinMods(repoRoot),
): Promise<BuiltinModSyncResult[]> {
  const results: BuiltinModSyncResult[] = [];
  for (const mod of mods) {
    const { buf } = packDeltaFiles(
      mod.distDir,
      mod.files.map((f) => f.rel),
    );
    const r = await run(builtinModSyncScript(mod, dryRun), { input: buf, capture: true });
    const res = parseBuiltinModSync(String(r.stdout));
    if (r.status !== 0 || res.state === "failed") {
      throw new Error(`built-in mod ${mod.id} (${mod.name}) sync failed:\n${res.detail || String(r.stderr || r.stdout).trim()}`);
    }
    if (res.state === "synced") say(`built-in mod ${mod.id} (${mod.name}): synced ${res.count} file(s) into ${REMOTE_MODS_ROOT}`);
    else if (res.state === "dry-run") say(`built-in mod ${mod.id} (${mod.name}) dry run: would sync ${res.count} changed file(s)`);
    else say(`built-in mod ${mod.id} (${mod.name}): already intact (${res.count} file(s))`);
    results.push(res);
  }
  return results;
}

export async function cmdPanel(args: string[]) {
  if (args.includes("--help") || args.includes("-h")) {
    console.log(
      "usage: bun tools/vps.ts panel [--dry-run] [--bin <host ark path>] [--panel-bin <host openark-panel path>] [--no-mod-reload]   (this checkout's openark-panel + ark + arkswarm into /srv/ark/bin and built-in mods into Content/Mods, which running maps then show in place; restarts only ark-panel)",
    );
    return;
  }
  let parsed: ReturnType<typeof parsePanelArgs>;
  try {
    parsed = parsePanelArgs(args);
  } catch (e) {
    console.error((e as Error).message);
    process.exit(2);
  }
  const { dryRun, bin, panelBin } = parsed;
  const dist = checkPanelDistFreshness(REPO);
  if (!dist.ok) {
    console.error(`[panel] REFUSED: ${dist.message}`);
    process.exit(1);
  }
  const rb = parseRollbackFlags(args);
  const t0 = performance.now();
  const say = (s: string) => console.log(`[${((performance.now() - t0) / 1000).toFixed(1).padStart(5)}s] ${s}`);
  try {
    const builtins = discoverBuiltinMods();
    let guardChecked: ReturnType<typeof checkWithLiveGuard> | null = null;
    const live = await readLiveBuild();
    const builtFrom = panelCommit(live);
    const repoRoot = join(REPO, "..");
    const unchanged = async (paths: string[]) => (await changedFiles(repoRoot, builtFrom, paths))?.length === 0;
    if (!dryRun) {
      const liveSha = live.panel?.sha ?? null;
      guardChecked = checkWithLiveGuard({
        repo: REPO,
        target: "openark/panel",
        liveSha,
        requireClean: true,
        rollback: rb.rollback,
        reason: rb.reason,
        noFetch: rb.noFetch,
      });
      say(`live-guard ok: ${guardChecked.action} ${guardChecked.candidate?.slice(0, 9)} (live ${guardChecked.live?.slice(0, 9) ?? "none"})`);
    }
    const resolveGateTools = async (): Promise<{ ark: string; swarm: string; compiled: string }> => {
      if (bin) {
        const swarm = swarmFromBin(bin);
        const check = await sshRun(`test -x ${shQuote(bin)} && test -x ${shQuote(swarm)}`, { capture: true });
        if (check.status !== 0) throw new Error(`panel --bin ${bin}: ${bin} / ${swarm} is not executable on the host (same-run reuse needs the exact binary \`vps live\` just built)`);
        say(`ark tools build: skipped duplicate build, reusing ${bin} (--bin)`);
        return { ark: bin, swarm, compiled: "reused same-run build (--bin)" };
      }
      if (await unchanged(panelRustInputs(repoRoot))) {
        say(`ark tools build: skipped, sources unchanged since the live ${builtFrom}`);
        return { ark: "/srv/ark/bin/ark", swarm: "/srv/ark/bin/arkswarm", compiled: "nothing" };
      }
      const built = await buildGateTools();
      say(`ark tools build: ${built.compiled}; ${built.ark}`);
      return built;
    };
    const resolveBloodPanel = async (): Promise<string> => {
      if (panelBin) {
        const check = await sshRun(`test -x ${shQuote(panelBin)}`, { capture: true });
        if (check.status !== 0) throw new Error(`panel --panel-bin ${panelBin}: ${panelBin} is not executable on the host`);
        say(`openark-panel build: reusing ${panelBin} (--panel-bin)`);
        return panelBin;
      }
      if (await unchanged(PANEL_BLOOD_INPUTS)) {
        say(`openark-panel build: skipped, sources unchanged since the live ${builtFrom}`);
        return "/srv/ark/bin/openark-panel";
      }
      const built = await buildAndStageBloodPanel({ say });
      say(`openark-panel build: ${(built.sizeBytes / 1_048_576).toFixed(2)} MiB (${built.sha256.slice(0, 12)}) in ${(built.ms / 1000).toFixed(1)} s; ${built.panelBin}`);
      return built.panelBin;
    };

    const [b, resolvedPanelBin] = await Promise.all([resolveGateTools(), resolveBloodPanel()]);
    const headSha = Bun.spawnSync(["git", "rev-parse", "--short=12", "HEAD"], { cwd: REPO }).stdout.toString().trim();
    const r = await sshRun(`bash -c ${shQuote(panelInstallScript(resolvedPanelBin, b.ark, b.swarm, dryRun, headSha))} 2>&1`, { capture: true });
    const res = parsePanelInstall(String(r.stdout));
    const short = (h: string) => h.slice(0, 12);
    if (res.state === "installed") {
      if (guardChecked?.candidate) {
        recordWithLiveGuard({
          repo: REPO,
          target: "openark/panel",
          commit: guardChecked.candidate,
          prevCommit: guardChecked.live,
          action: rb.rollback ? "rollback" : "deploy",
          reason: rb.reason,
          artifactSha256: res.newHash,
        });
      }
      say(`panel installed: openark-panel ${short(res.oldHash)} -> ${short(res.newHash)}, ark-panel healthy ${res.restartMs} ms after restart (previous kept as /srv/ark/releases/{openark-panel,ark,arkswarm}.prev)`);
    } else if (res.state === "same") {
      say(dryRun ? `panel dry run: live openark-panel ${short(res.oldHash)}, would install ${short(res.newHash)}` : `panel already live: openark-panel ${short(res.newHash)}`);
    } else {
      if (res.state === "rolled-back" && guardChecked?.live && guardChecked.candidate) {
        recordWithLiveGuard({
          repo: REPO,
          target: "openark/panel",
          commit: guardChecked.live,
          prevCommit: guardChecked.candidate,
          action: "auto-rollback",
          reason: "ark-panel health check failed",
        });
      }
      say(`panel ${res.state}: ${res.state === "rolled-back" ? `new openark-panel ${short(res.newHash)} failed its health check; ${short(res.oldHash)} restored` : "install failed"}\n${res.detail}`);
      process.exit(1);
    }

    const hasRestore = (await sshRun(`test -x ${RESTORE_BIN}`, { capture: true })).status === 0;
    if (hasRestore && (await unchanged(RESTORE_BLOOD_INPUTS))) {
      say(`ark-restore: skipped, sources unchanged since the live ${builtFrom}`);
    } else if (dryRun) {
      say(`ark-restore dry run: would build and install ${RESTORE_BIN}`);
    } else {
      const tool = await installRestoreTool();
      say(`ark-restore installed: ${tool.sha256.slice(0, 12)}, ${(tool.sizeBytes / 1_048_576).toFixed(2)} MiB`);
    }

    await syncBuiltinMods(dryRun, say, undefined, undefined, builtins);
    if (!dryRun && !args.includes("--no-mod-reload")) {
      await reloadMods(staleMods(await readLiveBuild(builtins.flatMap((m) => m.serverFiles))), say);
    }
  } catch (e) {
    console.error((e as Error).message);
    process.exit(1);
  }
}
