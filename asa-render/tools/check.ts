// check.ts — Repeatable offline verification runner for asa-render, run as parallel lanes: Rust workspace tests, asatool verify + lint (cvar & stream), Bun unit tests (FFI/CDP files in their own processes), `tsc --noEmit`, the repo-check gate (0 errors, 0 dumb waits, LF endings) and a stray-process check.
import { existsSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { exec, fresh, main, parallel, step, verify } from "../lib/run";

const BUN_TEST_CANDIDATES = [
  "tools/pulse.test.ts",
  "tools/rcon.test.ts",
  "tools/play.test.ts",
  "tools/manifest.test.ts",
  "tools/perf.test.ts",
  "tools/ship.test.ts",
  "tools/parity-oracle.test.ts",
  "tools/grind.test.ts",
  "tools/pack-live.test.ts",
  "tools/vps-asa.test.ts",
  "tools/usage.test.ts",
  "gcp-node/deploy.test.ts",
  "gcp-node/asa-server.test.ts",
  "../client/tools/depot-filter.test.ts",
  "client-seed/seed.test.ts",
  "client-seed/launch-mp-thin.test.ts",
];

// Run FFI, live HTTP server, and headless-Chrome CDP WebSocket tests in their own Bun process
// so Bun 1.4.3 Windows post-FFI/socket GC finalizers cannot segfault subsequent test files.
// Every test uses ephemeral ports and mkdtemp dirs, so all Bun processes run side by side.
const BUN_ISOLATED_TEST_CANDIDATES = [
  "lib/hidden-launch.test.ts",
  "tools/issues.test.ts",
  "tools/install-thin.test.ts",
  "client-seed/on-demand-cdn.test.ts",
];

function parseArgs(args: string[]) {
  let allowRunning = false;
  for (const a of args) {
    if (a === "--allow-running") allowRunning = true;
    else if (a === "--help" || a === "-h") {
      console.log("Usage: bun tools/check.ts [--allow-running]");
      process.exit(0);
    }
  }
  return { allowRunning };
}

async function listRunningAsaProcesses(): Promise<string[]> {
  if (process.platform !== "win32") return [];
  const res = await exec(["tasklist", "/FO", "CSV", "/NH"], { quiet: true });
  return res.out
    .split(/\r?\n/)
    .map((l) => /^"(ArkAscended[^"]*)","(\d+)"/i.exec(l.trim()))
    .filter((m): m is RegExpExecArray => m !== null)
    .map((m) => `${m[1].replace(/\.exe$/i, "")} (PID ${m[2]})`);
}

/** Nearest ancestor (incl. self) containing `.git`; `repo-check` requires the git root itself, and this cwd is the asa-render subdir. */
function gitRootDir(): string {
  let dir = process.cwd();
  for (;;) {
    if (existsSync(path.join(dir, ".git"))) return dir;
    const parent = path.dirname(dir);
    if (parent === dir) return process.cwd();
    dir = parent;
  }
}

/** `repo-check` lives in the 4th Wall tools; its JSON mode is the one source for doc drift, dumb waits and LF endings. */
function repoCheckArgv(): string[] | null {
  const mjs = path.join(os.homedir(), "4thwall", "tools", "repo-check.mjs");
  if (existsSync(mjs)) return [process.execPath, mjs];
  const bin = Bun.which("repo-check");
  return bin ? [bin] : null;
}

main("check", async (args) => {
  const cfg = parseArgs(args);
  const asatool = path.resolve("../target/release/asatool.exe");
  const serverExe =
    process.env.ASA_SERVER_EXE ??
    "C:\\Users\\Jk101\\asa-server\\server\\ShooterGame\\Binaries\\Win64\\ArkAscendedServer.exe";
  const clientExe =
    process.env.ASA_CLIENT_EXE ??
    "C:\\Program Files (x86)\\Steam\\steamapps\\common\\ARK Survival Ascended\\ShooterGame\\Binaries\\Win64\\ArkAscended.exe";
  const clientPak0Utoc =
    process.env.ASA_CLIENT_UTOC ??
    "C:\\Program Files (x86)\\Steam\\steamapps\\common\\ARK Survival Ascended\\ShooterGame\\Content\\Paks\\pakchunk0-Windows.utoc";
  const clientPak99Utoc = path.join(path.dirname(clientPak0Utoc), "pakchunk99-Windows.utoc");
  const tsc = path.resolve("node_modules/typescript/bin/tsc");

  // tsc comes from the repo's devDependencies (package.json + bun.lock); install once, ~2 s.
  if (!existsSync(tsc) || !existsSync(path.resolve("node_modules/@types/bun"))) {
    await step("bun-install (dev types)", () => exec(["bun", "install", "--frozen-lockfile"], { quiet: true }));
  }

  const lanes: Record<string, () => unknown> = {
    // `asa-loader`'s Windows hot-reload integration test loads a pre-built `asa_payload.dll`
    // (it does not depend on the `asa-payload` crate), so build it once before the workspace tests
    // or a fresh worktree fails with "asa_payload.dll not built yet".
    "cargo-test-workspace": async () => {
      await step("build-asa-payload", () => exec(["cargo", "build", "-p", "asa-payload"], { quiet: true }));
      await exec(["cargo", "test", "--workspace"], { quiet: true });
    },

    asatool: async () => {
      if (fresh(asatool, "../games/ascended/asatool/src", "../games/ascended/asatool/Cargo.toml", "../games/ascended/asa-abi/src") !== true) {
        await step("build-asatool-release", () => exec(["cargo", "build", "--release", "-p", "asatool", "--manifest-path", "../Cargo.toml"], { quiet: true }));
      }
      await step("asatool-verify-server", async () => {
        if (!existsSync(serverExe)) return console.log(`  skip: ArkAscendedServer.exe not found at ${serverExe}`);
        await exec([asatool, "verify", "server"], { quiet: true });
      });
      await step("asatool-lint-cvar", async () => {
        const tablePath = path.resolve("../client/crates/asa-client-prof/src/hooks.rs");
        if (!existsSync(clientExe) || !existsSync(tablePath)) {
          return console.log(`  skip: client exe or hooks.rs not found (${clientExe})`);
        }
        await exec([asatool, "lint", "cvar", "client", "--table", tablePath], { quiet: true });
      });
      await step("asatool-lint-stream", async () => {
        if (!existsSync(clientPak0Utoc) || !existsSync(clientPak99Utoc)) {
          return console.log(`  skip: client .utoc files not found (${clientPak0Utoc})`);
        }
        await exec([asatool, "lint", "stream"], { quiet: true });
      });
    },

    "tsc-noEmit": () => exec(["bun", tsc, "--noEmit", "-p", "."], { quiet: true }),

    "repo-check-gate": async () => {
      const argv = repoCheckArgv();
      if (!argv) return console.log("  skip: repo-check not installed (~/4thwall/tools/repo-check.mjs)");
      const res = await exec([...argv, "--json", "--no-lost-work", gitRootDir()], { quiet: true, ok: [0, 1] });
      const r = JSON.parse(res.out.slice(res.out.indexOf("{"))) as { errors: string[]; warnings: string[]; dumbWaits: number };
      const gated = r.warnings.filter((w) => w.startsWith("no LF line endings") || w.startsWith("dumb wait"));
      const bad = [...r.errors, ...gated];
      if (r.dumbWaits > 0 && !gated.some((w) => w.startsWith("dumb wait"))) bad.push(`${r.dumbWaits} dumb waits (run repo-check .)`);
      if (bad.length > 0) throw new Error(`repo-check gate:\n  ${bad.join("\n  ")}`);
    },
  };

  const shared = BUN_TEST_CANDIDATES.filter((p) => existsSync(path.resolve(p)));
  if (shared.length > 0) lanes["bun-tests"] = () => exec(["bun", "test", ...shared], { quiet: true });
  for (const f of BUN_ISOLATED_TEST_CANDIDATES.filter((p) => existsSync(path.resolve(p)))) {
    if (path.basename(f) === "install-thin.test.ts") {
      // Its loopback E2E tests drive the real ark-modsync.exe (skipIf when absent, pack-live
      // precedent); build the release exe once here so a fresh worktree exercises them under check.
      lanes[`bun-test ${path.basename(f)}`] = async () => {
        if (!existsSync(path.resolve("target/release/ark-modsync.exe"))) {
          await step("build-ark-modsync-release", () =>
            exec(["cargo", "build", "--release", "-p", "ark-modsync"], { quiet: true }),
          );
        }
        await exec(["bun", "test", f], { quiet: true });
      };
    } else {
      lanes[`bun-test ${path.basename(f)}`] = () => exec(["bun", "test", f], { quiet: true });
    }
  }

  lanes["process-check"] = async () => {
    const running = await listRunningAsaProcesses();
    if (running.length === 0) console.log("  no ArkAscended* processes running");
    else if (cfg.allowRunning) console.log(`  info (--allow-running): ${running.join(", ")}`);
    else console.log(`  WARN: running ASA process(es) detected: ${running.join(", ")} (non-fatal; pass --allow-running to silence)`);
  };

  await parallel(lanes);

  await verify("all check lanes passed", () => true);
});
