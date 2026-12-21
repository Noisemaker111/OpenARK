// `openark ingame server [--testmap <name>] [--bots N]`: the server lane proven on the test host (ARK_SSH_HOST). Builds this
// checkout's ark, arkswarm, libarkfix.so and liblivemods.so (through compute), boots an isolated --prod-gate --supervised
// testmap from the TheIsland save on those two libraries, then `ark reload-check`: arkswarm bots (real UDP clients) join and
// play while both libraries hot-swap in place the way a live reload does (`ark promote all --testmap`; same code, a new
// trailer). It fails when the testmap does not come up on them, or a bot is disconnected or goes without server packets
// past the budget. The testmap goes down after. The reload-check output is kept under target/proof/ (a capture).
import { ARK_BIN, shQuote, SSH_HOST, sshRun } from "../../ark-render/tools/lib/ssh.ts";
import { buildServerLibs } from "../../ark-render/tools/vps/live.ts";
import { runReloadCheck } from "../../ark-render/tools/vps/reload-check.ts";
import { liveHosts, resolveHost } from "./proof.ts";

/** The isolated testmap the reload runs on: the TheIsland save, the prod gate, supervised, on this tree's two libraries. */
export function testmapUpArgs(tm: string, libs: { arkfix: string; livemods: string }): string[] {
  return ["testmap", "up", tm, "--owner", "ingame", "--from-save", "TheIsland", "--prod-gate", "--supervised", "--arkfix", libs.arkfix, "--livemods", libs.livemods, "--force", "--wait"];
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
  const built = await buildServerLibs(undefined, undefined, say);
  say(`built this checkout's ark ${built.ark}, libarkfix.so ${built.arkfix}, liblivemods.so ${built.livemods}`);
  say(`booting isolated testmap ${tm} on ${SSH_HOST} (TheIsland save, prod gate, supervised, this tree's libraries)`);
  await sshRun(`${ark("testmap", "down", tm, "--purge", "--force")} >/dev/null 2>&1 || true`);
  const up = await sshRun([built.ark, ...testmapUpArgs(tm, built)].map(shQuote).join(" "));
  try {
    if ((up.status ?? 1) !== 0) {
      say(`testmap ${tm} did not come up on this tree's libraries (exit ${up.status})`);
      return 1;
    }
    say(`reload-check on ${tm}: both libraries hot-swap with ${bots} bots on`);
    const status = await runReloadCheck(built.ark, { testmap: tm, toolsOnly: false, forward: ["--bots", bots] }, built, say);
    say(status === 0 ? "ingame server: passed" : `ingame server: FAILED (reload-check exit ${status})`);
    return status;
  } finally {
    await sshRun(`${ark("testmap", "down", tm, "--purge", "--force")} >/dev/null 2>&1 || true`);
  }
}
