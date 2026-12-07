#!/usr/bin/env bun
/**
 * Builds, Ed25519-signs (using Jon's PC-only private key at ~/.ark-render/signing-key.pem),
 * and publishes client loader / payload binaries to gameservers.noisemakerjon.com (/srv/ark/client).
 *
 *   bun tools/publish-client-dll.ts --init-key                       generate PC-only Ed25519 keypair + update signing-pubkey.txt
 *   bun tools/publish-client-dll.ts --loader [--no-build]            build + upload one-time d3d11.dll loader
 *   bun tools/publish-client-dll.ts [--note "..."] [--version N] [--tag "..."] [--no-build] [--dll <path>]
 *                                                                    build + sign + upload ark_payload.dll
 *   bun tools/publish-client-dll.ts --sign-local <dir> [--version N] [--note "..."] [--dll <path>]
 *                                                                    sign local ark_payload.dll into <dir> (e.g. Win64/ark-payload)
 */
import { spawnSync } from "node:child_process";
import { createHash, createPrivateKey, createPublicKey, generateKeyPairSync, sign, verify } from "node:crypto";
import { copyFileSync, existsSync, mkdirSync, readFileSync, statSync, writeFileSync } from "node:fs";
import { homedir, tmpdir } from "node:os";
import { join, resolve } from "node:path";

const repo = resolve(import.meta.dir, "..");
const keyDir = join(homedir(), ".ark-render");
const keyPath = join(keyDir, "signing-key.pem");
const pubKeyFile = join(repo, "crates", "ark-loader", "signing-pubkey.txt");

const args = process.argv.slice(2);
const flag = (name: string) => args.includes(`--${name}`);
const opt = (name: string, def = "") => {
  const i = args.indexOf(`--${name}`);
  return i >= 0 && i + 1 < args.length ? args[i + 1] : def;
};

const LOADER_VERSION = 1;
const LOADER_ABI = 1;

function die(msg: string): never {
  console.error(`ERROR: ${msg}`);
  process.exit(1);
}

function run(cmd: string, cmdArgs: string[], envExtra?: Record<string, string>) {
  const r = spawnSync(cmd, cmdArgs, {
    cwd: repo,
    stdio: "inherit",
    env: envExtra ? { ...process.env, ...envExtra } : process.env,
  });
  if (r.status !== 0) process.exit(r.status ?? 1);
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

if (flag("loader")) {
  const dll = opt("dll") ? resolve(opt("dll")) : join(repo, "target", "release", "d3d11.dll");
  if (!flag("no-build")) {
    run("cargo", ["build", "--release", "-p", "ark-loader"]);
  }
  if (!existsSync(dll)) die(`no loader DLL at ${dll}`);
  const bytes = readFileSync(dll);
  if (bytes.length > 1_500_000) {
    die(`${dll} is ${(bytes.length / 1024).toFixed(0)} KB — expected the tiny ark-loader d3d11.dll, not a monolithic build`);
  }
  const sha = createHash("sha256").update(bytes).digest("hex");
  const pubHex = existsSync(pubKeyFile) ? readFileSync(pubKeyFile, "utf8").trim() : "";
  const meta = JSON.stringify(
    { version: LOADER_VERSION, abi: LOADER_ABI, sha256: sha, pubkey: pubHex, built_at: Math.floor(Date.now() / 1000) },
    null,
    2,
  );
  const tmpMeta = join(tmpdir(), `ark-loader-meta-${process.pid}.json`);
  writeFileSync(tmpMeta, `${meta}\n`);
  run("ssh", ["ark", "mkdir -p /srv/ark/client/payloads"]);
  run("scp", ["-q", dll, "ark:/srv/ark/client/d3d11.dll.new"]);
  run("scp", ["-q", tmpMeta, "ark:/srv/ark/client/loader.json.new"]);
  run("ssh", [
    "ark",
    "mv -f /srv/ark/client/d3d11.dll.new /srv/ark/client/d3d11.dll && mv -f /srv/ark/client/loader.json.new /srv/ark/client/loader.json && sha256sum /srv/ark/client/d3d11.dll | cut -c1-16",
  ]);
  console.log(`published one-time loader d3d11.dll v${LOADER_VERSION} (${(bytes.length / 1024).toFixed(0)} KB, sha256 ${sha.slice(0, 16)})`);
  process.exit(0);
}

const signLocalDir = opt("sign-local");
if (signLocalDir) {
  const dll = opt("dll") ? resolve(opt("dll")) : join(repo, "target", "release", "ark_payload.dll");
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

// Default: build, sign, and publish ark_payload.dll to the VPS panel.
const tag = opt("tag");
const dll = opt("dll") ? resolve(opt("dll")) : join(repo, "target", "release", "ark_payload.dll");
if (!flag("no-build")) {
  run("cargo", ["build", "--release", "-p", "ark-render"], tag ? { ARK_PAYLOAD_TAG: tag } : undefined);
}
if (!existsSync(dll)) die(`no payload DLL at ${dll}`);

const { priv, pub } = loadSigningKey();

// Determine next monotonic version from VPS unless --version N was passed explicitly.
let version = Number(opt("version", "0")) || 0;
let remoteCurrent = 0;
{
  const q = spawnSync("ssh", ["ark", "cat /srv/ark/client/payload-latest.json 2>/dev/null || true"], { encoding: "utf8" });
  if (q.status === 0 && q.stdout.trim()) {
    try {
      remoteCurrent = Number(JSON.parse(q.stdout).version) || 0;
    } catch {}
  }
}
if (version === 0) {
  version = remoteCurrent + 1;
} else if (version <= remoteCurrent && !flag("allow-same")) {
  die(`refusing to publish payload v${version} <= current live v${remoteCurrent} (bump version or pass --allow-same)`);
}

const note = opt("note", tag ? `payload v${version} (${tag})` : `payload v${version}`);
const bytes = readFileSync(dll);
const manifest = buildSignedManifest(bytes, version, note, priv, pub);
const manifestJson = `${JSON.stringify(manifest, null, 2)}\n`;
const tmpManifest = join(tmpdir(), `ark-payload-v${version}-${process.pid}.json`);
writeFileSync(tmpManifest, manifestJson);

run("ssh", ["ark", "mkdir -p /srv/ark/client/payloads"]);
run("scp", ["-q", dll, `ark:/srv/ark/client/payloads/v${version}.dll.new`]);
run("scp", ["-q", tmpManifest, `ark:/srv/ark/client/payloads/v${version}.json.new`]);
run("ssh", [
  "ark",
  `mv -f /srv/ark/client/payloads/v${version}.dll.new /srv/ark/client/payloads/v${version}.dll && ` +
    `mv -f /srv/ark/client/payloads/v${version}.json.new /srv/ark/client/payloads/v${version}.json && ` +
    `cp -f /srv/ark/client/payloads/v${version}.json /srv/ark/client/payload-latest.json.new && ` +
    `mv -f /srv/ark/client/payload-latest.json.new /srv/ark/client/payload-latest.json && ` +
    `sha256sum /srv/ark/client/payloads/v${version}.dll | cut -c1-16`,
]);
console.log(
  `published signed payload v${version} (${(statSync(dll).size / 1024).toFixed(0)} KB, sha256 ${manifest.sha256.slice(0, 16)}, sig ${manifest.sig.slice(0, 16)}...)`,
);
