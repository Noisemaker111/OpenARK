#!/usr/bin/env bun
// ship-artifacts.ts — build-once, test, ship-unchanged contract between Ask 105 (build/test) and Ask 104 (30 s sweep).
//
// Content-addressed cache of exact tested binaries keyed by `(lane, git tree key)`:
//   - win-client   : clientCompileKey(rev) -> ark_payload.dll, ark_payload.pdb, d3d11.dll
//   - linux-server : serverBuildKey(rev)   -> libarkfix.so, liblivemods.so
//   - panel        : panelBuildKey(rev)    -> ark, arkswarm
//
// Local/runner cache : ~/.cache/OpenARK/ship-artifacts/<lane>/<key>/manifest.json (+ binaries)
// VPS cache          : /srv/ark/artifacts/<lane>/<key>/manifest.json (+ binaries)
//
// Usage:
//   bun tools/ship-artifacts.ts key <win-client|linux-server|panel> [<rev>]
//   bun tools/ship-artifacts.ts verify <win-client|linux-server|panel> [<rev>] [--require-tested] [--json]
//   bun tools/ship-artifacts.ts show <win-client|linux-server|panel> [<rev>] [--json]
import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { copyFileSync, existsSync, mkdirSync, readFileSync, renameSync, statSync, writeFileSync } from "node:fs";
import { homedir, hostname } from "node:os";
import path from "node:path";
import { clientCompileKey, compileInputs, loadSpec, resolveRev, type Spec } from "./gate/windows-client.ts";

const root = path.resolve(import.meta.dir, "..");

export type ShipLane = "win-client" | "linux-server" | "panel";
export const SHIP_LANES: readonly ShipLane[] = ["win-client", "linux-server", "panel"];

export interface ShipFileEntry {
  path: string;
  sha256: string;
  size: number;
}

export interface ShipCompat {
  arkmodsProto?: number;
  loaderAbi?: number;
}

export interface ShipManifest {
  version: 1;
  lane: ShipLane;
  key: string;
  sha: string;
  profile: string;
  host: string;
  builtAt: string;
  tested?: boolean;
  testedAt?: string;
  compat?: ShipCompat;
  files: Record<string, ShipFileEntry>;
}

const SERVER_SPEC: Spec = {
  target: "x86_64-unknown-linux-gnu",
  pdbSha256: "",
  crates: [
    { name: "arkfix", dir: "ark-render/crates/arkfix", workspace: "ark-render" },
    { name: "livemods", dir: "ark-render/crates/livemods", workspace: "ark-render" },
  ],
};

const PANEL_SPEC: Spec = {
  target: "x86_64-unknown-linux-gnu",
  pdbSha256: "",
  crates: [
    { name: "ark-panel", dir: "ark-render/crates/panel", workspace: "ark-render" },
    { name: "arkswarm", dir: "ark-render/crates/arkswarm", workspace: "ark-render" },
  ],
};

export const EXPECTED_ARTIFACTS: Record<ShipLane, readonly string[]> = {
  "win-client": ["ark_payload.dll", "ark_payload.pdb", "d3d11.dll"],
  "linux-server": ["libarkfix.so", "liblivemods.so"],
  panel: ["ark", "arkswarm"],
};

function git(args: string[], cwd = root): { code: number; out: string; err: string } {
  const p = spawnSync("git", args, { cwd, encoding: "utf8", maxBuffer: 256 << 20 });
  return { code: p.status ?? 1, out: p.stdout ?? "", err: p.stderr ?? "" };
}

function treeKeyForSpec(rev: string, spec: Spec, cwd = root): string {
  const show = (f: string) => {
    const r = git(["show", `${rev}:${f}`], cwd);
    return r.code === 0 ? r.out : null;
  };
  const inputs = compileInputs(spec, show);
  const ls = git(["ls-tree", "-r", rev, "--", ...inputs], cwd);
  if (ls.code !== 0) throw new Error(`git ls-tree ${rev}: ${ls.err.trim()}`);
  return createHash("sha256").update(ls.out).digest("hex").slice(0, 20);
}

export function serverBuildKey(rev = "HEAD", cwd = root): string {
  return treeKeyForSpec(rev, SERVER_SPEC, cwd);
}

export function panelBuildKey(rev = "HEAD", cwd = root): string {
  return treeKeyForSpec(rev, PANEL_SPEC, cwd);
}

export function shipKey(lane: ShipLane, rev = "HEAD", cwd = root): string {
  if (lane === "win-client") return clientCompileKey(rev, cwd, loadSpec());
  if (lane === "linux-server") return serverBuildKey(rev, cwd);
  return panelBuildKey(rev, cwd);
}

export function shipCacheRoot(home = homedir()): string {
  return process.env.OPENARK_SHIP_ARTIFACTS_DIR || path.join(home, ".cache", "OpenARK", "ship-artifacts");
}

export function vpsArtifactDir(lane: ShipLane, key: string): string {
  return `/srv/ark/artifacts/${lane}/${key}`;
}

export function artifactDir(lane: ShipLane, key: string, cacheRoot = shipCacheRoot()): string {
  if (!/^[0-9a-f]{20}$/.test(key)) throw new Error(`invalid artifact key: ${key}`);
  return path.join(cacheRoot, lane, key);
}

export function manifestPath(lane: ShipLane, key: string, cacheRoot = shipCacheRoot()): string {
  return path.join(artifactDir(lane, key, cacheRoot), "manifest.json");
}

export function sha256File(filePath: string): { sha256: string; size: number } {
  const buf = readFileSync(filePath);
  const st = statSync(filePath);
  return { sha256: createHash("sha256").update(buf).digest("hex"), size: st.size };
}

export function readManifest(lane: ShipLane, key: string, cacheRoot = shipCacheRoot()): ShipManifest | null {
  try {
    const raw = JSON.parse(readFileSync(manifestPath(lane, key, cacheRoot), "utf8")) as ShipManifest;
    if (raw.version !== 1 || raw.lane !== lane || raw.key !== key || !raw.files || typeof raw.files !== "object") return null;
    return raw;
  } catch {
    return null;
  }
}

export function writeManifest(manifest: ShipManifest, cacheRoot = shipCacheRoot()): string {
  const dir = artifactDir(manifest.lane, manifest.key, cacheRoot);
  mkdirSync(dir, { recursive: true });
  const dst = path.join(dir, "manifest.json");
  const tmp = `${dst}.${process.pid}.tmp`;
  writeFileSync(tmp, `${JSON.stringify(manifest, null, 2)}\n`);
  renameSync(tmp, dst);
  return dst;
}

/**
 * Copies built artifacts into the content-addressed cache, hashes each file, and atomically writes `manifest.json`.
 */
export function stageArtifacts(
  opts: {
    lane: ShipLane;
    key: string;
    sha: string;
    profile: string;
    sources: Record<string, string>;
    tested?: boolean;
    testedAt?: string;
    compat?: ShipCompat;
    host?: string;
    builtAt?: string;
  },
  cacheRoot = shipCacheRoot(),
): ShipManifest {
  const dir = artifactDir(opts.lane, opts.key, cacheRoot);
  mkdirSync(dir, { recursive: true });
  const files: Record<string, ShipFileEntry> = {};
  for (const [name, src] of Object.entries(opts.sources)) {
    if (!existsSync(src)) throw new Error(`stageArtifacts: missing source ${name} at ${src}`);
    const dst = path.join(dir, name);
    const tmp = `${dst}.${process.pid}.tmp`;
    copyFileSync(src, tmp);
    renameSync(tmp, dst);
    const { sha256, size } = sha256File(dst);
    files[name] = { path: dst, sha256, size };
  }
  const manifest: ShipManifest = {
    version: 1,
    lane: opts.lane,
    key: opts.key,
    sha: opts.sha,
    profile: opts.profile,
    host: opts.host ?? hostname(),
    builtAt: opts.builtAt ?? new Date().toISOString(),
    ...(opts.tested !== undefined ? { tested: opts.tested } : {}),
    ...(opts.testedAt ? { testedAt: opts.testedAt } : opts.tested ? { testedAt: new Date().toISOString() } : {}),
    ...(opts.compat ? { compat: opts.compat } : {}),
    files,
  };
  writeManifest(manifest, cacheRoot);
  return manifest;
}

export function markTested(lane: ShipLane, key: string, cacheRoot = shipCacheRoot(), at = new Date().toISOString()): ShipManifest {
  const m = readManifest(lane, key, cacheRoot);
  if (!m) throw new Error(`markTested: no manifest for ${lane}/${key}`);
  const next: ShipManifest = { ...m, tested: true, testedAt: at };
  writeManifest(next, cacheRoot);
  return next;
}

export interface VerifyResult {
  ok: boolean;
  lane: ShipLane;
  key: string;
  reason?: string;
  manifest?: ShipManifest;
}

export function verifyArtifacts(
  lane: ShipLane,
  key: string,
  opts: { cacheRoot?: string; requireTested?: boolean; expectedFiles?: readonly string[] } = {},
): VerifyResult {
  const cacheRoot = opts.cacheRoot ?? shipCacheRoot();
  const m = readManifest(lane, key, cacheRoot);
  if (!m) return { ok: false, lane, key, reason: `no manifest at ${manifestPath(lane, key, cacheRoot)}` };
  if (opts.requireTested && m.tested !== true) {
    return { ok: false, lane, key, reason: `manifest exists for ${lane}/${key} but tested is not true`, manifest: m };
  }
  const want = opts.expectedFiles ?? Object.keys(m.files);
  if (want.length === 0) return { ok: false, lane, key, reason: "manifest lists zero artifact files", manifest: m };
  for (const name of want) {
    const entry = m.files[name];
    if (!entry) return { ok: false, lane, key, reason: `missing expected artifact ${name} in manifest`, manifest: m };
    if (!existsSync(entry.path)) return { ok: false, lane, key, reason: `artifact file missing on disk: ${entry.path}`, manifest: m };
    const actual = sha256File(entry.path);
    if (actual.sha256 !== entry.sha256 || actual.size !== entry.size) {
      return {
        ok: false,
        lane,
        key,
        reason: `sha256/size mismatch for ${name}: expected ${entry.sha256.slice(0, 12)} (${entry.size}B), got ${actual.sha256.slice(0, 12)} (${actual.size}B)`,
        manifest: m,
      };
    }
  }
  return { ok: true, lane, key, manifest: m };
}

function isLane(s: string | undefined): s is ShipLane {
  return s === "win-client" || s === "linux-server" || s === "panel";
}

if (import.meta.main) {
  const args = process.argv.slice(2);
  const json = args.includes("--json");
  const requireTested = args.includes("--require-tested");
  const pos = args.filter((a) => !a.startsWith("--"));
  const [cmd, laneArg, rev = "HEAD"] = pos;
  if (!cmd || !isLane(laneArg)) {
    console.log("usage: bun tools/ship-artifacts.ts <key|verify|show> <win-client|linux-server|panel> [<rev>] [--require-tested] [--json]");
    process.exit(2);
  }
  const sha = resolveRev(rev, root);
  const key = shipKey(laneArg, sha, root);
  if (cmd === "key") {
    console.log(json ? JSON.stringify({ lane: laneArg, sha, key, dir: artifactDir(laneArg, key), vpsDir: vpsArtifactDir(laneArg, key) }) : key);
    process.exit(0);
  }
  if (cmd === "show") {
    const m = readManifest(laneArg, key);
    console.log(json ? JSON.stringify(m) : m ? JSON.stringify(m, null, 2) : `none (${manifestPath(laneArg, key)})`);
    process.exit(m ? 0 : 1);
  }
  if (cmd === "verify") {
    const res = verifyArtifacts(laneArg, key, { requireTested });
    console.log(json ? JSON.stringify(res) : res.ok ? `ok ${laneArg}/${key} (${Object.keys(res.manifest!.files).join(", ")}${res.manifest!.tested ? ", tested" : ""})` : `FAIL ${laneArg}/${key}: ${res.reason}`);
    process.exit(res.ok ? 0 : 1);
  }
  console.error(`unknown subcommand: ${cmd}`);
  process.exit(2);
}
