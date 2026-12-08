#!/usr/bin/env bun
// Builds on the VPS (`vps.ts build dll`), Ed25519-signs with Jon's PC-only key, and publishes client loader/payload DLLs over the shared SSH mux.
/**
 *   bun tools/publish-client-dll.ts --init-key                       generate PC-only Ed25519 keypair + update signing-pubkey.txt
 *   bun tools/publish-client-dll.ts --loader [--no-build]            build on VPS + upload one-time d3d11.dll loader
 *   bun tools/publish-client-dll.ts [--note "..."] [--version N] [--tag "..."] [--no-build] [--dll <path>]
 *                                                                    build on VPS + sign + upload ark_payload.dll
 *   bun tools/publish-client-dll.ts --sign-local <dir> [--version N] [--note "..."] [--dll <path>]
 *                                                                    sign local ark_payload.dll into <dir> (e.g. Win64/ark-payload)
 */
import { createHash, createPrivateKey, createPublicKey, generateKeyPairSync, sign, verify } from "node:crypto";
import { copyFileSync, existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { homedir } from "node:os";
import { join, resolve } from "node:path";
import { gzipSync } from "node:zlib";
import { REPO, shQuote, sshRun } from "./lib/ssh.ts";
import { runBuild } from "./vps/build.ts";

const keyDir = join(homedir(), ".ark-render");
const keyPath = join(keyDir, "signing-key.pem");
const pubKeyFile = join(REPO, "crates", "ark-loader", "signing-pubkey.txt");

const LOADER_VERSION = 1;
const LOADER_ABI = 1;

function die(msg: string): never {
  console.error(`ERROR: ${msg}`);
  process.exit(1);
}

function rawPubHex(pubKey: ReturnType<typeof createPublicKey>): string {
  const spki = pubKey.export({ type: "spki", format: "der" }) as Buffer;
  return spki.subarray(spki.length - 32).toString("hex");
}

function loadSigningKey() {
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

export function buildSignedManifest(
  dllBytes: Buffer,
  version: number,
  note: string,
  priv: ReturnType<typeof createPrivateKey>,
  pub: ReturnType<typeof createPublicKey>,
) {
  const cleanNote = note.replace(/[\r\n]+/g, " ").trim();
  const sha256 = createHash("sha256").update(dllBytes).digest("hex");
  const size = dllBytes.length;
  const builtAt = Math.floor(Date.now() / 1000);
  const canonical =
    `ark-render-payload-v1\n` +
    `version=${version}\n` +
    `sha256=${sha256}\n` +
    `size=${size}\n` +
    `abi=${LOADER_ABI}\n` +
    `min_loader=${LOADER_VERSION}\n` +
    `built_at=${builtAt}\n` +
    `note=${cleanNote}\n`;
  const sigBuf = sign(null, Buffer.from(canonical, "utf8"), priv);
  if (!verify(null, Buffer.from(canonical, "utf8"), pub, sigBuf)) {
    die("self-verification of Ed25519 signature failed");
  }
  return {
    version,
    sha256,
    size,
    abi: LOADER_ABI,
    min_loader: LOADER_VERSION,
    built_at: builtAt,
    note: cleanNote,
    sig: sigBuf.toString("hex"),
    url: `/api/client/payload/v/${version}/dll`,
  };
}

/** Resolves the client DLL path: explicit `--dll`, else VPS cross-build output `target/vps/<name>`. */
function resolveDllPath(explicit: string, fileName: string, noBuild: boolean): string {
  if (explicit) return resolve(explicit);
  const vpsOut = join(REPO, "target", "vps", fileName);
  if (!noBuild || existsSync(vpsOut)) return vpsOut;
  const legacyRelease = join(REPO, "target", "release", fileName);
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
    process.exit(0);
  }

  const signLocalDir = opt("sign-local");
  if (signLocalDir) {
    const dll = resolveDllPath(opt("dll"), "ark_payload.dll", true);
    if (!existsSync(dll)) die(`no payload DLL at ${dll}`);
    const { priv, pub } = loadSigningKey();
    const ver = Number(opt("version", "1")) || 1;
    const note = opt("note", "local signed payload");
    const bytes = readFileSync(dll);
    const manifest = buildSignedManifest(bytes, ver, note, priv, pub);
    const dstDir = resolve(signLocalDir);
    mkdirSync(dstDir, { recursive: true });
    copyFileSync(dll, join(dstDir, `payload-v${ver}.dll`));
    writeFileSync(join(dstDir, `payload-v${ver}.manifest.json`), `${JSON.stringify(manifest)}\n`);
    writeFileSync(
      join(dstDir, "state.json"),
      `${JSON.stringify({ highest_version: ver, active_version: ver, prev_version: 0, pending_probe: 0, failed_versions: [] })}\n`,
    );
    console.log(`signed local payload v${ver} -> ${dstDir} (sha256 ${manifest.sha256.slice(0, 16)})`);
    process.exit(0);
  }

  const tag = opt("tag");
  const dll = resolveDllPath(opt("dll"), "ark_payload.dll", noBuild);
  if (!noBuild) {
    const code = await runBuild(["dll", "--release"], tag ? { ARK_PAYLOAD_TAG: tag } : undefined);
    if (code !== 0) process.exit(code);
  }
  if (!existsSync(dll)) die(`no payload DLL at ${dll}`);

  const { priv, pub } = loadSigningKey();

  let version = Number(opt("version", "0")) || 0;
  let remoteCurrent = 0;
  {
    const q = await sshRun("if [ -f /srv/ark/client/payload-latest.json ]; then cat /srv/ark/client/payload-latest.json; fi", {
      capture: true,
    });
    if (q.status !== 0) die(`failed to read live payload-latest.json from VPS (exit ${q.status})`);
    const raw = String(q.stdout).trim();
    if (raw) {
      let parsed: { version?: unknown };
      try {
        parsed = JSON.parse(raw) as { version?: unknown };
      } catch (e) {
        die(`live /srv/ark/client/payload-latest.json on VPS is corrupt (${e}); refusing to guess version`);
      }
      const v = Number(parsed.version);
      if (!Number.isInteger(v) || v < 1) {
        die(`live /srv/ark/client/payload-latest.json has invalid version '${String(parsed.version)}'`);
      }
      remoteCurrent = v;
    }
  }
  if (version === 0) {
    version = remoteCurrent + 1;
  } else if (version <= remoteCurrent && !flag("allow-same")) {
    die(`refusing to publish payload v${version} <= current live v${remoteCurrent} (bump version or pass --allow-same)`);
  }

  const note = opt("note", tag ? `payload v${version} (${tag})` : `payload v${version}`);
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
  console.log(
    `published signed payload v${version} (${formatGzipRatio(bytes.length, gzBytes.length)}, sha256 ${manifest.sha256.slice(0, 16)}, sig ${manifest.sig.slice(0, 16)}...)`,
  );
}

if (import.meta.main) {
  await main();
}
