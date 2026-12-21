// `openark ingame sim <scenario> [--testmap <name>] [-- <scenario args>]`: one server feature proven on the real server
// code. Builds this checkout's liblivemods.so and libmodharness.so on the test host (ARK_SSH_HOST, `vps build`), boots
// an isolated testmap from the TheIsland save with modharness as its livemods and this build chained behind it as
// liblivemods.real.so, checks the chain loaded exactly that file (the harness falls back to /srv/ark/bin/liblivemods.so
// otherwise, which would prove old code), runs `openark sim run <scenario> --json`, and takes the testmap down.
// Writes target/bench/<stamp>-ingame-sim-<scenario>/{result.json,journal.txt} so the harness copies them as captures.
import { spawnSync } from "node:child_process";
import { mkdirSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { ARK_BIN, shQuote, SSH_HOST, sshRun } from "../../ark-render/tools/lib/ssh.ts";
import { defaultWorkspace } from "../../ark-render/tools/vps/build.ts";
import { liveHosts, resolveHost } from "./proof.ts";

const root = resolve(import.meta.dir, "../..");
const openark = join(root, "tools", "openark.ts");

export async function simStep(args: string[]): Promise<number> {
  const live = liveHosts();
  if (live.includes(SSH_HOST) || live.includes(resolveHost(SSH_HOST))) {
    console.error(`refusing: ARK_SSH_HOST=${SSH_HOST} is the live game host`);
    return 2;
  }
  const dd = args.indexOf("--");
  const own = dd >= 0 ? args.slice(0, dd) : args;
  const extra = dd >= 0 ? args.slice(dd + 1) : [];
  const scenario = own.find((a, i) => !a.startsWith("--") && own[i - 1] !== "--testmap");
  if (!scenario) {
    console.error("usage: openark ingame sim <scenario> [--testmap <name>] [-- <scenario args>]");
    return 2;
  }
  const ti = own.indexOf("--testmap");
  const tm = ti >= 0 ? own[ti + 1]! : `ig-${scenario}`.slice(0, 24);
  const stamp = new Date().toISOString().replace(/[:.]/g, "-").slice(0, 19);
  const out = join(root, "target", "bench", `${stamp}-ingame-sim-${scenario}`);
  mkdirSync(out, { recursive: true });
  const t0 = Date.now();
  const say = (s: string) => console.log(`[ingame sim ${Math.round((Date.now() - t0) / 1000)}s] ${s}`);

  say(`building this checkout's livemods + modharness on ${SSH_HOST}`);
  const b = spawnSync(process.execPath, [openark, "vps", "build", "livemods", "modharness", "--fast"], { cwd: root, stdio: "inherit", env: process.env });
  if (b.status !== 0) {
    say(`build failed (exit ${b.status})`);
    return 1;
  }
  const ws = defaultWorkspace();
  const so = (name: string) => `${ws}/target/fast/lib${name}.so`;
  const ark = (...a: string[]) => [ARK_BIN, ...a].map(shQuote).join(" ");
  const dir = `/srv/ark/testmaps/${tm}`;
  const since = (await sshRun("date -u '+%Y-%m-%d %H:%M:%S'", { capture: true })).stdout.toString().trim();
  const sha = (await sshRun(`sha256sum ${shQuote(so("livemods"))} | cut -c1-64`, { capture: true })).stdout.toString().trim();
  say(`liblivemods.so sha256 ${sha.slice(0, 12)}; booting testmap ${tm} (TheIsland save, modharness)`);
  await sshRun(`${ark("testmap", "down", tm, "--force")} >/dev/null 2>&1 || true`);
  const up = await sshRun(
    `${ark("testmap", "up", tm, "--owner", "ingame", "--map", "TheIsland", "--supervised", "--livemods", so("modharness"), "--ttl", "3600", "--wait")} && cp ${shQuote(so("livemods"))} ${shQuote(`${dir}/liblivemods.real.so`)}`,
  );
  let code = up.status ?? 1;
  try {
    if (code !== 0) {
      say(`testmap ${tm} did not come up (exit ${code})`);
      return 1;
    }
    // The chain re-checks liblivemods.real.so every second; the journal says which file it loaded.
    const unit = `ark-test-${tm}`;
    const chained = (await sshRun(`for i in $(seq 1 60); do journalctl --user -u ${unit} --since ${shQuote(since)} --no-pager -o cat | grep -m1 -E 'chained livemods from .*/liblivemods[.]real[.]so' && exit 0; sleep 1; done; exit 1`, { capture: true })) as { status: number | null; stdout: string | Buffer };
    const chainLine = chained.stdout.toString().trim();
    say(chained.status === 0 ? `chain: ${chainLine}` : "chain: no journal line names liblivemods.real.so");
    say(`sim run ${scenario} --testmap ${tm}`);
    const r = spawnSync(process.execPath, [openark, "sim", "run", scenario, "--testmap", tm, "--json", ...extra], { cwd: root, encoding: "utf8", env: process.env, maxBuffer: 1 << 28 });
    process.stdout.write(r.stdout ?? "");
    process.stderr.write(r.stderr ?? "");
    writeFileSync(join(out, "result.json"), r.stdout ?? "");
    const journal = (await sshRun(`journalctl --user -u ${unit} --since ${shQuote(since)} --no-pager -o cat | grep -E 'livemods|modharness|map_social|shrink|craft' | tail -400`, { capture: true })).stdout.toString();
    writeFileSync(join(out, "journal.txt"), `${journal}\n`);
    writeFileSync(join(out, "build.txt"), `testmap ${tm} on ${SSH_HOST}\nliblivemods.so ${so("livemods")} sha256 ${sha}\nchain: ${chainLine || "(none)"}\n`);
    code = r.status ?? 1;
    if (chained.status !== 0) {
      say("FAILED: the testmap did not chain this build's liblivemods.so");
      code = 1;
    }
    say(code === 0 ? `ingame sim ${scenario}: passed` : `ingame sim ${scenario}: FAILED (exit ${code})`);
    return code;
  } finally {
    await sshRun(`${ark("testmap", "down", tm, "--force")} >/dev/null 2>&1 || true`);
  }
}
