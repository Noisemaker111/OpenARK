#!/usr/bin/env bun
// One command from local main to players: a payload-only fix (~40 s) or a new OpenARK.exe.
//
//   bun tools/openark.ts app-release [--bump patch|minor] [--full] [--dry-run] [--local] [--no-site]
//
// Mode (decided in preflight, printed with the reason):
//   payload-only  nothing in EXE_INPUTS changed since the latest vX.Y.Z tag. Builds and signs the
//                 payload, publishes the `payload-vX.Y.Z` prerelease (zip + the three plain files
//                 the app's Update downloads, notes `channel: payload-only` + `min_app: <latest exe
//                 release>`), tags vX.Y.Z, verifies the published manifest. No CI, no exe, no site.
//                 Players press Update; a running ARK swaps it live (installer/src/payload_release.rs).
//   full          EXE_INPUTS changed (or --full): the payload stage as below, then release.yml
//                 builds/publishes OpenARK.exe, verify, site.
//
// Stages (each timed into target/app-release-runs.jsonl and printed as it runs):
//   preflight  main clean and equal to origin/main, next tag, mode
//   payload    one version everywhere: the bundle is signed with code(nextTag)
//              (v0.1.1 -> 1001, tools/release-version.ts). Unchanged payload sources ->
//              re-sign the previous bundle's DLL bytes at the new code (no rebuild, ~1 s);
//              changed -> build ark_payload.dll + d3d11.dll locally (cargo.exe, needs the PC)
//              and sign fresh. Prerelease tag is payload-vX.Y.Z while files on disk keep the
//              code (payload-v1001.dll, loader-compatible).
//   tag        payload-only: push vX.Y.Z so the next release moves past it
//   release    full: dispatch release.yml (CI builds OpenARK.exe with OPENARK_RELEASE_TAG, proves
//              it, tags vX.Y.Z, publishes) and follow that exact run until it ends
//   verify     full: download OpenARK.exe, check checksum and `--version` == tag.
//              payload-only: download the published manifest, check digest + version code
//   site       full: stage site/ from that exact exe, deploy, read back live version.json
//
// --dry-run prints the plan and publishes nothing. --local also builds, signs and zips the
// payload into target/ (real timings, no upload) so the build path is measurable off main.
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
/** A change under any of these needs a new OpenARK.exe: the installer itself, the contracts it
 *  shares with the payload (helpers), the d3d11.dll loader it embeds, the site and the workflow
 *  that builds it. Everything else that changes only the payload ships payload-only. */
const EXE_INPUTS = [
  "installer",
  "helpers",
  "ark-render/crates/ark-loader",
  "ark-render/crates/ark-loader-abi",
  "site",
  ".github/workflows/release.yml",
];
/** Release-notes markers the app reads (installer/src/payload_release.rs CHANNEL_LINE, `min_app:`). */
const CHANNEL_LINE = "channel: payload-only";

const args = process.argv.slice(2);
if (args.includes("-h") || args.includes("--help")) {
  console.log("usage: openark app-release [--bump patch|minor] [--full] [--dry-run] [--local] [--no-site]");
  process.exit(0);
}
const has = (f: string) => args.includes(f);
const bump = args[args.indexOf("--bump") + 1] && has("--bump") ? args[args.indexOf("--bump") + 1]! : "patch";
if (bump !== "patch" && bump !== "minor") throw new Error("--bump patch|minor");
const local = has("--local");
const dryRun = has("--dry-run") || local;

const run = new Date().toISOString().replace(/[:.]/g, "-");
const ledger = join(root, "target", "app-release-runs.jsonl");
mkdirSync(join(root, "target"), { recursive: true });
const t0 = performance.now();
const say = (s: string) => console.log(`[${((performance.now() - t0) / 1000).toFixed(1).padStart(6)}s] ${s}`);
let mode = "full" as "payload-only" | "full";

async function stage<T>(name: string, fn: () => Promise<T> | T): Promise<T> {
  const start = performance.now();
  say(`── ${name}`);
  const record = (ok: boolean) => {
    const ms = Math.round(performance.now() - start);
    appendFileSync(ledger, JSON.stringify({ run, stage: name, ms, ok, mode, ...(local ? { local } : {}) }) + "\n");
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

/** `sh` without blocking, so independent gh/git queries overlap. */
async function shAsync(cmd: string[], cwd = root): Promise<string> {
  const p = Bun.spawn(cmd, { cwd, stdout: "pipe", stderr: "pipe" });
  const [out, err, code] = await Promise.all([new Response(p.stdout).text(), new Response(p.stderr).text(), p.exited]);
  if (code !== 0) throw new Error(`${cmd.join(" ")} failed (${code}):\n${(out + err).trim().split("\n").slice(-15).join("\n")}`);
  return out.trim();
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

/** Times one step inside a stage (printed; the stage total goes to the ledger). */
async function step<T>(name: string, fn: () => Promise<T> | T): Promise<T> {
  const s = performance.now();
  const r = await fn();
  say(`   · ${name} ${((performance.now() - s) / 1000).toFixed(1)}s`);
  return r;
}

function payloadInputsHash(): string {
  const ids = PAYLOAD_INPUTS.map((p) => `${p}:${sh(["git", "rev-parse", `HEAD:${p}`])}`);
  return createHash("sha256").update(ids.join("\n")).digest("hex").slice(0, 16);
}

/** EXE_INPUTS paths changed between `tag` and HEAD (empty = payload-only is safe). */
function exeInputsChanged(tag: string, cwd = root): string[] {
  const out = Bun.spawnSync(["git", "diff", "--name-only", tag, "HEAD", "--", ...EXE_INPUTS], { cwd, stdout: "pipe", stderr: "pipe" });
  if (out.exitCode !== 0) throw new Error(`git diff ${tag}..HEAD failed: ${out.stderr.toString().trim()}`);
  return out.stdout.toString().split("\n").map((l) => l.trim()).filter(Boolean);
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

const plan = await stage("preflight", async () => {
  if (process.platform !== "win32") throw new Error("run on the Windows PC (payload build and exe proof need it)");
  // An open ARK never blocks a release (Jon, 2026-12-13): nothing here touches the installed game.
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
  const p = JSON.parse(sh(["bun", "tools/openark.ts", "release", "--bump", bump, "--dry-run", "--json"]));
  const latest = p.latestTag as string | null;
  say(`   next tag ${p.nextTag} (latest ${latest ?? "none"}) at ${String(p.headSha).slice(0, 7)}`);
  const changed = latest ? exeInputsChanged(latest) : ["(no earlier release)"];
  mode = has("--full") || changed.length ? "full" : "payload-only";
  say(`   mode ${mode}: ${has("--full") ? "--full" : changed.length
    ? `${changed.length} app file(s) changed since ${latest}, e.g. ${changed.slice(0, 3).join(", ")}`
    : `no app files changed since ${latest}`}`);
  let minApp = latest ?? "";
  if (mode === "payload-only") {
    // The exe release whose installer/helpers this payload matches: the newest published one.
    try {
      minApp = sh(["gh", "release", "list", "-R", REPO, "--exclude-pre-releases", "--limit", "1", "--json", "tagName", "--jq", ".[0].tagName"]);
    } catch (e) {
      if (!dryRun) throw e;
    }
    say(`   players need OpenARK ${minApp} or newer for this payload (older apps get the exe update first)`);
  }
  return { nextTag: p.nextTag as string, minApp };
});
const nextTag = plan.nextTag;
const code = versionCode(nextTag);
const bundleTag = `payload-${nextTag}`;
const ark = join(root, "ark-render");
const out = join(root, "target", `release-bundle-v${code}`);
const zip = join(root, "target", `openark-bundle-v${code}.zip`);
const BUNDLE_FILES = ["ark_symbols.bin", "d3d11.dll", `payload-v${code}.dll`, `payload-v${code}.manifest.json`];

await stage("payload", async () => {
  const inputs = payloadInputsHash();
  // Independent lookups overlap; a payload-only build starts at once (it always rebuilds).
  const build = mode === "payload-only" && (local || !dryRun) ? buildFresh() : null;
  const [current, vars] = await Promise.all([
    currentBundle().catch((e) => { if (dryRun) return null; throw e; }),
    shAsync(["gh", "variable", "list", "-R", REPO, "--json", "name,value"])
      .then((v) => JSON.parse(v) as { name: string; value: string }[])
      .catch((e) => { if (dryRun) return []; throw e; }),
  ]);
  const varUrl = vars.find((v) => v.name === "OPENARK_BUNDLE_URL")?.value;
  // One version everywhere: this release's payload is signed with code(nextTag).
  say(`   payload ${nextTag} (code ${code})`);
  const sourcesSame = Boolean(current && current.inputs === inputs);
  if (mode === "payload-only" && sourcesSame) {
    await build;
    throw new Error(`nothing to ship: payload sources (${inputs}) and app sources are unchanged since ${current!.tag}`);
  }
  const unchanged = sourcesSame && varUrl === current!.url;
  if (unchanged && current!.version === code) {
    say(`   payload sources unchanged (inputs ${inputs}): reusing ${current!.tag}`);
    return;
  }
  const note = sh(["git", "log", "-1", "--format=%s"]).replace(/"/g, "'").slice(0, 100);
  const uploadBundle = async () => {
    rmSync(zip, { force: true });
    sh(["powershell", "-NoProfile", "-Command", `Compress-Archive -Path ${BUNDLE_FILES.join(",")} -DestinationPath '${zip}'`], out);
    const sha = createHash("sha256").update(readFileSync(zip)).digest("hex");
    if (dryRun) {
      say(`   local: ${zip} (${sha.slice(0, 12)}); nothing uploaded`);
      return;
    }
    const notes = [
      mode === "payload-only" ? "Signed game payload; installs from the app's Update, live in a running ARK." : "Pre-signed client bundle consumed by the Release workflow. Not an app release.",
      ...(mode === "payload-only" ? [CHANNEL_LINE, `min_app: ${plan.minApp}`] : []),
      `inputs: ${inputs}`,
      `sha256: ${sha}`,
    ].join("\n");
    // The zip feeds release.yml; the plain files feed the app's payload-only Update.
    const plain = ["ark_symbols.bin", `payload-v${code}.dll`, `payload-v${code}.manifest.json`].map((f) => join(out, f));
    await step("upload", () => shAsync(["gh", "release", "create", bundleTag, zip, ...plain, "-R", REPO, "--target", "main", "--prerelease",
      "--title", `Signed ASE payload ${nextTag}${mode === "payload-only" ? " (payload-only update)" : " (release input)"}`, "--notes", notes]));
    const url = `https://github.com/${REPO}/releases/download/${bundleTag}/openark-bundle-v${code}.zip`;
    await Promise.all([
      shAsync(["gh", "variable", "set", "OPENARK_BUNDLE_URL", "-R", REPO, "--body", url]),
      shAsync(["gh", "variable", "set", "OPENARK_BUNDLE_SHA256", "-R", REPO, "--body", sha]),
    ]);
    say(`   uploaded ${bundleTag} (${sha.slice(0, 12)})`);
  };
  if (unchanged) {
    // Sources unchanged: the DLL bytes are identical, only the signed version code moves
    // to this release's tag. Re-sign the previous bundle's DLL (~1 s, no rebuild).
    say(`   payload sources unchanged (inputs ${inputs}): re-signing ${current!.tag} DLL bytes as ${versionLabel(code)} (code ${code})`);
    if (dryRun && !local) return;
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
    await signLocal(prevDll, note);
    copyFileSync(join(extracted, "ark_symbols.bin"), join(out, "ark_symbols.bin"));
    copyFileSync(join(extracted, "d3d11.dll"), join(out, "d3d11.dll"));
    await uploadBundle();
    return;
  }
  say(`   payload sources ${inputs} != ${current?.tag ?? "none"} (${current?.inputs ?? "unrecorded"}): building ${nextTag} (code ${code})`);
  if (dryRun && !local) return;
  await (build ?? buildFresh());
  rmSync(out, { recursive: true, force: true });
  mkdirSync(out, { recursive: true });
  await step("sign", () => signLocal(join(root, "target", "release", "ark_payload.dll"), note));
  // Symbols change whenever ShooterGame.exe changes AND whenever the payload starts calling
  // a new engine function, so they are re-exported from the PDB for every built payload.
  // (Copying the previous bundle's table once shipped new features with their names missing.)
  await step("symbols", () => exportSymbols(join(out, "ark_symbols.bin")));
  copyFileSync(join(root, "target", "release", "d3d11.dll"), join(out, "d3d11.dll"));
  await uploadBundle();
});

function buildFresh(): Promise<void> {
  return step("cargo build", () => stream(["cargo.exe", "build", "--release", "-p", "ark-render", "-p", "ark-loader", "--color", "never"], ark,
    /^\s*(Compiling (ark|game|helper)|Finished|error|warning)/));
}

function signLocal(dll: string, note: string): Promise<void> {
  return stream(["bun", "tools/publish-client-dll.ts", "--sign-local", out, "--tag", nextTag, "--note", note, "--dll", dll], ark);
}

if (dryRun) {
  say(`${local ? "local" : "dry"} run: would release ${nextTag} (${mode}). Nothing published.`);
  process.exit(0);
}

if (mode === "payload-only") {
  await stage("tag", () => {
    // Same commit the prerelease points at; the next release computes its tag past this one.
    sh(["git", "tag", nextTag, "HEAD"]);
    sh(["git", "push", "-q", "origin", nextTag]);
    say(`   pushed ${nextTag}`);
  });
  await stage("verify", async () => {
    // What the app sees: the release list entry, the pinned digest, the signed version code.
    const rel = JSON.parse(sh(["gh", "api", `repos/${REPO}/releases/tags/${bundleTag}`])) as {
      body: string; assets: { name: string; digest?: string; browser_download_url: string }[];
    };
    if (!rel.body.split("\n").some((l) => l.trim() === CHANNEL_LINE)) throw new Error(`${bundleTag} notes lack '${CHANNEL_LINE}'`);
    for (const name of ["ark_symbols.bin", `payload-v${code}.dll`]) {
      if (!rel.assets.find((a) => a.name === name)?.digest?.startsWith("sha256:")) throw new Error(`${bundleTag} ${name} has no sha256 digest`);
    }
    const m = rel.assets.find((a) => a.name === `payload-v${code}.manifest.json`);
    if (!m?.digest) throw new Error(`${bundleTag} manifest asset missing`);
    const bytes = new Uint8Array(await (await fetch(m.browser_download_url)).arrayBuffer());
    if (`sha256:${createHash("sha256").update(bytes).digest("hex")}` !== m.digest) throw new Error("manifest digest mismatch");
    const version = JSON.parse(new TextDecoder().decode(bytes)).version;
    if (version !== code) throw new Error(`published manifest version ${version} != ${code}`);
    say(`   ${bundleTag}: manifest v${code}, digests pinned; players on ${plan.minApp}+ get it from Update`);
  });
  say(`done: ${nextTag} payload-only published (no exe, no site). Stage timings: ${ledger}`);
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
