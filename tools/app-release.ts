#!/usr/bin/env bun
// One command from origin/main to players: a payload-only fix or a full OpenARK.exe release.
//
//   bun tools/openark.ts app-release [--bump patch|minor] [--full | --payload-only] [--tag vX.Y.Z] [--dry-run] [--local] [--rehearse] [--ci-ref <ref>] [--no-site]
//
// Security & build boundary:
//   - The payload's libraries (`ark_payload.dll`, `d3d11.dll`) are compiled off this PC, as `openark dev` does
//     (tools/client-build.ts); signing and symbols stay here, with the key and `ShooterGame.pdb`.
//   - `OpenARK.exe` (openark-blood-ui) is ALWAYS built on GitHub Actions from a clean checkout
//     (`.github/workflows/release.yml`), NEVER compiled locally on Jon's PC for release.
//   - A full release is tagged with the app's `APP_VERSION` (tools/app-version.ts); `--bump` numbers payload-only
//     releases, which ship no exe.
//
// Stages (each timed into target/app-release-runs.jsonl and printed as it runs):
//   preflight  clean tree == origin/main (works on branch main OR train's detached worktree), next tag, mode
//   payload    builds/signs (or re-signs the previous release's DLL at the new version code, with the new mods swapped in
//              when only a built-in mod changed: seconds, no compile) and uploads
//              `payload-vX.Y.Z` (draft in --rehearse). Payload-only ships as stable `latest`, not a
//              prerelease, with canonical `ark-payload.*` assets — prereleases never advance the
//              `releases/latest` feed the loader and panel client_feed follow (Stage 131).
//   tag        payload-only: pushes vX.Y.Z (skipped in --rehearse)
//   site-feed  payload-only: merges payload metadata into the live site version.json + payload.json
//              and redeploys the staged site (skipped in --rehearse / --no-site)
//   release    full: dispatches `.github/workflows/release.yml` on GitHub Actions (builds with the pinned Blood
//              toolchain, runs the app's release gate, tags + publishes in live mode; uploads artifact in --rehearse).
//              Never compiles `OpenARK.exe` locally on Jon's PC.
//   verify     checks OpenARK.exe + .sha256 (or manifest for payload-only), verifies SHA-256 and `--version` == tag
//   site       full: stages site/ from that exact verified GitHub-built exe, deploys with wrangler
//              (--dry-run in --rehearse), verifies Cloudflare deployment ID + version view + edge
import { appendFileSync, copyFileSync, existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { createHash } from "node:crypto";
import { sha256File } from "./kit/fs.ts";
import { join, resolve } from "node:path";
import { versionCode, versionLabel } from "./release-version.ts";
import { arkWin64Dir } from "../ark-render/tools/lib/env.ts";
import { exportSymbols } from "../ark-render/tools/symbols.ts";
import { computeNextReleaseTag, latestReleaseTag, type ReleaseBump } from "./openark-ops.ts";
import { appVersion, requireNewerThanReleased } from "./app-version.ts";
import { EXE_INPUTS, payloadCode, payloadInputs as payloadSources } from "./ship-inputs.ts";
import { REMOTE_CLIENT_DIR, remoteClientBuild } from "./client-build.ts";
import { packMods, PAYLOAD_MODS, requireMods, withMods } from "./payload-mods.ts";
import { checkWithLiveGuard, parseRollbackFlags, recordWithLiveGuard } from "../ark-render/tools/lib/live-guard.ts";

export const REPO = "Noisemaker111/OpenARK";
const SITE = "https://openark.noisemakerjon.com";
/** Release-notes markers the app reads (installer/src/payload_release.rs CHANNEL_LINE, `min_app:`). */
const CHANNEL_LINE = "channel: payload-only";

// ---------- payload-only stable-feed contracts (Stage 131, tested in tools/app-release.test.ts) ----------

/** Canonical asset names the stable feed (`releases/latest/download/...`) serves. */
export const PAYLOAD_FEED_DLL = "ark-payload.dll";
export const PAYLOAD_FEED_MANIFEST = "ark-payload.manifest.json";

/**
 * A payload-only release must become GitHub's `latest` (non-prerelease): the loader
 * (`ark-loader/src/updater.rs`) and the server panel feed (`panel/src/client_feed.rs`) both
 * follow `releases/latest/download/ark-payload.*`, which never points at a prerelease — the
 * old prerelease payload-only releases froze both feeds on the previous full release.
 * The installer is unaffected: exe candidates require a `v*` tag, payload candidates are
 * matched by tag shape + `channel: payload-only` notes regardless of the prerelease flag.
 */
export function payloadOnlyReleaseIsStableLatest(mode: "payload-only" | "full", rehearse: boolean): boolean {
  return mode === "payload-only" && !rehearse;
}

export interface PayloadFeedMetadata {
  payload_tag: string;
  payload_code: number;
  payload_dll_sha256: string;
  payload_manifest_sha256: string;
}

/** The payload fields a payload-only release writes into the site feed (`version.json`/`payload.json`). */
export function payloadFeedMetadata(tag: string, code: number, dllSha256: string, manifestSha256: string): PayloadFeedMetadata {
  if (!/^v\d+\.\d+\.\d+$/.test(tag)) throw new Error(`payload feed tag '${tag}' is not vX.Y.Z`);
  if (!/^[0-9a-f]{64}$/i.test(dllSha256) || !/^[0-9a-f]{64}$/i.test(manifestSha256)) {
    throw new Error("payload feed shas must be 64 hex chars");
  }
  return {
    payload_tag: `payload-${tag}`,
    payload_code: code,
    payload_dll_sha256: dllSha256.toLowerCase(),
    payload_manifest_sha256: manifestSha256.toLowerCase(),
  };
}

/**
 * Merges payload metadata into the live site `version.json`, preserving every exe field
 * (`tag`/`asset`/`sha256`/`size`) untouched — a payload-only release ships no new exe.
 */
export function mergePayloadFeed(current: unknown, meta: PayloadFeedMetadata): Record<string, unknown> {
  const cur = current as Record<string, unknown> | null;
  if (!cur || typeof cur.tag !== "string" || typeof cur.sha256 !== "string") {
    throw new Error("live site version.json has no exe tag/sha256 to preserve");
  }
  return { ...cur, ...meta };
}

/** True when the staged site on this PC is byte-identical in identity to the live site. */
export function stagedSiteMatchesLive(staged: unknown, live: unknown): boolean {
  const s = staged as Record<string, unknown> | null;
  const l = live as Record<string, unknown> | null;
  return Boolean(s && l && s.tag === l.tag && s.sha256 === l.sha256);
}

// ---------- pure / shared contracts (tested in tools/ship.test.ts) ----------

export interface GitHubReleaseInfo {
  id: number;
  tag_name: string;
  draft: boolean;
  prerelease?: boolean;
  body: string;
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

export { sha256File };

// Windows' own tar writes zips. Under Git Bash a bare `tar` is GNU tar, which reads `C:` as a remote host.
const TAR = process.platform === "win32" ? join(process.env.SystemRoot ?? "C:\\Windows", "System32", "tar.exe") : "tar";

export function expectedReleaseAssetNames(tag: string): string[] {
  return [
    "OpenARK.exe",
    `OpenARK-${tag}.exe`,
    "OpenARK.exe.sha256",
    `OpenARK-${tag}.exe.sha256`,
    "blood-ark-client.exe",
    "wgpu_native.dll",
    "CLIENT-SHA256SUMS.txt",
    "ark-payload.dll",
    "ark-payload.manifest.json",
    "source-commit.txt",
  ];
}

/** Verifies a downloaded directory of GitHub-built release assets byte for byte. */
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
  for (const line of readFileSync(join(dir, "CLIENT-SHA256SUMS.txt"), "utf8").trim().split("\n")) {
    const [sha, name] = line.trim().split(/\s+/);
    if (!name || !names.includes(name) || sha256File(join(dir, name)) !== sha) return { ok: false, why: `client file does not match CLIENT-SHA256SUMS.txt: ${line}` };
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

/** Git tree hash over `paths` at `ref` (16 hex chars). */
export function inputsHash(repoRoot: string, paths: string[], ref = "HEAD"): string {
  const ids = paths.map((p) => {
    const r = Bun.spawnSync(["git", "rev-parse", `${ref}:${p}`], { cwd: repoRoot, stdout: "pipe", stderr: "pipe" });
    return `${p}:${r.exitCode === 0 ? r.stdout.toString().trim() : "missing"}`;
  });
  return createHash("sha256").update(ids.join("\n")).digest("hex").slice(0, 16);
}

/** EXE_INPUTS paths changed between `tag` and `ref` (empty = payload-only is safe). */
export function exeInputsChanged(tag: string, cwd: string, ref = "HEAD"): string[] {
  const out = Bun.spawnSync(["git", "diff", "--name-only", tag, ref, "--", ...EXE_INPUTS], { cwd, stdout: "pipe", stderr: "pipe" });
  if (out.exitCode !== 0) throw new Error(`git diff ${tag}..${ref} failed: ${out.stderr.toString().trim()}`);
  return out.stdout.toString().split("\n").map((l) => l.trim()).filter(Boolean);
}

/**
 * Resolves `wrangler`: local `node_modules/.bin` under any candidate root (repo root,
 * then cwd — the main checkout when running from a train worktree) wins, so site deploys
 * skip the ~30 s `bunx wrangler` cold start. PATH is next, `bunx wrangler` last.
 */
export function resolveWranglerCmd(
  repoRoot: string | string[],
  deps: {
    exists?: (p: string) => boolean;
    which?: (name: string) => string | null;
    cwd?: string;
    platform?: string;
  } = {},
): string[] {
  const exists = deps.exists ?? existsSync;
  const which = deps.which ?? ((n: string) => Bun.which(n));
  const roots = [...(Array.isArray(repoRoot) ? repoRoot : [repoRoot]), deps.cwd ?? process.cwd()];
  const bin = (deps.platform ?? process.platform) === "win32" ? "wrangler.exe" : "wrangler";
  for (const root of roots) {
    const localBin = join(root, "node_modules", ".bin", bin);
    if (exists(localBin)) return [localBin];
  }
  const onPath = which("wrangler");
  if (onPath) return [onPath];
  return ["bunx", "wrangler"];
}

/** What the site edge must serve before a release may be called "live on the site". */
export interface SiteEdgeWant {
  tag: string;
  sha256: string;
  /** Payload-only releases: the edge `payload_code` must have advanced to this code. */
  payloadCode?: number;
}

/** True when an edge `version.json` exactly matches the release just deployed. */
export function siteEdgeMatches(live: unknown, want: SiteEdgeWant): boolean {
  const l = live as { tag?: unknown; sha256?: unknown; payload_code?: unknown } | null;
  if (!l || l.tag !== want.tag) return false;
  if (typeof l.sha256 !== "string" || l.sha256.toLowerCase() !== want.sha256.toLowerCase()) return false;
  if (want.payloadCode !== undefined && l.payload_code !== want.payloadCode) return false;
  return true;
}

export interface PolledEdgeResult {
  live: Record<string, unknown>;
  attempts: number;
}

/**
 * Polls the site edge until `version.json` serves exactly `want` — a single check that
 * passes on the old tag while the edge propagates is NOT "live". Fails loudly on timeout
 * instead of claiming live on a stale edge (Stage 134).
 */
export async function pollSiteEdge(opts: {
  fetchJson: (url: string) => Promise<Record<string, unknown>>;
  want: SiteEdgeWant;
  url?: string;
  timeoutMs?: number;
  intervalMs?: number;
  sleep?: (ms: number) => Promise<void>;
  now?: () => number;
}): Promise<PolledEdgeResult> {
  const url = opts.url ?? `${SITE}/version.json`;
  const timeoutMs = opts.timeoutMs ?? 60_000;
  const intervalMs = opts.intervalMs ?? 2_000;
  const sleep = opts.sleep ?? ((ms: number) => new Promise<void>((r) => setTimeout(r, ms)));
  const now = opts.now ?? (() => Date.now());
  const start = now();
  let last: Record<string, unknown> | null = null;
  let lastError = "";
  for (let attempts = 1; ; attempts++) {
    try {
      last = await opts.fetchJson(url);
      lastError = "";
      if (siteEdgeMatches(last, opts.want)) return { live: last, attempts };
    } catch (e) {
      lastError = (e as Error).message;
    }
    if (now() - start >= timeoutMs) {
      const seen = last
        ? `tag=${String(last.tag)} sha256=${String(last.sha256).slice(0, 12)} payload_code=${String(last.payload_code ?? "none")}`
        : `no successful fetch${lastError ? ` (${lastError})` : ""}`;
      throw new Error(
        `site edge did not converge to ${opts.want.tag}` +
          `${opts.want.payloadCode !== undefined ? ` payload_code ${opts.want.payloadCode}` : ""}` +
          ` within ${timeoutMs / 1000}s (last seen: ${seen}); refusing to call a stale edge live`,
      );
    }
    await sleep(intervalMs);
  }
}

/** Production edge fetch: bypasses HTTP caches so each poll sees the deploying edge. */
async function fetchSiteEdgeJson(url: string): Promise<Record<string, unknown>> {
  const res = await fetch(url, { cache: "no-store", headers: { "Cache-Control": "no-cache" } });
  if (!res.ok) throw new Error(`${url} returned HTTP ${res.status}`);
  return (await res.json()) as Record<string, unknown>;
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

// ---------- CLI ----------

async function runCli(args: string[]): Promise<number> {
  const root = resolve(import.meta.dir, "..");
  if (args.includes("-h") || args.includes("--help")) {
    console.log("usage: openark app-release [--bump patch|minor] [--full | --payload-only] [--tag vX.Y.Z] [--dry-run] [--local] [--rehearse] [--ci-ref <ref>] [--no-site]");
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
  const rehearse = has("--rehearse");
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
      appendFileSync(ledger, JSON.stringify({ run, stage: name, ms, ok, mode, ...(local ? { local } : {}), ...(rehearse ? { rehearse } : {}) }) + "\n");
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
    const plan = await stage("preflight", async () => {
      if (process.platform !== "win32") throw new Error("run on the Windows PC (payload signing and exe verification need it)");
      if (sh(["git", "status", "--porcelain"])) throw new Error("working tree is not clean");
      const headSha = sh(["git", "rev-parse", "HEAD"]);
      const branch = sh(["git", "branch", "--show-current"]);
      const relaxRef = dryRun || rehearse;
      try {
        sh(["git", "fetch", "-q", "origin", "main", "--tags"]);
      } catch (e) {
        if (!relaxRef) throw e;
        say(`   tag fetch skipped (${(e as Error).message.split("\n")[0]})`);
      }
      if (!relaxRef) {
        const rb = parseRollbackFlags(args);
        const liveRes = await fetch(`${SITE}/version.json`, { cache: "no-store" }).catch(() => null);
        const liveVer = liveRes?.ok ? ((await liveRes.json().catch(() => null)) as { tag?: string } | null) : null;
        const liveTagSha =
          liveVer?.tag && /^v\d+\.\d+\.\d+$/.test(liveVer.tag)
            ? (() => {
                const r = Bun.spawnSync(["git", "rev-parse", "--verify", "--quiet", `${liveVer.tag}^{commit}`], { cwd: root, stdout: "pipe" });
                return r.exitCode === 0 ? r.stdout.toString().trim() : null;
              })()
            : null;
        checkWithLiveGuard({
          repo: root,
          target: "openark/app-release",
          commit: headSha,
          liveSha: liveTagSha,
          exactTrunk: true,
          requireClean: true,
          rollback: rb.rollback,
          reason: rb.reason,
          noFetch: rb.noFetch,
        });
      } else if (branch !== "main") {
        say(`   ${rehearse ? "rehearse" : "dry run"} on ${branch || "detached HEAD"} (${headSha.slice(0, 10)})`);
      }
      const latest = latestReleaseTag(sh(["git", "tag", "--list", "v*", "--sort=-v:refname"]).split(/\r?\n/));
      // The exe is compared with the last release that carried one: a payload-only `v*` tag ships none.
      const lastExe = latest
        ? sh(["gh", "release", "list", "-R", REPO, "--exclude-pre-releases", "--exclude-drafts", "--limit", "30", "--json", "tagName", "--jq", "[.[] | select(.tagName | startswith(\"v\"))][0].tagName"])
        : "";
      const changed = lastExe ? exeInputsChanged(lastExe, root) : ["(no earlier release)"];
      // --payload-only ships the game payload while an app change is not ready for players.
      mode = has("--payload-only") ? "payload-only" : has("--full") || changed.length ? "full" : "payload-only";
      // --tag skips past payload codes already signed outside a release (dev sends, prepared rollbacks).
      const nextTag = mode === "full" ? appVersion(root) : opt("--tag") ?? computeNextReleaseTag(latest, bump);
      if (mode === "payload-only" && latest) requireNewerThanReleased(nextTag, latest);
      if (mode === "full" && !relaxRef) requireNewerThanReleased(nextTag, latest);
      say(`   next tag ${nextTag} (latest ${latest ?? "none"}) at ${headSha.slice(0, 7)}`);
      say(`   mode ${mode}: ${has("--full") ? "--full" : has("--payload-only") ? "--payload-only" : changed.length
        ? `${changed.length} app file(s) changed since ${lastExe}, e.g. ${changed.slice(0, 3).join(", ")}`
        : `no app files changed since ${lastExe}`}`);
      let minApp = lastExe;
      if (mode === "payload-only") say(`   players need OpenARK ${minApp} or newer for this payload (older apps get the exe update first)`);
      return { headSha, nextTag, minApp };
    });

    const { headSha, nextTag } = plan;
    const code = versionCode(nextTag);
    const bundleTag = rehearse ? `${rehearseId}-payload` : `payload-${nextTag}`;
    const appReleaseTag = rehearse ? `${rehearseId}-app` : nextTag;
    const ark = join(root, "ark-render");
    const cargoTargetDir = process.env.CARGO_TARGET_DIR || join(root, "target");
    const workDir = join(root, "target", `bundle-${rehearse ? rehearseId : `v${code}`}`);
    const bundleDir = join(workDir, "bundle");
    const zipName = `openark-bundle-v${code}.zip`;
    const zip = join(workDir, zipName);
    const BUNDLE_FILES = ["ark_symbols.bin", "d3d11.dll", `payload-v${code}.dll`, `payload-v${code}.manifest.json`];

    const payloadInputs = inputsHash(root, payloadSources(root));

    if (dryRun && !local) {
      say(`dry run: would release ${nextTag} (${mode}). Nothing published.`);
      return 0;
    }

    /** Off this PC, where Jon may be playing; here only when no other machine can take it. Returns the libraries' folder. */
    const buildFreshPayload = () =>
      step("build", async () => {
        const remote = await remoteClientBuild(root);
        if (remote.ok) {
          say(`   built on ${remote.where}`);
          return join(root, REMOTE_CLIENT_DIR);
        }
        if (!remote.fallback) throw new Error(remote.why);
        say(`   building on this PC: ${remote.why}`);
        await stream(
          ["cargo.exe", "build", "--release", "-p", "ark-render", "-p", "ark-loader", "--color", "never"],
          ark,
          /^\s*(Compiling (ark|game|helper)|Finished|error|warning)/,
          { CARGO_TARGET_DIR: cargoTargetDir },
        );
        return join(cargoTargetDir, "release");
      });

    const signLocal = (dll: string, outDir: string, note: string) =>
      stream(["bun", "tools/publish-client-dll.ts", "--sign-local", outDir, "--tag", nextTag, "--note", note, "--dll", dll], ark);

    let bundleVarsPromise: Promise<unknown> | null = null;
    const payloadInfo = await stage("payload", async () => {
      const note = sh(["git", "log", "-1", "--format=%s"]).replace(/"/g, "'").slice(0, 100);
      // Launch the GitHub bundle lookup first and do local prep while its `gh` calls
      // run, instead of serial `gh` round-trips blocking the cargo build path (Stage 134).
      const currentPromise = currentBundle().catch(() => null);
      rmSync(workDir, { recursive: true, force: true });
      mkdirSync(bundleDir, { recursive: true });
      const current = await currentPromise;
      const sourcesSame = Boolean(current && current.inputs === payloadInputs);
      if (mode === "payload-only" && sourcesSame && !rehearse) {
        throw new Error(`nothing to ship: payload sources (${payloadInputs}) and app sources are unchanged since ${current!.tag}`);
      }

      const signed = join(bundleDir, `payload-v${code}.dll`);
      const codeSame = Boolean(current) && Bun.spawnSync(["git", "diff", "--quiet", current!.tag, "HEAD", "--", ...payloadCode(root)], { cwd: root }).exitCode === 0;
      /** The released DLL with this checkout's mods in it, already signed; false when it has to be compiled. */
      const reuseReleased = async (current: Bundle): Promise<boolean> => {
        const prevDir = join(root, "target", `resign-prev-v${current.version}`);
        const extracted = join(prevDir, "extracted");
        rmSync(prevDir, { recursive: true, force: true });
        mkdirSync(extracted, { recursive: true });
        await step("download", () => shAsync(["gh", "release", "download", current.tag, "-R", REPO, "-p", "openark-bundle-*.zip", "-D", prevDir, "--clobber"]));
        const prevZip = join(prevDir, `openark-bundle-v${current.version}.zip`);
        if (!existsSync(prevZip)) throw new Error(`previous bundle zip not found in ${prevDir}`);
        sh([TAR, "-xf", prevZip, "-C", extracted]);
        const prevDll = join(extracted, `payload-v${current.version}.dll`);
        if (!existsSync(prevDll)) throw new Error(`previous payload DLL not found at ${prevDll}`);
        let dll = prevDll;
        if (!sourcesSame) {
          const swapped = withMods(readFileSync(prevDll), packMods(join(root, PAYLOAD_MODS)));
          if (typeof swapped === "string") {
            say(`   only mods changed, but ${swapped}: compiling`);
            return false;
          }
          dll = join(prevDir, "ark_payload.dll");
          writeFileSync(dll, swapped);
        }
        say(`   ${sourcesSame ? "payload sources" : "payload code"} unchanged since ${current.tag}: signing its DLL${sourcesSame ? "" : " with the new mods"} as ${versionLabel(code)} (code ${code}), nothing to compile`);
        await step("sign", () => signLocal(dll, bundleDir, note));
        copyFileSync(join(extracted, "ark_symbols.bin"), join(bundleDir, "ark_symbols.bin"));
        copyFileSync(join(extracted, "d3d11.dll"), join(bundleDir, "d3d11.dll"));
        return true;
      };
      if (!(current && (sourcesSame || codeSame) && (await reuseReleased(current)))) {
        // The symbols come from the game's PDB, not from this build, so they are read while it compiles.
        const [built] = await Promise.all([
          buildFreshPayload(),
          step("symbols", async () => say(`   ${await exportSymbols(join(bundleDir, "ark_symbols.bin"), arkWin64Dir())}`)),
        ]);
        await step("sign", () => signLocal(join(built, "ark_payload.dll"), bundleDir, note));
        copyFileSync(join(built, "d3d11.dll"), join(bundleDir, "d3d11.dll"));
      }

      if (!sourcesSame) requireMods(signed, root);

      rmSync(zip, { force: true });
      await step("zip", () => sh([TAR, "-a", "-cf", zip, ...BUNDLE_FILES], bundleDir));
      const bundleFiles: Record<string, string> = {};
      for (const f of BUNDLE_FILES) bundleFiles[f] = sha256File(join(bundleDir, f));
      const zipSha256 = sha256File(zip);

      if (local) {
        say(`   local: ${zip} (${zipSha256.slice(0, 12)}); nothing uploaded (OpenARK.exe is built only on GitHub Actions)`);
        return { bundleFiles, zipSha256 };
      }

      const notes = [
        rehearse
          ? `Rehearsal payload for ${nextTag} (${headSha.slice(0, 10)}); auto-deleted.`
          : mode === "payload-only"
            ? "Signed game payload; installs from the app's Update, live in a running ARK."
            : "Pre-signed client bundle consumed by the Release workflow. Not an app release.",
        ...(mode === "payload-only" && !rehearse ? [CHANNEL_LINE, `min_app: ${plan.minApp}`] : []),
        `inputs: ${payloadInputs}`,
        `sha256: ${zipSha256}`,
      ].join("\n");
      const stableLatest = payloadOnlyReleaseIsStableLatest(mode, rehearse);
      if (stableLatest) {
        // Canonical feed names beside the versioned ones, so `releases/latest/download/`
        // (loader updater + panel client_feed) serves this payload (Stage 131).
        copyFileSync(join(bundleDir, `payload-v${code}.dll`), join(bundleDir, PAYLOAD_FEED_DLL));
        copyFileSync(join(bundleDir, `payload-v${code}.manifest.json`), join(bundleDir, PAYLOAD_FEED_MANIFEST));
      }
      const plain = ["ark_symbols.bin", `payload-v${code}.dll`, `payload-v${code}.manifest.json`, ...(stableLatest ? [PAYLOAD_FEED_DLL, PAYLOAD_FEED_MANIFEST] : [])].map((f) => join(bundleDir, f));
      const ghArgs = [
        "gh", "release", "create", bundleTag, zip, ...plain, "-R", REPO,
        ...(rehearse ? ["--draft"] : ["--target", headSha, ...(stableLatest ? [] : ["--prerelease"])]),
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
          shAsync(["gh", "variable", "set", "OPENARK_BUNDLE_SHA256", "-R", REPO, "--body", zipSha256]),
        ]);
        if (mode === "payload-only") await bundleVarsPromise;
      }
      say(`   uploaded ${bundleTag} (${zipSha256.slice(0, 12)})`);
      return { bundleFiles, zipSha256 };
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
        if (!rehearse) {
          // The stable feed must actually serve this payload at the canonical names.
          for (const asset of [PAYLOAD_FEED_DLL, PAYLOAD_FEED_MANIFEST]) {
            if (!rel.assets.some((a) => a.name === asset)) {
              throw new Error(`${bundleTag} lacks stable-feed asset ${asset}; releases/latest would not advance`);
            }
          }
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
      if (!rehearse && !has("--no-site")) {
        // Advance the site payload feed too (Stage 131): merge the payload metadata into
        // the live `version.json` (exe fields preserved) and redeploy the staged site —
        // failing loud, before any deploy, unless the staged site is exactly the live one.
        await stage("site-feed", async () => {
          const meta = payloadFeedMetadata(
            nextTag,
            code,
            payloadInfo.bundleFiles[`payload-v${code}.dll`]!,
            payloadInfo.bundleFiles[`payload-v${code}.manifest.json`]!,
          );
          const liveRes = await fetch(`${SITE}/version.json`, { cache: "no-store" });
          if (!liveRes.ok) throw new Error(`live ${SITE}/version.json returned HTTP ${liveRes.status}`);
          const live = (await liveRes.json()) as Record<string, unknown>;
          const publicDir = join(root, "site", "target", "public");
          const stagedPath = join(publicDir, "version.json");
          if (!existsSync(stagedPath) || !existsSync(join(publicDir, "index.html")) || !existsSync(join(publicDir, "OpenARK.exe"))) {
            throw new Error("no complete staged site in site/target/public; run a full release first to stage it");
          }
          const staged = JSON.parse(readFileSync(stagedPath, "utf8")) as Record<string, unknown>;
          if (!stagedSiteMatchesLive(staged, live)) {
            throw new Error(`staged site (${String(staged.tag)}) does not match live site (${String(live.tag)}); refusing to redeploy a stale exe — run a full release first`);
          }
          const merged = mergePayloadFeed(live, meta);
          writeFileSync(stagedPath, JSON.stringify(merged, null, 2) + "\n");
          writeFileSync(join(publicDir, "payload.json"), JSON.stringify(meta, null, 2) + "\n");
          const wrangler = resolveWranglerCmd(root);
          await step("wrangler deploy (payload feed)", () =>
            stream([...wrangler, "deploy", "--config", "site/wrangler.jsonc", "--tag", String(live.tag), "--message", `sha256=${String(live.sha256)}`], root, /Uploaded|Deployed|Current Version ID|error/i),
          );
          // Poll until the edge actually serves the new payload_code (60 s budget):
          // a stale edge must fail loudly, never pass as "deploying" (Stage 134).
          const polled = await pollSiteEdge({
            fetchJson: fetchSiteEdgeJson,
            want: { tag: String(live.tag), sha256: String(live.sha256), payloadCode: code },
          });
          say(`   ${SITE} payload feed live (payload_code ${code}, converged on poll ${polled.attempts})`);
        });
      }
      if (rehearse) {
        await stage("cleanup", () => cleanupDrafts());
        draftsToDelete.length = 0;
      } else {
        const rb = parseRollbackFlags(args);
        recordWithLiveGuard({
          repo: root,
          target: "openark/app-release",
          commit: headSha,
          action: rb.rollback ? "rollback" : "deploy",
          reason: rb.reason,
        });
      }
      say(`done: ${nextTag} payload-only ${rehearse ? "rehearsed" : "published (stable latest + site payload feed advanced; no new exe)"}. Stage timings: ${ledger}`);
      return 0;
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
      dryRun: boolean;
      ref: string;
      bundleTag?: string;
      bundleSha256?: string;
      targetSha?: string;
    }): Promise<number> {
      const wfArgs = [
        "gh", "workflow", "run", "release.yml", "-R", REPO, "--ref", opts.ref,
        "-f", `dry_run=${opts.dryRun ? "true" : "false"}`,
        "-f", `rehearse=${opts.dryRun ? "true" : "false"}`,
        ...(opts.bundleTag ? ["-f", `bundle_tag=${opts.bundleTag}`] : []),
        ...(opts.bundleSha256 ? ["-f", `bundle_sha256=${opts.bundleSha256}`] : []),
        ...(opts.targetSha ? ["-f", `target_sha=${opts.targetSha}`] : []),
      ];
      const dispatched = await shAsync(wfArgs);
      const fromUrl = dispatched.match(/actions\/runs\/(\d+)/)?.[1];
      if (fromUrl) return Number(fromUrl);
      const data = JSON.parse(
        await shAsync(["gh", "api", `repos/${REPO}/actions/workflows/release.yml/runs?head_sha=${headSha}&event=workflow_dispatch&per_page=5`]),
      ) as { workflow_runs?: GitHubWorkflowRunInfo[] };
      const newest = data.workflow_runs?.[0];
      if (!newest) throw new Error(`dispatched release.yml on ${opts.ref} but could not resolve run id (output: ${dispatched})`);
      return newest.id;
    }

    const exeDir = join(root, "target", appReleaseTag);
    const exe = join(exeDir, "OpenARK.exe");
    let expectedExeShaFromGitHub: string | undefined;

    await stage("release", async () => {
      if (rehearse) {
        const runId = await step(`dispatch release.yml rehearsal (${ciRef})`, () =>
          dispatchReleaseWorkflow({
            dryRun: true,
            ref: ciRef,
            bundleTag,
            bundleSha256: payloadInfo.zipSha256,
            targetSha: headSha,
          }),
        );
        await watchGitHubRun(runId);
        rmSync(exeDir, { recursive: true, force: true });
        mkdirSync(exeDir, { recursive: true });
        await step(`download artifact run #${runId}`, () =>
          shAsync(["gh", "run", "download", String(runId), "-R", REPO, "-n", `OpenARK-${nextTag}`, "-D", exeDir]),
        );
        const check = verifyDownloadedGitHubReleaseDir(exeDir, {
          sha: headSha,
          tag: nextTag,
          code,
          payloadDllSha256: payloadInfo.bundleFiles[`payload-v${code}.dll`]!,
          payloadManifestSha256: payloadInfo.bundleFiles[`payload-v${code}.manifest.json`]!,
        });
        if (!check.ok) throw new Error(`GitHub Actions run #${runId} artifact failed verification: ${check.why}`);
        expectedExeShaFromGitHub = check.exeSha256;
        say(`   GitHub Actions clean rehearsal build run #${runId} verified (sha ${check.exeSha256.slice(0, 12)}, zero local exe build)`);
        return;
      }

      if (bundleVarsPromise) await bundleVarsPromise;
      const runId = await step("dispatch release.yml publish", () =>
        dispatchReleaseWorkflow({
          dryRun: false,
          ref: "main",
          bundleTag,
          bundleSha256: payloadInfo.zipSha256,
          targetSha: headSha,
        }),
      );
      await watchGitHubRun(runId);
    });

    const exeSha = await stage("verify", () => {
      // Live mode verifies the FULL published asset set here (source-commit.txt +
      // payload dll/manifest + both exe copies), not just the rehearse artifact —
      // a tag whose payload or source pin is wrong must fail before the site stage.
      if (!rehearse || !existsSync(join(exeDir, "source-commit.txt"))) {
        mkdirSync(exeDir, { recursive: true });
        sh(["gh", "release", "download", appReleaseTag, "-R", REPO, "-p", "OpenARK.exe", "-p", "OpenARK.exe.sha256", "-p", `OpenARK-${nextTag}.exe`, "-p", `OpenARK-${nextTag}.exe.sha256`, "-p", "ark-payload.dll", "-p", "ark-payload.manifest.json", "-p", "source-commit.txt", "-D", exeDir, "--clobber"]);
      }
      const full = verifyDownloadedGitHubReleaseDir(exeDir, {
        sha: headSha,
        tag: nextTag,
        code,
        payloadDllSha256: payloadInfo.bundleFiles[`payload-v${code}.dll`]!,
        payloadManifestSha256: payloadInfo.bundleFiles[`payload-v${code}.manifest.json`]!,
      });
      if (!full.ok) throw new Error(`published ${appReleaseTag} assets failed verification: ${full.why}`);
      const sha = sha256File(exe);
      const pinned = readFileSync(join(exeDir, "OpenARK.exe.sha256"), "utf8").split(/\s+/)[0];
      if (sha !== pinned) throw new Error(`checksum ${sha} != published ${pinned}`);
      if (expectedExeShaFromGitHub && sha !== expectedExeShaFromGitHub) {
        throw new Error(`downloaded OpenARK.exe sha ${sha} != GitHub build ${expectedExeShaFromGitHub}`);
      }
      const reported = sh([exe, "--version"]).replace(/^OpenARK\s+/, "");
      if (reported !== nextTag) throw new Error(`exe reports ${reported}, expected ${nextTag}`);
      say(`   OpenARK.exe ${nextTag} sha ${sha.slice(0, 12)} ok (GitHub-built)`);
      return sha;
    });

    if (!has("--no-site")) {
      await stage("site", async () => {
        await step("stage site", () => sh([process.execPath, "site/build.ts", exe, "--tag", nextTag, "--sha256", exeSha]));
        const wrangler = resolveWranglerCmd(root);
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
            const [depsRaw, verRaw] = await Promise.all([
              shAsync([...wrangler, "deployments", "list", "--config", "site/wrangler.jsonc", "--json"]),
              shAsync([...wrangler, "versions", "view", versionId, "--config", "site/wrangler.jsonc", "--json"]),
            ]);
            const check = verifyCloudflareDeployment(versionId, JSON.parse(depsRaw), JSON.parse(verRaw), { tag: nextTag, sha256: exeSha });
            if (!check.ok) throw new Error(`Cloudflare deployment check failed: ${check.why}`);
            // Truly live means the EDGE serves this exact tag+sha. Poll (2 s x 60 s,
            // no-cache) until it converges; a stale edge fails the release instead of
            // printing "live on the site" over the old tag (Stage 134).
            const polled = await pollSiteEdge({
              fetchJson: fetchSiteEdgeJson,
              want: { tag: nextTag, sha256: exeSha },
            });
            say(`   ${SITE} deployment ${check.deploymentId.slice(0, 8)} version ${versionId.slice(0, 8)} (100%, ${nextTag}, ${exeSha.slice(0, 12)}) ok; edge live (${nextTag}, converged on poll ${polled.attempts})`);
          });
        }
      });
    }

    if (rehearse) {
      await stage("cleanup", () => cleanupDrafts());
      draftsToDelete.length = 0;
    } else {
      const rb = parseRollbackFlags(args);
      recordWithLiveGuard({
        repo: root,
        target: "openark/app-release",
        commit: headSha,
        action: rb.rollback ? "rollback" : "deploy",
        reason: rb.reason,
      });
    }

    say(`done: ${nextTag} ${rehearse ? "rehearsed" : "published"}${has("--no-site") ? "" : rehearse ? " (site dry-run ok)" : " and live on the site"}. Stage timings: ${ledger}`);
    return 0;
  } catch {
    await cleanupDrafts();
    return 1;
  }
}

if (import.meta.main) process.exit(await runCli(process.argv.slice(2)));
