#!/usr/bin/env bun
// One command from local main to a published, downloadable OpenARK.exe.
//
//   bun tools/openark.ts app-release [--bump patch|minor] [--dry-run] [--no-site]
//
// Stages (each timed into target/app-release-runs.jsonl and printed as it runs):
//   preflight  main clean and equal to origin/main, no ARK running, next tag
//   payload    reuse the current signed bundle when its inputs are unchanged; otherwise
//              build ark_payload.dll + d3d11.dll locally (cargo.exe, needs the PC), sign as
//              payload-v<N+1>, zip, upload as prerelease payload-v<N+1>, point repo vars at it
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

const REPO = "Noisemaker111/OpenARK";
const SITE = "https://openark.noisemakerjon.com";
const root = resolve(import.meta.dir, "..");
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

function currentBundle(): Bundle | null {
  const rows = JSON.parse(sh(["gh", "release", "list", "-R", REPO, "--limit", "100", "--json", "tagName"])) as { tagName: string }[];
  const tags = rows.map((r) => r.tagName).filter((t) => /^payload-v\d+$/.test(t));
  if (!tags.length) return null;
  const tag = tags.sort((a, b) => Number(b.slice(9)) - Number(a.slice(9)))[0]!;
  const rel = JSON.parse(sh(["gh", "release", "view", tag, "-R", REPO, "--json", "body,assets"])) as {
    body: string; assets: { name: string; url: string }[];
  };
  const zip = rel.assets.find((a) => a.name.endsWith(".zip"));
  if (!zip) return null;
  return { tag, version: Number(tag.slice(9)), url: zip.url, inputs: rel.body.match(/inputs: ([0-9a-f]{16})/)?.[1] ?? null };
}

const nextTag = await stage("preflight", () => {
  if (process.platform !== "win32") throw new Error("run on the Windows PC (payload build and exe proof need it)");
  if (sh(["tasklist", "/FI", "IMAGENAME eq ShooterGame.exe", "/NH"]).includes("ShooterGame.exe")) {
    throw new Error("ARK is running. Close it first.");
  }
  if (sh(["git", "status", "--porcelain"])) throw new Error("working tree is not clean");
  if (sh(["git", "branch", "--show-current"]) !== "main") throw new Error("switch to main");
  sh(["git", "fetch", "-q", "origin", "main", "--tags"]);
  const [ahead, behind] = sh(["git", "rev-list", "--left-right", "--count", "main...origin/main"]).split(/\s+/).map(Number);
  if (ahead || behind) throw new Error(`main is ${ahead} ahead / ${behind} behind origin; land it first (openark land)`);
  const plan = JSON.parse(sh(["bun", "tools/openark.ts", "release", "--bump", bump, "--dry-run", "--json"]));
  say(`   next tag ${plan.nextTag} (latest ${plan.latestTag ?? "none"}) at ${String(plan.headSha).slice(0, 7)}`);
  return plan.nextTag as string;
});

await stage("payload", async () => {
  const inputs = payloadInputsHash();
  const current = currentBundle();
  const vars = JSON.parse(sh(["gh", "variable", "list", "-R", REPO, "--json", "name,value"])) as { name: string; value: string }[];
  const varUrl = vars.find((v) => v.name === "OPENARK_BUNDLE_URL")?.value;
  if (current && current.inputs === inputs && varUrl === current.url) {
    say(`   payload sources unchanged (inputs ${inputs}): reusing ${current.tag}`);
    return;
  }
  const next = (current?.version ?? 0) + 1;
  say(`   payload sources ${inputs} != ${current?.tag ?? "none"} (${current?.inputs ?? "unrecorded"}): building payload-v${next}`);
  if (dryRun) return;
  const ark = join(root, "ark-render");
  await stream(["cargo.exe", "build", "--release", "-p", "ark-render", "-p", "ark-loader", "--color", "never"], ark,
    /^\s*(Compiling (ark|game|helper)|Finished|error|warning)/);
  const out = join(root, "installer", "target", `release-bundle-v${next}`);
  rmSync(out, { recursive: true, force: true });
  mkdirSync(out, { recursive: true });
  const note = sh(["git", "log", "-1", "--format=%s"]).replace(/"/g, "'").slice(0, 100);
  await stream(["bun", "tools/publish-client-dll.ts", "--sign-local", out, "--version", String(next), "--note", note,
    "--dll", "target/release/ark_payload.dll"], ark);
  // Symbols come from the previous bundle: they change only when ShooterGame.exe does.
  const prev = join(root, "installer", "target", `release-bundle-v${next - 1}`, "ark_symbols.bin");
  const symbols = existsSync(prev) ? prev : join(root, "installer", "target", "preview16", "ark_symbols.bin");
  if (!existsSync(symbols)) throw new Error(`missing ark_symbols.bin (looked in ${prev})`);
  copyFileSync(symbols, join(out, "ark_symbols.bin"));
  copyFileSync(join(ark, "target", "release", "d3d11.dll"), join(out, "d3d11.dll"));
  const zip = join(root, "installer", "target", `openark-bundle-v${next}.zip`);
  rmSync(zip, { force: true });
  const files = ["ark_symbols.bin", "d3d11.dll", `payload-v${next}.dll`, `payload-v${next}.manifest.json`];
  sh(["powershell", "-NoProfile", "-Command", `Compress-Archive -Path ${files.join(",")} -DestinationPath '${zip}'`], out);
  const sha = createHash("sha256").update(readFileSync(zip)).digest("hex");
  const tag = `payload-v${next}`;
  sh(["gh", "release", "create", tag, zip, "-R", REPO, "--target", "main", "--prerelease",
    "--title", `Signed ASE payload v${next} (release input)`,
    "--notes", `Pre-signed client bundle consumed by the Release workflow. Not an app release.\ninputs: ${inputs}\nsha256: ${sha}`]);
  const url = `https://github.com/${REPO}/releases/download/${tag}/openark-bundle-v${next}.zip`;
  sh(["gh", "variable", "set", "OPENARK_BUNDLE_URL", "-R", REPO, "--body", url]);
  sh(["gh", "variable", "set", "OPENARK_BUNDLE_SHA256", "-R", REPO, "--body", sha]);
  say(`   uploaded ${tag} (${sha.slice(0, 12)})`);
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

const exeDir = join(root, "installer", "target", nextTag);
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
