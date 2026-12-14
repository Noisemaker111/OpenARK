// `openark pkg`: ASE cooked packages through ark-package's `arkpkg` (module 2 of the native Rust
// server), built in this checkout's host workspace and run on the game host against its Content
// (137,104 packages, 22 GB; nothing is copied off the host).
//   openark pkg roundtrip|props|fields [<dir under Content>]  headers / tagged properties / class
//                                     definitions and bytecode written back byte for byte, and what fails
//   openark pkg show <file under Content>                    one package: tables, properties, fields
//   openark pkg defaults [--map TheIsland] [--keep]          class defaults: a fresh stock testmap (no mods,
//       default config, arkfix mask 0, this checkout's build) dumps every content default object it
//       loaded on its first game-mode tick, before livemods changes any (class-defaults.req, naming
//       every property the packages set), and arkpkg checks every package's decoded default object
//       against it; the dump is kept on the box
//   openark pkg defaults --dump <kept dump>                  the same check against a kept dump, no testmap
import { cargoEnv, collectFiles, defaultWorkspace, packWorkspaceFiles, syncPrelude } from "../ark-render/tools/vps/build.ts";
import { buildServerLibs } from "../ark-render/tools/vps/live.ts";
import { shQuote, sshRun } from "../ark-render/tools/lib/ssh.ts";
import { hex } from "./parity/cases.ts";
import { bootScript, bootVerdict, upWithMask } from "./parity/run.ts";

export const CONTENT = "/srv/ark/server/ShooterGame/Content";
/** `ark_contracts::class_defaults` (helpers/ark-contracts/src/class_defaults.rs); a test keeps them equal. */
export const CLASS_DEFAULTS_REQ = "class-defaults.req";
export const CLASS_DEFAULTS_TXT = "class-defaults.txt";
/** What arkfix logs once the dump is written (ark-render/crates/arkfix/src/class_defaults.rs). */
export const DUMP_LINE = "arkfix: class defaults: ";
/** Seconds the dump may take after the request (one game-thread pass over every default object). */
export const DUMP_WAIT_S = 600;

const t0 = performance.now();
const say = (msg: string) => console.log(`  [${Math.round((performance.now() - t0) / 1000)}s] ${msg}`);

function flag(args: string[], name: string, dflt: string): string {
  const i = args.indexOf(name);
  return i >= 0 && args[i + 1] ? args[i + 1]! : dflt;
}

/** A path under Content, refused when it would leave it. */
export function underContent(rel = ""): string {
  const parts = rel.replace(/\\/g, "/").split("/").filter((p) => p && p !== ".");
  if (parts.includes("..")) throw new Error(`${rel}: paths stay under Content`);
  return [CONTENT, ...parts].join("/");
}

/** Bash on the box: the dump request from the packages (`arkpkg defaults-request`: every default
 *  object and the properties its package sets), written whole to `pending`. */
export function requestScript(bin: string, pending: string): string {
  return `set -eu
nice -n 10 ${shQuote(bin)} defaults-request ${CONTENT} > ${shQuote(`${pending}.tmp`)}
mv ${shQuote(`${pending}.tmp`)} ${shQuote(pending)}
`;
}

/** Bash on the box, run straight after `ark testmap up`: puts the request in the new testmap's state
 *  dir while the server still loads, so arkfix answers it on the first game-mode tick, before
 *  livemods' first pass changes any default object (its build rules and wild level weights). */
export function placeScript(name: string, pending: string): string {
  const st = `/srv/ark/testmaps/${name}/state`;
  return `cp ${shQuote(pending)} ${st}/.${CLASS_DEFAULTS_REQ} && mv ${st}/.${CLASS_DEFAULTS_REQ} ${st}/${CLASS_DEFAULTS_REQ} && rm -f ${shQuote(pending)}`;
}

/** Bash on the box: waits (up to `secs`) for arkfix's line saying the dump is written, reading the
 *  testmap's journal from its start, and keeps a copy at `keep`; fails when the line never comes
 *  or the dump is empty. */
export function dumpWaitScript(name: string, keep: string, secs = DUMP_WAIT_S): string {
  const st = `/srv/ark/testmaps/${name}/state`;
  return `set -u
f=$(mktemp -u); mkfifo "$f"
timeout ${secs} journalctl --user -u ark-test-${name}.service -o cat -n all -f > "$f" 2>/dev/null & j=$!
grep -m1 -F -- ${shQuote(DUMP_LINE)} < "$f"; r=$?
kill $j 2>/dev/null; wait $j 2>/dev/null; rm -f "$f"
[ $r = 0 ] && [ -s ${st}/${CLASS_DEFAULTS_TXT} ] && cp ${st}/${CLASS_DEFAULTS_TXT} ${shQuote(keep)}
`;
}

/** Where `pkg defaults` keeps each map's last dump on the box (derived from game content: never in Git). */
export function keptDump(map: string): string {
  return `${pkgWorkspace().top}/class-defaults-${map}.txt`;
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

async function defaults(args: string[]): Promise<number> {
  const map = flag(args, "--map", "TheIsland");
  const name = `pkgdef-${Math.random().toString(36).slice(2, 8)}`;
  const bin = await arkpkg();
  const kept = flag(args, "--dump", "");
  if (kept) {
    say(`checking the kept dump ${kept} (no testmap)`);
    return (await remote(`nice -n 10 ${bin} defaults ${shQuote(kept)} ${CONTENT}`)).status;
  }
  say("building arkfix + livemods (release) on the box");
  const build = await buildServerLibs();
  const mask = hex(0n);
  const pending = `${pkgWorkspace().top}/class-defaults-${name}.req`;
  say("writing the request from the packages (every default object and the properties its package sets)");
  if ((await remote(requestScript(bin, pending))).status) throw new Error("arkpkg wrote no request");
  try {
    say(`starting ${name} (${map}, fresh world, no mods, default config, arkfix mask ${mask}: stock); the request is in place before its first game-mode tick`);
    const libs = `--arkfix ${shQuote(build.arkfix)} --livemods ${shQuote(build.livemods)}`;
    // No --from-save: a fresh world with no mods and default config (the live maps' mods change
    // vanilla default objects after load: StructuresPlus edits structures' placement flags).
    const up = upWithMask(name, `--owner pkg-defaults --map ${map} ${libs}`, mask);
    if ((await remote(`${up} && ${placeScript(name, pending)}`)).status) throw new Error(`${name} did not start`);
    const keep = keptDump(map);
    say(`waiting for ${name}'s dump on its first game-mode tick (up to ${DUMP_WAIT_S} s)`);
    if ((await remote(dumpWaitScript(name, keep))).status) throw new Error(`${name} wrote no class-defaults dump`);
    if ((await remote(`ark wait ${name} ready`)).status) throw new Error(`${name} never got ready`);
    const boot = bootVerdict((await remote(bootScript([name]), false)).out, [{ name, label: "stock", mask }], build.hashes);
    boot.lines.forEach(say);
    if (boot.errors.length) throw new Error(`${name} did not boot this checkout's build at mask ${mask}:\n  ${boot.errors.join("\n  ")}`);
    say(`kept the dump at ${keep} (openark pkg defaults --dump ${keep} checks it again without a testmap)`);
    return (await remote(`nice -n 10 ${bin} defaults ${shQuote(keep)} ${CONTENT}`)).status;
  } finally {
    await remote(`rm -f ${shQuote(pending)}`, false);
    if (args.includes("--keep")) say(`kept ${name}: ark testmap down ${name} --purge`);
    else await remote(`ark testmap down ${name} --purge`, false);
  }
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
    case "defaults":
      return defaults(rest);
  }
  console.error("usage: openark pkg roundtrip|props|fields [<dir under Content>] | show <file under Content> | defaults [--map TheIsland] [--keep] [--dump <kept dump>]");
  return 2;
}

if (import.meta.main) process.exitCode = await main(process.argv.slice(2));
