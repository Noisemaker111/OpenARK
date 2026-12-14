// Off-box server builds: Linux crates compile on a `compute` machine (Boat first), and only the built
// files and their hashes go to the game box, which then does what it did after its own cargo build.
//
// Why: `vps build` and buildServerLibs ran cargo on the game box itself and loaded its 8 cores to 37
// with players on (Dec 14). A compute machine has the same OS, glibc and rustc as the box (Ubuntu 24.04,
// glibc 2.39, rustc 1.100.1, measured Dec 14), so its .so loads in ShooterGameServer the same way.
// The box build stays as the fallback, used only when compute says it has no machine (exit 69) or is
// not installed here.
import { spawn } from "node:child_process";
import { existsSync, readFileSync, rmSync } from "node:fs";
import { delimiter, join, posix } from "node:path";
import { REPO, shQuote, sshRun } from "../lib/ssh.ts";
import { workspaceManifestScript } from "./manifest.ts";

/** The box's target: compute is told it explicitly, so a Windows caller's cargo is never rewritten to an MSVC build. */
export const BOX_TRIPLE = "x86_64-unknown-linux-gnu";
/** compute's exit code when the pool could not run the job (no machine). */
export const COMPUTE_NO_MACHINE = 69;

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
  /** Crates compile printed `Compiling` for. */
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

/** `roots` (relative to ark-render) as repo-root paths that exist in this checkout, for tar. */
export function repoRoots(roots: string[], repoDir = REPO): string[] {
  const out = new Set<string>();
  for (const r of roots) {
    const p = posix.normalize(`ark-render/${r.replace(/\\/g, "/")}`);
    if (!p.startsWith("..") && existsSync(join(repoDir, "..", p))) out.add(p);
  }
  return [...out].sort();
}

/**
 * The bash the compute job runs from the repo root. It lays out a scratch copy the way the box workspace
 * is (`<S>/ark-render` with the same files, the same generated Cargo.toml and parent manifest), builds
 * there with the box's cargo env for the box's target, and copies each artifact into
 * `<outRel>/target/<profileDir>/` for `--out`. The checkout itself is never written: compute brings
 * changed files back. Same manifest, same profiles: the box's `fast` is `dev` at opt-level 0 with debug
 * assertions, not the repo's `fast` (release at opt-level 2), so a build from the repo manifest differed
 * (Dec 14: 20.0 MB with DWARF vs the box's 9.7 MB liblivemods.so).
 */
export function offBoxBuildScript(req: OffBoxRequest, outRel: string, manifestScript: string, repoDir = REPO): string {
  const pd = profileDirOf(req.profile);
  const profileFlag = req.profile === "release" ? "--release" : "--profile fast";
  const pkgs = req.packages.map((p) => `-p ${shQuote(p)}`).join(" ");
  const roots = repoRoots(req.roots, repoDir);
  return `set -euo pipefail
OUT="$PWD/${outRel}"
S=$(mktemp -d /tmp/openark-offbox.XXXXXX); trap 'rm -rf "$S"' EXIT
mkdir -p "$S/ark-render"
tar --exclude=target --exclude=node_modules --exclude=.git -cf - ${roots.map(shQuote).join(" ")} | tar -C "$S" -xf -
cd "$S/ark-render"
WS="$PWD"
${manifestScript}
${req.env} CARGO_TARGET_DIR="$S/target" nice -n 5 cargo build --target ${BOX_TRIPLE} ${profileFlag} ${pkgs} 2>&1
T="$S/target/${BOX_TRIPLE}/${pd}"
rm -rf "$OUT" && mkdir -p "$OUT/target/${pd}"
cp ${req.artifacts.map((a) => `"$T/${a}"`).join(" ")} "$OUT/target/${pd}/"
echo "OFFBOX_GLIBC $(objdump -T ${req.artifacts.map((a) => `"$T/${a}"`).join(" ")} 2>/dev/null | grep -o 'GLIBC_[0-9.]*' | sort -Vu | tail -1)"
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

/** One cargo build on compute (`--need quiet`: Boat, Colab or GCP, never the game box or this PC). */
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
    const p = spawn(cmd[0]!, [...cmd.slice(1), "--need", "quiet", "--out", `${outRel}/**`, "bash", "-c", `echo ${b64} | base64 -d | bash`], {
      cwd: root,
      stdio: ["ignore", "pipe", "pipe"],
      windowsHide: true,
    });
    let out = "";
    p.stdout.on("data", (d) => (out += String(d)));
    p.stderr.on("data", (d) => (out += String(d)));
    p.on("error", (e) => done({ code: 127, log: `${out}\n${e.message}` }));
    p.on("close", (c) => done({ code: c ?? 1, log: out }));
  });
  const ms = Math.round(performance.now() - t0);
  const place = log.match(/compute: ran on \S+ \(([^)]+)\)/)?.[1] ?? "compute";
  if (code === COMPUTE_NO_MACHINE || (code === 127 && !/ran on /.test(log))) {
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
    console.log(`[offbox] ${place} built for GLIBC_${glibc} but the box has ${boxGlibc || "an unknown glibc"}: building on the box`);
    return null;
  }
  console.log(`[offbox] built ${req.packages.join(", ")} (${req.profile}) on ${place} in ${(ms / 1000).toFixed(1)} s, needs GLIBC_${glibc || "?"} (box ${boxGlibc})`);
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
function boxGlibcVersion(): Promise<string> {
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
