// Off-box server builds: Linux crates compile on a `compute` machine (Boat first), and only the built
// files and their hashes go to the game box, which then does what it did after its own cargo build.
//
// Why: `vps build` and buildServerLibs ran cargo on the game box itself and pegged its 8 cores to 98%
// while live maps were running. A compute machine (Boat large VM: 8 vCPU, Ubuntu 24.04, glibc 2.39,
// rustc 1.100.1) matches the box, so its .so loads in ShooterGameServer identically. The box build
// stays as the fallback when compute has no machine (exit 69/78), is not installed, or built for a
// newer glibc than the box has.
import { spawn } from "node:child_process";
import { existsSync, readFileSync, rmSync } from "node:fs";
import { delimiter, join, posix } from "node:path";
import { REPO, shQuote, sshRun } from "../lib/ssh.ts";
import { workspaceManifestScript } from "./manifest.ts";

/** The box's target: compute is told it explicitly, so a Windows caller's cargo is never rewritten to an MSVC build. */
export const BOX_TRIPLE = "x86_64-unknown-linux-gnu";
/** compute's exit code when the pool could not run the job (no machine). */
export const COMPUTE_NO_MACHINE = 69;
/** compute's exit code when preflight failed on every candidate (missing declared need). */
export const COMPUTE_PREFLIGHT_FAILED = 78;
/** Exclusive Linux VM with cargo: Boat first, then GCP/Colab — never the shared game box or Jon's PC. */
export const COMPUTE_NEED = "quiet,os=linux,tool=cargo";
/** Wall-clock cap for one compute build: a wedged worker fails loudly instead of hanging forever. */
export const COMPUTE_BUILD_TIMEOUT_MS = 600_000;

/** True for a Windows path (`C:\...`, `C:/...`, UNC) that must never reach a Linux compute job. */
export function isWindowsPath(p: string): boolean {
  return /^[a-zA-Z]:[\\/]/.test(p) || p.includes("\\") || p.startsWith("\\\\");
}

/**
 * Env for the Linux compute child: a Windows caller's `CARGO_TARGET_DIR` (e.g. train exporting
 * `C:\Users\<name>\target`) leaked into Boat and keyed `$BASE` off a Windows path. Always stripped;
 * the job script sets its own Linux `CARGO_TARGET_DIR="$BASE/target"`.
 */
export function sanitizeComputeEnv(env: NodeJS.ProcessEnv = process.env): NodeJS.ProcessEnv {
  const out: NodeJS.ProcessEnv = { ...env };
  delete out.CARGO_TARGET_DIR;
  return out;
}

export interface OffBoxRequest {
  /** Cargo packages of the ark-render workspace. */
  packages: string[];
  profile: "fast" | "release";
  /** Artifact file names cargo writes into `target/<profile dir>/` (libarkfix.so, ark, ...). */
  artifacts: string[];
  /** Cargo env prefix for this build (build.ts cargoEnv, workspace `$WS`), as on the box. */
  env: string;
  /** What the box workspace receives, relative to ark-render (`crates/arkfix`, `../helpers/x`, `Cargo.lock`). */
  roots: string[];
  /** The box workspace's members (workspaceManifestScript writes the same Cargo.toml from them). */
  members: string[];
}

export interface OffBoxBuild {
  /** Local dir holding `target/<profileDir>/<artifact>` for every artifact. */
  root: string;
  /** Paths relative to `root`, one per artifact. */
  files: string[];
  /** Crates cargo printed `Compiling` for. */
  compiled: string[];
  /** Where compute ran it (`boat:bx_...`). */
  place: string;
  ms: number;
}

/** Builds off the box, or null when compute has no machine (the caller builds on the box). Throws on a failed build. */
export type OffBoxBuilder = (req: OffBoxRequest) => Promise<OffBoxBuild | null>;

/** `fast` or `release`: the profile dir cargo writes to (the box layout `target/<profileDir>/` is the same). */
export function profileDirOf(profile: "fast" | "release"): string {
  return profile === "release" ? "release" : "fast";
}

/**
 * `roots` (relative to ark-render) as repo-root paths that exist in this checkout, for sync.
 * Top-level `Cargo.toml` and `ark-render/Cargo.toml` are excluded because `workspaceManifestScript`
 * writes both inside the off-box workspace — syncing the repo's manifests over them would rewrite
 * them every run and bust Cargo's manifest mtime fingerprint on warm Boat VMs.
 */
export function repoRoots(roots: string[], repoDir = REPO): string[] {
  const out = new Set<string>();
  for (const r of roots) {
    const p = posix.normalize(`ark-render/${r.replace(/\\/g, "/")}`);
    if (p === "Cargo.toml" || p === "ark-render/Cargo.toml") continue;
    if (!p.startsWith("..") && existsSync(join(repoDir, "..", p))) out.add(p);
  }
  return [...out].sort();
}

/**
 * The bash the compute job runs from the repo root. It syncs `roots` into a persistent cache
 * workspace (`$BASE/ws`) with content-checksum comparison and no-times (`rsync -rlp --checksum
 * --delete -R`) so unchanged files keep their mtimes across worktrees on warm Boat VMs, writes the
 * box's exact workspace manifest (`fast` = `dev` opt-level 0, not the repo's opt-level 2), builds
 * into `$BASE/target` for the box's target, and copies only the built artifacts into
 * `<outRel>/target/<profileDir>/` for `--out`. `$PWD` itself is never modified.
 */
export function offBoxBuildScript(req: OffBoxRequest, outRel: string, manifestScript: string, repoDir = REPO): string {
  const pd = profileDirOf(req.profile);
  const profileFlag = req.profile === "release" ? "--release" : "--profile fast";
  const pkgs = req.packages.map((p) => `-p ${shQuote(p)}`).join(" ");
  const roots = repoRoots(req.roots, repoDir);
  const quotedRoots = roots.map(shQuote).join(" ");
  const artArgs = req.artifacts.map((a) => `"$T/${a}"`).join(" ");
  return `set -euo pipefail
OUT="$PWD/${outRel}"
unset CARGO_TARGET_DIR
BASE="$HOME/.cache/openark-offbox"
echo "OFFBOX_BASE $BASE"
S="$BASE/ws"
mkdir -p "$BASE" "$S/ark-render" "$BASE/target"
if command -v flock >/dev/null 2>&1; then exec 9>"$BASE/lock"; flock 9; fi
if command -v rsync >/dev/null 2>&1; then
  rsync -rlp --checksum --delete --exclude=target --exclude=node_modules --exclude=.git -R ${quotedRoots} "$S/"
else
  rm -rf "$S/ark-render" "$S/helpers" "$S/games"
  mkdir -p "$S/ark-render"
  tar --exclude=target --exclude=node_modules --exclude=.git -cf - ${quotedRoots} | tar -C "$S" -xf -
fi
cd "$S/ark-render"
WS="$PWD"
${manifestScript}
${req.env} CARGO_TARGET_DIR="$BASE/target" nice -n 5 cargo build --target ${BOX_TRIPLE} ${profileFlag} ${pkgs} 2>&1
T="$BASE/target/${BOX_TRIPLE}/${pd}"
rm -rf "$OUT" && mkdir -p "$OUT/target/${pd}"
cp ${artArgs} "$OUT/target/${pd}/"
echo "OFFBOX_GLIBC $(objdump -T ${artArgs} 2>/dev/null | grep -o 'GLIBC_[0-9.]*' | sort -Vu | tail -1 || true)"
`;
}

/**
 * `node <compute.mjs>`: the launcher on PATH is a sh script or a .cmd, and a .cmd would hand the
 * build script to cmd.exe's own parsing; node runs compute.mjs with argv as given. Null: not installed.
 */
export function computeCommand(env: NodeJS.ProcessEnv = process.env): string[] | null {
  if (process.platform !== "win32") return ["compute"];
  for (const dir of String(env.PATH ?? env.Path ?? "").split(delimiter).filter(Boolean)) {
    for (const name of ["compute.cmd", "compute"]) {
      const p = join(dir, name);
      if (!existsSync(p)) continue;
      const m = readFileSync(p, "utf8").match(/node\s+"([^"]*compute\.mjs)"/);
      if (m) return ["node", m[1]!.replace(/^\/([a-z])\//i, "$1:/")];
    }
  }
  return null;
}

/** Crates a cargo log compiled (`Compiling <crate> v...`). */
export function compiledCrates(log: string): string[] {
  return [...new Set([...log.matchAll(/^\s*Compiling (\S+) v/gm)].map((m) => m[1]!))];
}

/** One cargo build on compute (`--need quiet,os=linux,tool=cargo`: Boat, GCP or Colab, never the game box or this PC). */
export const computeCargoBuild: OffBoxBuilder = async (req) => {
  const cmd = computeCommand();
  if (!cmd) {
    console.log("[offbox] compute is not installed here: building on the box");
    return null;
  }
  const label = `${process.pid}-${Date.now().toString(36)}`;
  const outRel = `target/offbox/${label}`;
  const root = join(REPO, "..");
  const b64 = Buffer.from(offBoxBuildScript(req, outRel, workspaceManifestScript(req.members)), "utf8").toString("base64");
  const t0 = performance.now();
  const { code, log } = await new Promise<{ code: number; log: string }>((done) => {
    let out = "";
    let settled = false;
    const finish = (r: { code: number; log: string }) => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      done(r);
    };
    const p = spawn(cmd[0]!, [...cmd.slice(1), "--need", COMPUTE_NEED, "--out", `${outRel}/**`, "bash", "-c", `echo ${b64} | base64 -d | bash`], {
      cwd: root,
      stdio: ["ignore", "pipe", "pipe"],
      windowsHide: true,
      env: sanitizeComputeEnv(),
    });
    const timer = setTimeout(() => {
      try {
        p.kill("SIGKILL");
      } catch {}
      finish({ code: 124, log: `${out}\n[offbox] compute build timed out after ${COMPUTE_BUILD_TIMEOUT_MS / 1000}s` });
    }, COMPUTE_BUILD_TIMEOUT_MS);
    // Stream every line as it arrives (never buffer a build silently for minutes).
    const pump = (prefix: string) => {
      let buf = "";
      return (d: Buffer) => {
        const text = String(d);
        out += text;
        buf += text;
        const lines = buf.split(/\r?\n/);
        buf = lines.pop() ?? "";
        for (const l of lines) if (l.trim()) console.log(`${prefix} ${l}`);
      };
    };
    p.stdout.on("data", pump("[offbox]"));
    p.stderr.on("data", pump("[offbox]"));
    p.on("error", (e) => finish({ code: 127, log: `${out}\n${e.message}` }));
    p.on("close", (c) => finish({ code: c ?? 1, log: out }));
  });
  const ms = Math.round(performance.now() - t0);
  const place = log.match(/compute: ran on \S+ \(([^)]+)\)/)?.[1] ?? "compute";
  const base = log.match(/^OFFBOX_BASE (\S+)/m)?.[1];
  if (base) console.log(`[offbox] base ${base} on ${place}`);
  if (code === COMPUTE_NO_MACHINE || code === COMPUTE_PREFLIGHT_FAILED || (code === 127 && !/ran on /.test(log))) {
    const why = log.match(/compute: degraded:[^\n]*/)?.[0] ?? `exit ${code}`;
    console.log(`[offbox] compute has no machine (${why}): building on the box`);
    return null;
  }
  const local = join(root, outRel);
  const files = req.artifacts.map((a) => `target/${profileDirOf(req.profile)}/${a}`);
  const missing = files.filter((f) => !existsSync(join(local, f)));
  if (code !== 0 || missing.length) {
    rmSync(local, { recursive: true, force: true });
    const tail = log.trim().split(/\r?\n/).slice(-30).join("\n");
    throw new Error(`build on compute (${place}) failed (exit ${code}${missing.length ? `, missing ${missing.join(", ")}` : ""}):\n${tail}`);
  }
  const glibc = log.match(/^OFFBOX_GLIBC GLIBC_(\S+)/m)?.[1] ?? "";
  const boxGlibc = await boxGlibcVersion();
  if (!glibcFits(glibc, boxGlibc)) {
    rmSync(local, { recursive: true, force: true });
    console.log(`[offbox] ${place} built for GLIBC_${glibc || "?"} but the box has ${boxGlibc || "an unknown glibc"}: building on the box`);
    return null;
  }
  console.log(`[offbox] built ${req.packages.join(", ")} (${req.profile}) on ${place} in ${(ms / 1000).toFixed(1)} s, needs GLIBC_${glibc} (box ${boxGlibc})`);
  return { root: local, files, compiled: compiledCrates(log), place, ms };
};

/** True when a library needing glibc `need` (e.g. "2.39") loads on a box with glibc `have`; unknown never fits. */
export function glibcFits(need: string, have: string): boolean {
  const v = (s: string) => s.split(".").map((n) => Number(n));
  if (!/^\d+(\.\d+)*$/.test(need) || !/^\d+(\.\d+)*$/.test(have)) return false;
  const [a, b] = [v(need), v(have)];
  for (let i = 0; i < Math.max(a.length, b.length); i++) {
    if ((a[i] ?? 0) !== (b[i] ?? 0)) return (a[i] ?? 0) < (b[i] ?? 0);
  }
  return true;
}

/** The game box's glibc (`2.39`), read once per process; "" when the box could not say. */
let boxGlibc: Promise<string> | null = null;
export function boxGlibcVersion(): Promise<string> {
  boxGlibc ??= sshRun("getconf GNU_LIBC_VERSION", { capture: true }).then((r) => String(r.stdout).match(/glibc (\S+)/)?.[1] ?? "");
  return boxGlibc;
}

/**
 * Bash for the box after the artifacts were unpacked into `$WS/target/<profileDir>/`. They get cargo's
 * mode back (0755: the delta unpacker writes 0644, and `ark` failed with "Permission denied", Dec 14),
 * and cargo's fingerprints for these packages go, so a later box build (the fallback) relinks them
 * instead of taking a compute-built file as its own up-to-date output.
 */
export function prebuiltOnBox(packages: string[], artifacts: string[], profile: "fast" | "release"): string {
  const dir = `"$WS/target/${profileDirOf(profile)}"`;
  return [
    `chmod 755 ${artifacts.map((a) => `${dir}/${shQuote(a)}`).join(" ")}`,
    ...packages.map((p) => `rm -rf ${dir}/.fingerprint/${p}-* ${dir}/.fingerprint/${p.replace(/-/g, "_")}-*`),
  ].join("\n");
}
