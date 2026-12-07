#!/usr/bin/env bun
// Run saved scripts, fast incremental VPS builds, HEAD-only deploys, and isolated testmaps without PowerShell/SSH quoting bugs.
/**
 * Zero-quoting VPS workflow tool for ark-render.
 *
 *   bun tools/vps.ts exec <script-file> [args...]        run a saved shell script on the VPS with safe args
 *   bun tools/vps.ts cmd <prog> [args...]                run one command on the VPS with every arg safely escaped
 *   bun tools/vps.ts build [target] [--fast|--release]   incremental sync + build on the VPS in ONE SSH session
 *       targets: livemods (default), arkfix, panel, modharness, all
 *       --workspace <dir>         remote build dir (default /srv/ark/dev-build)
 *       --install-to <path>       atomically install the built .so / binary to <path>
 *       --testmap <name>          after building livemods, install into testmap <name>'s hot-reload .so
 *       --test                    also run cargo test for the target crate
 *   bun tools/vps.ts deploy [--dry-run]                  deploy ONLY committed HEAD via `git push ark HEAD:rust-renderer`
 *   bun tools/vps.ts testmap <subcmd> [args...]          manage isolated VPS testmaps (up|down|list|status|wait|run|logs|dinos)
 *   bun tools/vps.ts wait <map> <ready|stopped|players>  event-driven wait on a cluster map or testmap
 *   bun tools/vps.ts run <map> <rcon command...>         run an admin command and print its actual output
 */
import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync, readdirSync, readFileSync, statSync } from "node:fs";
import { join, relative, resolve } from "node:path";
import { deflateSync } from "node:zlib";

const REPO = resolve(import.meta.dir, "..");
const SSH_HOST = process.env.ARK_SSH_HOST || "ark";

/** POSIX single-quote escaping: immune to $, `, ", \, (, ), |, ;, spaces, newlines. */
export function shQuote(arg: string): string {
  return `'${arg.replace(/'/g, `'\\''`)}'`;
}

export function sshExec(remoteCmd: string, opts?: { input?: string | Buffer; capture?: boolean }) {
  return spawnSync("ssh", ["-o", "BatchMode=yes", SSH_HOST, remoteCmd], {
    input: opts?.input,
    encoding: opts?.capture ? "utf8" : undefined,
    stdio: opts?.capture ? ["pipe", "pipe", "pipe"] : [opts?.input !== undefined ? "pipe" : "inherit", "inherit", "inherit"],
    maxBuffer: 64 * 1024 * 1024,
  });
}

function usage(): never {
  console.log(`Usage:
  bun tools/vps.ts exec <script-file> [args...]
  bun tools/vps.ts cmd <program> [args...]
  bun tools/vps.ts build [livemods|arkfix|panel|modharness|all] [--fast|--release] [--workspace <dir>] [--install-to <path>] [--testmap <name>] [--test]
  bun tools/vps.ts deploy [--dry-run]
  bun tools/vps.ts testmap <up|down|list|status> [args...]
  bun tools/vps.ts wait <map-or-testmap> <ready|stopped|players>
  bun tools/vps.ts run <map-or-testmap> <command...>`);
  process.exit(1);
}

/** Recursively collect relative paths under `relDir`, excluding build/node_modules junk. */
function collectFiles(relPath: string, out: string[]) {
  const full = join(REPO, relPath);
  if (!existsSync(full)) return;
  const st = statSync(full);
  if (st.isFile()) {
    out.push(relPath.replace(/\\/g, "/"));
    return;
  }
  if (!st.isDirectory()) return;
  for (const entry of readdirSync(full, { withFileTypes: true })) {
    if (entry.name === "target" || entry.name === "node_modules" || entry.name === ".git") continue;
    collectFiles(join(relPath, entry.name), out);
  }
}

interface TargetSpec {
  packages: string[];
  members: string[];
  paths: string[];
  artifacts: Array<{ pkg: string; file: string }>;
  framePointers: boolean;
}

function targetSpec(name: string): TargetSpec {
  const basePaths = ["Cargo.lock"];
  const arkfix = ["crates/arkfix/Cargo.toml", "crates/arkfix/src"];
  const livemods = ["crates/livemods/Cargo.toml", "crates/livemods/src"];
  const modharness = ["crates/modharness/Cargo.toml", "crates/modharness/src"];
  const panel = [
    "crates/arkrcon/Cargo.toml",
    "crates/arkrcon/src",
    "crates/panel/Cargo.toml",
    "crates/panel/src",
    "crates/panel/static",
    "crates/panel/web/src/data/creatures.json",
  ];

  switch (name) {
    case "livemods":
      return {
        packages: ["livemods"],
        members: ["crates/livemods"],
        paths: [...basePaths, ...livemods],
        artifacts: [{ pkg: "livemods", file: "liblivemods.so" }],
        framePointers: true,
      };
    case "arkfix":
      return {
        packages: ["arkfix"],
        members: ["crates/arkfix"],
        paths: [...basePaths, ...arkfix],
        artifacts: [{ pkg: "arkfix", file: "libarkfix.so" }],
        framePointers: true,
      };
    case "modharness":
      return {
        packages: ["modharness"],
        members: ["crates/modharness"],
        paths: [...basePaths, ...modharness],
        artifacts: [{ pkg: "modharness", file: "libmodharness.so" }],
        framePointers: true,
      };
    case "panel":
    case "ark-panel":
      return {
        packages: ["ark-panel"],
        members: ["crates/arkrcon", "crates/panel"],
        paths: [...basePaths, ...panel],
        artifacts: [{ pkg: "ark-panel", file: "ark" }],
        framePointers: false,
      };
    case "all": {
      const members = ["crates/arkfix", "crates/livemods", "crates/arkrcon", "crates/panel"];
      const paths = [...basePaths, ...arkfix, ...livemods, ...panel];
      const artifacts = [
        { pkg: "arkfix", file: "libarkfix.so" },
        { pkg: "livemods", file: "liblivemods.so" },
        { pkg: "ark-panel", file: "ark" },
      ];
      if (existsSync(join(REPO, "crates/modharness/Cargo.toml"))) {
        members.push("crates/modharness");
        paths.push(...modharness);
        artifacts.push({ pkg: "modharness", file: "libmodharness.so" });
      }
      return {
        packages: artifacts.map((a) => a.pkg),
        members,
        paths,
        artifacts,
        framePointers: true,
      };
    }
    default:
      console.error(`Unknown build target '${name}'. Expected: livemods, arkfix, panel, modharness, all`);
      process.exit(1);
  }
}

/**
 * Packs files into a simple binary frame stream:
 *   4-byte u32 pathLen, path UTF-8, 32-byte sha256, 4-byte u32 dataLen, raw bytes
 *   terminated by 4-byte 0.
 * Remote Python unpacker compares sha256 against the existing file on disk and ONLY writes
 * files whose content changed, preserving mtimes on every untouched file so Cargo's
 * incremental compilation stays hot.
 */
function packDeltaPayload(files: string[]): { buf: Buffer; rawBytes: number; wireBytes: number } {
  const chunks: Buffer[] = [];
  let rawBytes = 0;
  for (const rel of files) {
    const data = readFileSync(join(REPO, rel));
    const pathBuf = Buffer.from(rel, "utf8");
    const hash = createHash("sha256").update(data).digest();
    const hdr = Buffer.alloc(4);
    hdr.writeUInt32LE(pathBuf.length, 0);
    const lenBuf = Buffer.alloc(4);
    lenBuf.writeUInt32LE(data.length, 0);
    chunks.push(hdr, pathBuf, hash, lenBuf, data);
    rawBytes += data.length;
  }
  const end = Buffer.alloc(4, 0);
  chunks.push(end);
  const raw = Buffer.concat(chunks);
  const wire = deflateSync(raw, { level: 1 });
  return { buf: wire, rawBytes, wireBytes: wire.length };
}

function cmdExec(args: string[]) {
  const file = args[0];
  if (!file) usage();
  const scriptArgs = args.slice(1);
  const raw = file === "-" ? readFileSync(0, "utf8") : readFileSync(resolve(file), "utf8");
  const clean = raw.replace(/\r\n/g, "\n");
  const quotedArgs = scriptArgs.map(shQuote).join(" ");
  const remote = quotedArgs ? `bash -s -- ${quotedArgs}` : "bash -s";
  const r = sshExec(remote, { input: clean });
  process.exit(r.status ?? 1);
}

function cmdRunOne(args: string[]) {
  if (args.length === 0) usage();
  const remote = args.map(shQuote).join(" ");
  const r = sshExec(remote);
  process.exit(r.status ?? 1);
}

function cmdBuild(args: string[]) {
  let target = "livemods";
  let profile: "fast" | "release" = "fast";
  let workspace = "/srv/ark/dev-build";
  let installTo = "";
  let testmap = "";
  let runTests = false;

  for (let i = 0; i < args.length; i++) {
    const a = args[i];
    if (a === "--fast") profile = "fast";
    else if (a === "--release") profile = "release";
    else if (a === "--test") runTests = true;
    else if (a === "--workspace" && i + 1 < args.length) workspace = args[++i];
    else if (a === "--install-to" && i + 1 < args.length) installTo = args[++i];
    else if (a === "--testmap" && i + 1 < args.length) testmap = args[++i];
    else if (!a.startsWith("-")) target = a;
    else {
      console.error(`Unknown option: ${a}`);
      usage();
    }
  }

  const tStart = performance.now();
  const spec = targetSpec(target);
  const files: string[] = [];
  for (const p of spec.paths) collectFiles(p, files);
  const { buf, rawBytes, wireBytes } = packDeltaPayload(files);
  const tPack = performance.now();

  const workspaceToml = [
    "[workspace]",
    'resolver = "3"',
    `members = [${spec.members.map((m) => `"${m}"`).join(", ")}]`,
    "",
    "[profile.release]",
    'debug = "line-tables-only"',
    "",
    "[profile.fast]",
    'inherits = "dev"',
    "debug = 0",
    "opt-level = 0",
    "incremental = true",
    "",
  ].join("\n");

  const pkgFlags = spec.packages.map((p) => `-p ${shQuote(p)}`).join(" ");
  const profileDir = profile === "release" ? "release" : "fast";
  const profileFlag = profile === "release" ? "--release" : "--profile fast";
  const rustflags = spec.framePointers ? 'RUSTFLAGS="-C force-frame-pointers=yes"' : "";

  if (!installTo && testmap) {
    const art = spec.artifacts[0]?.file ?? "liblivemods.so";
    installTo = `/srv/ark/testmaps/${testmap}/${art}`;
  }

  const installCmd = installTo
    ? `
t_inst0=$(date +%s%3N)
mkdir -p $(dirname ${shQuote(installTo)})
cp ${shQuote(`${workspace}/target/${profileDir}/${spec.artifacts[0].file}`)} ${shQuote(`${installTo}.new`)}
mv ${shQuote(`${installTo}.new`)} ${shQuote(installTo)}
t_inst1=$(date +%s%3N)
echo "[vps] installed ${spec.artifacts[0].file} -> ${installTo} ($((t_inst1 - t_inst0)) ms)"
`
    : "";

  const testCmd = runTests
    ? `
t_tst0=$(date +%s%3N)
${rustflags} cargo test ${profileFlag} ${pkgFlags}
t_tst1=$(date +%s%3N)
echo "[vps] cargo test: $((t_tst1 - t_tst0)) ms"
`
    : "";

  const pyUnpack = [
    "import hashlib, io, os, struct, sys, zlib",
    "ws = sys.argv[1]",
    "raw = zlib.decompress(sys.stdin.buffer.read())",
    "inp = io.BytesIO(raw)",
    "written = skipped = bytes_written = 0",
    "def rx(n):",
    "  b = inp.read(n)",
    "  if len(b) != n: raise EOFError('eof')",
    "  return b",
    "while True:",
    "  plen = struct.unpack('<I', rx(4))[0]",
    "  if plen == 0: break",
    "  rel = rx(plen).decode('utf-8')",
    "  dig = rx(32)",
    "  dlen = struct.unpack('<I', rx(4))[0]",
    "  data = rx(dlen)",
    "  dst = os.path.join(ws, rel)",
    "  if rel == 'Cargo.lock' and os.path.isfile(dst):",
    "    skipped += 1",
    "    continue",
    "  if os.path.isfile(dst):",
    "    with open(dst, 'rb') as f:",
    "      if hashlib.sha256(f.read()).digest() == dig:",
    "        skipped += 1",
    "        continue",
    "  os.makedirs(os.path.dirname(dst), exist_ok=True)",
    "  tmp = dst + '.tmp'",
    "  with open(tmp, 'wb') as f: f.write(data)",
    "  os.replace(tmp, dst)",
    "  written += 1",
    "  bytes_written += dlen",
    "print(f'[vps] sync: {written} changed ({bytes_written} B), {skipped} unchanged', flush=True)",
  ].join("\n");

  // Single SSH session: unpack changed files only, update Cargo.toml only if changed, build, optional test & atomic install.
  const remoteScript = `set -euo pipefail
export PATH="$HOME/.cargo/bin:$PATH"
WS=${shQuote(workspace)}
mkdir -p "$WS"
cd "$WS"

t0=$(date +%s%3N)
python3 -c ${shQuote(pyUnpack)} "$WS"

NEW_TOML=${shQuote(workspaceToml)}
if [ ! -f Cargo.toml ] || [ "$(cat Cargo.toml)" != "$NEW_TOML" ]; then
  printf '%s' "$NEW_TOML" > Cargo.toml
fi
t1=$(date +%s%3N)
echo "[vps] unpack: $((t1 - t0)) ms"

t2=$(date +%s%3N)
${rustflags} cargo build ${profileFlag} ${pkgFlags}
t3=$(date +%s%3N)
echo "[vps] build (${profileFlag} ${spec.packages.join(",")}): $((t3 - t2)) ms"
${testCmd}${installCmd}
ls -lh ${spec.artifacts.map((a) => shQuote(`target/${profileDir}/${a.file}`)).join(" ")}
`;

  const remoteCmd = `bash -c ${shQuote(remoteScript)}`;
  const r = sshExec(remoteCmd, { input: buf });
  const tEnd = performance.now();
  const totalMs = Math.round(tEnd - tStart);
  const packMs = Math.round(tPack - tStart);
  console.log(
    `[vps.ts] target=${target} profile=${profile} files=${files.length} (raw ${(rawBytes / 1024).toFixed(1)} KB -> wire ${(wireBytes / 1024).toFixed(1)} KB) pack=${packMs}ms total=${totalMs}ms (${(totalMs / 1000).toFixed(2)}s)`
  );
  process.exit(r.status ?? 1);
}

function cmdDeploy(args: string[]) {
  const dryRun = args.includes("--dry-run");
  const t0 = performance.now();

  const git = (gargs: string[]) => spawnSync("git", gargs, { cwd: REPO, encoding: "utf8" });
  const branch = git(["rev-parse", "--abbrev-ref", "HEAD"]).stdout.trim();
  const sha = git(["rev-parse", "--short", "HEAD"]).stdout.trim();
  const subject = git(["log", "-1", "--pretty=%s", "HEAD"]).stdout.trim();
  const status = git(["status", "--porcelain"]).stdout.trim();

  console.log(`[deploy] branch=${branch} committed HEAD=${sha} ("${subject}")`);
  if (status) {
    const dirtyLines = status.split("\n").filter(Boolean);
    console.log(`[deploy] note: ${dirtyLines.length} uncommitted working-tree file(s) exist and will NOT be deployed:`);
    for (const l of dirtyLines.slice(0, 12)) console.log(`  ${l}`);
    if (dirtyLines.length > 12) console.log(`  ... and ${dirtyLines.length - 12} more`);
  }
  console.log("[deploy] deploying committed HEAD only (git push ark HEAD:rust-renderer)");
  if (dryRun) {
    console.log("[deploy] --dry-run: skipped push");
    return;
  }

  const push = spawnSync("git", ["push", "ark", "HEAD:rust-renderer"], { cwd: REPO, stdio: "inherit" });
  const ms = Math.round(performance.now() - t0);
  console.log(`[deploy] finished in ${(ms / 1000).toFixed(2)}s (exit ${push.status})`);
  process.exit(push.status ?? 1);
}

function cmdArkForward(sub: string, args: string[]) {
  const t0 = performance.now();
  const cmd = ["/srv/ark/bin/ark", sub, ...args].map(shQuote).join(" ");
  const r = sshExec(cmd);
  const ms = Math.round(performance.now() - t0);
  if (process.env.VPS_TIMING === "1") {
    console.error(`[vps.ts] ark ${sub} finished in ${(ms / 1000).toFixed(2)}s`);
  }
  process.exit(r.status ?? 1);
}

if (import.meta.main) {
  const [sub, ...rest] = process.argv.slice(2);
  if (!sub || sub === "-h" || sub === "--help" || sub === "help") usage();

  switch (sub) {
    case "exec":
    case "run-script":
      cmdExec(rest);
      break;
    case "cmd":
      cmdRunOne(rest);
      break;
    case "build":
      cmdBuild(rest);
      break;
    case "deploy":
      cmdDeploy(rest);
      break;
    case "testmap":
    case "wait":
    case "run":
      cmdArkForward(sub, rest);
      break;
    default:
      console.error(`Unknown subcommand: ${sub}`);
      usage();
  }
}
