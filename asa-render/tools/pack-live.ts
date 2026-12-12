// pack-live.ts — One-command standalone packager for Product 5 (`ark-live`: Hot-Reload + Live Mod Sync), then proves the packaged ark-modsync end to end (keygen, signed sync, wrong-key reject, bad-DLL rollback, status).
// Usage:
//   bun tools/pack-live.ts [--out dist/ark-live] [--dry-run] [--skip-build] [--skip-prove] [--json]
// Honors CARGO_TARGET_DIR for where the release ark-modsync is built and picked up.

import { createHash } from "node:crypto";
import {
  copyFileSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  rmSync,
  statSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { exec, Failure, main, step, verify } from "../lib/run";

export const REPO_ROOT = path.resolve(import.meta.dir, "..");
export const DEFAULT_OUT_DIR = path.join(REPO_ROOT, "dist", "ark-live");

export interface PackLiveOptions {
  outDir: string;
  dryRun: boolean;
  skipBuild: boolean;
  skipProve: boolean;
  json: boolean;
}

export interface BundleSourceEntry {
  label: string;
  srcPath: string;
  destRel: string;
  required: boolean;
}

export interface PackagedFileInfo {
  relPath: string;
  bytes: number;
  sha256: string;
}

export interface PackLiveResult {
  outDir: string;
  dryRun: boolean;
  files: PackagedFileInfo[];
  missingOptional: string[];
  totalBytes: number;
  checksumFile: string;
}

export function parsePackLiveArgs(argv: string[], repoRoot: string = REPO_ROOT): PackLiveOptions {
  let outDir = path.join(repoRoot, "dist", "ark-live");
  let dryRun = false;
  let skipBuild = false;
  let skipProve = false;
  let json = false;

  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    if (a === "--out") {
      const next = argv[++i];
      if (!next) throw new Failure("--out requires a directory path", 2);
      outDir = path.isAbsolute(next) ? next : path.resolve(repoRoot, next);
    } else if (a === "--dry-run") {
      dryRun = true;
    } else if (a === "--skip-build") {
      skipBuild = true;
    } else if (a === "--skip-prove") {
      skipProve = true;
    } else if (a === "--json") {
      json = true;
    } else if (a === "-h" || a === "--help") {
      console.log(
        "Usage: bun tools/pack-live.ts [--out dist/ark-live] [--dry-run] [--skip-build] [--skip-prove] [--json]",
      );
      process.exit(0);
    } else {
      throw new Failure(`Unknown argument: ${a}`, 2);
    }
  }

  return { outDir, dryRun, skipBuild, skipProve, json };
}

export function sha256File(filePath: string): string {
  const hash = createHash("sha256");
  hash.update(readFileSync(filePath));
  return hash.digest("hex");
}

export const MODSYNC_EXE = process.platform === "win32" ? "ark-modsync.exe" : "ark-modsync";

/** The root workspace's cargo target dir: `CARGO_TARGET_DIR` (relative to the repo) or `<repo>/target`. */
export function cargoTargetDir(
  repoRoot: string = REPO_ROOT,
  env: Record<string, string | undefined> = process.env,
): string {
  const t = env.CARGO_TARGET_DIR;
  if (!t) return path.join(repoRoot, "target");
  return path.isAbsolute(t) ? t : path.resolve(repoRoot, t);
}

export function defaultBundleSources(
  repoRoot: string = REPO_ROOT,
  env: Record<string, string | undefined> = process.env,
): BundleSourceEntry[] {
  const exeName = MODSYNC_EXE;
  const target = cargoTargetDir(repoRoot, env);
  return [
    {
      label: "ark-modsync CLI",
      srcPath: path.join(target, "release", exeName),
      destRel: exeName,
      required: true,
    },
    {
      label: "ASA client hot-reload loader",
      srcPath: path.join(repoRoot, "..", "client", "target", "release", "asa_client_loader.dll"),
      destRel: "client/asa_client_loader.dll",
      required: false,
    },
    {
      label: "ASA client hot-reload payload",
      srcPath: path.join(repoRoot, "..", "client", "target", "release", "asa_client_prof.dll"),
      destRel: "client/asa_client_prof.dll",
      required: false,
    },
    {
      label: "ASA server hot-reload loader",
      srcPath: path.join(repoRoot, "..", "client", "target", "release", "asa_loader.dll"),
      destRel: "server/asa_loader.dll",
      required: false,
    },
    {
      label: "ASA server hot-reload payload",
      srcPath: path.join(target, "release", "asa_payload.dll"),
      destRel: "server/asa_payload.dll",
      required: false,
    },
  ];
}

export function generateBundleReadme(includedRels: string[], missingOptional: string[]): string {
  const hasClientLoader = includedRels.includes("client/asa_client_loader.dll");
  const hasServerLoader = includedRels.includes("server/asa_loader.dll");
  const lines: string[] = [
    "# ARK Live (`ark-live`) — Standalone Hot-Reload & Auto Mod Sync Bundle",
    "",
    "Self-contained package for **Product 5 (`ark-live`)**: works standalone for **client only**, **server only**, or **both**, across **ASA** and **ASE**.",
    "",
    "## Included Files",
    "",
    ...includedRels.map((rel) => `- \`${rel}\``),
  ];

  if (missingOptional.length > 0) {
    lines.push(
      "",
      "## Optional Artifacts Not Built at Package Time",
      "",
      ...missingOptional.map((m) => `- ${m}`),
    );
  }

  lines.push(
    "",
    "## Quick Start — Server Side (Serve & Push Mods)",
    "",
    "```bash",
    "# 0. Once: make the signing key. Keep ark-live.key on the server only; hand ark-live.pub to players.",
    "./ark-modsync.exe keygen --out ./keys",
    "",
    "# 1. Start the signed live mod server (scans folder, SHA-256 per file and per mod, Ed25519-signs the",
    "#    manifest, serves HTTP 206 Range + SSE push; generation numbers persist across restarts)",
    "./ark-modsync.exe serve --mods-dir ./mods --bind 0.0.0.0:8790 --game asa --sign-key ./keys/ark-live.key",
    "",
    "# 2. Pull a mod from any HTTP/HTTPS/R2 URL straight into the live manifest & notify players",
    "./ark-modsync.exe pull-mod --url https://example.com/MyMod.pak --id my_mod --mods-dir ./mods --notify-server http://127.0.0.1:8790",
    "```",
    "",
    "## Quick Start — Client Side (Auto-Download & Zero-Restart Watch)",
    "",
    "```bash",
    "# One-shot signed sync (resumable, SHA-256 verified, CAS-cached, structured JSONL progress).",
    "# --verify-pubkey refuses unsigned, forged, wrong-key and older (replayed) manifests.",
    "./ark-modsync.exe sync --server http://<SERVER_IP>:8790 --out ./ark-mods --verify-pubkey ./ark-live.pub",
    "",
    "# Continuous live watch (subscribes to SSE /v1/events, pulls changes in <1 s, fires reload trigger)",
    "./ark-modsync.exe sync --server http://<SERVER_IP>:8790 --out ./ark-mods --verify-pubkey ./ark-live.pub --watch --reload-trigger ./ark-mods/.reload",
    "```",
    "",
    "## Automatic Rollback",
    "",
    "After every sync the mounted files are checked again (sizes, SHA-256 of changed files, and every",
    "`.dll`/`.so`/`.dylib` must be a real native image). Add `--post-verify-cmd \"<prog> [args]\"` for your own",
    "check (it gets `ARK_MODSYNC_ACTIVE_DIR`, `ARK_MODSYNC_GENERATION`, `ARK_MODSYNC_MANIFEST_SHA256`; non-zero",
    "exit = bad push). A bad push is quarantined and **every** mod goes back to the last generation that passed,",
    "straight from the local cache, without firing the reload trigger. The next fixed push applies normally.",
    "",
    "## Health",
    "",
    "```bash",
    "# JSON report in a few ms; exit 0 only when a verified generation is mounted intact",
    "# (and, with --server, matches what the server offers). --deep re-hashes every file.",
    "./ark-modsync.exe status --out ./ark-mods --server http://<SERVER_IP>:8790",
    "```",
  );

  if (hasClientLoader || hasServerLoader) {
    lines.push(
      "",
      "## Hot-Reload Loader Install",
      "",
      ...(hasClientLoader
        ? [
            "- **Client:** Copy `client/asa_client_loader.dll` next to `ArkAscended.exe` as `VERSION.dll` (and `client/asa_client_prof.dll` alongside it for live hot-swapping).",
          ]
        : []),
      ...(hasServerLoader
        ? [
            "- **Server:** Copy `server/asa_loader.dll` next to `ArkAscendedServer.exe` as `VERSION.dll` (and `server/asa_payload.dll` alongside it for live hot-swapping).",
          ]
        : []),
    );
  }

  lines.push(
    "",
    "## Integrity Verification",
    "",
    "Every file in this bundle is hashed in `SHA256SUMS.txt` (`sha256sum -c SHA256SUMS.txt` or `Get-FileHash`).",
    "",
  );
  return lines.join("\n");
}

function walkFilesSorted(root: string, dir: string = root): string[] {
  if (!existsSync(dir)) return [];
  const out: string[] = [];
  for (const ent of readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, ent.name);
    if (ent.isDirectory()) {
      out.push(...walkFilesSorted(root, full));
    } else if (ent.isFile()) {
      out.push(path.relative(root, full).replace(/\\/g, "/"));
    }
  }
  out.sort();
  return out;
}

export function assemblePackage(
  outDir: string,
  sources: BundleSourceEntry[],
  dryRun: boolean,
): PackLiveResult {
  const missingRequired: string[] = [];
  const missingOptional: string[] = [];
  const presentSources: BundleSourceEntry[] = [];

  for (const s of sources) {
    if (existsSync(s.srcPath)) {
      presentSources.push(s);
    } else if (s.required) {
      missingRequired.push(`${s.label} (${s.srcPath})`);
    } else {
      missingOptional.push(`${s.label} (${s.destRel})`);
    }
  }

  if (missingRequired.length > 0 && !dryRun) {
    throw new Failure(
      `Missing required release binary:\n  - ${missingRequired.join("\n  - ")}`,
      2,
    );
  }

  const checksumFile = path.join(outDir, "SHA256SUMS.txt");

  if (dryRun) {
    const plannedFiles: PackagedFileInfo[] = presentSources.map((s) => ({
      relPath: s.destRel,
      bytes: statSync(s.srcPath).size,
      sha256: sha256File(s.srcPath),
    }));
    return {
      outDir,
      dryRun: true,
      files: plannedFiles,
      missingOptional,
      totalBytes: plannedFiles.reduce((acc, f) => acc + f.bytes, 0),
      checksumFile,
    };
  }

  // Clean & recreate bundle directories deterministically.
  if (existsSync(outDir)) {
    rmSync(outDir, { recursive: true, force: true });
  }
  mkdirSync(path.join(outDir, "client"), { recursive: true });
  mkdirSync(path.join(outDir, "server"), { recursive: true });

  const includedRels: string[] = [];
  for (const s of presentSources) {
    const dest = path.join(outDir, s.destRel);
    mkdirSync(path.dirname(dest), { recursive: true });
    copyFileSync(s.srcPath, dest);
    includedRels.push(s.destRel);
  }

  const readmeText = generateBundleReadme(includedRels, missingOptional);
  writeFileSync(path.join(outDir, "README.md"), readmeText, "utf8");

  // Hash every packaged file (excluding SHA256SUMS.txt itself) deterministically.
  const allRels = walkFilesSorted(outDir).filter((r) => r !== "SHA256SUMS.txt");
  const files: PackagedFileInfo[] = allRels.map((relPath) => {
    const full = path.join(outDir, relPath);
    return {
      relPath,
      bytes: statSync(full).size,
      sha256: sha256File(full),
    };
  });

  const sumsContent = files.map((f) => `${f.sha256}  ${f.relPath}`).join("\n") + "\n";
  writeFileSync(checksumFile, sumsContent, "utf8");

  return {
    outDir,
    dryRun: false,
    files,
    missingOptional,
    totalBytes: files.reduce((acc, f) => acc + f.bytes, 0),
    checksumFile,
  };
}

export function verifyPackageChecksums(outDir: string): { ok: boolean; checked: number; errors: string[] } {
  const checksumPath = path.join(outDir, "SHA256SUMS.txt");
  if (!existsSync(checksumPath)) {
    return { ok: false, checked: 0, errors: [`Missing ${checksumPath}`] };
  }
  const lines = readFileSync(checksumPath, "utf8")
    .split(/\r?\n/)
    .map((l) => l.trim())
    .filter(Boolean);
  const errors: string[] = [];
  let checked = 0;

  for (const line of lines) {
    const match = /^([0-9a-f]{64})\s+(.+)$/i.exec(line);
    if (!match) {
      errors.push(`Malformed checksum line: ${line}`);
      continue;
    }
    const expected = match[1].toLowerCase();
    const relPath = match[2];
    const full = path.join(outDir, relPath);
    if (!existsSync(full)) {
      errors.push(`Missing packaged file: ${relPath}`);
      continue;
    }
    const actual = sha256File(full);
    if (actual !== expected) {
      errors.push(`SHA-256 mismatch for ${relPath}: expected ${expected}, got ${actual}`);
    }
    checked++;
  }

  return { ok: errors.length === 0 && checked > 0, checked, errors };
}

export interface CliRun {
  code: number;
  stdout: string;
  stderr: string;
  ms: number;
}

async function runCli(exe: string, args: string[]): Promise<CliRun> {
  const t = performance.now();
  const p = Bun.spawn([exe, ...args], { stdout: "pipe", stderr: "pipe" });
  const [stdout, stderr, code] = await Promise.all([
    new Response(p.stdout).text(),
    new Response(p.stderr).text(),
    p.exited,
  ]);
  return { code, stdout, stderr, ms: performance.now() - t };
}

function jsonLines(s: string): Record<string, unknown>[] {
  return s
    .split(/\r?\n/)
    .filter((l) => l.startsWith("{"))
    .map((l) => JSON.parse(l) as Record<string, unknown>);
}

export interface SignedSyncProof {
  publicKey: string;
  signedSyncMs: number;
  wrongKeyRejected: boolean;
  wrongKeyError: string;
  rollback: { failedGeneration: number; restoredGeneration: number; reason: string };
  activeRestoredBitExact: boolean;
  reloadTriggerUntouched: boolean;
  quarantinedRepushRejected: boolean;
  fixedPushGeneration: number;
  statusReadyExit: number;
  statusDriftExit: number;
  statusElapsedUs: number;
  statusWallMs: number;
}

/**
 * Drives the real `ark-modsync` binary over loopback: keygen → signed serve → pinned-key sync →
 * wrong-key reject → non-native DLL push rolls back every mod → quarantined re-push refused →
 * fixed push applies → `status` exit codes and timing. Throws on any deviation.
 */
export async function proveSignedSync(exe: string, workDir: string): Promise<SignedSyncProof> {
  const fail = (what: string, r?: CliRun): never => {
    throw new Failure(
      `ark-live proof: ${what}${r ? `\n  exit ${r.code}\n  stdout: ${r.stdout.trim().slice(-1500)}\n  stderr: ${r.stderr.trim().slice(-800)}` : ""}`,
      3,
    );
  };
  const keys = path.join(workDir, "keys");
  const otherKeys = path.join(workDir, "other-keys");
  const mods = path.join(workDir, "server-mods");
  const out = path.join(workDir, "client");
  const trigger = path.join(workDir, "reload.trigger");
  const put = (rel: string, bytes: string | Uint8Array) => {
    const p = path.join(mods, rel);
    mkdirSync(path.dirname(p), { recursive: true });
    writeFileSync(p, bytes);
  };
  const active = (rel: string) => readFileSync(path.join(out, "active", rel));
  const dll = (tag: string) => Buffer.concat([Buffer.from("MZ"), Buffer.from(tag), Buffer.alloc(256, 0x90)]);

  const kg = await runCli(exe, ["keygen", "--out", keys]);
  if (kg.code !== 0) fail("keygen failed", kg);
  const publicKey = String(jsonLines(kg.stdout)[0]?.public_key ?? "");
  if (!/^[0-9a-f]{64}$/.test(publicKey)) fail("keygen printed no public key", kg);
  if ((await runCli(exe, ["keygen", "--out", keys])).code === 0) fail("keygen overwrote an existing key without --force");
  if ((await runCli(exe, ["keygen", "--out", otherKeys])).code !== 0) fail("second keygen failed");

  const alphaV1 = Buffer.from("ALPHA_PAK_V1_".repeat(400));
  put("alpha/Content/Paks/Alpha.pak", alphaV1);
  put("beta/beta.dll", dll("BETA_V1"));

  const server = Bun.spawn(
    [exe, "serve", "--mods-dir", mods, "--bind", "127.0.0.1:0", "--watch-ms", "3600000", "--sign-key", path.join(keys, "ark-live.key")],
    { stdout: "pipe", stderr: "pipe" },
  );
  try {
    // The first stdout line is the `listening` event with the bound port.
    const reader = server.stdout.getReader();
    let buf = "";
    while (!buf.includes("\n")) {
      const { value, done } = await reader.read();
      if (done) fail(`serve exited before listening: ${await new Response(server.stderr).text()}`);
      buf += new TextDecoder().decode(value);
    }
    reader.releaseLock();
    const listening = JSON.parse(buf.split("\n")[0]) as { addr: string; signed: boolean; public_key: string };
    if (!listening.signed || listening.public_key !== publicKey) fail(`server not signing with the generated key: ${buf}`);
    const url = `http://${listening.addr}`;
    const rescan = async () => {
      const r = await fetch(`${url}/v1/rescan`, { method: "POST" });
      if (!r.ok) fail(`rescan HTTP ${r.status}`);
      return (await r.json()) as { generation: number };
    };
    const sync = (pub: string) =>
      runCli(exe, ["sync", "--server", url, "--out", out, "--verify-pubkey", pub, "--reload-trigger", trigger]);
    const pub = path.join(keys, "ark-live.pub");

    const first = await sync(pub);
    if (first.code !== 0) fail("signed sync failed", first);
    if (!active("alpha/Content/Paks/Alpha.pak").equals(alphaV1) || !active("beta/beta.dll").equals(dll("BETA_V1")))
      fail("signed sync mounted wrong bytes");

    const wrong = await sync(path.join(otherKeys, "ark-live.pub"));
    if (wrong.code === 0) fail("sync with the wrong public key succeeded", wrong);
    const wrongErr = jsonLines(wrong.stdout).find((e) => e.event === "error");
    if (!wrongErr) fail("wrong-key sync emitted no error event", wrong);

    // Bad push: alpha changes, a new mod appears, and beta.dll is an HTML error page, not a DLL.
    put("alpha/Content/Paks/Alpha.pak", Buffer.from("ALPHA_PAK_V2_".repeat(400)));
    put("gamma/g.pak", "NEW_MOD");
    put("beta/beta.dll", "<html>502 Bad Gateway</html>");
    if ((await rescan()).generation !== 2) fail("bad push did not become generation 2");
    rmSync(trigger, { force: true });
    const bad = await sync(pub);
    if (bad.code === 0) fail("bad DLL push was accepted", bad);
    const rb = jsonLines(bad.stdout).find((e) => e.event === "rolled_back");
    if (!rb) fail("bad DLL push emitted no rolled_back event", bad);
    const rollback = {
      failedGeneration: Number(rb!.failed_generation),
      restoredGeneration: Number(rb!.restored_generation),
      reason: String(rb!.reason),
    };
    if (rollback.failedGeneration !== 2 || rollback.restoredGeneration !== 1) fail(`unexpected rollback ${JSON.stringify(rb)}`);
    const activeRestoredBitExact =
      active("alpha/Content/Paks/Alpha.pak").equals(alphaV1) &&
      active("beta/beta.dll").equals(dll("BETA_V1")) &&
      !existsSync(path.join(out, "active", "gamma"));
    if (!activeRestoredBitExact) fail("rollback left active/ different from generation 1");
    const reloadTriggerUntouched = !existsSync(trigger);
    if (!reloadTriggerUntouched) fail("rollback fired the reload trigger");

    const again = await sync(pub);
    const quarantinedRepushRejected =
      again.code !== 0 && jsonLines(again.stdout).some((e) => e.event === "error" && e.stage === "quarantined");
    if (!quarantinedRepushRejected) fail("quarantined push was not refused", again);

    const t0 = await runCli(exe, ["status", "--out", out]);
    const driftRun = await runCli(exe, ["status", "--out", out, "--server", url]);
    if (t0.code !== 0) fail("status not ready on a rolled-back but intact mount", t0);
    if (driftRun.code !== 2) fail("status --server should report drift (exit 2)", driftRun);
    const rep = jsonLines(t0.stdout)[0] as { generation: number; elapsed_us: number; last_rollback: unknown };
    if (rep.generation !== 1 || !rep.last_rollback) fail("status lost the rollback record", t0);

    put("beta/beta.dll", dll("BETA_V3_FIXED"));
    const fixedGen = (await rescan()).generation;
    const fixed = await sync(pub);
    if (fixed.code !== 0) fail("fixed push failed", fixed);
    if (!active("beta/beta.dll").equals(dll("BETA_V3_FIXED")) || !existsSync(trigger)) fail("fixed push not mounted / no reload trigger");
    const ready = await runCli(exe, ["status", "--out", out, "--server", url]);
    if (ready.code !== 0) fail("status --server not ready after the fixed push", ready);

    return {
      publicKey,
      signedSyncMs: Math.round(first.ms),
      wrongKeyRejected: true,
      wrongKeyError: String(wrongErr!.message),
      rollback,
      activeRestoredBitExact,
      reloadTriggerUntouched,
      quarantinedRepushRejected,
      fixedPushGeneration: fixedGen,
      statusReadyExit: ready.code,
      statusDriftExit: driftRun.code,
      statusElapsedUs: rep.elapsed_us,
      statusWallMs: Math.round(t0.ms),
    };
  } finally {
    server.kill();
    await server.exited;
  }
}

if (import.meta.main) {
  await main("pack-live", async () => {
    const opts = parsePackLiveArgs(process.argv.slice(2), REPO_ROOT);
    const sources = defaultBundleSources(REPO_ROOT);

    if (!opts.dryRun && !opts.skipBuild) {
      await step("build ark-modsync (--release)", async () => {
        await exec(["cargo", "build", "--release", "-p", "ark-modsync"], { cwd: REPO_ROOT });
      });
    }

    const result = await step(
      opts.dryRun ? "plan ark-live bundle (--dry-run)" : "assemble ark-live bundle",
      () => assemblePackage(opts.outDir, sources, opts.dryRun),
    );

    if (opts.dryRun) {
      await verify("dry-run bundle plan validated", () => true);
    } else {
      const check = await step("verify SHA256SUMS.txt", () => verifyPackageChecksums(result.outDir));
      await verify("all packaged files match SHA256SUMS.txt", () =>
        check.ok ? true : `checksum verification failed: ${check.errors.join("; ")}`,
      );
    }

    let proof: SignedSyncProof | undefined;
    if (!opts.dryRun && !opts.skipProve) {
      const work = mkdtempSync(path.join(tmpdir(), "ark-live-prove-"));
      try {
        proof = await step("prove packaged ark-modsync: signed sync, wrong key, rollback, status", () =>
          proveSignedSync(path.join(result.outDir, MODSYNC_EXE), work),
        );
      } finally {
        rmSync(work, { recursive: true, force: true });
      }
      await verify("signed sync, wrong-key reject and bad-DLL rollback proven on the packaged binary", () => true);
    }

    if (opts.json) {
      console.log(JSON.stringify({ ...result, proof }, null, 2));
    } else {
      const kb = (result.totalBytes / 1024).toFixed(1);
      console.log(
        `\nark-live package ${opts.dryRun ? "(dry-run)" : "ready"}: ${result.outDir} (${result.files.length} files, ${kb} KiB)`,
      );
      for (const f of result.files) {
        console.log(`  ${f.sha256.slice(0, 12)}  ${String(f.bytes).padStart(9)} B  ${f.relPath}`);
      }
      if (result.missingOptional.length > 0) {
        console.log(`  optional skipped: ${result.missingOptional.join(", ")}`);
      }
      if (proof) {
        console.log(
          `  proof: signed sync ${proof.signedSyncMs} ms, wrong key refused, gen ${proof.rollback.failedGeneration} rolled back to gen ${proof.rollback.restoredGeneration} bit-exact, status ${proof.statusElapsedUs} us in-process / ${proof.statusWallMs} ms wall`,
        );
      }
    }
  });
}
