#!/usr/bin/env bun
// One command from local main to a published, downloadable OpenARK.exe.
//
//   bun tools/openark.ts app-release [--bump patch|minor] [--dry-run] [--no-site]
//
// Stages (each timed into target/app-release-runs.jsonl and printed as it runs):
//   preflight  main clean and equal to origin/main, no ARK running, next tag
//   payload    one version everywhere: the bundle is signed with code(nextTag)
//              (v0.1.1 -> 1001, tools/release-version.ts). Unchanged payload sources ->
//              re-sign the previous bundle's DLL bytes at the new code (no rebuild, ~1 s);
//              changed -> build ark_payload.dll + d3d11.dll locally (cargo.exe, needs the PC)
//              and sign fresh. Zip/upload/vars as before; prerelease tag is payload-vX.Y.Z
//              while files on disk keep the code (payload-v1001.dll, loader-compatible).
//   release    dispatch release.yml (CI builds OpenARK.exe with OPENARK_RELEASE_TAG, proves it,
//              tags vX.Y.Z, publishes) and follow that exact run until it ends
//   verify     download OpenARK.exe, check checksum and `--version` == tag
//   site       stage site/ from that exact exe, deploy, read back live version.json
//
// The payload is built here because it needs ShooterGame symbols and the PC-only signing key;
// CI only builds the exe from a clean checkout. Inputs hash = git tree ids of every path the
// payload compiles from, stored in the bundle prerelease notes, so an unchanged payload is reused.
import { appendFileSync, existsSync, mkdirSync, readFileSync, rmSync, copyFileSync } from "node:fs";
import { createHash } from "node:crypto";
import { join, resolve } from "node:path";
import { versionCode, versionLabel } from "./release-version.ts";
import { arkWin64Dir } from "../ark-render/tools/lib/env.ts";

const REPO = "Noisemaker111/OpenARK";
const SITE = "https://openark.noisemakerjon.com";
const root = resolve(import.meta.dir, "..");

/** `pdbscan export-symbols`: the compact table of every engine symbol the payload sources name. */
async function exportSymbols(outBin: string): Promise<void> {
  const win64 = arkWin64Dir();
  const src = ["ark-render/crates/ark-render/src", "games/evolved", "ark-render/crates/ark-render/examples/benchcheck.rs"];
  const p = Bun.spawnSync(
    ["cargo.exe", "run", "-q", "--release", "--manifest-path", "games/evolved/arkpdb/Cargo.toml", "--bin", "pdbscan", "--",
      join(win64, "ShooterGame.pdb"), "export-symbols", join(win64, "ShooterGame.exe"), outBin,
      ...src.flatMap((d) => ["--src", join(root, d)])],
    { cwd: root, stdout: "pipe", stderr: "pipe" },
  );
  const text = (p.stdout.toString() + p.stderr.toString()).trim();
  if (p.exitCode !== 0 || !existsSync(outBin)) throw new Error(`symbol export failed:\n${text.slice(-1500)}`);
  console.log(`   ${text.split("\n").at(-1)?.slice(0, 160)}`);
}
const PAYLOAD_INPUTS = [
  "ark-render/Cargo.toml",
  "ark-render/Cargo.lock",
  "ark-render/crates/ark-render",
  "ark-render/crates/ark-loader",
  "helpers",
  "games/evolved",
];

const args = process.argv.slice(2);
if (args.includes("-h") || args.includes("--help")) {
  console.log("usage: openark app-release [--bump patch|minor] [--dry-run] [--no-site]");
  process.exit(0);
}
const has = (f: string) => args.includes(f);
const bump = args[args.indexOf("--bump") + 1] && has("--bump") ? args[args.indexOf("--bump") + 1]! : "patch";
if (bump !== "patch" && bump !== "minor") throw new Error("--bump patch|minor");
const dryRun = has("--dry-run");

const run = new Date().toISOString().replace(/[:.]/g, "-");
const ledger = join(root, "target", "app-release-runs.jsonl");
mkdirSync(join(root, "target"), { recursive: true });
const t0 = performance.now();
const say = (s: string) => console.log(`[${((performance.now() - t0) / 1000).toFixed(1).padStart(6)}s] ${s}`);

async function stage<T>(name: string, fn: () => Promise<T> | T): Promise<T> {
  const start = performance.now();
  say(`── ${name}`);
  const record = (ok: boolean) => {
    const ms = Math.round(performance.now() - start);
    appendFileSync(ledger, JSON.stringify({ run, stage: name, ms, ok }) + "\n");
    return (ms / 1000).toFixed(1);
  };
  try {
    const r = await fn();
    say(`   ${name} done in ${record(true)}s`);
    return r;
  } catch (e) {
    console.error(`\n${name} FAILED after ${record(false)}s: ${(e as Error).message}`);
    process.exit(1);
  }
}

function sh(cmd: string[], cwd = root): string {
  const p = Bun.spawnSync(cmd, { cwd, stdout: "pipe", stderr: "pipe" });
  if (p.exitCode !== 0) {
    const out = (p.stdout.toString() + p.stderr.toString()).trim().split("\n").slice(-15).join("\n");
    throw new Error(`${cmd.join(" ")} failed (${p.exitCode}):\n${out}`);
  }
  return p.stdout.toString().trim();
}

/** Runs a long command with its output visible line by line, so a slow step never looks hung. */
async function stream(cmd: string[], cwd = root, keep: RegExp = /./): Promise<void> {
  say(`$ ${cmd.join(" ")}`);
  const p = Bun.spawn(cmd, { cwd, stdout: "pipe", stderr: "pipe" });
  const pump = async (s: ReadableStream<Uint8Array>) => {
    const dec = new TextDecoder();
    let buf = "";
    for await (const c of s) {
      buf += dec.decode(c, { stream: true });
      let i: number;
      while ((i = buf.indexOf("\n")) >= 0) {
        const line = buf.slice(0, i).replace(/\r/g, "").trimEnd();
        buf = buf.slice(i + 1);
        if (line.trim() && keep.test(line)) say(`   ${line.slice(0, 160)}`);
      }
    }
  };
  await Promise.all([pump(p.stdout), pump(p.stderr)]);
  const code = await p.exited;
  if (code !== 0) throw new Error(`${cmd.slice(0, 3).join(" ")} exited ${code}`);
}

function payloadInputsHash(): string {
  const ids = PAYLOAD_INPUTS.map((p) => `${p}:${sh(["git", "rev-parse", `HEAD:${p}`])}`);
  return createHash("sha256").update(ids.join("\n")).digest("hex").slice(0, 16);
}

interface Bundle { tag: string; version: number; url: string; inputs: string | null }

/** Bundle prerelease tag -> payload version code. Legacy `payload-v17` -> 17;
 *  current `payload-v0.1.1` -> versionCode("v0.1.1") = 1001. Null when not a bundle tag. */
function bundleCode(tag: string): number | null {
  const m = /^payload-v(\d+)(?:\.(\d+)\.(\d+))?$/.exec(tag);
  if (!m) return null;
  try {
    return m[2] === undefined ? Number(m[1]) : versionCode(`v${m[1]}.${m[2]}.${m[3]}`);
  } catch {
    return null;
  }
}

function currentBundle(): Bundle | null {
  const rows = JSON.parse(sh(["gh", "release", "list", "-R", REPO, "--limit", "100", "--json", "tagName"])) as { tagName: string }[];
  const tags = rows.map((r) => r.tagName).filter((t) => bundleCode(t) !== null);
  if (!tags.length) return null;
  const tag = tags.sort((a, b) => bundleCode(b)! - bundleCode(a)!)[0]!;
  const rel = JSON.parse(sh(["gh", "release", "view", tag, "-R", REPO, "--json", "body,assets"])) as {
    body: string; assets: { name: string; url: string }[];
  };
  const zip = rel.assets.find((a) => a.name.endsWith(".zip"));
  if (!zip) return null;
  return { tag, version: bundleCode(tag)!, url: zip.url, inputs: rel.body.match(/inputs: ([0-9a-f]{16})/)?.[1] ?? null };
}

const nextTag = await stage("preflight", () => {
  if (process.platform !== "win32") throw new Error("run on the Windows PC (payload build and exe proof need it)");
  if (sh(["tasklist", "/FI", "IMAGENAME eq ShooterGame.exe", "/NH"]).includes("ShooterGame.exe")) {
    throw new Error("ARK is running. Close it first.");
  }
  if (sh(["git", "status", "--porcelain"])) throw new Error("working tree is not clean");
  const branch = sh(["git", "branch", "--show-current"]);
  // A real release must run on clean, synced main. A dry run publishes nothing, so it may
  // preview from any branch (e.g. a worktree) against the local tags.
  if (!dryRun && branch !== "main") throw new Error("switch to main");
  if (dryRun && branch !== "main") say(`   dry run off ${branch || "detached HEAD"} (a real release needs main)`);
  try {
    sh(["git", "fetch", "-q", "origin", "main", "--tags"]);
  } catch (e) {
    if (!dryRun) throw e;
    say(`   dry run: tag fetch skipped (${(e as Error).message.split("\n")[0]})`);
  }
  if (!dryRun) {
    const [ahead, behind] = sh(["git", "rev-list", "--left-right", "--count", "main...origin/main"]).split(/\s+/).map(Number);
    if (ahead || behind) throw new Error(`main is ${ahead} ahead / ${behind} behind origin; land it first (openark land)`);
  }
  const plan = JSON.parse(sh(["bun", "tools/openark.ts", "release", "--bump", bump, "--dry-run", "--json"]));
  say(`   next tag ${plan.nextTag} (latest ${plan.latestTag ?? "none"}) at ${String(plan.headSha).slice(0, 7)}`);
  return plan.nextTag as string;
});

await stage("payload", async () => {
  const inputs = payloadInputsHash();
  const current = currentBundle();
  const vars = JSON.parse(sh(["gh", "variable", "list", "-R", REPO, "--json", "name,value"])) as { name: string; value: string }[];
  const varUrl = vars.find((v) => v.name === "OPENARK_BUNDLE_URL")?.value;
  // One version everywhere: this release's payload is signed with code(nextTag).
  const code = versionCode(nextTag);
  say(`   payload ${nextTag} (code ${code})`);
  const unchanged = Boolean(current && current.inputs === inputs && varUrl === current.url);
  if (unchanged && current!.version === code) {
    say(`   payload sources unchanged (inputs ${inputs}): reusing ${current!.tag}`);
    return;
  }
  const ark = join(root, "ark-render");
  const out = join(root, "target", `release-bundle-v${code}`);
  const zip = join(root, "target", `openark-bundle-v${code}.zip`);
  const bundleTag = `payload-${nextTag}`;
  const note = sh(["git", "log", "-1", "--format=%s"]).replace(/"/g, "'").slice(0, 100);
  const signLocal = (dll: string) =>
    stream(["bun", "tools/publish-client-dll.ts", "--sign-local", out, "--tag", nextTag, "--note", note,
      "--dll", dll], ark);
  const uploadBundle = () => {
    rmSync(zip, { force: true });
    const files = ["ark_symbols.bin", "d3d11.dll", `payload-v${code}.dll`, `payload-v${code}.manifest.json`];
    sh(["powershell", "-NoProfile", "-Command", `Compress-Archive -Path ${files.join(",")} -DestinationPath '${zip}'`], out);
    const sha = createHash("sha256").update(readFileSync(zip)).digest("hex");
    sh(["gh", "release", "create", bundleTag, zip, "-R", REPO, "--target", "main", "--prerelease",
      "--title", `Signed ASE payload ${nextTag} (release input)`,
      "--notes", `Pre-signed client bundle consumed by the Release workflow. Not an app release.\ninputs: ${inputs}\nsha256: ${sha}`]);
    const url = `https://github.com/${REPO}/releases/download/${bundleTag}/openark-bundle-v${code}.zip`;
    sh(["gh", "variable", "set", "OPENARK_BUNDLE_URL", "-R", REPO, "--body", url]);
    sh(["gh", "variable", "set", "OPENARK_BUNDLE_SHA256", "-R", REPO, "--body", sha]);
    say(`   uploaded ${bundleTag} (${sha.slice(0, 12)})`);
  };
  if (unchanged) {
    // Sources unchanged: the DLL bytes are identical, only the signed version code moves
    // to this release's tag. Re-sign the previous bundle's DLL (~1 s, no rebuild).
    say(`   payload sources unchanged (inputs ${inputs}): re-signing ${current!.tag} DLL bytes as ${versionLabel(code)} (code ${code})`);
    if (dryRun) return;
    const prevDir = join(root, "target", `resign-prev-v${current!.version}`);
    const extracted = join(prevDir, "extracted");
    rmSync(prevDir, { recursive: true, force: true });
    mkdirSync(extracted, { recursive: true });
    sh(["gh", "release", "download", current!.tag, "-R", REPO, "-p", "openark-bundle-*.zip", "-D", prevDir, "--clobber"]);
    const prevZip = join(prevDir, `openark-bundle-v${current!.version}.zip`);
    if (!existsSync(prevZip)) throw new Error(`previous bundle zip not found in ${prevDir}`);
    sh(["powershell", "-NoProfile", "-Command", `Expand-Archive -Force -Path '${prevZip}' -DestinationPath '${extracted}'`]);
    const prevDll = join(extracted, `payload-v${current!.version}.dll`);
    if (!existsSync(prevDll)) throw new Error(`previous payload DLL not found at ${prevDll}`);
    rmSync(out, { recursive: true, force: true });
    mkdirSync(out, { recursive: true });
    await signLocal(prevDll);
    copyFileSync(join(extracted, "ark_symbols.bin"), join(out, "ark_symbols.bin"));
    copyFileSync(join(extracted, "d3d11.dll"), join(out, "d3d11.dll"));
    uploadBundle();
    return;
  }
  say(`   payload sources ${inputs} != ${current?.tag ?? "none"} (${current?.inputs ?? "unrecorded"}): building ${nextTag} (code ${code})`);
  if (dryRun) return;
  await stream(["cargo.exe", "build", "--release", "-p", "ark-render", "-p", "ark-loader", "--color", "never"], ark,
    /^\s*(Compiling (ark|game|helper)|Finished|error|warning)/);
  rmSync(out, { recursive: true, force: true });
  mkdirSync(out, { recursive: true });
  await signLocal(join(root, "target", "release", "ark_payload.dll"));
  // Symbols change whenever ShooterGame.exe changes AND whenever the payload starts calling
  // a new engine function, so they are re-exported from the PDB for every built payload.
  // (Copying the previous bundle's table once shipped new features with their names missing.)
  await exportSymbols(join(out, "ark_symbols.bin"));
  copyFileSync(join(root, "target", "release", "d3d11.dll"), join(out, "d3d11.dll"));
  uploadBundle();
});

if (dryRun) {
  say(`dry run: would release ${nextTag}. Nothing published.`);
  process.exit(0);
}

await stage("release", async () => {
  const dispatched = sh(["gh", "workflow", "run", "release.yml", "-R", REPO, "--ref", "main", "-f", `bump=${bump}`, "-f", "dry_run=false"]);
  const runId = dispatched.match(/actions\/runs\/(\d+)/)?.[1];
  if (!runId) throw new Error(`could not read the run id from: ${dispatched}`);
  say(`   https://github.com/${REPO}/actions/runs/${runId}`);
  // gh run watch exits when the run ends and prints step progress meanwhile.
  try {
    await stream(["gh", "run", "watch", runId, "-R", REPO, "--exit-status", "--interval", "10"], root, /✓|X |\*|completed|failed/);
  } catch {
    throw new Error(`release run failed:\n${sh(["gh", "run", "view", runId, "-R", REPO, "--log-failed"]).split("\n").slice(-25).join("\n")}`);
  }
});

const exeDir = join(root, "target", nextTag);
const exe = join(exeDir, "OpenARK.exe");
const exeSha = await stage("verify", () => {
  sh(["gh", "release", "download", nextTag, "-R", REPO, "-p", "OpenARK.exe", "-p", "OpenARK.exe.sha256", "-D", exeDir, "--clobber"]);
  const sha = createHash("sha256").update(readFileSync(exe)).digest("hex");
  const pinned = readFileSync(join(exeDir, "OpenARK.exe.sha256"), "utf8").split(/\s+/)[0];
  if (sha !== pinned) throw new Error(`checksum ${sha} != published ${pinned}`);
  const reported = sh([exe, "--version"]).replace(/^ark-patcher\s+/, "");
  if (reported !== nextTag) throw new Error(`exe reports ${reported}, expected ${nextTag}`);
  say(`   OpenARK.exe ${nextTag} sha ${sha.slice(0, 12)} ok`);
  return sha;
});

if (!has("--no-site")) {
  await stage("site", async () => {
    sh(["bun", "site/build.ts", exe, "--sha256", exeSha]);
    await stream(["bunx", "wrangler", "deploy", "--config", "site/wrangler.jsonc"], root, /Uploaded|Deployed|error/i);
    const live = (await (await fetch(`${SITE}/version.json`, { cache: "no-store" })).json()) as { tag: string; sha256: string };
    if (live.tag !== nextTag || live.sha256 !== exeSha) throw new Error(`site serves ${live.tag} ${live.sha256.slice(0, 12)}`);
    say(`   ${SITE} serves ${nextTag}`);
  });
}

say(`done: ${nextTag} published${has("--no-site") ? "" : " and live on the site"}. Stage timings: ${ledger}`);
