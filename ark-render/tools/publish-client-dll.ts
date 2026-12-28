#!/usr/bin/env bun
// Signs the players' DLL with our Ed25519 key. A release gives it to players (`openark ship`); this uploads nothing.
/**
 *   bun tools/publish-client-dll.ts --init-key                       generate the key pair + update signing-pubkey.txt
 *   bun tools/publish-client-dll.ts --sign-local <dir> --tag vX.Y.Z [--note "..."] [--dll|--payload <path>]
 *                                                                    sign local ark_payload.dll into <dir> (e.g. Win64/ark-payload)
 * One version everywhere: --tag vX.Y.Z signs manifest version = versionCode(tag)
 * (X*1_000_000 + Y*1_000 + Z, see tools/release-version.ts). Bare-integer --version is refused.
 */
import { createHash, createPrivateKey, createPublicKey, generateKeyPairSync, sign, verify } from "node:crypto";
import { copyFileSync, existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { homedir } from "node:os";
import { join, resolve } from "node:path";
import { gzipSync } from "node:zlib";
import { REPO, TARGET_DIR } from "./lib/ssh.ts";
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

  die("--init-key or --sign-local <dir>; players get their files from a release (`openark ship`)");
}

if (import.meta.main) {
  await main();
}
