// `openark pkg`: ASE cooked packages through ark-package's `arkpkg` (module 2 of the native Rust
// server), built in this checkout's host workspace and run on the game host against its Content
// (137,104 packages, 22 GB; nothing is copied off the host).
//   openark pkg roundtrip|props|fields [<dir under Content>]  headers / tagged properties / class
//                                     definitions and bytecode written back byte for byte, and what fails
//   openark pkg show <file under Content>                    one package: tables, properties, fields
import { cargoEnv, collectFiles, defaultWorkspace, packWorkspaceFiles, syncPrelude } from "../ark-render/tools/vps/build.ts";
import { shQuote, sshRun } from "../ark-render/tools/lib/ssh.ts";

export const CONTENT = "/srv/ark/server/ShooterGame/Content";

const t0 = performance.now();
const say = (msg: string) => console.log(`  [${Math.round((performance.now() - t0) / 1000)}s] ${msg}`);

/** A path under Content, refused when it would leave it. */
export function underContent(rel = ""): string {
  const parts = rel.replace(/\\/g, "/").split("/").filter((p) => p && p !== ".");
  if (parts.includes("..")) throw new Error(`${rel}: paths stay under Content`);
  return [CONTENT, ...parts].join("/");
}

async function remote(cmd: string, echo = true): Promise<{ status: number; out: string }> {
  const r = await sshRun(`bash -c ${shQuote(cmd)} 2>&1`, { capture: true, onOutput: echo ? (c) => process.stdout.write(c) : undefined });
  return { status: r.status ?? 1, out: String(r.stdout) };
}

/** The repo-root crates arkpkg is built from (ark-package and its path deps). `vps build` only knows
 *  ark-render members and what they reach, so these build in their own box workspace instead. */
export const PKG_PATHS = ["../games/evolved/ark-package", "../games/evolved/ue-archive", "../helpers/ark-contracts", "../Cargo.lock"] as const;

/** This checkout's box workspace for arkpkg. Like `liveWorkspace` it mirrors the repo: the synced
 *  crates sit at their repo paths under `top`, whose root manifest the sync generates from the crates
 *  present (so `[lints] workspace = true` and the path deps resolve), and cargo runs in `top`. */
export function pkgWorkspace(): { top: string; ws: string } {
  const top = `${defaultWorkspace("")}-pkg`;
  return { top, ws: `${top}/ark-render` };
}

/** Bash that syncs the packed crates into the pkg workspace and builds arkpkg (release); the last
 *  line is `ARKPKG <path>`. The old binary goes first, so a failed build never hands back a stale one. */
export function arkpkgScript(): string {
  const { top, ws } = pkgWorkspace();
  return `mkdir -p ${shQuote(top)} && touch ${shQuote(`${top}/.last-used`)}
${syncPrelude(ws, [], "pkg")}
cd ${shQuote(top)}
rm -f target/release/arkpkg
if ! ( ${cargoEnv({ framePointers: false }, "release", top)} nice -n 5 cargo build --release -p ark-package ) > pkg-build.log 2>&1; then tail -30 pkg-build.log; exit 1; fi
echo "ARKPKG ${top}/target/release/arkpkg"
`;
}

/** arkpkg built (release) on the box from this checkout. */
async function arkpkg(): Promise<string> {
  say("building ark-package (release) on the box");
  const files: string[] = [];
  for (const p of PKG_PATHS) collectFiles(p, files);
  const r = await sshRun(`bash -c ${shQuote(arkpkgScript())} 2>&1`, { input: packWorkspaceFiles(files).buf, capture: true });
  const out = String(r.stdout);
  const bin = out.match(/^ARKPKG (\S+)$/m)?.[1];
  if (r.status !== 0 || !bin) throw new Error(`building ark-package on the box failed (exit ${r.status}):\n${out.trim().split("\n").slice(-25).join("\n")}`);
  return bin;
}

async function main(args: string[]): Promise<number> {
  const [verb, ...rest] = args;
  switch (verb) {
    case "roundtrip":
    case "props":
    case "fields":
      return (await remote(`nice -n 10 ${await arkpkg()} ${verb} ${shQuote(underContent(rest[0]))}`)).status;
    case "show":
      if (!rest[0]) break;
      return (await remote(`${await arkpkg()} show ${shQuote(underContent(rest[0]))}`)).status;
  }
  console.error("usage: openark pkg roundtrip|props|fields [<dir under Content>] | show <file under Content>");
  return 2;
}

if (import.meta.main) process.exitCode = await main(process.argv.slice(2));
