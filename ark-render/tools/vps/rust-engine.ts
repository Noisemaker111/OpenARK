// Native Rust `ark-server` engine wiring for `openark vps`:
//   - `live handover <map|testmap> --engine rust|cpp` (panel `ark handover`, Stage 88.19):
//     builds `games/evolved/ark-server` off-box on Linux cloud compute (never cargo on the
//     game box or this PC), uploads it to the host live workspace `bin/`, and hands it to
//     `ark handover` as `ARK_RUST_SERVER_BIN`, or rolls a Rust map back with `--engine cpp`.
//   - `build ark-server`: the same off-box build on its own, optionally installed to a
//     testmap dir (`--testmap`) or an explicit non-production path (`--install-to`).
// Default engine is `cpp` and an omitted `--engine` keeps the existing `ark gate handover`
// command byte-for-byte, so current flows do not change. `--engine rust` on a production
// cluster map is refused unless `--allow-prod-rust` is passed (testmaps are always allowed).
import { spawn } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync, readFileSync, rmSync, statSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { REPO, shQuote, sshRun, type SshResult } from "../lib/ssh.ts";
import {
  BOX_TRIPLE,
  COMPUTE_NEED,
  COMPUTE_NO_MACHINE,
  COMPUTE_PREFLIGHT_FAILED,
  boxGlibcVersion,
  compiledCrates,
  computeCommand,
  glibcFits,
  profileDirOf,
} from "./offbox.ts";

export const ARK_SERVER_BIN = "ark-server";
export type EngineKind = "cpp" | "rust";
export type ArkServerProfile = "fast" | "release";

/** Repo-root crates the off-box `ark-server` build syncs (its standalone workspace + path deps). */
export const ARK_SERVER_CRATES = [
  "helpers/ark-contracts",
  "games/evolved/ue-archive",
  "games/evolved/ark-save",
  "games/evolved/ark-package",
  "games/evolved/ark-world",
  "games/evolved/ark-physics",
  "games/evolved/ark-movement",
  "games/evolved/ark-bpvm",
  "games/evolved/ark-bp-thunks",
  "games/evolved/ark-handover",
  "games/evolved/ark-server-net",
  "games/evolved/ark-ai",
  "games/evolved/ark-gameplay",
  "games/evolved/ark-mods-runtime",
  "games/evolved/ark-native-diag",
  "games/evolved/ark-server",
] as const;

/** Production cluster maps, mirroring the panel's `MAPS` keys + titles (config.rs). */
export const CLUSTER_MAP_NAMES = [
  "TheIsland", "The Island", "TheCenter", "The Center", "ScorchedEarth_P", "Scorched Earth",
  "Ragnarok", "Aberration_P", "Aberration", "Extinction", "Valguero_P", "Valguero",
  "Genesis", "Genesis Part 1", "CrystalIsles", "Crystal Isles", "Gen2", "Genesis Part 2",
  "LostIsland", "Lost Island", "Fjordur",
] as const;

const normMapName = (s: string) => s.toLowerCase().replace(/[ _-]/g, "");
const CLUSTER_NORMS = CLUSTER_MAP_NAMES.map(normMapName);

/**
 * True when `name` looks like a production cluster map: the panel resolves map names loosely
 * (exact or unique substring, ignoring case/spaces/underscores/hyphens), so the guard mirrors
 * that and fails closed — any normalized substring hit counts as a cluster map.
 */
export function isClusterMapName(name: string): boolean {
  const want = normMapName(name.trim());
  if (!want) return false;
  if (["gen1", "genesis1", "genesisp1"].includes(want)) return true;
  return CLUSTER_NORMS.some((m) => m === want || m.includes(want));
}

export const HANDOVER_USAGE =
  "usage: bun tools/vps.ts live handover <map|testmap> [--engine rust|cpp] [--rust-bin <host path>] [--allow-prod-rust] [--testmap <name>] [--wait-players <secs>] [--fast|--release] [--test] [--build-only] [--dry-run]";

export interface HandoverPlan {
  /** Panel target name (`testmap:` prefix stripped; panel resolves testmap vs cluster map itself). */
  name: string;
  /** True when the target was given explicitly as a testmap (`testmap:<name>` or `--testmap <name>`). */
  explicitTestmap: boolean;
  engine: EngineKind;
  /** False when `--engine` was omitted: the legacy `ark gate handover` command runs unchanged. */
  engineExplicit: boolean;
  waitPlayers: string;
  /** `ark-server` profile for the off-box build (`--release` default, `--fast` on request). */
  profile: ArkServerProfile;
  /** Explicit host path of an already-uploaded `ark-server` (`--rust-bin`); skips build + upload. */
  rustBin?: string;
  allowProdRust: boolean;
  test: boolean;
  buildOnly: boolean;
  dryRun: boolean;
}

/** Parses `live handover` args. Throws with usage on any invalid flag/value (before any side effect). */
export function parseHandoverArgs(args: string[]): HandoverPlan {
  let positional: string | undefined;
  let testmapFlag: string | undefined;
  let engine: EngineKind = "cpp";
  let engineExplicit = false;
  let waitPlayers = "600";
  let profile: ArkServerProfile = "release";
  let rustBin: string | undefined;
  let allowProdRust = false;
  let test = false;
  let buildOnly = false;
  let dryRun = false;
  const valueOf = (flag: string, i: number): string => {
    const v = args[i + 1];
    if (v === undefined || v.startsWith("--")) throw new Error(`missing value for '${flag}'; ${HANDOVER_USAGE}`);
    return v;
  };
  for (let i = 0; i < args.length; i++) {
    const a = args[i]!;
    const eq = (name: string) => (a.startsWith(`${name}=`) ? a.slice(name.length + 1) : undefined);
    if (a === "--engine") {
      const v = valueOf(a, i++);
      engine = parseEngine(v);
      engineExplicit = true;
    } else if (eq("--engine") !== undefined) {
      engine = parseEngine(eq("--engine")!);
      engineExplicit = true;
    } else if (a === "--rust-bin") rustBin = valueOf(a, i++);
    else if (eq("--rust-bin") !== undefined) rustBin = eq("--rust-bin")!;
    else if (a === "--wait-players") waitPlayers = valueOf(a, i++);
    else if (eq("--wait-players") !== undefined) waitPlayers = eq("--wait-players")!;
    else if (a === "--testmap") testmapFlag = valueOf(a, i++);
    else if (eq("--testmap") !== undefined) testmapFlag = eq("--testmap")!;
    else if (a === "--allow-prod-rust") allowProdRust = true;
    else if (a === "--test") test = true;
    else if (a === "--build-only") buildOnly = true;
    else if (a === "--dry-run") dryRun = true;
    else if (a === "--fast") profile = "fast";
    else if (a === "--release") profile = "release";
    else if (a === "--help" || a === "-h") throw new Error(HANDOVER_USAGE);
    else if (a.startsWith("-")) throw new Error(`unknown option '${a}'; ${HANDOVER_USAGE}`);
    else if (positional === undefined) positional = a;
    else throw new Error(`unexpected extra argument '${a}'; ${HANDOVER_USAGE}`);
  }
  if (waitPlayers !== "" && !/^\d+$/.test(waitPlayers)) {
    throw new Error(`invalid --wait-players seconds '${waitPlayers}'; ${HANDOVER_USAGE}`);
  }
  let name = positional;
  let explicitTestmap = false;
  const fromPrefix = name?.startsWith("testmap:") ? name.slice("testmap:".length) : undefined;
  if (fromPrefix !== undefined) {
    name = fromPrefix;
    explicitTestmap = true;
  }
  if (testmapFlag !== undefined) {
    if (name !== undefined && name !== testmapFlag) throw new Error(`conflicting targets '${name}' and --testmap '${testmapFlag}'; ${HANDOVER_USAGE}`);
    name = testmapFlag;
    explicitTestmap = true;
  }
  if (!name && !buildOnly) throw new Error(HANDOVER_USAGE);
  return { name: name ?? "", explicitTestmap, engine, engineExplicit, waitPlayers, profile, rustBin, allowProdRust, test, buildOnly, dryRun };
}

function parseEngine(raw: string): EngineKind {
  const v = raw.trim().toLowerCase();
  if (v === "rust" || v === "cpp") return v;
  throw new Error(`--engine must be 'rust' or 'cpp' (got '${raw}'); ${HANDOVER_USAGE}`);
}

/**
 * Production-map safety guard: `--engine rust` on a cluster map needs `--allow-prod-rust`.
 * Testmap targets (any name that is not a cluster map, `testmap:`-prefixed, or `--testmap`)
 * and every `--engine cpp` handover pass untouched.
 */
export function assertRustEngineAllowed(plan: HandoverPlan): void {
  if (plan.engine !== "rust") return;
  if (plan.explicitTestmap && !isClusterMapName(plan.name)) return;
  if (!isClusterMapName(plan.name)) return;
  if (plan.allowProdRust) return;
  throw new Error(
    `REFUSED: --engine rust on production cluster map '${plan.name}'. ` +
      `Use a testmap target (testmap:<name> or --testmap <name>), or pass --allow-prod-rust to override.`,
  );
}

/** Where the freshly built `ark-server` is uploaded on the host: the live workspace `bin/`. */
export function rustServerRemoteBin(liveTop: string): string {
  return `${liveTop.replace(/\/+$/, "")}/bin/${ARK_SERVER_BIN}`;
}

/**
 * The exact remote handover command for a plan. Omitted `--engine` keeps the legacy
 * `ark gate handover` (which has no `--engine` flag); an explicit engine goes through the
 * panel's top-level `ark handover --engine rust|cpp`, with `ARK_RUST_SERVER_BIN` pointing
 * at the uploaded Rust binary for `--engine rust`.
 */
export function handoverCommand(ark: string, plan: HandoverPlan, rustRemoteBin?: string): string {
  if (!plan.engineExplicit) {
    return [ark, "gate", "handover", plan.name, "--wait-players", plan.waitPlayers, "--json"].map(shQuote).join(" ");
  }
  const argv = [ark, "handover", plan.name, "--engine", plan.engine, "--wait-players", plan.waitPlayers, "--json"];
  const cmd = argv.map(shQuote).join(" ");
  if (plan.engine === "rust") {
    if (!rustRemoteBin) throw new Error("handoverCommand: --engine rust needs the uploaded ark-server path (rustRemoteBin)");
    return `ARK_RUST_SERVER_BIN=${shQuote(rustRemoteBin)} ${cmd}`;
  }
  return cmd;
}

/** The planned steps `live handover --dry-run` prints: no build, no ssh, nothing remote touched. */
export function handoverDryRunLines(plan: HandoverPlan, ark = "<ark>", rustRemoteBin?: string): string[] {
  assertRustEngineAllowed(plan);
  const lines: string[] = [];
  if (plan.engine === "rust" && plan.engineExplicit) {
    if (plan.rustBin) {
      lines.push(`ark-server: using existing host binary ${plan.rustBin} (--rust-bin), no build`);
      rustRemoteBin = plan.rustBin;
    } else {
      rustRemoteBin ??= "<live-workspace>/bin/ark-server";
      lines.push(`ark-server: build games/evolved/ark-server (${plan.profile}) off-box on Linux cloud compute (compute ${COMPUTE_NEED}), never cargo on the game host`);
      lines.push(`ark-server: upload to ${rustRemoteBin} on the host`);
    }
  }
  lines.push(`handover: ${handoverCommand(ark, plan, rustRemoteBin)}`);
  return lines;
}

// ---------- off-box ark-server build (compute only, fail closed) ----------

const ROOT = resolve(REPO, "..");

/** Bash run on Linux cloud compute: syncs the crates, builds `ark-server`, copies out the binary only. */
export function arkServerBuildScript(profile: ArkServerProfile, outRel: string): string {
  const pd = profileDirOf(profile);
  const profileFlag = profile === "release" ? "--release" : "--profile fast";
  const quotedCrates = ARK_SERVER_CRATES.map(shQuote).join(" ");
  const minimalRootManifest = [
    "[workspace]",
    'resolver = "3"',
    'members = ["helpers/ark-contracts", "games/evolved/ark-package", "games/evolved/ark-save", "games/evolved/ue-archive"]',
    "",
    "[workspace.lints.rust]",
    'warnings = "deny"',
    "",
  ].join("\n");
  return `set -euo pipefail
OUT="$PWD/${outRel}"
BASE="\${CARGO_TARGET_DIR:-$HOME/.cache/openark-rust-server}-arkserver"
S="$BASE/ws"
mkdir -p "$BASE" "$S" "$BASE/target"
if command -v flock >/dev/null 2>&1; then exec 9>"$BASE/lock"; flock 9; fi
if command -v rsync >/dev/null 2>&1; then
  rsync -rlp --checksum --delete --exclude=target --exclude=node_modules --exclude=.git -R ${quotedCrates} "$S/"
else
  rm -rf "$S/helpers" "$S/games"
  mkdir -p "$S/helpers" "$S/games"
  tar --exclude=target --exclude=node_modules --exclude=.git -cf - ${quotedCrates} | tar -C "$S" -xf -
fi
cat > "$S/Cargo.toml" <<'EOF'
${minimalRootManifest}EOF
CARGO_TARGET_DIR="$BASE/target" nice -n 5 cargo build --manifest-path "$S/games/evolved/ark-server/Cargo.toml" --target ${BOX_TRIPLE} ${profileFlag} --bin ${ARK_SERVER_BIN} 2>&1
BIN="$BASE/target/${BOX_TRIPLE}/${pd}/${ARK_SERVER_BIN}"
rm -rf "$OUT" && mkdir -p "$OUT"
cp "$BIN" "$OUT/${ARK_SERVER_BIN}"
chmod 755 "$OUT/${ARK_SERVER_BIN}"
echo "ARK_SERVER_GLIBC $(objdump -T "$BIN" 2>/dev/null | grep -o 'GLIBC_[0-9.]*' | sort -Vu | tail -1 || true)"
echo "ARK_SERVER_SHA256 $(sha256sum "$BIN" | cut -c1-64)"
echo "ARK_SERVER_BYTES $(stat -c%s "$BIN")"
`;
}

/** The `compute` argv running `script` on Linux cloud compute and fetching `<outRel>/**` back. */
export function arkServerComputeArgs(script: string, outRel: string): string[] {
  const b64 = Buffer.from(script, "utf8").toString("base64");
  return ["--need", COMPUTE_NEED, "--out", `${outRel}/**`, "bash", "-c", `echo ${b64} | base64 -d | bash`];
}

export interface ArkServerBuild {
  localPath: string;
  sha256: string;
  sizeBytes: number;
  place: string;
  ms: number;
  glibc: string;
  compiled: string[];
}

export type RunCompute = (args: string[], cwd: string) => Promise<{ code: number; log: string }>;

const spawnCompute: RunCompute = (args, cwd) =>
  new Promise((done) => {
    const cmd = computeCommand();
    if (!cmd) return done({ code: 127, log: "compute CLI is not installed on PATH" });
    const p = spawn(cmd[0]!, [...cmd.slice(1), ...args], { cwd, stdio: ["ignore", "pipe", "pipe"], windowsHide: true });
    let out = "";
    p.stdout.on("data", (d) => (out += String(d)));
    p.stderr.on("data", (d) => (out += String(d)));
    p.on("error", (e) => done({ code: 127, log: `${out}\n${e.message}` }));
    p.on("close", (c) => done({ code: c ?? 1, log: out }));
  });

export interface ArkServerBuildDeps {
  runCompute?: RunCompute;
  boxGlibc?: () => Promise<string>;
  say?: (s: string) => void;
  label?: () => string;
}

/**
 * Builds `games/evolved/ark-server` strictly off-box on Linux cloud compute. Fails closed:
 * no compute CLI / no machine / glibc mismatch all throw — cargo never falls back to the
 * game box or this PC, and a previously built binary is never reused in place of a build.
 */
export async function buildArkServerOffBox(profile: ArkServerProfile = "release", deps: ArkServerBuildDeps = {}): Promise<ArkServerBuild> {
  const say = deps.say ?? console.log;
  const runCompute = deps.runCompute ?? spawnCompute;
  const label = deps.label?.() ?? `${process.pid}-${Date.now().toString(36)}`;
  const outRel = `target/vps-rust-build/${label}`;
  const script = arkServerBuildScript(profile, outRel);
  say(`building ${profile} games/evolved/${ARK_SERVER_BIN} on Linux cloud compute (${COMPUTE_NEED})`);
  const t0 = performance.now();
  const { code, log } = await runCompute(arkServerComputeArgs(script, outRel), ROOT);
  const ms = Math.round(performance.now() - t0);
  const place = log.match(/compute: ran on \S+ \(([^)]+)\)/)?.[1] ?? "compute";
  if (code === COMPUTE_NO_MACHINE || code === COMPUTE_PREFLIGHT_FAILED || (code === 127 && !/ran on /.test(log))) {
    const why = log.match(/compute: degraded:[^\n]*/)?.[0] ?? `exit ${code}`;
    throw new Error(`Linux cloud compute had no machine for the ark-server build (${why}); refusing to build on the game host or this PC`);
  }
  const localPath = resolve(ROOT, outRel, ARK_SERVER_BIN);
  if (code !== 0 || !existsSync(localPath)) {
    rmSync(resolve(ROOT, outRel), { recursive: true, force: true });
    const tail = log.trim().split(/\r?\n/).slice(-30).join("\n");
    throw new Error(`ark-server build on compute (${place}) failed (exit ${code}):\n${tail}`);
  }
  const glibc = log.match(/^ARK_SERVER_GLIBC GLIBC_(\S+)/m)?.[1] ?? "";
  const have = await (deps.boxGlibc ?? boxGlibcVersion)();
  if (glibc && have && !glibcFits(glibc, have)) {
    rmSync(resolve(ROOT, outRel), { recursive: true, force: true });
    throw new Error(`ark-server built on ${place} needs GLIBC_${glibc}, but the game box has glibc ${have}`);
  }
  const bytes = readFileSync(localPath);
  const sha256 = createHash("sha256").update(bytes).digest("hex");
  const sizeBytes = statSync(localPath).size;
  say(`built ark-server on ${place} in ${(ms / 1000).toFixed(1)} s (${(sizeBytes / 1_048_576).toFixed(2)} MiB, sha256 ${sha256.slice(0, 12)})`);
  return { localPath, sha256, sizeBytes, place, ms, glibc, compiled: compiledCrates(log) };
}

/** Bash uploading stdin as `remotePath` on the host and printing its SHA-256. */
export function arkServerUploadScript(remotePath: string): string {
  const dir = dirname(remotePath);
  const tmp = `${remotePath}.tmp.$$`;
  return `mkdir -p ${shQuote(dir)} && cat > ${shQuote(tmp)} && chmod 755 ${shQuote(tmp)} && mv -f ${shQuote(tmp)} ${shQuote(remotePath)} && sha256sum ${shQuote(remotePath)}`;
}

/** Uploads a locally built `ark-server` to `remotePath` on the game host, verifying its SHA-256. */
export async function uploadArkServer(
  localPath: string,
  remotePath: string,
  run: typeof sshRun = sshRun,
  say?: (s: string) => void,
): Promise<{ sha256: string; sizeBytes: number }> {
  const buf = readFileSync(localPath);
  const localSha = createHash("sha256").update(buf).digest("hex");
  say?.(`uploading ark-server (${(buf.length / 1_048_576).toFixed(2)} MiB) to ${remotePath}`);
  const r: SshResult = await run(arkServerUploadScript(remotePath), { input: buf, capture: true });
  const remoteSha = String(r.stdout).match(/([0-9a-f]{64})/)?.[1] ?? "";
  if (r.status !== 0 || remoteSha !== localSha) {
    throw new Error(`uploaded ark-server SHA-256 mismatch for ${remotePath}: got ${remoteSha.slice(0, 12) || `exit ${r.status}`}, expected ${localSha.slice(0, 12)}`);
  }
  return { sha256: localSha, sizeBytes: buf.length };
}

// ---------- `vps build ark-server` ----------

export interface ArkServerBuildPlan {
  profile: ArkServerProfile;
  dryRun: boolean;
  installDest?: string;
}

const PROD_INSTALL_PREFIXES = ["/srv/ark/bin", "/srv/ark/maps"];

/** Parses `build ark-server` args (the target itself is consumed by the caller). Throws on misuse. */
export function parseArkServerBuildArgs(args: string[]): ArkServerBuildPlan {
  let profile: ArkServerProfile = "release";
  let dryRun = false;
  let installTo = "";
  let testmap = "";
  for (let i = 0; i < args.length; i++) {
    const a = args[i]!;
    if (a === "--fast") profile = "fast";
    else if (a === "--release" || a === "--shrink") profile = "release";
    else if (a === "--dry-run") dryRun = true;
    else if (a === "--install-to" && args[i + 1]) installTo = args[++i]!;
    else if (a === "--testmap" && args[i + 1]) testmap = args[++i]!;
    else if (a === "ark-server") continue;
    else if (!a.startsWith("-")) throw new Error(`ark-server build takes no other target ('${a}'); combine nothing with it — build other crates separately`);
    else throw new Error(`unknown option for build ark-server: ${a}`);
  }
  const installDest = installTo || (testmap ? `/srv/ark/testmaps/${testmap}/${ARK_SERVER_BIN}` : undefined);
  if (installDest) {
    const norm = installDest.replace(/\\/g, "/");
    if (PROD_INSTALL_PREFIXES.some((p) => norm === p || norm.startsWith(`${p}/`)) || norm.startsWith("/usr/local/bin/")) {
      throw new Error(`REFUSED: cannot install a working-tree ark-server build to production path '${installDest}'. Install into a testmap (--testmap <name>) or a workspace bin dir.`);
    }
  }
  return { profile, dryRun, installDest };
}

/** What `build ark-server --dry-run` prints, without touching compute, the host, or cargo anywhere. */
export function arkServerBuildPlanLines(plan: ArkServerBuildPlan): string[] {
  const lines = [
    `build ark-server (${plan.profile}): cargo build --target ${BOX_TRIPLE} ${plan.profile === "release" ? "--release" : "--profile fast"} --bin ${ARK_SERVER_BIN} on Linux cloud compute (${COMPUTE_NEED})`,
    `crates synced: ${ARK_SERVER_CRATES.join(", ")}`,
  ];
  if (plan.installDest) lines.push(`install: upload ark-server to ${plan.installDest} on the host (SHA-256 verified)`);
  else lines.push(`install: none (binary stays at the local off-box result path; use --install-to or --testmap <name>)`);
  lines.push("dry-run: nothing built, uploaded, or executed remotely");
  return lines;
}

export interface RunArkServerBuildDeps extends ArkServerBuildDeps {
  build?: (profile: ArkServerProfile) => Promise<ArkServerBuild>;
  upload?: typeof uploadArkServer;
  log?: (...a: unknown[]) => void;
  error?: (...a: unknown[]) => void;
}

/** `openark vps build ark-server [--fast|--release] [--dry-run] [--install-to <path>|--testmap <name>]`. */
export async function runArkServerBuild(args: string[], deps: RunArkServerBuildDeps = {}): Promise<number> {
  const log = deps.log ?? console.log;
  const error = deps.error ?? console.error;
  let plan: ArkServerBuildPlan;
  try {
    plan = parseArkServerBuildArgs(args);
  } catch (e) {
    error(e instanceof Error ? e.message : String(e));
    return 1;
  }
  if (plan.dryRun) {
    for (const l of arkServerBuildPlanLines(plan)) log(`[vps.ts] ${l}`);
    log(`[vps.ts] build ok target=ark-server profile=${plan.profile} (dry-run)`);
    return 0;
  }
  try {
    const built = await (deps.build ?? ((p: ArkServerProfile) => buildArkServerOffBox(p, deps)))(plan.profile);
    if (plan.installDest) {
      await (deps.upload ?? uploadArkServer)(built.localPath, plan.installDest, sshRun, deps.say);
      log(`[vps.ts] ark-server -> ${plan.installDest} sha256 ${built.sha256}`);
    }
    log(`[vps.ts] build ok target=ark-server profile=${plan.profile} place=${built.place} sha256=${built.sha256.slice(0, 12)} (${(built.sizeBytes / 1_048_576).toFixed(2)} MiB)`);
    return 0;
  } catch (e) {
    error(e instanceof Error ? e.message : String(e));
    log(`[vps.ts] build FAILED target=ark-server profile=${plan.profile}`);
    return 1;
  }
}
