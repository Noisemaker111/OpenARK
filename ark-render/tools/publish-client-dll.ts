#!/usr/bin/env bun
// Builds on the VPS (`vps.ts build dll`), Ed25519-signs with Jon's PC-only key, and publishes client loader/payload DLLs over the shared SSH mux.
/**
 *   bun tools/publish-client-dll.ts --init-key                       generate PC-only Ed25519 keypair + update signing-pubkey.txt
 *   bun tools/publish-client-dll.ts --loader [--no-build]            build on VPS + upload one-time d3d11.dll loader
 *   bun tools/publish-client-dll.ts --tag vX.Y.Z [--note "..."] [--no-build] [--dll|--payload <path>]
 *                                                                    build on VPS + sign + upload ark_payload.dll
 *   bun tools/publish-client-dll.ts --sign-local <dir> --tag vX.Y.Z [--note "..."] [--dll|--payload <path>]
 *                                                                    sign local ark_payload.dll into <dir> (e.g. Win64/ark-payload)
 * One version everywhere: --tag vX.Y.Z signs manifest version = versionCode(tag)
 * (X*1_000_000 + Y*1_000 + Z, see tools/release-version.ts). Bare-integer --version is refused;
 * a hot payload update between app releases is a patch release (bump the tag).
 *   bun tools/publish-client-dll.ts --remote-challenge <path|-|/srv/ark/.../ark_payload.dll> [--release-sha <sha>] [--note "..."] [--version N]
 *                                                                    0 MB WAN challenge-sign for v<N> + forward-rollback v<N+1>
 */
import { createHash, createPrivateKey, createPublicKey, generateKeyPairSync, sign, verify } from "node:crypto";
import { copyFileSync, existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { homedir } from "node:os";
import { join, resolve } from "node:path";
import { gzipSync } from "node:zlib";
import { REPO, shQuote, sshRun, TARGET_DIR } from "./lib/ssh.ts";
import { checkWithLiveGuard, parseRollbackFlags, recordWithLiveGuard } from "./lib/live-guard.ts";
import { runBuild } from "./vps/build.ts";
import { versionCode, versionLabel } from "../../tools/release-version.ts";

const keyDir = join(homedir(), ".ark-render");
const keyPath = join(keyDir, "signing-key.pem");
const pubKeyFile = join(REPO, "crates", "ark-loader", "signing-pubkey.txt");

export const LOADER_VERSION = 1;
export const LOADER_ABI = 1;

/** Matches `../helpers/ark-contracts/src/release.rs::SigningChallenge` 1:1. */
export interface SigningChallenge {
  version: number;
  sha256: string;
  size: number;
  abi: number;
  min_loader: number;
  built_at: number;
  note: string;
  canonical: string;
}

/** Matches `payload-v<N>.json` / `payload-latest.json` consumed by `ark-loader` and `routes/client.rs`. */
export interface SignedPayloadManifest {
  version: number;
  sha256: string;
  size: number;
  abi: number;
  min_loader: number;
  built_at: number;
  note: string;
  sig: string;
  url: string;
}

export interface SigningKeyPair {
  priv: ReturnType<typeof createPrivateKey>;
  pub: ReturnType<typeof createPublicKey>;
  pubHex?: string;
}

export interface SignedChallengeResult {
  sig: string;
  manifest: SignedPayloadManifest;
  challenge: SigningChallenge;
}

export interface SignedReleaseChallenges {
  primary: SignedChallengeResult | null;
  rollback: SignedChallengeResult | null;
}

const SHA256_HEX_RE = /^[0-9a-f]{64}$/;

function die(msg: string): never {
  console.error(`ERROR: ${msg}`);
  process.exit(1);
}

export function rawPubHex(pubKey: ReturnType<typeof createPublicKey>): string {
  const spki = pubKey.export({ type: "spki", format: "der" }) as Buffer;
  return spki.subarray(spki.length - 32).toString("hex");
}

export function loadSigningKey(): SigningKeyPair & { pubHex: string } {
  if (!existsSync(keyPath)) {
    die(`no signing key at ${keyPath}. Run: bun tools/publish-client-dll.ts --init-key`);
  }
  const priv = createPrivateKey(readFileSync(keyPath, "utf8"));
  const pub = createPublicKey(priv);
  const pubHex = rawPubHex(pub);
  if (existsSync(pubKeyFile)) {
    const baked = readFileSync(pubKeyFile, "utf8").trim().toLowerCase();
    if (baked !== pubHex) {
      die(`local key pubkey (${pubHex}) != baked crates/ark-loader/signing-pubkey.txt (${baked})`);
    }
  }
  return { priv, pub, pubHex };
}

/** Builds the exact domain-separated canonical string verified by `ark-loader/src/verify.rs` and `gate/release.rs`. */
export function buildCanonicalChallenge(fields: Omit<SigningChallenge, "canonical">): string {
  const cleanNote = fields.note.replace(/[\r\n]+/g, " ").trim();
  const sha256 = fields.sha256.trim().toLowerCase();
  return (
    `ark-render-payload-v1\n` +
    `version=${fields.version}\n` +
    `sha256=${sha256}\n` +
    `size=${fields.size}\n` +
    `abi=${fields.abi}\n` +
    `min_loader=${fields.min_loader}\n` +
    `built_at=${fields.built_at}\n` +
    `note=${cleanNote}\n`
  );
}

/** Validates fields and constructs a canonical `SigningChallenge` matching Rust `SigningChallenge::new`. */
export function createSigningChallenge(fields: Omit<SigningChallenge, "canonical">): SigningChallenge {
  if (!Number.isInteger(fields.version) || fields.version < 1) {
    throw new Error(`payload version must be an integer >= 1 (got ${String(fields.version)})`);
  }
  const sha256 = String(fields.sha256 ?? "").trim().toLowerCase();
  if (!SHA256_HEX_RE.test(sha256)) {
    throw new Error(`invalid payload sha256 '${sha256}': expected 64 lowercase hex chars`);
  }
  if (!Number.isInteger(fields.size) || fields.size <= 0) {
    throw new Error(`payload size must be a positive integer (got ${String(fields.size)})`);
  }
  if (fields.abi !== LOADER_ABI) {
    throw new Error(`payload ABI ${fields.abi} != expected ${LOADER_ABI}`);
  }
  if (!Number.isInteger(fields.min_loader) || fields.min_loader < 1 || fields.min_loader > LOADER_VERSION) {
    throw new Error(`payload min_loader ${fields.min_loader} out of supported range 1..=${LOADER_VERSION}`);
  }
  if (!Number.isInteger(fields.built_at) || fields.built_at < 0) {
    throw new Error(`payload built_at must be a non-negative integer (got ${String(fields.built_at)})`);
  }
  const cleanNote = String(fields.note ?? "").replace(/[\r\n]+/g, " ").trim();
  const canonical = buildCanonicalChallenge({
    version: fields.version,
    sha256,
    size: fields.size,
    abi: fields.abi,
    min_loader: fields.min_loader,
    built_at: fields.built_at,
    note: cleanNote,
  });
  return {
    version: fields.version,
    sha256,
    size: fields.size,
    abi: fields.abi,
    min_loader: fields.min_loader,
    built_at: fields.built_at,
    note: cleanNote,
    canonical,
  };
}

/** Verifies a signed payload manifest's Ed25519 signature against `pub`. */
export function verifySignedManifest(
  manifest: SignedPayloadManifest,
  pub: ReturnType<typeof createPublicKey>,
): boolean {
  if (!/^[0-9a-f]{128}$/i.test(manifest.sig ?? "")) return false;
  const canonical = buildCanonicalChallenge({
    version: manifest.version,
    sha256: manifest.sha256,
    size: manifest.size,
    abi: manifest.abi,
    min_loader: manifest.min_loader,
    built_at: manifest.built_at,
    note: manifest.note,
  });
  return verify(null, Buffer.from(canonical, "utf8"), pub, Buffer.from(manifest.sig, "hex"));
}

/**
 * Signs a single ~180-byte `SigningChallenge` JSON string or object with the PC-only Ed25519 key in <1 ms.
 * Strictly validates all fields and rejects any canonical string mismatch before signing.
 */
export function signChallenge(
  challengeInput: SigningChallenge | string,
  keys?: SigningKeyPair,
): SignedChallengeResult {
  const raw = typeof challengeInput === "string" ? (JSON.parse(challengeInput) as Partial<SigningChallenge>) : challengeInput;
  if (!raw || typeof raw !== "object") {
    throw new Error("SigningChallenge must be a JSON object");
  }
  const ch = createSigningChallenge({
    version: Number(raw.version),
    sha256: String(raw.sha256 ?? ""),
    size: Number(raw.size),
    abi: raw.abi !== undefined ? Number(raw.abi) : LOADER_ABI,
    min_loader: raw.min_loader !== undefined ? Number(raw.min_loader) : LOADER_VERSION,
    built_at: raw.built_at !== undefined ? Number(raw.built_at) : Math.floor(Date.now() / 1000),
    note: String(raw.note ?? ""),
  });
  if (raw.canonical !== undefined && raw.canonical !== ch.canonical) {
    throw new Error("SigningChallenge canonical string does not match structured fields (refusing to sign)");
  }
  const { priv, pub } = keys ?? loadSigningKey();
  const sigBuf = sign(null, Buffer.from(ch.canonical, "utf8"), priv);
  if (!verify(null, Buffer.from(ch.canonical, "utf8"), pub, sigBuf)) {
    throw new Error("self-verification of Ed25519 signature failed");
  }
  const sig = sigBuf.toString("hex");
  const manifest: SignedPayloadManifest = {
    version: ch.version,
    sha256: ch.sha256,
    size: ch.size,
    abi: ch.abi,
    min_loader: ch.min_loader,
    built_at: ch.built_at,
    note: ch.note,
    sig,
    url: `/api/client/payload/v/${ch.version}/dll`,
  };
  return { sig, manifest, challenge: ch };
}

/**
 * Signs both the primary payload challenge (`v<N>`) and optional pre-signed forward-rollback
 * challenge (`v<N+1>` pointing back to live `v<N-1>` bytes) in <1 ms.
 * Accepts `{ signing_challenge, rollback_signing_challenge }`, `ark release prepare --json`
 * (`{ manifest: { ... } }`), or a bare `SigningChallenge`.
 */
export function signReleaseChallenges(
  input:
    | string
    | SigningChallenge
    | { signing_challenge?: SigningChallenge | null; rollback_signing_challenge?: SigningChallenge | null }
    | { manifest?: { signing_challenge?: SigningChallenge | null; rollback_signing_challenge?: SigningChallenge | null } },
  keys?: SigningKeyPair,
): SignedReleaseChallenges {
  const parsed = (typeof input === "string" ? JSON.parse(input) : input) as Record<string, unknown>;
  if (!parsed || typeof parsed !== "object") {
    throw new Error("release challenge input must be a JSON object");
  }
  const box = (parsed.manifest && typeof parsed.manifest === "object"
    ? parsed.manifest
    : parsed) as Record<string, unknown>;

  let primaryChallenge = (box.signing_challenge ?? null) as SigningChallenge | null;
  const rollbackChallenge = (box.rollback_signing_challenge ?? null) as SigningChallenge | null;
  if (!primaryChallenge && !rollbackChallenge && typeof box.sha256 === "string" && box.version !== undefined) {
    primaryChallenge = box as unknown as SigningChallenge;
  }

  const resolvedKeys = primaryChallenge || rollbackChallenge ? (keys ?? loadSigningKey()) : undefined;
  const primary = primaryChallenge ? signChallenge(primaryChallenge, resolvedKeys) : null;
  const rollback = rollbackChallenge ? signChallenge(rollbackChallenge, resolvedKeys) : null;

  if (primary && rollback && rollback.challenge.version <= primary.challenge.version) {
    throw new Error(
      `forward-rollback version v${rollback.challenge.version} must be > primary v${primary.challenge.version}`,
    );
  }
  return { primary, rollback };
}

export function buildSignedManifest(
  dllBytes: Buffer,
  version: number,
  note: string,
  priv: ReturnType<typeof createPrivateKey>,
  pub: ReturnType<typeof createPublicKey>,
): SignedPayloadManifest {
  const sha256 = createHash("sha256").update(dllBytes).digest("hex");
  const builtAt = Math.floor(Date.now() / 1000);
  const ch = createSigningChallenge({
    version,
    sha256,
    size: dllBytes.length,
    abi: LOADER_ABI,
    min_loader: LOADER_VERSION,
    built_at: builtAt,
    note,
  });
  return signChallenge(ch, { priv, pub }).manifest;
}

/**
 * Remote VPS Bun snippet that hashes + gzips `ark_payload.dll` directly on the VPS (0 MB WAN transfer!)
 * and emits compact `SigningChallenge` JSON (~180 B per challenge) for both `v<N>` and forward-rollback `v<N+1>`.
 */
export const REMOTE_CHALLENGE_PREPARE_SCRIPT = `
const fs = require("node:fs");
const path = require("node:path");
const crypto = require("node:crypto");
const zlib = require("node:zlib");

const [dllPath, releaseDir, noteArg, explicitVerArg] = process.argv.slice(1);
if (!dllPath || !fs.existsSync(dllPath)) {
  console.error("missing remote DLL: " + dllPath);
  process.exit(1);
}
const dllBytes = fs.readFileSync(dllPath);
const dllSha = crypto.createHash("sha256").update(dllBytes).digest("hex");
const dllSize = dllBytes.length;
const gzBytes = zlib.gzipSync(dllBytes, { level: 9 });
const gzSize = gzBytes.length;

if (releaseDir) {
  fs.mkdirSync(releaseDir, { recursive: true });
  const dstDll = path.join(releaseDir, "ark_payload.dll");
  if (path.resolve(dllPath) !== path.resolve(dstDll)) {
    fs.writeFileSync(dstDll + ".tmp", dllBytes);
    fs.renameSync(dstDll + ".tmp", dstDll);
  }
  const dstGz = path.join(releaseDir, "ark_payload.dll.gz");
  fs.writeFileSync(dstGz + ".tmp", gzBytes);
  fs.renameSync(dstGz + ".tmp", dstGz);
} else {
  const dstGz = dllPath + ".gz";
  fs.writeFileSync(dstGz + ".tmp", gzBytes);
  fs.renameSync(dstGz + ".tmp", dstGz);
}

let liveVer = 0;
let liveSha = null;
let prevDllPath = null;
const latestPath = "/srv/ark/client/payload-latest.json";
if (fs.existsSync(latestPath)) {
  try {
    const latest = JSON.parse(fs.readFileSync(latestPath, "utf8"));
    liveVer = Number(latest.version) || 0;
    liveSha = typeof latest.sha256 === "string" ? latest.sha256.toLowerCase() : null;
    if (liveVer > 0) {
      const cand = "/srv/ark/client/payloads/v" + liveVer + ".dll";
      if (fs.existsSync(cand)) prevDllPath = cand;
    }
  } catch {}
}

const explicitVer = Number(explicitVerArg) || 0;
const nextVer = explicitVer > 0 ? explicitVer : liveVer + 1;
const nowS = Math.floor(Date.now() / 1000);
const mkChallenge = (version, sha256, size, note) => {
  const cleanNote = String(note || "").replace(/[\\r\\n]+/g, " ").trim();
  const canonical =
    "ark-render-payload-v1\\n" +
    "version=" + version + "\\n" +
    "sha256=" + sha256 + "\\n" +
    "size=" + size + "\\n" +
    "abi=1\\n" +
    "min_loader=1\\n" +
    "built_at=" + nowS + "\\n" +
    "note=" + cleanNote + "\\n";
  return { version, sha256, size, abi: 1, min_loader: 1, built_at: nowS, note: cleanNote, canonical };
};

const note = noteArg || ("payload v" + nextVer);
const signing_challenge = mkChallenge(nextVer, dllSha, dllSize, note);

let rollback_signing_challenge = null;
if (prevDllPath) {
  const prevBytes = fs.readFileSync(prevDllPath);
  const prevSha = crypto.createHash("sha256").update(prevBytes).digest("hex");
  const prevSize = prevBytes.length;
  const rbVer = nextVer + 1;
  if (releaseDir) {
    const rbDll = path.join(releaseDir, "rollback-v" + rbVer + ".dll");
    fs.writeFileSync(rbDll + ".tmp", prevBytes);
    fs.renameSync(rbDll + ".tmp", rbDll);
    const prevGz = prevDllPath + ".gz";
    const rbGz = path.join(releaseDir, "rollback-v" + rbVer + ".dll.gz");
    if (fs.existsSync(prevGz)) {
      fs.copyFileSync(prevGz, rbGz + ".tmp");
    } else {
      fs.writeFileSync(rbGz + ".tmp", zlib.gzipSync(prevBytes, { level: 9 }));
    }
    fs.renameSync(rbGz + ".tmp", rbGz);
  }
  rollback_signing_challenge = mkChallenge(rbVer, prevSha, prevSize, "rollback to v" + liveVer);
}

console.log(JSON.stringify({
  dll_sha256: dllSha,
  dll_size: dllSize,
  gzip_size: gzSize,
  live_version: liveVer,
  live_sha256: liveSha,
  already_live: Boolean(liveSha && liveSha === dllSha),
  signing_challenge,
  rollback_signing_challenge,
}));
`.trim();

export interface RemoteChallengePrepareResult {
  dll_sha256: string;
  dll_size: number;
  gzip_size: number;
  live_version: number;
  live_sha256: string | null;
  already_live: boolean;
  signing_challenge: SigningChallenge;
  rollback_signing_challenge: SigningChallenge | null;
}

/**
 * Hashes & gzips `remoteDllPath` directly on the VPS (0 MB DLL download/upload over WAN),
 * signs both `v<N>` and forward-rollback `v<N+1>` locally with the PC-only Ed25519 key in <1 ms,
 * and (when `releaseSha` is set) atomically writes the signed manifests into `/srv/ark/releases/<sha>/`.
 */
export async function remoteChallengeSign(opts: {
  remoteDllPath: string;
  releaseSha?: string;
  note?: string;
  version?: number;
  keys?: SigningKeyPair;
}): Promise<{
  prepared: RemoteChallengePrepareResult;
  signed: SignedReleaseChallenges;
}> {
  const releaseDir = opts.releaseSha ? `/srv/ark/releases/${opts.releaseSha}` : "";
  const prepCmd = [
    "bun",
    "-e",
    shQuote(REMOTE_CHALLENGE_PREPARE_SCRIPT),
    "--",
    shQuote(opts.remoteDllPath),
    shQuote(releaseDir),
    shQuote(opts.note ?? ""),
    shQuote(String(opts.version ?? 0)),
  ].join(" ");
  const r = await sshRun(prepCmd, { capture: true });
  if (r.status !== 0) {
    throw new Error(`remote challenge prepare failed (exit ${r.status}): ${String(r.stderr || r.stdout).trim()}`);
  }
  const rawLine = String(r.stdout)
    .trim()
    .split(/\r?\n/)
    .reverse()
    .find((l) => l.trim().startsWith("{"));
  if (!rawLine) {
    throw new Error(`remote challenge prepare returned no JSON: ${String(r.stdout).trim()}`);
  }
  const prepared = JSON.parse(rawLine) as RemoteChallengePrepareResult;
  const signed = signReleaseChallenges(prepared, opts.keys);

  if (opts.releaseSha && signed.primary) {
    await postSignedManifestsToRelease(opts.releaseSha, signed);
  }
  return { prepared, signed };
}

/** Posts signed primary (`payload-v<N>.json`) and optional forward-rollback (`rollback-payload.json`) manifests into `/srv/ark/releases/<sha>/`. */
export async function postSignedManifestsToRelease(
  releaseSha: string,
  signed: SignedReleaseChallenges,
): Promise<void> {
  if (!/^[0-9a-fA-F_-]{4,40}$/.test(releaseSha) || releaseSha.startsWith("-")) {
    throw new Error(`invalid release sha '${releaseSha}'`);
  }
  if (!signed.primary) {
    throw new Error("no primary signed manifest to post");
  }
  const payload = JSON.stringify({
    releaseDir: `/srv/ark/releases/${releaseSha}`,
    primaryFile: `payload-v${signed.primary.manifest.version}.json`,
    primaryJson: `${JSON.stringify(signed.primary.manifest, null, 2)}\n`,
    rollbackJson: signed.rollback ? `${JSON.stringify(signed.rollback.manifest, null, 2)}\n` : null,
  });
  const writeScript = `
const fs = require("node:fs");
const path = require("node:path");
const p = JSON.parse(fs.readFileSync(0, "utf8"));
fs.mkdirSync(p.releaseDir, { recursive: true });
const writeAtomic = (dst, text) => {
  fs.writeFileSync(dst + ".tmp", text);
  fs.renameSync(dst + ".tmp", dst);
};
writeAtomic(path.join(p.releaseDir, p.primaryFile), p.primaryJson);
if (p.rollbackJson) {
  writeAtomic(path.join(p.releaseDir, "rollback-payload.json"), p.rollbackJson);
}
`.trim();
  const r = await sshRun(`bun -e ${shQuote(writeScript)}`, { input: payload, capture: true });
  if (r.status !== 0) {
    throw new Error(`failed to write signed manifests to /srv/ark/releases/${releaseSha}: ${String(r.stderr || r.stdout).trim()}`);
  }
}

/** Resolves the client DLL path: explicit `--dll`, else VPS cross-build output `target/vps/<name>`. */
function resolveDllPath(explicit: string, fileName: string, noBuild: boolean): string {
  if (explicit) return resolve(explicit);
  const vpsOut = join(TARGET_DIR, "vps", fileName);
  if (!noBuild || existsSync(vpsOut)) return vpsOut;
  const legacyRelease = join(TARGET_DIR, "release", fileName);
  return existsSync(legacyRelease) ? legacyRelease : vpsOut;
}

export function compressDllGzip9(bytes: Buffer): Buffer {
  return gzipSync(bytes, { level: 9 });
}

export function formatGzipRatio(rawBytes: number, gzBytes: number): string {
  const ratio = rawBytes / Math.max(1, gzBytes);
  return `${(rawBytes / 1024).toFixed(1)} KB raw -> ${(gzBytes / 1024).toFixed(1)} KB gzip (${ratio.toFixed(2)}x)`;
}

async function uploadAtomic(remotePath: string, data: Buffer | string) {
  const tmp = `${remotePath}.new`;
  const r = await sshRun(`mkdir -p $(dirname ${shQuote(remotePath)}) && cat > ${shQuote(tmp)}`, { input: data });
  if (r.status !== 0) die(`failed to upload ${remotePath} (exit ${r.status})`);
}

async function main() {
  const args = process.argv.slice(2);
  const flag = (name: string) => args.includes(`--${name}`);
  const opt = (name: string, def = "") => {
    const i = args.indexOf(`--${name}`);
    return i >= 0 && i + 1 < args.length ? args[i + 1] : def;
  };

  if (flag("init-key")) {
    mkdirSync(keyDir, { recursive: true });
    if (existsSync(keyPath) && !flag("force")) {
      const { pubHex } = loadSigningKey();
      writeFileSync(pubKeyFile, `${pubHex}\n`);
      console.log(`existing key kept at ${keyPath}`);
      console.log(`public key: ${pubHex} (baked in crates/ark-loader/signing-pubkey.txt)`);
      process.exit(0);
    }
    const kp = generateKeyPairSync("ed25519");
    const pem = kp.privateKey.export({ type: "pkcs8", format: "pem" }).toString();
    writeFileSync(keyPath, pem, { mode: 0o600 });
    const pubHex = rawPubHex(kp.publicKey);
    writeFileSync(pubKeyFile, `${pubHex}\n`);
    console.log(`generated new Ed25519 signing key at ${keyPath} (PC-only, never commit or upload)`);
    console.log(`baked public key ${pubHex} into crates/ark-loader/signing-pubkey.txt`);
    process.exit(0);
  }

  const noBuild = flag("no-build");

  if (flag("loader")) {
    const rb = parseRollbackFlags(args);
    let loaderGuard: ReturnType<typeof checkWithLiveGuard>;
    try {
      loaderGuard = checkWithLiveGuard({
        repo: REPO,
        target: "openark/client-loader",
        requireClean: true,
        rollback: rb.rollback,
        reason: rb.reason,
        noFetch: rb.noFetch,
      });
    } catch (e) {
      die((e as Error).message);
    }
    const dll = resolveDllPath(opt("dll"), "d3d11.dll", noBuild);
    if (!noBuild) {
      const code = await runBuild(["dll", "--release"]);
      if (code !== 0) process.exit(code);
    }
    if (!existsSync(dll)) die(`no loader DLL at ${dll}`);
    const bytes = readFileSync(dll);
    if (bytes.length > 1_500_000) {
      die(`${dll} is ${(bytes.length / 1024).toFixed(0)} KB — expected the tiny ark-loader d3d11.dll, not a monolithic build`);
    }
    const sha = createHash("sha256").update(bytes).digest("hex");
    const pubHex = existsSync(pubKeyFile) ? readFileSync(pubKeyFile, "utf8").trim() : "";
    const meta =
      JSON.stringify(
        { version: LOADER_VERSION, abi: LOADER_ABI, sha256: sha, pubkey: pubHex, built_at: Math.floor(Date.now() / 1000) },
        null,
        2,
      ) + "\n";
    const gzBytes = compressDllGzip9(bytes);
    await uploadAtomic("/srv/ark/client/d3d11.dll", bytes);
    await uploadAtomic("/srv/ark/client/d3d11.dll.gz", gzBytes);
    await uploadAtomic("/srv/ark/client/loader.json", meta);
    const fin = await sshRun(
      "mkdir -p /srv/ark/client/payloads && " +
        "mv -f /srv/ark/client/d3d11.dll.new /srv/ark/client/d3d11.dll && " +
        "mv -f /srv/ark/client/d3d11.dll.gz.new /srv/ark/client/d3d11.dll.gz && " +
        "mv -f /srv/ark/client/loader.json.new /srv/ark/client/loader.json && " +
        "sha256sum /srv/ark/client/d3d11.dll | cut -c1-16",
    );
    if (fin.status !== 0) process.exit(fin.status ?? 1);
    console.log(
      `published one-time loader d3d11.dll v${LOADER_VERSION} (${formatGzipRatio(bytes.length, gzBytes.length)}, sha256 ${sha.slice(0, 16)})`,
    );
    if (loaderGuard.candidate) {
      recordWithLiveGuard({
        repo: REPO,
        target: "openark/client-loader",
        commit: loaderGuard.candidate,
        prevCommit: loaderGuard.live,
        action: rb.rollback ? "rollback" : "deploy",
        reason: rb.reason,
        artifactSha256: sha,
      });
    }
    process.exit(0);
  }

  const remoteChallengeArg = opt("remote-challenge");
  if (remoteChallengeArg) {
    const releaseSha = opt("release-sha");
    const note = opt("note");
    const ver = Number(opt("version", "0")) || 0;
    const tSign0 = performance.now();
    if (remoteChallengeArg === "-" || existsSync(remoteChallengeArg)) {
      const raw = remoteChallengeArg === "-" ? readFileSync(0, "utf8") : readFileSync(remoteChallengeArg, "utf8");
      const signed = signReleaseChallenges(raw);
      if (releaseSha && signed.primary) {
        await postSignedManifestsToRelease(releaseSha, signed);
      }
      console.log(
        JSON.stringify(
          {
            elapsed_ms: Number((performance.now() - tSign0).toFixed(2)),
            sig: signed.primary?.sig ?? null,
            manifest: signed.primary?.manifest ?? null,
            rollback_sig: signed.rollback?.sig ?? null,
            rollback_manifest: signed.rollback?.manifest ?? null,
          },
          null,
          2,
        ),
      );
      process.exit(0);
    }
    if (remoteChallengeArg.startsWith("/")) {
      const { prepared, signed } = await remoteChallengeSign({
        remoteDllPath: remoteChallengeArg,
        releaseSha: releaseSha || undefined,
        note: note || undefined,
        version: ver || undefined,
      });
      console.log(
        JSON.stringify(
          {
            elapsed_ms: Number((performance.now() - tSign0).toFixed(2)),
            dll_sha256: prepared.dll_sha256,
            dll_size: prepared.dll_size,
            gzip_size: prepared.gzip_size,
            already_live: prepared.already_live,
            sig: signed.primary?.sig ?? null,
            manifest: signed.primary?.manifest ?? null,
            rollback_sig: signed.rollback?.sig ?? null,
            rollback_manifest: signed.rollback?.manifest ?? null,
          },
          null,
          2,
        ),
      );
      process.exit(0);
    }
    die(`--remote-challenge target not found: '${remoteChallengeArg}' (pass '-', a local JSON file, or a VPS path starting with '/')`);
  }

  const signLocalDir = opt("sign-local");
  if (signLocalDir) {
    if (flag("version")) die(`--version is refused: one version everywhere, pass --tag vX.Y.Z (got --version ${opt("version")})`);
    const tag = opt("tag");
    if (!tag) die(`--tag vX.Y.Z is required to sign the payload (one version everywhere; bare integers refused)`);
    let ver: number;
    try {
      ver = versionCode(tag);
    } catch (e) {
      die(`${(e as Error).message}; pass --tag vX.Y.Z`);
    }
    const dll = resolveDllPath(opt("dll") || opt("payload"), "ark_payload.dll", true);
    if (!existsSync(dll)) die(`no payload DLL at ${dll}`);
    const { priv, pub } = loadSigningKey();
    const note = opt("note", `payload ${versionLabel(ver)}`);
    const bytes = readFileSync(dll);
    const manifest = buildSignedManifest(bytes, ver, note, priv, pub);
    const dstDir = resolve(signLocalDir);
    mkdirSync(dstDir, { recursive: true });
    // Filenames on disk keep the numeric code (payload-v1001.dll); the tag label is the
    // user-facing version (v0.1.1) and the loader keys off the manifest `version` code.
    copyFileSync(dll, join(dstDir, `payload-v${ver}.dll`));
    writeFileSync(join(dstDir, `payload-v${ver}.manifest.json`), `${JSON.stringify(manifest)}\n`);
    writeFileSync(
      join(dstDir, "state.json"),
      `${JSON.stringify({ highest_version: ver, active_version: ver, prev_version: 0, pending_probe: 0, failed_versions: [] })}\n`,
    );
    console.log(`signed local payload ${versionLabel(ver)} (code ${ver}) -> ${dstDir} (sha256 ${manifest.sha256.slice(0, 16)})`);
    process.exit(0);
  }

  if (flag("version")) die(`--version is refused: one version everywhere, pass --tag vX.Y.Z (got --version ${opt("version")})`);
  const tag = opt("tag");
  if (!tag) die(`--tag vX.Y.Z is required to publish the payload (one version everywhere; a hot update between app releases is a patch release)`);
  let versionFromTag: number;
  try {
    versionFromTag = versionCode(tag);
  } catch (e) {
    die(`${(e as Error).message}; pass --tag vX.Y.Z`);
  }
  const explicitPayload = opt("dll") || opt("payload");
  const effectiveNoBuild = noBuild || Boolean(opt("payload"));
  const dll = resolveDllPath(explicitPayload, "ark_payload.dll", effectiveNoBuild);
  if (!effectiveNoBuild) {
    const code = await runBuild(["ark-payload", "--release"], tag ? { ARK_PAYLOAD_TAG: tag } : undefined);
    if (code !== 0) process.exit(code);
  }
  if (!existsSync(dll)) die(`no payload DLL at ${dll}`);

  const { priv, pub } = loadSigningKey();

  const version = versionFromTag;
  const rb = parseRollbackFlags(args);
  let remoteCurrent = 0;
  let remoteLiveGit: string | null = null;
  {
    const q = await sshRun("if [ -f /srv/ark/client/payload-latest.json ]; then cat /srv/ark/client/payload-latest.json; fi", {
      capture: true,
    });
    if (q.status !== 0) die(`failed to read live payload-latest.json from VPS (exit ${q.status})`);
    const raw = String(q.stdout).trim();
    if (raw) {
      let parsed: { version?: unknown; note?: unknown };
      try {
        parsed = JSON.parse(raw) as { version?: unknown; note?: unknown };
      } catch (e) {
        die(`live /srv/ark/client/payload-latest.json on VPS is corrupt (${e}); refusing to guess version`);
      }
      const v = Number(parsed.version);
      if (!Number.isInteger(v) || v < 1) {
        die(`live /srv/ark/client/payload-latest.json has invalid version '${String(parsed.version)}'`);
      }
      remoteCurrent = v;
      const m = typeof parsed.note === "string" ? /\bgit=([0-9a-f]{7,40})\b/.exec(parsed.note) : null;
      remoteLiveGit = m?.[1] ?? null;
    }
  }
  let payloadGuard: ReturnType<typeof checkWithLiveGuard>;
  try {
    payloadGuard = checkWithLiveGuard({
      repo: REPO,
      target: "openark/client-payload",
      liveSha: remoteLiveGit,
      requireClean: true,
      rollback: rb.rollback,
      reason: rb.reason,
      noFetch: rb.noFetch,
    });
  } catch (e) {
    die((e as Error).message);
  }
  if (version <= remoteCurrent && !flag("allow-same") && !rb.rollback) {
    die(`refusing to publish payload ${versionLabel(version)} (code ${version}) <= current live code ${remoteCurrent} (bump --tag to the next patch release or pass --allow-same)`);
  }

  const baseNote = opt("note", `payload ${versionLabel(version)}`);
  const note = payloadGuard.candidate && !/\bgit=[0-9a-f]{7,40}\b/.test(baseNote)
    ? `${baseNote} git=${payloadGuard.candidate.slice(0, 12)}`
    : baseNote;
  const bytes = readFileSync(dll);
  const gzBytes = compressDllGzip9(bytes);
  const manifest = buildSignedManifest(bytes, version, note, priv, pub);
  const manifestJson = `${JSON.stringify(manifest, null, 2)}\n`;

  await uploadAtomic(`/srv/ark/client/payloads/v${version}.dll`, bytes);
  await uploadAtomic(`/srv/ark/client/payloads/v${version}.dll.gz`, gzBytes);
  await uploadAtomic(`/srv/ark/client/payloads/v${version}.json`, manifestJson);
  const fin = await sshRun(
    `mv -f /srv/ark/client/payloads/v${version}.dll.new /srv/ark/client/payloads/v${version}.dll && ` +
      `mv -f /srv/ark/client/payloads/v${version}.dll.gz.new /srv/ark/client/payloads/v${version}.dll.gz && ` +
      `mv -f /srv/ark/client/payloads/v${version}.json.new /srv/ark/client/payloads/v${version}.json && ` +
      `cp -f /srv/ark/client/payloads/v${version}.json /srv/ark/client/payload-latest.json.new && ` +
      `mv -f /srv/ark/client/payload-latest.json.new /srv/ark/client/payload-latest.json && ` +
      `sha256sum /srv/ark/client/payloads/v${version}.dll | cut -c1-16`,
  );
  if (fin.status !== 0) process.exit(fin.status ?? 1);
  if (payloadGuard.candidate) {
    recordWithLiveGuard({
      repo: REPO,
      target: "openark/client-payload",
      commit: payloadGuard.candidate,
      prevCommit: payloadGuard.live,
      action: rb.rollback ? "rollback" : "deploy",
      reason: rb.reason,
      artifactSha256: manifest.sha256,
    });
  }
  console.log(
    `published signed payload ${versionLabel(version)} (code ${version}) (${formatGzipRatio(bytes.length, gzBytes.length)}, sha256 ${manifest.sha256.slice(0, 16)}, sig ${manifest.sig.slice(0, 16)}...)`,
  );
}

if (import.meta.main) {
  await main();
}
