#!/usr/bin/env bun
// One command from origin/main to players: a payload-only fix or a full OpenARK.exe release.
//
//   bun tools/openark.ts app-release [--bump patch|minor] [--full] [--dry-run] [--local] [--prebuild [--no-wait]] [--rehearse] [--ci] [--ci-ref <ref>] [--no-site]
//
// Security & build boundary (Stage 110.1):
//   - The signed payload bundle (`ark_payload.dll`, `d3d11.dll`, `ark_symbols.bin`, manifest) is built
//     and signed on this Windows PC because it needs `ShooterGame.pdb` and `~/.openark/secrets/`.
//   - `OpenARK.exe` is ALWAYS built on GitHub Actions from a clean checkout (`.github/workflows/release.yml`),
//     NEVER compiled locally on Jon's PC for release.
//
// Prebuild (`--prebuild`, triggered automatically in the background by `openark land` when client files change):
//   1. Builds/re-signs the payload bundle + symbols into `<git-common-dir>/openark-prebuild/client/<tag>-<sha12>/`
//      and records every file's SHA-256 in `receipt.json`.
//   2. For `full` mode (`EXE_INPUTS` changed): ensures shared `wrangler` is installed once, uploads the bundle
//      to a private draft release `prebuild-bundle-<tag>-<sha12>`, and dispatches GitHub Actions `release.yml`
//      (`prebuild=true`) so GitHub's clean Windows runner builds, proves (`--version` + `prove-standalone.ts`),
//      and stages all 7 release assets into a SHA-keyed draft release `prebuild-<tag>-<sha12>` + artifact.
//
// Ship (runs on Jon's word):
//   accept     `accept gate`: every accept.json scenario + parity record passed on these exact files
//   preflight  clean tree == origin/main (works on branch main OR train's detached worktree), next tag, mode
//   payload    verifies prebuilt bundle receipt + SHA-256 on disk (else builds/re-signs now), uploads
//              `payload-vX.Y.Z` prerelease (draft in --rehearse)
//   tag        payload-only: pushes vX.Y.Z (skipped in --rehearse)
//   release    full: verifies GitHub's clean prebuild draft `prebuild-<tag>-<sha12>` (checking commit SHA,
//              tag, EXE_INPUTS, PAYLOAD_INPUTS, bundle SHA-256, passing `release.yml` workflow run on
//              GitHub Actions, and asset digests) and promotes it in-place in ~1 s (or reuses a verified
//              `release.yml` artifact / joins an in-flight run / dispatches `release.yml` on miss). Never
//              compiles `OpenARK.exe` locally on Jon's PC.
//   verify     downloads OpenARK.exe + .sha256 (or manifest for payload-only) from GitHub, verifies
//              SHA-256 and `--version` == tag
//   site       full: stages site/ from that exact verified GitHub-built exe, deploys with pre-installed
//              wrangler (--dry-run in --rehearse), verifies Cloudflare deployment ID + version view + edge
import { appendFileSync, copyFileSync, existsSync, mkdirSync, readdirSync, readFileSync, renameSync, rmSync, statSync, writeFileSync } from "node:fs";
import { createHash } from "node:crypto";
import { join, resolve } from "node:path";
import { versionCode, versionLabel } from "./release-version.ts";
import { arkWin64Dir } from "../ark-render/tools/lib/env.ts";
import { exportSymbols } from "../ark-render/tools/symbols.ts";
import { acceptGate } from "./accept/gate.ts";
import { computeNextReleaseTag, latestReleaseTag, type ReleaseBump } from "./openark-ops.ts";
import { EXE_INPUTS, PAYLOAD_INPUTS } from "./ship-inputs.ts";

export const REPO = "Noisemaker111/OpenARK";
const SITE = "https://openark.noisemakerjon.com";
/** Release-notes markers the app reads (installer/src/payload_release.rs CHANNEL_LINE, `min_app:`). */
const CHANNEL_LINE = "channel: payload-only";
const KEEP_PREBUILDS = 6;
const RELEASE_WORKFLOW_PATH = ".github/workflows/release.yml";

// ---------- pure / shared contracts (tested in tools/train.test.ts) ----------

export interface ClientPrebuildReceipt {
  sha: string;
  tag: string;
  code: number;
  payloadInputs: string;
  exeInputs: string;
  gameFingerprint: string;
  mode: "payload-only" | "full";
  builtAt: string;
  bundleFiles: Record<string, string>;
  zipName: string;
  zipSha256: string;
  githubPrebuild?: {
    draftTag: string;
    runId?: number;
    dispatchedAt: string;
    exeInputs: string;
    bundleSha256: string;
  };
}

export interface PrebuildWant {
  sha: string;
  tag: string;
  code: number;
  payloadInputs: string;
  gameFingerprint: string;
}

/** Structured metadata written into `prebuild-<tag>-<sha12>` draft release body by `.github/workflows/release.yml`. */
export interface GitHubPrebuildMeta {
  sha: string;
  tag: string;
  code: number;
  exeInputs: string;
  payloadInputs: string;
  bundleSha256: string;
  exeSha256: string;
  workflowRunId: number;
}

export interface GitHubReleaseAssetInfo {
  name: string;
  size?: number;
  digest?: string | null;
  url?: string;
}

export interface GitHubReleaseInfo {
  id: number;
  tag_name: string;
  draft: boolean;
  prerelease?: boolean;
  body: string;
  created_at?: string;
  assets: GitHubReleaseAssetInfo[];
}

export interface GitHubWorkflowRunInfo {
  id: number;
  status: string;
  conclusion: string | null;
  head_sha: string;
  path?: string;
  html_url?: string;
  repository?: { full_name?: string };
}

export interface GitHubPrebuildWant {
  sha: string;
  tag: string;
  code: number;
  exeInputs: string;
  payloadInputs: string;
  bundleSha256: string;
  payloadDllSha256: string;
  payloadManifestSha256: string;
}

export function sha256File(file: string): string {
  return createHash("sha256").update(readFileSync(file)).digest("hex");
}

export function prebuildDraftTag(tag: string, sha: string): string {
  return `prebuild-${tag}-${sha.slice(0, 12)}`;
}

export function prebuildBundleDraftTag(tag: string, sha: string): string {
  return `prebuild-bundle-${tag}-${sha.slice(0, 12)}`;
}

export function expectedReleaseAssetNames(tag: string): string[] {
  return [
    "OpenARK.exe",
    `OpenARK-${tag}.exe`,
    "OpenARK.exe.sha256",
    `OpenARK-${tag}.exe.sha256`,
    "ark-payload.dll",
    "ark-payload.manifest.json",
    "source-commit.txt",
  ];
}

/** Verifies a local signed-payload prebuild receipt against `want` and re-hashes every bundle file on disk. */
export function verifyPrebuildReceipt(
  dir: string,
  receipt: ClientPrebuildReceipt | null,
  want: PrebuildWant,
): { ok: true; receipt: ClientPrebuildReceipt } | { ok: false; why: string } {
  if (!receipt) return { ok: false, why: "no payload prebuild receipt for this commit/tag" };
  if (receipt.sha !== want.sha) return { ok: false, why: `receipt sha ${receipt.sha.slice(0, 10)} != ${want.sha.slice(0, 10)}` };
  if (receipt.tag !== want.tag || receipt.code !== want.code) return { ok: false, why: `receipt tag ${receipt.tag} != ${want.tag}` };
  if (receipt.payloadInputs !== want.payloadInputs) return { ok: false, why: `payload inputs ${receipt.payloadInputs} != ${want.payloadInputs}` };
  if (receipt.gameFingerprint !== want.gameFingerprint) return { ok: false, why: "ShooterGame.exe changed since prebuild" };
  const bundleDir = join(dir, "bundle");
  const expectedBundle = ["ark_symbols.bin", "d3d11.dll", `payload-v${want.code}.dll`, `payload-v${want.code}.manifest.json`];
  for (const name of expectedBundle) {
    const expected = receipt.bundleFiles[name];
    const fp = join(bundleDir, name);
    if (!expected || !existsSync(fp)) return { ok: false, why: `missing prebuilt bundle/${name}` };
    if (sha256File(fp) !== expected) return { ok: false, why: `sha256 mismatch on bundle/${name}` };
  }
  const zipPath = join(dir, receipt.zipName);
  if (!existsSync(zipPath)) return { ok: false, why: `missing prebuilt ${receipt.zipName}` };
  if (sha256File(zipPath) !== receipt.zipSha256) return { ok: false, why: `sha256 mismatch on ${receipt.zipName}` };
  return { ok: true, receipt };
}

/** Parses the structured `openark-prebuild-v1` release body written by `.github/workflows/release.yml`. */
export function parsePrebuildReleaseBody(body: string): GitHubPrebuildMeta | null {
  const lines = body.replace(/\r/g, "").split("\n").map((l) => l.trim()).filter(Boolean);
  if (lines[0] !== "openark-prebuild-v1") return null;
  const kv = new Map<string, string>();
  for (const line of lines.slice(1)) {
    const i = line.indexOf(":");
    if (i <= 0) continue;
    kv.set(line.slice(0, i).trim(), line.slice(i + 1).trim());
  }
  const sha = kv.get("sha") ?? "";
  const tag = kv.get("tag") ?? "";
  const code = Number(kv.get("code") ?? "");
  const exeInputs = kv.get("exe_inputs") ?? "";
  const payloadInputs = kv.get("payload_inputs") ?? "";
  const bundleSha256 = (kv.get("bundle_sha256") ?? "").toLowerCase();
  const exeSha256 = (kv.get("exe_sha256") ?? "").toLowerCase();
  const workflowRunId = Number(kv.get("workflow_run_id") ?? "");
  if (!/^[0-9a-f]{40}$/i.test(sha)) return null;
  if (!/^v\d+\.\d+\.\d+$/.test(tag)) return null;
  if (!Number.isSafeInteger(code) || code <= 0) return null;
  if (!/^[0-9a-f]{16}$/i.test(exeInputs)) return null;
  if (!/^[0-9a-f]{16}$/i.test(payloadInputs)) return null;
  if (!/^[0-9a-f]{64}$/.test(bundleSha256)) return null;
  if (!/^[0-9a-f]{64}$/.test(exeSha256)) return null;
  if (!Number.isSafeInteger(workflowRunId) || workflowRunId <= 0) return null;
  return {
    sha: sha.toLowerCase(),
    tag,
    code,
    exeInputs: exeInputs.toLowerCase(),
    payloadInputs: payloadInputs.toLowerCase(),
    bundleSha256,
    exeSha256,
    workflowRunId,
  };
}

/**
 * Verifies a SHA-keyed GitHub prebuild draft release against `want` AND against the authoritative
 * GitHub Actions workflow run record (`repos/.../actions/runs/<id>`), proving the exe was built
 * cleanly by `.github/workflows/release.yml` on GitHub for this exact commit, inputs, and bundle.
 */
export function verifyGitHubPrebuildDraft(
  release: GitHubReleaseInfo,
  run: GitHubWorkflowRunInfo | null,
  want: GitHubPrebuildWant,
): { ok: true; releaseId: number; tagName: string; meta: GitHubPrebuildMeta } | { ok: false; why: string } {
  if (!release.draft) return { ok: false, why: `release ${release.tag_name} is not a draft` };
  const expectedTag = prebuildDraftTag(want.tag, want.sha);
  if (release.tag_name !== expectedTag) return { ok: false, why: `draft tag ${release.tag_name} != ${expectedTag}` };
  const meta = parsePrebuildReleaseBody(release.body ?? "");
  if (!meta) return { ok: false, why: `draft ${release.tag_name} body lacks valid openark-prebuild-v1 metadata` };
  if (meta.sha !== want.sha.toLowerCase()) return { ok: false, why: `draft sha ${meta.sha.slice(0, 10)} != ${want.sha.slice(0, 10)}` };
  if (meta.tag !== want.tag || meta.code !== want.code) return { ok: false, why: `draft tag ${meta.tag} (v${meta.code}) != ${want.tag} (v${want.code})` };
  if (meta.exeInputs !== want.exeInputs.toLowerCase()) return { ok: false, why: `draft exe_inputs ${meta.exeInputs} != ${want.exeInputs}` };
  if (meta.payloadInputs !== want.payloadInputs.toLowerCase()) return { ok: false, why: `draft payload_inputs ${meta.payloadInputs} != ${want.payloadInputs}` };
  if (meta.bundleSha256 !== want.bundleSha256.toLowerCase()) {
    return { ok: false, why: `draft bundle_sha256 ${meta.bundleSha256.slice(0, 12)} != ${want.bundleSha256.slice(0, 12)}` };
  }
  if (!run) return { ok: false, why: `workflow run #${meta.workflowRunId} not found` };
  if (run.id !== meta.workflowRunId) return { ok: false, why: `workflow run id ${run.id} != ${meta.workflowRunId}` };
  if (run.status !== "completed" || run.conclusion !== "success") {
    return { ok: false, why: `workflow run #${run.id} is ${run.status}/${run.conclusion ?? "none"}, expected completed/success` };
  }
  if (run.head_sha.toLowerCase() !== want.sha.toLowerCase()) {
    return { ok: false, why: `workflow run #${run.id} built ${run.head_sha.slice(0, 10)} != ${want.sha.slice(0, 10)}` };
  }
  if (run.path && run.path !== RELEASE_WORKFLOW_PATH) {
    return { ok: false, why: `workflow run #${run.id} ran ${run.path}, expected ${RELEASE_WORKFLOW_PATH}` };
  }
  if (run.repository?.full_name && run.repository.full_name.toLowerCase() !== REPO.toLowerCase()) {
    return { ok: false, why: `workflow run #${run.id} came from ${run.repository.full_name}, expected ${REPO}` };
  }
  const byName = new Map(release.assets.map((a) => [a.name, a]));
  for (const name of expectedReleaseAssetNames(want.tag)) {
    if (!byName.has(name)) return { ok: false, why: `draft ${release.tag_name} missing asset ${name}` };
  }
  const checkDigest = (name: string, expectedSha: string): string | null => {
    const d = byName.get(name)?.digest;
    if (!d) return null; // Older GitHub API mocks may omit digest; download verification still re-hashes bytes.
    const wantDigest = `sha256:${expectedSha.toLowerCase()}`;
    return d.toLowerCase() === wantDigest ? null : `asset ${name} digest ${d} != ${wantDigest}`;
  };
  for (const [name, expected] of [
    ["OpenARK.exe", meta.exeSha256],
    [`OpenARK-${want.tag}.exe`, meta.exeSha256],
    ["ark-payload.dll", want.payloadDllSha256],
    ["ark-payload.manifest.json", want.payloadManifestSha256],
  ] as const) {
    const err = checkDigest(name, expected);
    if (err) return { ok: false, why: err };
  }
  return { ok: true, releaseId: release.id, tagName: release.tag_name, meta };
}

/** Verifies a downloaded directory of GitHub-built release assets (from draft or Actions artifact) byte for byte. */
export function verifyDownloadedGitHubReleaseDir(
  dir: string,
  want: {
    sha: string;
    tag: string;
    code: number;
    payloadDllSha256: string;
    payloadManifestSha256: string;
    expectedExeSha256?: string;
  },
): { ok: true; exeSha256: string; distFiles: string[] } | { ok: false; why: string } {
  const names = expectedReleaseAssetNames(want.tag);
  for (const name of names) {
    if (!existsSync(join(dir, name))) return { ok: false, why: `missing GitHub asset ${name}` };
  }
  const commit = readFileSync(join(dir, "source-commit.txt"), "utf8").trim().toLowerCase();
  if (commit !== want.sha.toLowerCase()) return { ok: false, why: `source-commit.txt '${commit.slice(0, 10)}' != '${want.sha.slice(0, 10)}'` };
  const exeSha = sha256File(join(dir, "OpenARK.exe"));
  const versionedExeSha = sha256File(join(dir, `OpenARK-${want.tag}.exe`));
  if (exeSha !== versionedExeSha) return { ok: false, why: `OpenARK.exe sha ${exeSha.slice(0, 12)} != OpenARK-${want.tag}.exe ${versionedExeSha.slice(0, 12)}` };
  if (want.expectedExeSha256 && exeSha !== want.expectedExeSha256.toLowerCase()) {
    return { ok: false, why: `OpenARK.exe sha ${exeSha.slice(0, 12)} != expected ${want.expectedExeSha256.slice(0, 12)}` };
  }
  const pinnedPlain = readFileSync(join(dir, "OpenARK.exe.sha256"), "utf8").trim().split(/\s+/)[0]?.toLowerCase();
  const pinnedVer = readFileSync(join(dir, `OpenARK-${want.tag}.exe.sha256`), "utf8").trim().split(/\s+/)[0]?.toLowerCase();
  if (pinnedPlain !== exeSha || pinnedVer !== exeSha) {
    return { ok: false, why: `sha256 manifest mismatch (${pinnedPlain?.slice(0, 12)} / ${pinnedVer?.slice(0, 12)} vs ${exeSha.slice(0, 12)})` };
  }
  const dllSha = sha256File(join(dir, "ark-payload.dll"));
  if (dllSha !== want.payloadDllSha256.toLowerCase()) {
    return { ok: false, why: `ark-payload.dll sha ${dllSha.slice(0, 12)} != signed payload ${want.payloadDllSha256.slice(0, 12)}` };
  }
  const manifestSha = sha256File(join(dir, "ark-payload.manifest.json"));
  if (manifestSha !== want.payloadManifestSha256.toLowerCase()) {
    return { ok: false, why: `ark-payload.manifest.json sha ${manifestSha.slice(0, 12)} != signed manifest ${want.payloadManifestSha256.slice(0, 12)}` };
  }
  try {
    const version = JSON.parse(readFileSync(join(dir, "ark-payload.manifest.json"), "utf8")).version;
    if (version !== want.code) return { ok: false, why: `ark-payload.manifest.json version ${version} != ${want.code}` };
  } catch (e) {
    return { ok: false, why: `unreadable ark-payload.manifest.json: ${(e as Error).message}` };
  }
  return { ok: true, exeSha256: exeSha, distFiles: names };
}

function shSync(cmd: string[], cwd: string, input?: string): string {
  const p = Bun.spawnSync(cmd, { cwd, stdout: "pipe", stderr: "pipe", stdin: input !== undefined ? new TextEncoder().encode(input) : undefined });
  if (p.exitCode !== 0) {
    const out = (p.stdout.toString() + p.stderr.toString()).trim().split("\n").slice(-15).join("\n");
    throw new Error(`${cmd.join(" ")} failed (${p.exitCode}):\n${out}`);
  }
  return p.stdout.toString().trim();
}

/** Shared across main and every worktree: `<git-common-dir>/openark-prebuild`. */
export function prebuildRoot(repoRoot: string): string {
  const common = shSync(["git", "rev-parse", "--path-format=absolute", "--git-common-dir"], repoRoot);
  return join(resolve(repoRoot, common), "openark-prebuild");
}

export function clientPrebuildDir(repoRoot: string, tag: string, sha: string): string {
  return join(prebuildRoot(repoRoot), "client", `${tag}-${sha.slice(0, 12)}`);
}

export function readClientReceipt(dir: string): ClientPrebuildReceipt | null {
  const f = join(dir, "receipt.json");
  if (!existsSync(f)) return null;
  try {
    return JSON.parse(readFileSync(f, "utf8")) as ClientPrebuildReceipt;
  } catch {
    return null;
  }
}

function writeClientReceipt(dir: string, receipt: ClientPrebuildReceipt): void {
  mkdirSync(dir, { recursive: true });
  const f = join(dir, "receipt.json");
  const tmp = `${f}.${process.pid}.tmp`;
  writeFileSync(tmp, JSON.stringify(receipt, null, 2) + "\n");
  renameSync(tmp, f);
}

function pruneOldDirs(base: string, keepDir: string, keepCount = KEEP_PREBUILDS): void {
  if (!existsSync(base)) return;
  const dirs = readdirSync(base, { withFileTypes: true })
    .filter((e) => e.isDirectory())
    .map((e) => {
      const full = join(base, e.name);
      return { full, mtime: statSync(full).mtimeMs };
    })
    .sort((a, b) => b.mtime - a.mtime);
  for (const d of dirs.slice(keepCount)) {
    if (resolve(d.full) !== resolve(keepDir)) {
      try {
        rmSync(d.full, { recursive: true, force: true });
      } catch {}
    }
  }
}

/** Git tree hash over `paths` at `ref` (16 hex chars). */
export function inputsHash(repoRoot: string, paths: string[], ref = "HEAD"): string {
  const ids = paths.map((p) => {
    const r = Bun.spawnSync(["git", "rev-parse", `${ref}:${p}`], { cwd: repoRoot, stdout: "pipe", stderr: "pipe" });
    return `${p}:${r.exitCode === 0 ? r.stdout.toString().trim() : "missing"}`;
  });
  return createHash("sha256").update(ids.join("\n")).digest("hex").slice(0, 16);
}

export function shooterGameFingerprint(): string {
  try {
    const exe = join(arkWin64Dir(), "ShooterGame.exe");
    const st = statSync(exe);
    return `${st.size}:${Math.trunc(st.mtimeMs)}`;
  } catch {
    return "no-game";
  }
}

/** EXE_INPUTS paths changed between `tag` and `ref` (empty = payload-only is safe). */
export function exeInputsChanged(tag: string, cwd: string, ref = "HEAD"): string[] {
  const out = Bun.spawnSync(["git", "diff", "--name-only", tag, ref, "--", ...EXE_INPUTS], { cwd, stdout: "pipe", stderr: "pipe" });
  if (out.exitCode !== 0) throw new Error(`git diff ${tag}..${ref} failed: ${out.stderr.toString().trim()}`);
  return out.stdout.toString().split("\n").map((l) => l.trim()).filter(Boolean);
}

/** Resolves a locally installed `wrangler` binary so `site` never waits on a 29 s `bunx` npm download. */
export function resolveWranglerCmd(repoRoot: string): string[] | null {
  const onPath = Bun.which("wrangler");
  if (onPath) return [onPath];
  const localBin = join(prebuildRoot(repoRoot), "wrangler", "node_modules", ".bin", process.platform === "win32" ? "wrangler.exe" : "wrangler");
  if (existsSync(localBin)) return [localBin];
  const localJs = join(prebuildRoot(repoRoot), "wrangler", "node_modules", "wrangler", "bin", "wrangler.js");
  if (existsSync(localJs)) return [process.execPath, localJs];
  return null;
}

/** Extracts `Current Version ID: <uuid>` from `wrangler deploy` stdout. */
export function parseWranglerVersionId(output: string): string | null {
  return output.match(/Current Version ID:\s*([0-9a-f-]{36})/i)?.[1] ?? null;
}

/**
 * Verifies from Cloudflare's authoritative control-plane JSON (`wrangler deployments list --json`
 * and `wrangler versions view <id> --json`) that the exact version just deployed is active at 100%
 * and carries the expected tag, sha256 annotation, and versioned exe asset headers — no blind sleep
 * or edge-propagation retry loop.
 */
export function verifyCloudflareDeployment(
  versionId: string,
  deployments: Array<{ id?: string; versions?: Array<{ version_id?: string; percentage?: number }> }>,
  versionView: {
    id?: string;
    annotations?: Record<string, string>;
    resources?: { script_runtime?: { assets?: { headers?: { rules?: Record<string, { set?: Record<string, string> }> } } } };
  },
  want: { tag: string; sha256: string },
): { ok: true; deploymentId: string } | { ok: false; why: string } {
  const active = deployments.at(-1);
  if (!active?.id) return { ok: false, why: "no deployments returned by Cloudflare" };
  const activeEntry = active.versions?.find((v) => v.version_id === versionId);
  if (!activeEntry) return { ok: false, why: `active deployment ${active.id} does not reference version ${versionId}` };
  if (activeEntry.percentage !== 100) return { ok: false, why: `version ${versionId} is at ${activeEntry.percentage ?? 0}%, expected 100%` };
  if (versionView.id !== versionId) return { ok: false, why: `versions view id ${versionView.id ?? "missing"} != ${versionId}` };
  const ann = versionView.annotations ?? {};
  if (ann["workers/tag"] !== want.tag) return { ok: false, why: `version tag '${ann["workers/tag"] ?? ""}' != '${want.tag}'` };
  if (ann["workers/message"] !== `sha256=${want.sha256}`) {
    return { ok: false, why: `version message '${ann["workers/message"] ?? ""}' != 'sha256=${want.sha256}'` };
  }
  const rules = versionView.resources?.script_runtime?.assets?.headers?.rules ?? {};
  const versionedPath = `/OpenARK-${want.tag}.exe`;
  if (!rules[versionedPath]) return { ok: false, why: `deployed assets missing ${versionedPath} header rule` };
  const disp = rules["/OpenARK.exe"]?.set?.["content-disposition"] ?? "";
  if (!disp.includes(`OpenARK-${want.tag}.exe`)) {
    return { ok: false, why: `/OpenARK.exe Content-Disposition '${disp}' does not name OpenARK-${want.tag}.exe` };
  }
  return { ok: true, deploymentId: active.id };
}

/** Ensures `wrangler` is installed once under `<git-common-dir>/openark-prebuild/wrangler/`. */
export function ensureWranglerCmd(repoRoot: string, say?: (s: string) => void): string[] {
  const existing = resolveWranglerCmd(repoRoot);
  if (existing) return existing;
  const dir = join(prebuildRoot(repoRoot), "wrangler");
  mkdirSync(dir, { recursive: true });
  const pkg = join(dir, "package.json");
  if (!existsSync(pkg)) writeFileSync(pkg, '{"private":true}\n');
  say?.("   installing wrangler once into shared prebuild dir (avoids 29 s bunx download at ship time)");
  shSync([process.execPath, "add", "wrangler"], dir);
  const installed = resolveWranglerCmd(repoRoot);
  if (!installed) throw new Error(`wrangler installed in ${dir} but binary not found`);
  return installed;
}

/** Fast local + GitHub probe for `openark train status`: is the client payload + GitHub clean installer ready? */
export function probeClientPrebuild(repoRoot: string, sha: string, bump: ReleaseBump = "patch"): {
  tag: string;
  mode: "payload-only" | "full";
  payloadReady: boolean;
  githubState: "not-needed" | "ready" | "running" | "miss";
  ready: boolean;
  why?: string;
} {
  const tags = shSync(["git", "tag", "--list", "v*", "--sort=-v:refname"], repoRoot).split(/\r?\n/);
  const latest = latestReleaseTag(tags);
  const tag = computeNextReleaseTag(latest, bump);
  const code = versionCode(tag);
  const changed = latest ? exeInputsChanged(latest, repoRoot, sha) : ["(no earlier release)"];
  const mode: "payload-only" | "full" = changed.length ? "full" : "payload-only";
  const dir = clientPrebuildDir(repoRoot, tag, sha);
  const payloadInputs = inputsHash(repoRoot, PAYLOAD_INPUTS, sha);
  const exeInputs = inputsHash(repoRoot, EXE_INPUTS, sha);
  const v = verifyPrebuildReceipt(dir, readClientReceipt(dir), {
    sha,
    tag,
    code,
    payloadInputs,
    gameFingerprint: shooterGameFingerprint(),
  });
  if (!v.ok) {
    return { tag, mode, payloadReady: false, githubState: mode === "full" ? "miss" : "not-needed", ready: false, why: v.why };
  }
  if (mode === "payload-only") {
    return { tag, mode, payloadReady: true, githubState: "not-needed", ready: true };
  }
  // Check GitHub for a SHA-keyed prebuild draft or an in-flight release.yml run.
  try {
    const releases = JSON.parse(shSync(["gh", "api", `repos/${REPO}/releases?per_page=30`], repoRoot)) as GitHubReleaseInfo[];
    const wantTag = prebuildDraftTag(tag, sha);
    const draft = releases.find((r) => r.draft && r.tag_name === wantTag);
    if (draft) {
      const meta = parsePrebuildReleaseBody(draft.body ?? "");
      if (meta) {
        const run = JSON.parse(shSync(["gh", "api", `repos/${REPO}/actions/runs/${meta.workflowRunId}`], repoRoot)) as GitHubWorkflowRunInfo;
        const ok = verifyGitHubPrebuildDraft(draft, run, {
          sha,
          tag,
          code,
          exeInputs,
          payloadInputs,
          bundleSha256: v.receipt.zipSha256,
          payloadDllSha256: v.receipt.bundleFiles[`payload-v${code}.dll`]!,
          payloadManifestSha256: v.receipt.bundleFiles[`payload-v${code}.manifest.json`]!,
        });
        if (ok.ok) return { tag, mode, payloadReady: true, githubState: "ready", ready: true };
        return { tag, mode, payloadReady: true, githubState: "miss", ready: false, why: `GitHub draft stale (${ok.why})` };
      }
    }
    const runs = JSON.parse(shSync(["gh", "api", `repos/${REPO}/actions/workflows/release.yml/runs?head_sha=${sha}&per_page=5`], repoRoot)) as {
      workflow_runs?: GitHubWorkflowRunInfo[];
    };
    const inFlight = (runs.workflow_runs ?? []).find((r) => r.status === "queued" || r.status === "in_progress");
    if (inFlight) return { tag, mode, payloadReady: true, githubState: "running", ready: false, why: `GitHub Actions run #${inFlight.id} ${inFlight.status}` };
  } catch (e) {
    return { tag, mode, payloadReady: true, githubState: "miss", ready: false, why: `GitHub probe failed: ${(e as Error).message.split("\n")[0]}` };
  }
  return { tag, mode, payloadReady: true, githubState: "miss", ready: false, why: `no GitHub clean prebuild draft ${prebuildDraftTag(tag, sha)} yet` };
}

// ---------- CLI ----------

async function runCli(args: string[]): Promise<number> {
  const root = resolve(import.meta.dir, "..");
  if (args.includes("-h") || args.includes("--help")) {
    console.log("usage: openark app-release [--bump patch|minor] [--full] [--dry-run] [--local] [--prebuild [--no-wait]] [--rehearse] [--ci] [--ci-ref <ref>] [--no-site]");
    return 0;
  }
  const has = (f: string) => args.includes(f);
  const opt = (f: string) => {
    const i = args.indexOf(f);
    return i >= 0 && i + 1 < args.length ? args[i + 1] : undefined;
  };
  const bump = (opt("--bump") ?? "patch") as ReleaseBump;
  if (bump !== "patch" && bump !== "minor") throw new Error("--bump patch|minor");
  const local = has("--local");
  const prebuildOnly = has("--prebuild");
  const noWait = has("--no-wait");
  const rehearse = has("--rehearse");
  const forceFreshCi = has("--ci");
  const ciRef = opt("--ci-ref") ?? "main";
  const dryRun = has("--dry-run") || local;

  const run = new Date().toISOString().replace(/[:.]/g, "-");
  const ledger = join(root, "target", rehearse ? "app-release-rehearse.jsonl" : "app-release-runs.jsonl");
  mkdirSync(join(root, "target"), { recursive: true });
  const t0 = performance.now();
  const say = (s: string) => console.log(`[${((performance.now() - t0) / 1000).toFixed(1).padStart(6)}s] ${s}`);
  let mode = "full" as "payload-only" | "full";
  const draftsToDelete: string[] = [];
  const rehearseId = `rehearse-${run.replace(/[^0-9A-Za-z]/g, "").slice(0, 15)}`;

  async function stage<T>(name: string, fn: () => Promise<T> | T): Promise<T> {
    const start = performance.now();
    say(`── ${name}`);
    const record = (ok: boolean) => {
      const ms = Math.round(performance.now() - start);
      if (!prebuildOnly) {
        appendFileSync(ledger, JSON.stringify({ run, stage: name, ms, ok, mode, ...(local ? { local } : {}), ...(rehearse ? { rehearse } : {}) }) + "\n");
      }
      return (ms / 1000).toFixed(1);
    };
    try {
      const r = await fn();
      say(`   ${name} done in ${record(true)}s`);
      return r;
    } catch (e) {
      console.error(`\n${name} FAILED after ${record(false)}s: ${(e as Error).message}`);
      throw e;
    }
  }

  const sh = (cmd: string[], cwd = root, input?: string) => shSync(cmd, cwd, input);

  async function shAsync(cmd: string[], cwd = root, input?: string): Promise<string> {
    const p = Bun.spawn(cmd, { cwd, stdout: "pipe", stderr: "pipe", stdin: input !== undefined ? new TextEncoder().encode(input) : undefined });
    const [out, err, code] = await Promise.all([new Response(p.stdout).text(), new Response(p.stderr).text(), p.exited]);
    if (code !== 0) throw new Error(`${cmd.join(" ")} failed (${code}):\n${(out + err).trim().split("\n").slice(-15).join("\n")}`);
    return out.trim();
  }

  async function stream(cmd: string[], cwd = root, keep: RegExp = /./, env?: Record<string, string>): Promise<string> {
    say(`$ ${cmd.join(" ")}`);
    const p = Bun.spawn(cmd, { cwd, stdout: "pipe", stderr: "pipe", env: env ? { ...process.env, ...env } : undefined });
    let captured = "";
    const pump = async (s: ReadableStream<Uint8Array>) => {
      const dec = new TextDecoder();
      let buf = "";
      for await (const c of s) {
        const chunk = dec.decode(c, { stream: true });
        captured += chunk;
        buf += chunk;
        let i: number;
        while ((i = buf.indexOf("\n")) >= 0) {
          const line = buf.slice(0, i).replace(/\r/g, "").trimEnd();
          buf = buf.slice(i + 1);
          if (line.trim() && keep.test(line)) say(`   ${line.slice(0, 160)}`);
        }
      }
      if (buf.trim() && keep.test(buf)) say(`   ${buf.trim().slice(0, 160)}`);
    };
    await Promise.all([pump(p.stdout), pump(p.stderr)]);
    const code = await p.exited;
    if (code !== 0) throw new Error(`${cmd.slice(0, 3).join(" ")} exited ${code}`);
    return captured;
  }

  async function step<T>(name: string, fn: () => Promise<T> | T): Promise<T> {
    const s = performance.now();
    const r = await fn();
    say(`   · ${name} ${((performance.now() - s) / 1000).toFixed(1)}s`);
    return r;
  }

  interface Bundle { tag: string; version: number; url: string; inputs: string | null }
  function bundleCode(tag: string): number | null {
    const m = /^payload-v(\d+)(?:\.(\d+)\.(\d+))?$/.exec(tag);
    if (!m) return null;
    try {
      return m[2] === undefined ? Number(m[1]) : versionCode(`v${m[1]}.${m[2]}.${m[3]}`);
    } catch {
      return null;
    }
  }
  async function currentBundle(): Promise<Bundle | null> {
    const rows = JSON.parse(await shAsync(["gh", "release", "list", "-R", REPO, "--limit", "100", "--json", "tagName"])) as { tagName: string }[];
    const tags = rows.map((r) => r.tagName).filter((t) => bundleCode(t) !== null);
    if (!tags.length) return null;
    const tag = tags.sort((a, b) => bundleCode(b)! - bundleCode(a)!)[0]!;
    const rel = JSON.parse(await shAsync(["gh", "release", "view", tag, "-R", REPO, "--json", "body,assets"])) as {
      body: string; assets: { name: string; url: string }[];
    };
    const zip = rel.assets.find((a) => a.name.endsWith(".zip"));
    if (!zip) return null;
    return { tag, version: bundleCode(tag)!, url: zip.url, inputs: rel.body.match(/inputs: ([0-9a-f]{16})/)?.[1] ?? null };
  }

  /** Deletes any GitHub draft release(s) matching `tagName` by numeric release id. */
  async function deleteDraftReleasesByTag(tagName: string): Promise<void> {
    const releases = JSON.parse(await shAsync(["gh", "api", `repos/${REPO}/releases?per_page=50`])) as GitHubReleaseInfo[];
    for (const r of releases) {
      if (r.draft && r.tag_name === tagName) {
        await shAsync(["gh", "api", "-X", "DELETE", `repos/${REPO}/releases/${r.id}`]);
      }
    }
  }

  const cleanupDrafts = async () => {
    if (!draftsToDelete.length) return;
    await Promise.all(
      draftsToDelete.map(async (tag) => {
        try {
          await deleteDraftReleasesByTag(tag);
          say(`   cleanup: deleted draft release ${tag}`);
        } catch (e) {
          say(`   cleanup warning: could not delete draft ${tag}: ${(e as Error).message.split("\n")[0]}`);
        }
      }),
    );
  };

  try {
    // Real-use gate first (skipped only in --prebuild, which publishes nothing and runs right after land's gate).
    if (!prebuildOnly) {
      await stage("accept", () => {
        console.log(`   ${acceptGate()}`);
      });
    }

    const plan = await stage("preflight", async () => {
      if (process.platform !== "win32") throw new Error("run on the Windows PC (payload signing and exe verification need it)");
      if (!prebuildOnly && sh(["git", "status", "--porcelain"])) throw new Error("working tree is not clean");
      const headSha = sh(["git", "rev-parse", "HEAD"]);
      const branch = sh(["git", "branch", "--show-current"]);
      const relaxRef = dryRun || prebuildOnly || rehearse;
      try {
        sh(["git", "fetch", "-q", "origin", "main", "--tags"]);
      } catch (e) {
        if (!relaxRef) throw e;
        say(`   tag fetch skipped (${(e as Error).message.split("\n")[0]})`);
      }
      if (!relaxRef) {
        const originSha = sh(["git", "rev-parse", "origin/main"]);
        if (headSha !== originSha) {
          throw new Error(`HEAD (${headSha.slice(0, 10)}) != origin/main (${originSha.slice(0, 10)}); land it first (openark land)`);
        }
      } else if (branch !== "main") {
        say(`   ${prebuildOnly ? "prebuild" : rehearse ? "rehearse" : "dry run"} on ${branch || "detached HEAD"} (${headSha.slice(0, 10)})`);
      }
      const latest = latestReleaseTag(sh(["git", "tag", "--list", "v*", "--sort=-v:refname"]).split(/\r?\n/));
      const nextTag = computeNextReleaseTag(latest, bump);
      say(`   next tag ${nextTag} (latest ${latest ?? "none"}) at ${headSha.slice(0, 7)}`);
      const changed = latest ? exeInputsChanged(latest, root) : ["(no earlier release)"];
      mode = has("--full") || changed.length ? "full" : "payload-only";
      say(`   mode ${mode}: ${has("--full") ? "--full" : changed.length
        ? `${changed.length} app file(s) changed since ${latest}, e.g. ${changed.slice(0, 3).join(", ")}`
        : `no app files changed since ${latest}`}`);
      let minApp = latest ?? "";
      if (mode === "payload-only") {
        try {
          minApp = sh(["gh", "release", "list", "-R", REPO, "--exclude-pre-releases", "--limit", "1", "--json", "tagName", "--jq", ".[0].tagName"]);
        } catch (e) {
          if (!relaxRef) throw e;
        }
        say(`   players need OpenARK ${minApp} or newer for this payload (older apps get the exe update first)`);
      }
      return { headSha, nextTag, minApp };
    });

    const { headSha, nextTag } = plan;
    const code = versionCode(nextTag);
    const bundleTag = rehearse ? `${rehearseId}-payload` : `payload-${nextTag}`;
    const appReleaseTag = rehearse ? `${rehearseId}-app` : nextTag;
    const ark = join(root, "ark-render");
    const cargoTargetDir = process.env.CARGO_TARGET_DIR || join(root, "target");
    const preDir = clientPrebuildDir(root, nextTag, headSha);
    const bundleDir = join(preDir, "bundle");
    const zipName = `openark-bundle-v${code}.zip`;
    const zip = join(preDir, zipName);
    const BUNDLE_FILES = ["ark_symbols.bin", "d3d11.dll", `payload-v${code}.dll`, `payload-v${code}.manifest.json`];

    const payloadInputs = inputsHash(root, PAYLOAD_INPUTS);
    const exeInputs = inputsHash(root, EXE_INPUTS);
    const gameFp = shooterGameFingerprint();

    const buildFreshPayload = () =>
      step("cargo build", () =>
        stream(
          ["cargo.exe", "build", "--release", "-p", "ark-render", "-p", "ark-loader", "--color", "never"],
          ark,
          /^\s*(Compiling (ark|game|helper)|Finished|error|warning)/,
          { CARGO_TARGET_DIR: cargoTargetDir },
        ),
      );

    const signLocal = (dll: string, outDir: string, note: string) =>
      stream(["bun", "tools/publish-client-dll.ts", "--sign-local", outDir, "--tag", nextTag, "--note", note, "--dll", dll], ark);

    /** Builds/re-signs payload into `preDir/bundle` + `zip` and saves the local payload prebuild receipt. */
    const ensurePayloadPrebuilt = async (): Promise<ClientPrebuildReceipt> => {
      const check = verifyPrebuildReceipt(preDir, readClientReceipt(preDir), {
        sha: headSha,
        tag: nextTag,
        code,
        payloadInputs,
        gameFingerprint: gameFp,
      });
      if (check.ok) {
        say(`   prebuilt payload hit (${payloadInputs}, verified sha256)`);
        return check.receipt;
      }
      say(`   prebuilt payload miss (${check.why}): preparing ${nextTag} (code ${code})`);
      const note = sh(["git", "log", "-1", "--format=%s"]).replace(/"/g, "'").slice(0, 100);
      const current = await currentBundle().catch(() => null);
      const sourcesSame = Boolean(current && current.inputs === payloadInputs);
      if (mode === "payload-only" && sourcesSame && !prebuildOnly && !rehearse) {
        throw new Error(`nothing to ship: payload sources (${payloadInputs}) and app sources are unchanged since ${current!.tag}`);
      }
      mkdirSync(preDir, { recursive: true });
      rmSync(bundleDir, { recursive: true, force: true });
      mkdirSync(bundleDir, { recursive: true });

      if (sourcesSame && current) {
        say(`   payload sources unchanged (${payloadInputs}): re-signing ${current.tag} DLL bytes as ${versionLabel(code)} (code ${code})`);
        const prevDir = join(root, "target", `resign-prev-v${current.version}`);
        const extracted = join(prevDir, "extracted");
        rmSync(prevDir, { recursive: true, force: true });
        mkdirSync(extracted, { recursive: true });
        sh(["gh", "release", "download", current.tag, "-R", REPO, "-p", "openark-bundle-*.zip", "-D", prevDir, "--clobber"]);
        const prevZip = join(prevDir, `openark-bundle-v${current.version}.zip`);
        if (!existsSync(prevZip)) throw new Error(`previous bundle zip not found in ${prevDir}`);
        sh(["tar", "-xf", prevZip, "-C", extracted]);
        const prevDll = join(extracted, `payload-v${current.version}.dll`);
        if (!existsSync(prevDll)) throw new Error(`previous payload DLL not found at ${prevDll}`);
        await step("sign", () => signLocal(prevDll, bundleDir, note));
        copyFileSync(join(extracted, "ark_symbols.bin"), join(bundleDir, "ark_symbols.bin"));
        copyFileSync(join(extracted, "d3d11.dll"), join(bundleDir, "d3d11.dll"));
      } else {
        await buildFreshPayload();
        await step("sign", () => signLocal(join(cargoTargetDir, "release", "ark_payload.dll"), bundleDir, note));
        await step("symbols", () => console.log(`   ${exportSymbols(join(bundleDir, "ark_symbols.bin"), arkWin64Dir())}`));
        copyFileSync(join(cargoTargetDir, "release", "d3d11.dll"), join(bundleDir, "d3d11.dll"));
      }

      rmSync(zip, { force: true });
      await step("zip", () => sh(["tar", "-a", "-cf", zip, ...BUNDLE_FILES], bundleDir));
      const bundleFiles: Record<string, string> = {};
      for (const f of BUNDLE_FILES) bundleFiles[f] = sha256File(join(bundleDir, f));
      const zipSha256 = sha256File(zip);
      const prev = readClientReceipt(preDir);
      const receipt: ClientPrebuildReceipt = {
        sha: headSha,
        tag: nextTag,
        code,
        payloadInputs,
        exeInputs,
        gameFingerprint: gameFp,
        mode,
        builtAt: new Date().toISOString(),
        bundleFiles,
        zipName,
        zipSha256,
        ...(prev?.githubPrebuild && prev.sha === headSha && prev.tag === nextTag && prev.githubPrebuild.bundleSha256 === zipSha256
          ? { githubPrebuild: prev.githubPrebuild }
          : {}),
      };
      writeClientReceipt(preDir, receipt);
      pruneOldDirs(join(prebuildRoot(root), "client"), preDir);
      return receipt;
    };

    const githubWantFor = (rec: ClientPrebuildReceipt): GitHubPrebuildWant => ({
      sha: headSha,
      tag: nextTag,
      code,
      exeInputs,
      payloadInputs,
      bundleSha256: rec.zipSha256,
      payloadDllSha256: rec.bundleFiles[`payload-v${code}.dll`]!,
      payloadManifestSha256: rec.bundleFiles[`payload-v${code}.manifest.json`]!,
    });

    /** Looks up a verified SHA-keyed prebuild draft release built cleanly by GitHub Actions. */
    async function findVerifiedGitHubDraft(
      rec: ClientPrebuildReceipt,
    ): Promise<{ ok: true; releaseId: number; tagName: string; meta: GitHubPrebuildMeta } | { ok: false; why: string }> {
      const want = githubWantFor(rec);
      const wantTag = prebuildDraftTag(nextTag, headSha);
      const releases = JSON.parse(await shAsync(["gh", "api", `repos/${REPO}/releases?per_page=50`])) as GitHubReleaseInfo[];
      const draft = releases.find((r) => r.draft && r.tag_name === wantTag);
      if (!draft) return { ok: false, why: `no draft release ${wantTag}` };
      const meta = parsePrebuildReleaseBody(draft.body ?? "");
      if (!meta) return { ok: false, why: `draft ${wantTag} lacks valid openark-prebuild-v1 metadata` };
      const runInfo = await shAsync(["gh", "api", `repos/${REPO}/actions/runs/${meta.workflowRunId}`])
        .then((s) => JSON.parse(s) as GitHubWorkflowRunInfo)
        .catch(() => null);
      return verifyGitHubPrebuildDraft(draft, runInfo, want);
    }

    /** Looks for an active (queued/in_progress) `release.yml` run for `headSha`. */
    async function findInFlightGitHubRun(): Promise<GitHubWorkflowRunInfo | null> {
      const data = JSON.parse(
        await shAsync(["gh", "api", `repos/${REPO}/actions/workflows/release.yml/runs?head_sha=${headSha}&per_page=10`]),
      ) as { workflow_runs?: GitHubWorkflowRunInfo[] };
      return (data.workflow_runs ?? []).find((r) => r.status === "queued" || r.status === "in_progress") ?? null;
    }

    /**
     * Fallback: finds a completed, successful `release.yml` run on `headSha` that uploaded artifact
     * `OpenARK-<nextTag>`, downloads it into `<prebuildRoot>/github-cache/run-<id>/`, and verifies
     * every file + `source-commit.txt` + payload hashes + `OpenARK.exe --version`.
     */
    async function findVerifiedGitHubArtifact(
      rec: ClientPrebuildReceipt,
    ): Promise<{ runId: number; dir: string; exeSha256: string; distFiles: string[] } | null> {
      const data = JSON.parse(
        await shAsync(["gh", "api", `repos/${REPO}/actions/workflows/release.yml/runs?head_sha=${headSha}&status=completed&per_page=10`]),
      ) as { workflow_runs?: GitHubWorkflowRunInfo[] };
      const runs = (data.workflow_runs ?? []).filter((r) => r.conclusion === "success" && r.head_sha.toLowerCase() === headSha.toLowerCase());
      const wantArt = `OpenARK-${nextTag}`;
      for (const r of runs) {
        const arts = JSON.parse(await shAsync(["gh", "api", `repos/${REPO}/actions/runs/${r.id}/artifacts`])) as {
          artifacts?: Array<{ name: string; expired: boolean }>;
        };
        if (!(arts.artifacts ?? []).some((a) => a.name === wantArt && !a.expired)) continue;
        const cacheBase = join(prebuildRoot(root), "github-cache");
        const cacheDir = join(cacheBase, `run-${r.id}-${nextTag}`);
        const verifyDir = () =>
          verifyDownloadedGitHubReleaseDir(cacheDir, {
            sha: headSha,
            tag: nextTag,
            code,
            payloadDllSha256: rec.bundleFiles[`payload-v${code}.dll`]!,
            payloadManifestSha256: rec.bundleFiles[`payload-v${code}.manifest.json`]!,
          });
        let check = verifyDir();
        if (!check.ok) {
          rmSync(cacheDir, { recursive: true, force: true });
          mkdirSync(cacheDir, { recursive: true });
          await step(`download artifact run #${r.id}`, () =>
            shAsync(["gh", "run", "download", String(r.id), "-R", REPO, "-n", wantArt, "-D", cacheDir]),
          );
          check = verifyDir();
        }
        if (!check.ok) continue;
        const reported = sh([join(cacheDir, "OpenARK.exe"), "--version"]).replace(/^ark-patcher\s+/, "");
        if (reported !== nextTag) continue;
        pruneOldDirs(cacheBase, cacheDir);
        return { runId: r.id, dir: cacheDir, exeSha256: check.exeSha256, distFiles: check.distFiles };
      }
      return null;
    }

    /** Downloads + caches + verifies all 7 assets of a verified GitHub prebuild draft (used in --rehearse). */
    async function ensureDraftAssetsCached(
      draft: { releaseId: number; tagName: string; meta: GitHubPrebuildMeta },
      rec: ClientPrebuildReceipt,
    ): Promise<{ dir: string; exeSha256: string; distFiles: string[] }> {
      const cacheBase = join(prebuildRoot(root), "github-cache");
      const cacheDir = join(cacheBase, `draft-${draft.meta.workflowRunId}-${nextTag}`);
      const verifyDir = () =>
        verifyDownloadedGitHubReleaseDir(cacheDir, {
          sha: headSha,
          tag: nextTag,
          code,
          payloadDllSha256: rec.bundleFiles[`payload-v${code}.dll`]!,
          payloadManifestSha256: rec.bundleFiles[`payload-v${code}.manifest.json`]!,
          expectedExeSha256: draft.meta.exeSha256,
        });
      let check = verifyDir();
      if (check.ok) {
        const reported = sh([join(cacheDir, "OpenARK.exe"), "--version"]).replace(/^ark-patcher\s+/, "");
        if (reported === nextTag) {
          say(`   cached GitHub clean assets verified (run #${draft.meta.workflowRunId}, sha ${check.exeSha256.slice(0, 12)})`);
          return { dir: cacheDir, exeSha256: check.exeSha256, distFiles: check.distFiles };
        }
      }
      rmSync(cacheDir, { recursive: true, force: true });
      mkdirSync(cacheDir, { recursive: true });
      await step(`download GitHub draft ${draft.tagName}`, () =>
        shAsync(["gh", "release", "download", draft.tagName, "-R", REPO, "-D", cacheDir, "--clobber"]),
      );
      check = verifyDir();
      if (!check.ok) throw new Error(`downloaded GitHub draft ${draft.tagName} failed verification: ${check.why}`);
      const reported = sh([join(cacheDir, "OpenARK.exe"), "--version"]).replace(/^ark-patcher\s+/, "");
      if (reported !== nextTag) throw new Error(`GitHub draft OpenARK.exe reports '${reported}', expected '${nextTag}'`);
      pruneOldDirs(cacheBase, cacheDir);
      return { dir: cacheDir, exeSha256: check.exeSha256, distFiles: check.distFiles };
    }

    /** Watches a GitHub Actions workflow run until completion, printing failed logs on error. */
    async function watchGitHubRun(runId: number | string): Promise<void> {
      say(`   https://github.com/${REPO}/actions/runs/${runId}`);
      try {
        await stream(["gh", "run", "watch", String(runId), "-R", REPO, "--exit-status", "--interval", "3"], root, /✓|X |\*|completed|failed/);
      } catch {
        throw new Error(`release.yml run #${runId} failed:\n${sh(["gh", "run", "view", String(runId), "-R", REPO, "--log-failed"]).split("\n").slice(-25).join("\n")}`);
      }
    }

    /** Dispatches `.github/workflows/release.yml` and resolves its run ID. */
    async function dispatchReleaseWorkflow(opts: {
      prebuild: boolean;
      dryRun: boolean;
      ref: string;
      bundleTag?: string;
      bundleSha256?: string;
      targetSha?: string;
    }): Promise<number> {
      const wfArgs = [
        "gh", "workflow", "run", "release.yml", "-R", REPO, "--ref", opts.ref,
        "-f", `bump=${bump}`,
        "-f", `dry_run=${opts.dryRun ? "true" : "false"}`,
        "-f", `prebuild=${opts.prebuild ? "true" : "false"}`,
        ...(opts.bundleTag ? ["-f", `bundle_tag=${opts.bundleTag}`] : []),
        ...(opts.bundleSha256 ? ["-f", `bundle_sha256=${opts.bundleSha256}`] : []),
        ...(opts.targetSha ? ["-f", `target_sha=${opts.targetSha}`] : []),
      ];
      const dispatched = await shAsync(wfArgs);
      const fromUrl = dispatched.match(/actions\/runs\/(\d+)/)?.[1];
      if (fromUrl) return Number(fromUrl);
      // Fallback: find the newest workflow_dispatch run on `headSha`.
      const data = JSON.parse(
        await shAsync(["gh", "api", `repos/${REPO}/actions/workflows/release.yml/runs?head_sha=${headSha}&event=workflow_dispatch&per_page=5`]),
      ) as { workflow_runs?: GitHubWorkflowRunInfo[] };
      const newest = data.workflow_runs?.[0];
      if (!newest) throw new Error(`dispatched release.yml on ${opts.ref} but could not resolve run id (output: ${dispatched})`);
      return newest.id;
    }

    /** Uploads the signed bundle to a private draft release and dispatches GitHub Actions clean prebuild. */
    async function triggerGitHubPrebuild(rec: ClientPrebuildReceipt, waitForFinish: boolean): Promise<number | null> {
      const existingDraft = await findVerifiedGitHubDraft(rec);
      if (existingDraft.ok) {
        say(`   GitHub clean installer prebuild already ready: ${existingDraft.tagName} (run #${existingDraft.meta.workflowRunId}, sha ${existingDraft.meta.exeSha256.slice(0, 12)})`);
        return existingDraft.meta.workflowRunId;
      }
      const inFlight = await findInFlightGitHubRun();
      if (inFlight) {
        say(`   GitHub Actions release.yml run #${inFlight.id} is already ${inFlight.status} for ${headSha.slice(0, 10)}`);
        if (waitForFinish) {
          await watchGitHubRun(inFlight.id);
          const verified = await findVerifiedGitHubDraft(rec);
          if (!verified.ok) throw new Error(`GitHub run #${inFlight.id} finished but prebuild draft check failed: ${verified.why}`);
          say(`   GitHub clean installer prebuild verified: ${verified.tagName} (sha ${verified.meta.exeSha256.slice(0, 12)})`);
        }
        return inFlight.id;
      }

      const bDraft = prebuildBundleDraftTag(nextTag, headSha);
      await step("upload draft bundle for GitHub Actions", async () => {
        await deleteDraftReleasesByTag(bDraft).catch(() => {});
        await shAsync([
          "gh", "release", "create", bDraft, zip, "-R", REPO,
          "--draft",
          "--target", headSha,
          "--title", `Prebuild bundle ${nextTag} (${headSha.slice(0, 12)})`,
          "--notes", `Private pre-signed bundle input for GitHub Actions release.yml prebuild.\nsha: ${headSha}\ninputs: ${payloadInputs}\nsha256: ${rec.zipSha256}`,
        ]);
      });

      const runId = await step(`dispatch release.yml prebuild (${ciRef})`, () =>
        dispatchReleaseWorkflow({
          prebuild: true,
          dryRun: false,
          ref: ciRef,
          bundleTag: bDraft,
          bundleSha256: rec.zipSha256,
          targetSha: headSha,
        }),
      );
      writeClientReceipt(preDir, {
        ...rec,
        githubPrebuild: {
          draftTag: prebuildDraftTag(nextTag, headSha),
          runId,
          dispatchedAt: new Date().toISOString(),
          exeInputs,
          bundleSha256: rec.zipSha256,
        },
      });
      say(`   dispatched GitHub Actions clean installer prebuild run #${runId} (https://github.com/${REPO}/actions/runs/${runId})`);
      if (waitForFinish) {
        await watchGitHubRun(runId);
        const verified = await findVerifiedGitHubDraft(rec);
        if (!verified.ok) throw new Error(`GitHub prebuild run #${runId} finished but draft verification failed: ${verified.why}`);
        say(`   GitHub clean installer prebuild ready: ${verified.tagName} (sha ${verified.meta.exeSha256.slice(0, 12)})`);
      }
      return runId;
    }

    // --prebuild: prepare signed payload locally + dispatch GitHub Actions clean installer prebuild; publish nothing.
    if (prebuildOnly) {
      const payloadRec = await stage("prebuild payload", () => ensurePayloadPrebuilt());
      if (mode === "full") {
        if (!has("--no-site")) {
          await stage("prebuild wrangler", () => {
            ensureWranglerCmd(root, say);
          });
        }
        await stage("prebuild installer (GitHub Actions)", () => triggerGitHubPrebuild(payloadRec, !noWait));
      }
      say(`prebuild ${noWait ? "dispatched" : "ready"} for ${nextTag} (${mode}) at ${headSha.slice(0, 10)} in ${((performance.now() - t0) / 1000).toFixed(1)}s`);
      return 0;
    }

    if (dryRun && !local) {
      const p = probeClientPrebuild(root, headSha, bump);
      say(`dry run: would release ${nextTag} (${mode}); payload=${p.payloadReady ? "ready" : "miss"}, github-installer=${p.githubState}${p.why ? ` (${p.why})` : ""}. Nothing published.`);
      return 0;
    }

    let bundleVarsPromise: Promise<unknown> | null = null;
    const payloadReceipt = await stage("payload", async () => {
      const rec = await ensurePayloadPrebuilt();
      if (local) {
        say(`   local: ${zip} (${rec.zipSha256.slice(0, 12)}); nothing uploaded (OpenARK.exe is built only on GitHub Actions)`);
        return rec;
      }
      const notes = [
        rehearse
          ? `Rehearsal payload for ${nextTag} (${headSha.slice(0, 10)}); auto-deleted.`
          : mode === "payload-only"
            ? "Signed game payload; installs from the app's Update, live in a running ARK."
            : "Pre-signed client bundle consumed by the Release workflow. Not an app release.",
        ...(mode === "payload-only" && !rehearse ? [CHANNEL_LINE, `min_app: ${plan.minApp}`] : []),
        `inputs: ${payloadInputs}`,
        `sha256: ${rec.zipSha256}`,
      ].join("\n");
      const plain = ["ark_symbols.bin", `payload-v${code}.dll`, `payload-v${code}.manifest.json`].map((f) => join(bundleDir, f));
      const ghArgs = [
        "gh", "release", "create", bundleTag, zip, ...plain, "-R", REPO,
        ...(rehearse ? ["--draft"] : ["--target", headSha, "--prerelease"]),
        "--title", rehearse ? `Rehearsal payload ${nextTag} (${rehearseId})` : `Signed ASE payload ${nextTag}${mode === "payload-only" ? " (payload-only update)" : " (release input)"}`,
        "--notes", notes,
      ];
      await step("upload", () => shAsync(ghArgs));
      if (rehearse) {
        draftsToDelete.push(bundleTag);
      } else {
        const url = `https://github.com/${REPO}/releases/download/${bundleTag}/${zipName}`;
        bundleVarsPromise = Promise.all([
          shAsync(["gh", "variable", "set", "OPENARK_BUNDLE_URL", "-R", REPO, "--body", url]),
          shAsync(["gh", "variable", "set", "OPENARK_BUNDLE_SHA256", "-R", REPO, "--body", rec.zipSha256]),
        ]);
        if (forceFreshCi || mode === "payload-only") await bundleVarsPromise;
      }
      say(`   uploaded ${bundleTag} (${rec.zipSha256.slice(0, 12)})`);
      return rec;
    });

    if (local) {
      say(`local run: built signed payload bundle for ${nextTag} (${mode}). Nothing published.`);
      return 0;
    }

    if (mode === "payload-only") {
      if (!rehearse) {
        await stage("tag", () => {
          sh(["git", "tag", nextTag, headSha]);
          sh(["git", "push", "-q", "origin", nextTag]);
          say(`   pushed ${nextTag}`);
        });
      }
      await stage("verify", async () => {
        const rel = rehearse
          ? (JSON.parse(sh(["gh", "release", "view", bundleTag, "-R", REPO, "--json", "body,assets"])) as {
              body: string; assets: { name: string; digest?: string; url?: string }[];
            })
          : (JSON.parse(sh(["gh", "api", `repos/${REPO}/releases/tags/${bundleTag}`])) as {
              body: string; assets: { name: string; digest?: string; browser_download_url?: string }[];
            });
        if (!rehearse && !rel.body.split("\n").some((l) => l.trim() === CHANNEL_LINE)) {
          throw new Error(`${bundleTag} notes lack '${CHANNEL_LINE}'`);
        }
        const dlDir = join(root, "target", `verify-${bundleTag}`);
        rmSync(dlDir, { recursive: true, force: true });
        mkdirSync(dlDir, { recursive: true });
        sh(["gh", "release", "download", bundleTag, "-R", REPO, "-p", `payload-v${code}.manifest.json`, "-D", dlDir, "--clobber"]);
        const bytes = readFileSync(join(dlDir, `payload-v${code}.manifest.json`));
        const version = JSON.parse(bytes.toString("utf8")).version;
        if (version !== code) throw new Error(`published manifest version ${version} != ${code}`);
        say(`   ${bundleTag}: manifest v${code} verified`);
      });
      if (rehearse) {
        await stage("cleanup", () => cleanupDrafts());
        draftsToDelete.length = 0;
      }
      say(`done: ${nextTag} payload-only ${rehearse ? "rehearsed" : "published"} (no exe, no site). Stage timings: ${ledger}`);
      return 0;
    }

    let expectedExeShaFromGitHub: string | undefined;

    await stage("release", async () => {
      const promoteDraftRelease = async (draft: { releaseId: number; tagName: string; meta: GitHubPrebuildMeta }) => {
        expectedExeShaFromGitHub = draft.meta.exeSha256;
        if (rehearse) {
          const cached = await ensureDraftAssetsCached(draft, payloadReceipt);
          const distAssets = cached.distFiles.map((f) => join(cached.dir, f));
          await step("upload rehearsal draft (GitHub-built assets)", () =>
            shAsync([
              "gh", "release", "create", appReleaseTag, ...distAssets, "-R", REPO,
              "--draft",
              "--title", `Rehearsal ${nextTag} (${rehearseId})`,
              "--notes", `Rehearsal of GitHub clean build ${draft.tagName} (run #${draft.meta.workflowRunId}) at ${headSha.slice(0, 10)}; auto-deleted.`,
            ]),
          );
          draftsToDelete.push(appReleaseTag);
          say(`   reused GitHub clean prebuild draft ${draft.tagName} (run #${draft.meta.workflowRunId}, sha ${draft.meta.exeSha256.slice(0, 12)}, zero local exe build)`);
          return;
        }
        const exists = Bun.spawnSync(["git", "rev-parse", "--verify", "--quiet", `refs/tags/${nextTag}`], { cwd: root });
        if (exists.exitCode === 0) throw new Error(`Tag ${nextTag} already exists; refusing to re-release`);
        const [, notesJson] = await Promise.all([
          step("tag", async () => {
            sh(["git", "tag", nextTag, headSha]);
            sh(["git", "push", "-q", "origin", nextTag]);
          }),
          step("generate notes", () =>
            shAsync(
              ["gh", "api", "-X", "POST", `repos/${REPO}/releases/generate-notes`, "--input", "-"],
              root,
              JSON.stringify({ tag_name: nextTag, target_commitish: headSha }),
            ),
          ),
        ]);
        const notes = JSON.parse(notesJson) as { name?: string; body?: string };
        await step(`promote GitHub draft ${draft.tagName} -> ${nextTag}`, () =>
          shAsync(
            ["gh", "api", "-X", "PATCH", `repos/${REPO}/releases/${draft.releaseId}`, "--input", "-"],
            root,
            JSON.stringify({
              tag_name: nextTag,
              target_commitish: headSha,
              name: notes.name || nextTag,
              body: notes.body || "",
              draft: false,
              prerelease: false,
            }),
          ),
        );
        if (bundleVarsPromise) await bundleVarsPromise;
        say(`   promoted GitHub clean prebuild draft ${draft.tagName} (run #${draft.meta.workflowRunId}) -> ${nextTag} (${draft.meta.exeSha256.slice(0, 12)}, zero local exe build)`);
      };

      const publishFromGitHubArtifact = async (art: { runId: number; dir: string; exeSha256: string; distFiles: string[] }) => {
        expectedExeShaFromGitHub = art.exeSha256;
        const distAssets = art.distFiles.map((f) => join(art.dir, f));
        if (rehearse) {
          await step(`upload rehearsal draft (GitHub artifact run #${art.runId})`, () =>
            shAsync([
              "gh", "release", "create", appReleaseTag, ...distAssets, "-R", REPO,
              "--draft",
              "--title", `Rehearsal ${nextTag} (${rehearseId})`,
              "--notes", `Rehearsal of GitHub clean artifact run #${art.runId} at ${headSha.slice(0, 10)}; auto-deleted.`,
            ]),
          );
          draftsToDelete.push(appReleaseTag);
          say(`   reused GitHub clean artifact run #${art.runId} (sha ${art.exeSha256.slice(0, 12)}, zero local exe build)`);
          return;
        }
        const exists = Bun.spawnSync(["git", "rev-parse", "--verify", "--quiet", `refs/tags/${nextTag}`], { cwd: root });
        if (exists.exitCode === 0) throw new Error(`Tag ${nextTag} already exists; refusing to re-release`);
        await step("tag", () => {
          sh(["git", "tag", nextTag, headSha]);
          sh(["git", "push", "-q", "origin", nextTag]);
        });
        await step(`publish GitHub artifact run #${art.runId}`, () =>
          shAsync([
            "gh", "release", "create", nextTag, ...distAssets, "-R", REPO,
            "--verify-tag",
            "--title", nextTag,
            "--generate-notes",
          ]),
        );
        if (bundleVarsPromise) await bundleVarsPromise;
        say(`   published GitHub clean artifact run #${art.runId} -> ${nextTag} (${art.exeSha256.slice(0, 12)}, zero local exe build)`);
      };

      if (!forceFreshCi) {
        // 1. Verified SHA-keyed GitHub prebuild draft release (fastest: ~1 s in-place promotion).
        const draftCheck = await step("check GitHub prebuild draft", () => findVerifiedGitHubDraft(payloadReceipt));
        if (draftCheck.ok) {
          await promoteDraftRelease(draftCheck);
          return;
        }
        say(`   GitHub prebuild draft miss (${draftCheck.why})`);

        // 2. Verified GitHub Actions artifact from a passing release.yml run on this exact SHA.
        const art = await step("check GitHub Actions artifact", () => findVerifiedGitHubArtifact(payloadReceipt));
        if (art) {
          await publishFromGitHubArtifact(art);
          return;
        }

        // 3. Join an already in-flight GitHub Actions release.yml run for this SHA if one is running.
        const inFlight = await findInFlightGitHubRun();
        if (inFlight) {
          say(`   joining in-flight GitHub Actions release.yml run #${inFlight.id}`);
          await watchGitHubRun(inFlight.id);
          const afterDraft = await findVerifiedGitHubDraft(payloadReceipt);
          if (afterDraft.ok) {
            await promoteDraftRelease(afterDraft);
            return;
          }
          const afterArt = await findVerifiedGitHubArtifact(payloadReceipt);
          if (afterArt) {
            await publishFromGitHubArtifact(afterArt);
            return;
          }
          throw new Error(`in-flight GitHub run #${inFlight.id} succeeded but produced no matching prebuild draft or artifact`);
        }
      }

      // 4. Cold miss (or explicit --ci): dispatch GitHub Actions release.yml (NEVER compile OpenARK.exe locally).
      if (rehearse) {
        say(`   cold miss on GitHub clean prebuild: dispatching release.yml prebuild on ${ciRef} (never compiling OpenARK.exe locally)`);
        const runId = await step("dispatch release.yml prebuild", () =>
          dispatchReleaseWorkflow({
            prebuild: true,
            dryRun: false,
            ref: ciRef,
            bundleTag,
            bundleSha256: payloadReceipt.zipSha256,
            targetSha: headSha,
          }),
        );
        await watchGitHubRun(runId);
        const readyDraft = await findVerifiedGitHubDraft(payloadReceipt);
        if (readyDraft.ok) {
          await promoteDraftRelease(readyDraft);
          return;
        }
        const readyArt = await findVerifiedGitHubArtifact(payloadReceipt);
        if (readyArt) {
          await publishFromGitHubArtifact(readyArt);
          return;
        }
        throw new Error(`GitHub release.yml run #${runId} completed but produced no verifiable prebuild for ${headSha.slice(0, 10)}`);
      }

      if (bundleVarsPromise) await bundleVarsPromise;
      say("   cold miss on GitHub clean prebuild: dispatching release.yml publish on GitHub Actions (never compiling OpenARK.exe locally)");
      const runId = await step("dispatch release.yml publish", () =>
        dispatchReleaseWorkflow({
          prebuild: false,
          dryRun: false,
          ref: "main",
          bundleTag,
          bundleSha256: payloadReceipt.zipSha256,
          targetSha: headSha,
        }),
      );
      await watchGitHubRun(runId);
    });

    const exeDir = join(root, "target", appReleaseTag);
    const exe = join(exeDir, "OpenARK.exe");
    const exeSha = await stage("verify", () => {
      mkdirSync(exeDir, { recursive: true });
      sh(["gh", "release", "download", appReleaseTag, "-R", REPO, "-p", "OpenARK.exe", "-p", "OpenARK.exe.sha256", "-D", exeDir, "--clobber"]);
      const sha = sha256File(exe);
      const pinned = readFileSync(join(exeDir, "OpenARK.exe.sha256"), "utf8").split(/\s+/)[0];
      if (sha !== pinned) throw new Error(`checksum ${sha} != published ${pinned}`);
      if (expectedExeShaFromGitHub && sha !== expectedExeShaFromGitHub) {
        throw new Error(`downloaded OpenARK.exe sha ${sha} != GitHub clean prebuild ${expectedExeShaFromGitHub}`);
      }
      const reported = sh([exe, "--version"]).replace(/^ark-patcher\s+/, "");
      if (reported !== nextTag) throw new Error(`exe reports ${reported}, expected ${nextTag}`);
      say(`   OpenARK.exe ${nextTag} sha ${sha.slice(0, 12)} ok (GitHub-built)`);
      return sha;
    });

    if (!has("--no-site")) {
      await stage("site", async () => {
        await step("stage site", () => sh([process.execPath, "site/build.ts", exe, "--sha256", exeSha]));
        const wrangler = ensureWranglerCmd(root, say);
        if (rehearse) {
          await step("wrangler dry-run", () =>
            stream([...wrangler, "deploy", "--config", "site/wrangler.jsonc", "--dry-run"], root, /Total Upload|dry-run|assets|error/i),
          );
          const staged = JSON.parse(readFileSync(join(root, "site", "target", "public", "version.json"), "utf8")) as { tag: string; sha256: string };
          if (staged.tag !== nextTag || staged.sha256 !== exeSha) {
            throw new Error(`staged site version.json has ${staged.tag} ${staged.sha256.slice(0, 12)}`);
          }
          say(`   rehearse site staged + wrangler dry-run ok (${nextTag})`);
        } else {
          const deployOut = await step("wrangler deploy", () =>
            stream(
              [...wrangler, "deploy", "--config", "site/wrangler.jsonc", "--tag", nextTag, "--message", `sha256=${exeSha}`],
              root,
              /Uploaded|Deployed|Current Version ID|error/i,
            ),
          );
          const versionId = parseWranglerVersionId(deployOut);
          if (!versionId) throw new Error("wrangler deploy did not print Current Version ID");
          await step("verify deployment", async () => {
            const [depsRaw, verRaw, edgeRes] = await Promise.all([
              shAsync([...wrangler, "deployments", "list", "--config", "site/wrangler.jsonc", "--json"]),
              shAsync([...wrangler, "versions", "view", versionId, "--config", "site/wrangler.jsonc", "--json"]),
              fetch(`${SITE}/version.json?tag=${nextTag}`, { cache: "no-store" }),
            ]);
            const check = verifyCloudflareDeployment(versionId, JSON.parse(depsRaw), JSON.parse(verRaw), { tag: nextTag, sha256: exeSha });
            if (!check.ok) throw new Error(`Cloudflare deployment check failed: ${check.why}`);
            if (!edgeRes.ok) throw new Error(`${SITE}/version.json returned HTTP ${edgeRes.status}`);
            const live = (await edgeRes.json()) as { tag: string; sha256: string };
            if (live.tag === nextTag && live.sha256 !== exeSha) {
              throw new Error(`site serves ${live.tag} with wrong sha256 ${live.sha256.slice(0, 12)} (expected ${exeSha.slice(0, 12)})`);
            }
            const edgeNote = live.tag === nextTag ? `edge live (${nextTag})` : `edge propagating (${live.tag} -> ${nextTag})`;
            say(`   ${SITE} deployment ${check.deploymentId.slice(0, 8)} version ${versionId.slice(0, 8)} (100%, ${nextTag}, ${exeSha.slice(0, 12)}) ok; ${edgeNote}`);
          });
        }
      });
    }

    if (rehearse) {
      await stage("cleanup", () => cleanupDrafts());
      draftsToDelete.length = 0;
    }

    say(`done: ${nextTag} ${rehearse ? "rehearsed" : "published"}${has("--no-site") ? "" : rehearse ? " (site dry-run ok)" : " and live on the site"}. Stage timings: ${ledger}`);
    return 0;
  } catch {
    await cleanupDrafts();
    return 1;
  }
}

if (import.meta.main) process.exit(await runCli(process.argv.slice(2)));
