// Delta-sync source pack, remote VPS Cargo build/test runner, and worktree workspace lifecycle.
import { createHash } from "node:crypto";
import { existsSync, mkdirSync, readdirSync, statSync, writeFileSync } from "node:fs";
import { join, relative } from "node:path";
import { mainCheckout, WINDOWS_ONLY_TESTS } from "../lib/env.ts";
import { packDeltaFiles, REPO, shQuote, sshRun } from "../lib/ssh.ts";

export interface TargetSpec {
  packages: string[];
  members: string[];
  paths: string[];
  artifacts: Array<{ pkg: string; file: string }>;
  framePointers: boolean;
  /** Cross-compile for this target (the client DLL: Windows, linked by rust-lld against xwin's MSVC libs). */
  triple?: string;
  env?: string;
}

/** MSVC import libraries on the VPS, from `xwin splat` (see docs/benchmark.md, "Off the PC"). */
const XWIN = "/srv/ark/xwin";
const WIN_ENV = [
  "ARK_DIR=/srv/ark/winclient/game",
  "CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_LINKER=rust-lld",
  `CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS='-Lnative=${XWIN}/crt/lib/x86_64 -Lnative=${XWIN}/sdk/lib/um/x86_64 -Lnative=${XWIN}/sdk/lib/ucrt/x86_64'`,
].join(" ");

function cratePaths(crateName: string, extra: string[] = []): string[] {
  return [`crates/${crateName}/Cargo.toml`, `crates/${crateName}/src`, ...extra];
}

function hasCrate(repoDir: string, crateName: string): boolean {
  return existsSync(join(repoDir, "crates", crateName, "Cargo.toml"));
}

/** Shared crates from Wave 1A (`ark-contracts`, `ark-server-abi`) included automatically when present. */
function optionalSharedCrates(repoDir: string, includeServerAbi: boolean): { members: string[]; paths: string[] } {
  const members: string[] = [];
  const paths: string[] = [];
  if (hasCrate(repoDir, "ark-contracts")) {
    members.push("crates/ark-contracts");
    paths.push(...cratePaths("ark-contracts", ["crates/ark-contracts/tests"]));
  }
  if (includeServerAbi && hasCrate(repoDir, "ark-server-abi")) {
    members.push("crates/ark-server-abi");
    paths.push(...cratePaths("ark-server-abi", ["crates/ark-server-abi/tests"]));
  }
  return { members, paths };
}

/** Linux crates every Linux workspace lists, so switching targets never rewrites the manifest. */
export function linuxMembers(repoDir = REPO): string[] {
  const shared = optionalSharedCrates(repoDir, true);
  const m = [
    ...shared.members,
    "crates/arkfix",
    "crates/arkhook",
    "crates/offpc",
    "crates/livemods",
    "crates/arkrcon",
    "crates/panel",
  ];
  if (hasCrate(repoDir, "modharness")) m.push("crates/modharness");
  return m;
}

export function targetSpec(name: string, repoDir = REPO): TargetSpec {
  const basePaths = ["Cargo.lock"];
  const sharedLinux = optionalSharedCrates(repoDir, true);
  const sharedClient = optionalSharedCrates(repoDir, false);
  const arkhook = cratePaths("arkhook");
  const arkfix = [...sharedLinux.paths, ...cratePaths("arkfix"), ...arkhook];
  const offpc = [...sharedLinux.paths, ...cratePaths("offpc"), ...arkhook];
  const livemods = [...sharedLinux.paths, ...cratePaths("livemods")];
  const modharness = [...sharedLinux.paths, ...cratePaths("modharness")];
  const panel = [
    ...sharedLinux.paths,
    ...cratePaths("arkrcon"),
    ...cratePaths("panel", ["crates/panel/static", "crates/panel/web/src/data/creatures.json"]),
  ];

  switch (name) {
    case "ark-contracts":
      return {
        packages: ["ark-contracts"],
        members: ["crates/ark-contracts"],
        paths: [...basePaths, ...cratePaths("ark-contracts", ["crates/ark-contracts/tests"])],
        artifacts: [],
        framePointers: true,
      };
    case "ark-server-abi":
      return {
        packages: ["ark-server-abi"],
        members: [...(hasCrate(repoDir, "ark-contracts") ? ["crates/ark-contracts"] : []), "crates/ark-server-abi"],
        paths: [...basePaths, ...sharedLinux.paths],
        artifacts: [],
        framePointers: true,
      };
    case "livemods":
      return {
        packages: ["livemods"],
        members: [...sharedLinux.members, "crates/livemods"],
        paths: [...basePaths, ...livemods],
        artifacts: [{ pkg: "livemods", file: "liblivemods.so" }],
        framePointers: true,
      };
    case "arkfix":
      return {
        packages: ["arkfix"],
        members: [...sharedLinux.members, "crates/arkfix", "crates/arkhook"],
        paths: [...basePaths, ...arkfix],
        artifacts: [{ pkg: "arkfix", file: "libarkfix.so" }],
        framePointers: true,
      };
    case "offpc":
      return {
        packages: ["offpc"],
        members: [...sharedLinux.members, "crates/offpc", "crates/arkhook"],
        paths: [...basePaths, ...offpc],
        artifacts: [{ pkg: "offpc", file: "liboffpc.so" }],
        framePointers: true,
      };
    case "modharness":
      return {
        packages: ["modharness"],
        members: [...sharedLinux.members, "crates/modharness"],
        paths: [...basePaths, ...modharness],
        artifacts: [{ pkg: "modharness", file: "libmodharness.so" }],
        framePointers: true,
      };
    case "dll":
    case "ark-render": {
      const clientCrates = ["ark-loader-abi", "ark-loader", "ark-render", "arkpdb", "arkrcon", "dxbc"];
      return {
        packages: ["ark-loader", "ark-render"],
        members: [...sharedClient.members, ...clientCrates.map((c) => `crates/${c}`)],
        paths: [
          ...basePaths,
          ...sharedClient.paths,
          "crates/ark-loader/signing-pubkey.txt",
          ...clientCrates.flatMap((c) => [
            `crates/${c}/Cargo.toml`,
            `crates/${c}/build.rs`,
            `crates/${c}/src`,
            `crates/${c}/examples`,
            `crates/${c}/tests`,
          ]),
        ],
        artifacts: [
          { pkg: "ark-loader", file: "d3d11.dll" },
          { pkg: "ark-render", file: "ark_payload.dll" },
        ],
        framePointers: false,
        triple: "x86_64-pc-windows-msvc",
        env: WIN_ENV,
      };
    }
    case "panel":
    case "ark-panel":
      return {
        packages: ["ark-panel"],
        members: [...sharedLinux.members, "crates/arkrcon", "crates/panel"],
        paths: [...basePaths, ...panel],
        artifacts: [{ pkg: "ark-panel", file: "ark" }],
        framePointers: true,
      };
    case "all": {
      const members = [
        ...sharedLinux.members,
        "crates/arkfix",
        "crates/arkhook",
        "crates/offpc",
        "crates/livemods",
        "crates/arkrcon",
        "crates/panel",
      ];
      const paths = [...basePaths, ...arkfix, ...offpc, ...livemods, ...panel];
      const artifacts = [
        { pkg: "arkfix", file: "libarkfix.so" },
        { pkg: "offpc", file: "liboffpc.so" },
        { pkg: "livemods", file: "liblivemods.so" },
        { pkg: "ark-panel", file: "ark" },
      ];
      if (hasCrate(repoDir, "modharness")) {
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
      throw new Error(`Unknown build target '${name}'. Expected: livemods, arkfix, panel, modharness, offpc, dll, all`);
  }
}

export function collectFiles(relPath: string, out: string[], repoDir = REPO) {
  const full = join(repoDir, relPath);
  if (!existsSync(full)) return;
  const st = statSync(full);
  if (st.isFile()) {
    out.push(relPath.replace(/\\/g, "/"));
    return;
  }
  if (!st.isDirectory()) return;
  for (const entry of readdirSync(full, { withFileTypes: true })) {
    if (entry.name === "target" || entry.name === "node_modules" || entry.name === ".git") continue;
    collectFiles(join(relPath, entry.name), out, repoDir);
  }
}

// ---------------------------------------------------------------------------
// Remote workspaces: one per checkout, synced by content hash, pruned when idle.
// ---------------------------------------------------------------------------

const WORKSPACE_TOML = [
  "[workspace]",
  'resolver = "3"',
  "members = [@MEMBERS@]",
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

export const MAIN_WORKSPACE = "/srv/ark/dev-build";
export const WORKTREE_PREFIX = "/srv/ark/dev-build-wt-";
export const WORKSPACE_IDLE_HOURS = 24;

function normPath(p: string): string {
  return p.replace(/\\/g, "/").replace(/\/+$/, "").toLowerCase();
}

/**
 * The VPS workspace for a checkout: the main checkout builds in `/srv/ark/dev-build`
 * (`-dll` for the client DLL), any other worktree in `/srv/ark/dev-build-wt-<hash>` keyed
 * by its path, so parallel threads never overwrite each other's sources or artifacts.
 */
export function devWorkspace(repo: string, mainRepo: string, flavor: "" | "dll" = ""): string {
  const suffix = flavor ? `-${flavor}` : "";
  if (normPath(repo) === normPath(mainRepo)) return `${MAIN_WORKSPACE}${suffix}`;
  const h = createHash("sha256").update(normPath(repo)).digest("hex").slice(0, 8);
  return `${WORKTREE_PREFIX}${h}${suffix}`;
}

export function defaultWorkspace(flavor: "" | "dll" = ""): string {
  return devWorkspace(REPO, mainCheckout(REPO), flavor);
}

function pyUnpack(label: string): string {
  return [
    "import hashlib, io, os, struct, sys, zlib",
    "ws = sys.argv[1]",
    "raw = zlib.decompress(sys.stdin.buffer.read())",
    "inp = io.BytesIO(raw)",
    "written = skipped = removed = bytes_written = 0",
    "seen = set()",
    "src_roots = set()",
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
    "  seen.add(rel)",
    "  parts = rel.split('/')",
    "  if len(parts) >= 3 and parts[0] == 'crates' and parts[2] in ('src', 'examples', 'tests'):",
    "    src_roots.add('/'.join(parts[:3]))",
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
    "for root in src_roots:",
    "  full_root = os.path.join(ws, root)",
    "  if not os.path.isdir(full_root): continue",
    "  for dp, _, fns in os.walk(full_root, topdown=False):",
    "    for fn in fns:",
    "      fp = os.path.join(dp, fn)",
    "      rel = os.path.relpath(fp, ws).replace(os.sep, '/')",
    "      if rel not in seen:",
    "        os.remove(fp)",
    "        removed += 1",
    "    if dp != full_root and not os.listdir(dp):",
    "      os.rmdir(dp)",
    `print(f'[${label}] sync: {written} changed ({bytes_written} B), {skipped} unchanged, {removed} pruned', flush=True)`,
  ].join("\n");
}

/**
 * Bash that enters `workspace`, prunes idle worktree workspaces, seeds a new one's target/
 * from the main workspace (registry crates then don't rebuild), unpacks the delta payload
 * from stdin and writes the manifest only when it changed. Leaves `$t_sync` (ms) set.
 */
export function syncPrelude(workspace: string, members: string[], label: string): string {
  const seedFrom = workspace.endsWith("-dll") ? `${MAIN_WORKSPACE}-dll` : MAIN_WORKSPACE;
  return `set -euo pipefail
WS=${shQuote(workspace)}
t_sync0=$(date +%s%3N)
for d in ${WORKTREE_PREFIX}*; do
  [ -d "$d" ] && [ "$d" != "$WS" ] || continue
  stamp="$d/.last-used"; [ -e "$stamp" ] || stamp="$d"
  if [ -n "$(find "$stamp" -maxdepth 0 -mmin +${WORKSPACE_IDLE_HOURS * 60})" ]; then rm -rf "$d"; echo "[${label}] pruned idle workspace $d"; fi
done
if [ ! -d "$WS/target" ] && [ "$WS" != ${shQuote(seedFrom)} ] && [ -d ${shQuote(`${seedFrom}/target`)} ]; then
  mkdir -p "$WS"
  cp -a ${shQuote(`${seedFrom}/target`)} "$WS/target"
  echo "[${label}] new workspace $WS, target/ seeded from ${seedFrom} in $(( $(date +%s%3N) - t_sync0 )) ms"
fi
mkdir -p "$WS"
cd "$WS"
touch .last-used
python3 -c ${shQuote(pyUnpack(label))} "$WS"
MEMBERS=""
for m in ${members.join(" ")}; do
  if [ -f "$m/Cargo.toml" ]; then MEMBERS="$MEMBERS\${MEMBERS:+, }\\"$m\\""; fi
done
NEW_TOML=${shQuote(WORKSPACE_TOML)}
NEW_TOML="\${NEW_TOML/@MEMBERS@/$MEMBERS}"
if [ ! -f Cargo.toml ] || [ "$(cat Cargo.toml)" != "$NEW_TOML" ]; then
  printf '%s' "$NEW_TOML" > Cargo.toml
fi
t_sync=$(( $(date +%s%3N) - t_sync0 ))
`;
}

export function cargoEnv(spec: TargetSpec, profile: "fast" | "release"): string {
  if (spec.env) return spec.env;
  const useLld = !spec.triple && profile === "fast";
  const lld = useLld ? " -C link-arg=-B$LLD_DIR -C link-arg=-fuse-ld=lld" : "";
  const lldDir = useLld ? 'LLD_DIR="$(rustc --print sysroot)/lib/rustlib/x86_64-unknown-linux-gnu/bin/gcc-ld"; ' : "";
  const flags = spec.framePointers ? `-C force-frame-pointers=yes${lld}` : lld.trim();
  return flags ? `${lldDir}RUSTFLAGS="${flags}"` : lldDir;
}

/** Runs `vps.ts build` in-process and returns its exit code (0 on success). */
export async function runBuild(args: string[], extraEnv?: Record<string, string>): Promise<number> {
  let target = "livemods";
  let profile: "fast" | "release" | "" = "";
  let workspace = "";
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
      return 1;
    }
  }

  const tStart = performance.now();
  let spec: TargetSpec;
  try {
    spec = targetSpec(target);
  } catch (e) {
    console.error(String(e instanceof Error ? e.message : e));
    return 1;
  }

  // The DLL goes into the game, so it is always a release build, in its own workspace so
  // the Linux targets' workspace manifest isn't rewritten (which would rebuild them).
  profile ||= spec.triple ? "release" : "fast";
  workspace ||= defaultWorkspace(spec.triple ? "dll" : "");
  const files: string[] = [];
  for (const p of new Set(spec.paths)) collectFiles(p, files);
  const { buf, rawBytes, wireBytes } = packDeltaFiles(REPO, files);
  const tPack = performance.now();

  const wsMembers = spec.triple ? spec.members : linuxMembers();
  const pkgFlags = spec.packages.map((p) => `-p ${shQuote(p)}`).join(" ");
  const profileDir = (spec.triple ? `${spec.triple}/` : "") + (profile === "release" ? "release" : "fast");
  const profileFlag = (profile === "release" ? "--release" : "--profile fast") + (spec.triple ? ` --target ${spec.triple}` : "");
  const extraPrefix = extraEnv
    ? Object.entries(extraEnv)
        .map(([k, v]) => `${k}=${shQuote(v)} `)
        .join("")
    : "";
  const env = `${extraPrefix}${cargoEnv(spec, profile)}`;

  if (!installTo && testmap) {
    const art = spec.artifacts[0]?.file ?? "liblivemods.so";
    installTo = `/srv/ark/testmaps/${testmap}/${art}`;
  }

  if (installTo) {
    const normDst = installTo.replace(/\\/g, "/");
    if (
      normDst.startsWith("/srv/ark/bin/") ||
      normDst === "/srv/ark/bin" ||
      normDst.startsWith("/srv/ark/maps/") ||
      normDst.startsWith("/usr/local/bin/")
    ) {
      console.error(
        `REFUSED: cannot install a working-tree build to production path '${installTo}'.\n` +
          `Install into a testmap (--testmap <name>), or commit cleanly and run: bun tools/vps.ts deploy + ark stage + ark promote.`,
      );
      return 1;
    }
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
${env} nice -n 5 cargo test ${profileFlag} ${pkgFlags}
t_tst1=$(date +%s%3N)
echo "[vps] cargo test: $((t_tst1 - t_tst0)) ms"
`
    : "";

  const lsCmd = spec.artifacts.length
    ? `ls -lh ${spec.artifacts.map((a) => shQuote(`target/${profileDir}/${a.file}`)).join(" ")}`
    : "";

  const remoteScript = `${syncPrelude(workspace, wsMembers, "vps")}echo "[vps] unpack: $t_sync ms"

t2=$(date +%s%3N)
${env} nice -n 5 cargo build ${profileFlag} ${pkgFlags}
t3=$(date +%s%3N)
echo "[vps] build (${profileFlag} ${spec.packages.join(",")}): $((t3 - t2)) ms"
${testCmd}${installCmd}
${lsCmd}
`;

  const r = await sshRun(`bash -c ${shQuote(remoteScript)}`, { input: buf });
  if (r.status === 0 && spec.triple) {
    for (const a of spec.artifacts) {
      const got = await sshRun(`cat ${shQuote(`${workspace}/target/${profileDir}/${a.file}`)}`, { capture: true, binary: true });
      if (got.status !== 0) return got.status ?? 1;
      const local = join(REPO, "target", "vps", a.file);
      mkdirSync(join(REPO, "target", "vps"), { recursive: true });
      writeFileSync(local, got.stdout as Buffer);
      console.log(`[vps.ts] ${a.file} -> ${relative(REPO, local)} sha256 ${createHash("sha256").update(got.stdout as Buffer).digest("hex")}`);
    }
  }
  const tEnd = performance.now();
  const totalMs = Math.round(tEnd - tStart);
  const packMs = Math.round(tPack - tStart);
  console.log(
    `[vps.ts] target=${target} profile=${profile} files=${files.length} (raw ${(rawBytes / 1024).toFixed(1)} KB -> wire ${(wireBytes / 1024).toFixed(1)} KB) pack=${packMs}ms total=${totalMs}ms (${(totalMs / 1000).toFixed(2)}s)`,
  );
  return r.status ?? 1;
}

export async function cmdBuild(args: string[]) {
  process.exit(await runBuild(args));
}

export const DEFAULT_TEST_TARGETS = ["arkfix", "livemods", "panel"];

export function defaultTestTargets(repoDir = REPO): string[] {
  const targets: string[] = [];
  if (hasCrate(repoDir, "ark-contracts")) targets.push("ark-contracts");
  if (hasCrate(repoDir, "ark-server-abi")) targets.push("ark-server-abi");
  targets.push(...DEFAULT_TEST_TARGETS);
  return targets;
}

export interface CrateTests {
  crate: string;
  passed: number;
  failed: number;
  ignored: number;
}

export interface TestSummary {
  crates: CrateTests[];
  failures: string[];
}

/**
 * Per-package totals from `cargo test` output. Each test binary's results go to the package
 * its `Running` line names (`deps/livemods-<hash>`, or a binary in `bins`: `ark` is
 * `ark-panel`); an integration-test binary (named after its file) and `Doc-tests <crate>`
 * count for the package before it.
 */
export function summarizeCargoTest(output: string, packages: string[], bins: Record<string, string> = {}): TestSummary {
  const byBin = new Map([...packages.map((p): [string, string] => [p.replace(/-/g, "_"), p]), ...Object.entries(bins)]);
  const crates = new Map<string, CrateTests>();
  const failures: string[] = [];
  let current = "";
  for (const line of output.split(/\r?\n/)) {
    const run = line.match(/^\s*Running .*\((?:.*[\\/])?([A-Za-z0-9_]+)-[0-9a-f]+(?:\.exe)?\)\s*$/);
    const doc = line.match(/^\s*Doc-tests (\S+)\s*$/);
    if (run || doc) {
      const name = run ? run[1] : doc![1];
      current = byBin.get(name) ?? (current || name);
      continue;
    }
    const res = line.match(/^test result: \w+\. (\d+) passed; (\d+) failed; (\d+) ignored/);
    if (res && current) {
      const c = crates.get(current) ?? { crate: current, passed: 0, failed: 0, ignored: 0 };
      c.passed += Number(res[1]);
      c.failed += Number(res[2]);
      c.ignored += Number(res[3]);
      crates.set(current, c);
      continue;
    }
    const fail = line.match(/^test (\S+) \.\.\. FAILED$/);
    if (fail) failures.push(`${current}: ${fail[1]}`);
  }
  const order = (c: string) => (packages.indexOf(c) < 0 ? packages.length : packages.indexOf(c));
  return { crates: [...crates.values()].sort((a, b) => order(a.crate) - order(b.crate)), failures };
}

export function formatTestSummary(s: TestSummary): string {
  const lines = s.crates.map((c) => {
    const parts = [`${c.passed} passed`];
    if (c.failed) parts.push(`${c.failed} FAILED`);
    if (c.ignored) parts.push(`${c.ignored} ignored`);
    return `${c.crate}: ${parts.join(", ")}`;
  });
  for (const f of s.failures) lines.push(`  FAILED ${f}`);
  return lines.join("\n");
}

export function isProgressLine(line: string): boolean {
  return /^\[vps\]/.test(line) || /^\s*Finished /.test(line) || /^error(\[E\d+\])?:/.test(line);
}

export async function cmdTest(args: string[]) {
  const targets: string[] = [];
  let workspace = "";
  for (let i = 0; i < args.length; i++) {
    const a = args[i];
    if (a === "--workspace" && i + 1 < args.length) workspace = args[++i];
    else if (!a.startsWith("-")) targets.push(a);
    else {
      console.error(`Unknown option for test: ${a}`);
      process.exit(1);
    }
  }
  const usedDefault = targets.length === 0;
  if (usedDefault) targets.push(...defaultTestTargets());
  let specs: TargetSpec[];
  try {
    specs = targets.map((t) => targetSpec(t));
  } catch (e) {
    console.error(String(e instanceof Error ? e.message : e));
    process.exit(1);
  }
  if (specs.some((s) => s.triple)) {
    console.error("test runs the Linux crates on the VPS; Windows client crates are cross-checked with `bun tools/vps.ts build dll`");
    process.exit(1);
  }
  workspace ||= defaultWorkspace();
  const packages = [...new Set(specs.flatMap((s) => s.packages))];
  const tStart = performance.now();
  const files: string[] = [];
  for (const p of new Set(specs.flatMap((s) => s.paths))) collectFiles(p, files);
  const { buf, wireBytes } = packDeltaFiles(REPO, files);

  const env = cargoEnv({ ...specs[0], framePointers: true }, "fast");
  const remoteScript = `${syncPrelude(workspace, linuxMembers(), "vps")}echo "[vps] ${workspace}: sync ${(wireBytes / 1024).toFixed(0)} KB in $t_sync ms"
t0=$(date +%s%3N)
set +e
${env} nice -n 5 cargo test --profile fast --no-fail-fast ${packages.map((p) => `-p ${shQuote(p)}`).join(" ")} 2>&1
rc=$?
echo "[vps] cargo test (${packages.join(", ")}): $(( $(date +%s%3N) - t0 )) ms, exit $rc"
exit $rc
`;
  let pending = "";
  const r = await sshRun(`bash -c ${shQuote(remoteScript)}`, {
    input: buf,
    capture: true,
    onOutput: (chunk) => {
      pending += chunk.toString("utf8");
      const lines = pending.split("\n");
      pending = lines.pop() ?? "";
      for (const l of lines) if (isProgressLine(l)) console.log(l.trimEnd());
    },
  });
  const out = String(r.stdout) + String(r.stderr);
  const bins = Object.fromEntries(specs.flatMap((s) => s.artifacts).filter((a) => !a.file.startsWith("lib")).map((a) => [a.file, a.pkg]));
  const summary = summarizeCargoTest(out, packages, bins);
  const missing = packages.filter((p) => !summary.crates.some((c) => c.crate === p));
  if (r.status !== 0 || missing.length) {
    console.log(out);
    if (missing.length) console.log(`[vps.ts] no test results for: ${missing.join(", ")}`);
  }
  console.log(formatTestSummary(summary));
  if (usedDefault) {
    console.log(`[vps.ts] note: Windows-only tests skipped on Linux VPS: ${WINDOWS_ONLY_TESTS.join(", ")}`);
  }
  console.log(`[vps.ts] test ${r.status === 0 ? "ok" : "FAILED"} in ${((performance.now() - tStart) / 1000).toFixed(1)} s`);
  process.exit(r.status === 0 && !missing.length ? 0 : 1);
}
