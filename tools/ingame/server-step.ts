// `openark ingame server [--testmap <name>] [--bots N]`: the server lane proven on the test host (ARK_SSH_HOST). Boots an
// isolated --prod-gate --supervised testmap from the TheIsland save, then `openark vps reload-check`: this checkout's ark,
// arkswarm, libarkfix.so and liblivemods.so built (through compute), arkswarm bots (real UDP clients) join and play, and
// both libraries hot-swap in place the way a live reload does (`ark promote all --testmap`). It fails when a bot is
// disconnected or goes without server packets past the budget. The testmap goes down after. The reload-check output is
// kept under target/proof/, which the harness copies as a capture.
import { spawnSync } from "node:child_process";
import { join, resolve } from "node:path";
import { ARK_BIN, shQuote, SSH_HOST, sshRun } from "../../ark-render/tools/lib/ssh.ts";
import { liveHosts, resolveHost } from "./proof.ts";

const root = resolve(import.meta.dir, "../..");

export function testmapUpArgs(tm: string): string[] {
  return ["testmap", "up", tm, "--owner", "ingame", "--from-save", "TheIsland", "--prod-gate", "--supervised", "--force", "--wait"];
}

export async function serverStep(args: string[]): Promise<number> {
  const live = liveHosts();
  if (live.includes(SSH_HOST) || live.includes(resolveHost(SSH_HOST))) {
    console.error(`refusing: ARK_SSH_HOST=${SSH_HOST} is the live game host`);
    return 2;
  }
  const opt = (f: string) => (args.indexOf(f) >= 0 ? args[args.indexOf(f) + 1] : undefined);
  const tm = opt("--testmap") ?? "ig-server";
  const bots = opt("--bots") ?? "4";
  const ark = (...a: string[]) => [ARK_BIN, ...a].map(shQuote).join(" ");
  const t0 = Date.now();
  const say = (s: string) => console.log(`[ingame server ${Math.round((Date.now() - t0) / 1000)}s] ${s}`);
  say(`booting isolated testmap ${tm} on ${SSH_HOST} (TheIsland save, prod gate, supervised)`);
  await sshRun(`${ark("testmap", "down", tm, "--purge", "--force")} >/dev/null 2>&1 || true`);
  const up = await sshRun(ark(...testmapUpArgs(tm)));
  try {
    if ((up.status ?? 1) !== 0) {
      say(`testmap ${tm} did not come up (exit ${up.status})`);
      return 1;
    }
    say(`reload-check on ${tm}: this checkout's ark, arkswarm and both server libraries, ${bots} bots`);
    const r = spawnSync(process.execPath, [join(root, "tools", "openark.ts"), "vps", "reload-check", tm, "--bots", bots], { cwd: root, stdio: "inherit", env: process.env });
    say(r.status === 0 ? "ingame server: passed" : `ingame server: FAILED (reload-check exit ${r.status})`);
    return r.status ?? 1;
  } finally {
    await sshRun(`${ark("testmap", "down", tm, "--purge", "--force")} >/dev/null 2>&1 || true`);
  }
}
