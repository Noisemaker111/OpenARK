import { expect, test } from "bun:test";
import { chmodSync, copyFileSync, existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

const BOX = join(import.meta.dir, "server-box.sh");
const SCORE = join(import.meta.dir, "..", "truth", "score.ts");

/** A copy of only the wrapper and scorer CLI: no recordings, pack, game files, weather-ready marker or git repo. */
function sandbox(options: { ready?: boolean; scoreExit?: number } = {}) {
  const tmp = mkdtempSync(join(tmpdir(), "server-box-"));
  const repo = join(tmp, "repo");
  const tools = join(repo, "tools");
  const truth = join(repo, "truth");
  const bin = join(tmp, "bin");
  const home = join(tmp, "home");
  const log = join(tmp, "calls.log");
  mkdirSync(tools, { recursive: true });
  mkdirSync(truth, { recursive: true });
  mkdirSync(bin, { recursive: true });
  mkdirSync(home, { recursive: true });
  copyFileSync(BOX, join(tools, "server-box.sh"));
  copyFileSync(SCORE, join(truth, "score.ts"));
  const writeTool = (name: string, body: string) => {
    writeFileSync(join(bin, name), `#!/bin/bash\n${body}\n`, { mode: 0o755 });
    chmodSync(join(bin, name), 0o755);
  };
  writeTool("bun", `printf 'bun' >> "${log}"
for a in "$@"; do printf '\\t%s' "$a" >> "${log}"; done
printf '\\n' >> "${log}"
if [ "$1" = "-e" ]; then
  case "$2" in
    *cliPreflight*) exec ${JSON.stringify(process.execPath)} "$@" ;;
  esac
fi
if [ "$1" = "tools/pack-store.ts" ] && [ "$2" = "ref" ]; then printf 'test-ref\\n'; exit 0; fi
if [ "$1" = "truth/score.ts" ]; then exit ${options.scoreExit ?? 0}; fi
echo "unexpected bun call: $*" >&2
exit 99
`);
  writeTool("blood", `printf 'blood' >> "${log}"\nfor a in "$@"; do printf '\\t%s' "$a" >> "${log}"; done\nprintf '\\n' >> "${log}"\nexit 0`);
  for (const tool of ["rustc", "curl", "git", "sudo", "sysctl"]) {
    writeTool(tool, `printf '${tool}' >> "${log}"\nfor a in "$@"; do printf '\\t%s' "$a" >> "${log}"; done\nprintf '\\n' >> "${log}"\nexit 97`);
  }
  if (options.ready) {
    mkdirSync(join(home, "ark-server"), { recursive: true });
    mkdirSync(join(home, ".local", "share", "OpenARK-accept"), { recursive: true });
    writeFileSync(join(home, ".local", "share", "OpenARK-accept", "box-ready"), "test-ref\n");
  }
  const run = (...args: string[]) => Bun.spawnSync(["bash", join(tools, "server-box.sh"), ...args], {
    cwd: tmp,
    env: { ...process.env, HOME: home, PATH: `${bin}:/usr/bin:/bin` },
    stdout: "pipe",
    stderr: "pipe",
  });
  const calls = () => (existsSync(log) ? readFileSync(log, "utf8").trim().split("\n").filter(Boolean) : []);
  return { tmp, home, calls, run };
}

test("server box wrapper answers help and rejects bad arguments before any setup", () => {
  for (const [args, expected, output] of [
    [["--help"], 0, "usage: bun truth/score.ts [options]"],
    [["-h"], 0, "--family <name>"],
    [["--bogus"], 2, "truth: unknown option: --bogus"],
    [["--base"], 2, "truth: --base needs a value"],
    [["--family", "walk", "--json"], 2, "truth: --family cannot be combined with --json, --base or --why"],
  ] as const) {
    const box = sandbox();
    try {
      const res = box.run(...args);
      expect(res.exitCode).toBe(expected);
      const out = `${res.stdout}${res.stderr}`.toString();
      expect(out).toContain(output);
      const calls = box.calls();
      expect(calls).toHaveLength(1);
      expect(calls[0]).toContain("cliPreflight");
      expect(existsSync(join(box.home, "ark-server"))).toBe(false);
      expect(existsSync(join(box.home, ".local"))).toBe(false);
      expect(existsSync(join(box.home, ".cache"))).toBe(false);
      expect(readdirSync(box.home).filter((name) => name !== ".bun")).toEqual([]);
      expect(readdirSync(join(box.tmp, "repo")).sort()).toEqual(["tools", "truth"]);
    } finally {
      rmSync(box.tmp, { recursive: true, force: true });
    }
  }
});

test("server box wrapper skips setup by its ready marker and forwards valid or no arguments with status", () => {
  for (const [args, scoreExit, expectedDispatch] of [
    [[], 0, "bun\ttruth/score.ts"],
    [["--json"], 7, "bun\ttruth/score.ts\t--json"],
    [["--family", "storage", "--server", "/tmp/my server"], 1, "bun\ttruth/score.ts\t--family\tstorage\t--server\t/tmp/my server"],
  ] as const) {
    const box = sandbox({ ready: true, scoreExit });
    try {
      const res = box.run(...args);
      expect(res.exitCode).toBe(scoreExit);
      const calls = box.calls().filter((line) => !line.includes("cliPreflight"));
      expect(calls).toEqual([
        "bun\ttools/pack-store.ts\tref",
        "blood\tpkg\tfetch",
        expectedDispatch,
      ]);
    } finally {
      rmSync(box.tmp, { recursive: true, force: true });
    }
  }
});
