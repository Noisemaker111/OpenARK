// `vps.ts reload-check <testmap> [--tools-only | --libs <host dir>] [ark reload-check flags...]`
//
// A server reload must be seamless for everyone on the map. This builds this checkout's `ark` +
// `arkswarm` (and both server libraries, unless --tools-only), then runs `ark reload-check` on the
// host: arkswarm bots join the --prod-gate --supervised testmap, play, and the libraries reload
// through `ark promote all --testmap` while they stay on. It fails when a bot is disconnected or
// waits longer than the budget (100 ms) for a server packet during the reload. Every run's output
// is kept under target/proof/.
//   --tools-only   reload the libraries the testmap runs now (measures its current host and gate)
//   --libs <dir>   reload a host dir holding libarkfix.so + liblivemods.so
import { mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { shQuote, sshRun, TARGET_DIR } from "../lib/ssh.ts";
import { buildGateTools, buildServerLibs } from "./live.ts";

export interface ReloadCheckArgs {
  testmap: string;
  toolsOnly: boolean;
  libs?: string;
  forward: string[];
}

export function parseReloadCheckArgs(args: string[]): ReloadCheckArgs {
  const [testmap, ...rest] = args;
  if (!testmap || testmap.startsWith("-")) throw new Error("usage: bun tools/vps.ts reload-check <testmap> [--tools-only | --libs <host dir>] [--bots N] [--baseline S] [--after S] [--budget-ms MS]");
  const out: ReloadCheckArgs = { testmap, toolsOnly: false, forward: [] };
  for (let i = 0; i < rest.length; i++) {
    const a = rest[i]!;
    if (a === "--tools-only") out.toolsOnly = true;
    else if (a === "--libs") out.libs = rest[++i];
    else out.forward.push(a);
  }
  if (out.toolsOnly && out.libs) throw new Error("--tools-only and --libs are exclusive");
  return out;
}

/** The host command: the checkout's `ark reload-check`, with the built libraries unless tools-only. */
export function reloadCheckCommand(ark: string, a: ReloadCheckArgs, libs?: { arkfix: string; livemods: string }): string {
  const lib = libs ? ["--arkfix", libs.arkfix, "--livemods", libs.livemods] : [];
  return `${[ark, "reload-check", a.testmap, ...lib, ...a.forward].map(shQuote).join(" ")} 2>&1`;
}

/** Runs `ark reload-check` on the host and keeps its output under target/proof/; the exit status. */
export async function runReloadCheck(ark: string, a: ReloadCheckArgs, libs: { arkfix: string; livemods: string } | undefined, say: (s: string) => void): Promise<number> {
  const cmd = reloadCheckCommand(ark, a, libs);
  say(`[vps] ${cmd}`);
  const r = await sshRun(cmd, { capture: true, onOutput: (c) => process.stdout.write(c) });
  const dir = join(TARGET_DIR, "proof");
  mkdirSync(dir, { recursive: true });
  const stamp = new Date().toISOString().replace(/[:.]/g, "-");
  const file = join(dir, `reload-check-${a.testmap}-${stamp}.txt`);
  writeFileSync(file, `$ ${cmd}\n${String(r.stdout)}\nexit ${r.status}\n`);
  say(`[vps] output kept in ${file}`);
  return r.status ?? 1;
}

export async function cmdReloadCheck(args: string[]): Promise<void> {
  const a = parseReloadCheckArgs(args);
  const say = (s: string) => console.log(s);
  let ark: string;
  let libs: { arkfix: string; livemods: string } | undefined;
  if (a.toolsOnly) {
    ark = (await buildGateTools(undefined, say)).ark;
  } else {
    const b = await buildServerLibs(a.libs, undefined, say);
    ark = b.ark;
    libs = { arkfix: b.arkfix, livemods: b.livemods };
  }
  process.exit(await runReloadCheck(ark, a, libs, say));
}
