// check.ts — Repeatable offline verification runner for asa-render: Rust workspace tests, asatool verify + lint (cvar & stream), Bun unit tests, and stray process check.
import { existsSync } from "node:fs";
import path from "node:path";
import { exec, fresh, main, step, verify } from "../lib/run";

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
  "gcp-node/deploy.test.ts",
  "gcp-node/asa-server.test.ts",
  "client/tools/depot-filter.test.ts",
  "client-seed/seed.test.ts",
  "client-seed/launch-mp-thin.test.ts",
];

// Run FFI, live HTTP server, and headless-Chrome CDP WebSocket tests in their own Bun process
// so Bun 1.4.3 Windows post-FFI/socket GC finalizers cannot segfault subsequent test files.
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
  const res = await exec(
    [
      "powershell",
      "-NoProfile",
      "-NonInteractive",
      "-Command",
      "Get-Process -Name 'ArkAscended*' -ErrorAction SilentlyContinue | ForEach-Object { \"$($_.ProcessName) (PID $($_.Id))\" }",
    ],
    { quiet: true, ok: [0, 1] },
  );
  return res.out
    .split(/\r?\n/)
    .map((l) => l.trim())
    .filter(Boolean);
}

main("check", async (args) => {
  const cfg = parseArgs(args);
  const asatool = path.resolve("target/release/asatool.exe");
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

  let cargoOk = false;
  let verifyOk = false;
  let lintCvarOk = false;
  let lintStreamOk = false;
  let bunOk = false;

  await step("cargo-test-workspace", async () => {
    await exec(["cargo", "test", "--workspace"]);
    cargoOk = true;
  });

  if (fresh(asatool, "crates/asatool/src", "crates/asatool/Cargo.toml", "crates/asa-abi/src") !== true) {
    await step("build-asatool-release", async () => {
      await exec(["cargo", "build", "--release", "-p", "asatool"]);
    });
  }

  await step("asatool-verify-server", async () => {
    if (!existsSync(serverExe)) {
      console.log(`  skip: ArkAscendedServer.exe not found at ${serverExe}`);
      verifyOk = true;
      return;
    }
    await exec([asatool, "verify", "server"]);
    verifyOk = true;
  });

  await step("asatool-lint-cvar", async () => {
    const tablePath = path.resolve("client/crates/asa-client-prof/src/hooks.rs");
    if (!existsSync(clientExe) || !existsSync(tablePath)) {
      console.log(`  skip: client exe or hooks.rs not found (${clientExe})`);
      lintCvarOk = true;
      return;
    }
    await exec([asatool, "lint", "cvar", "client", "--table", tablePath]);
    lintCvarOk = true;
  });

  await step("asatool-lint-stream", async () => {
    if (!existsSync(clientPak0Utoc) || !existsSync(clientPak99Utoc)) {
      console.log(`  skip: client .utoc files not found (${clientPak0Utoc})`);
      lintStreamOk = true;
      return;
    }
    await exec([asatool, "lint", "stream"]);
    lintStreamOk = true;
  });

  await step("bun-unit-tests", async () => {
    const existing = BUN_TEST_CANDIDATES.filter((p) => existsSync(path.resolve(p)));
    const isolated = BUN_ISOLATED_TEST_CANDIDATES.filter((p) => existsSync(path.resolve(p)));
    if (existing.length === 0 && isolated.length === 0) {
      console.log("  no Bun unit test files found");
      bunOk = true;
      return;
    }
    if (existing.length > 0) {
      await exec(["bun", "test", ...existing]);
    }
    for (const testFile of isolated) {
      await exec(["bun", "test", testFile]);
    }
    bunOk = true;
  });

  await step("process-check", async () => {
    const running = await listRunningAsaProcesses();
    if (running.length === 0) {
      console.log("  no ArkAscended* processes running");
    } else if (cfg.allowRunning) {
      console.log(`  info (--allow-running): ${running.join(", ")}`);
    } else {
      console.log(`  WARN: running ASA process(es) detected: ${running.join(", ")} (non-fatal; pass --allow-running to silence)`);
    }
  });

  await verify("all check suites passed", () => {
    if (!cargoOk) return "cargo test --workspace did not pass";
    if (!verifyOk) return "asatool verify server did not pass";
    if (!lintCvarOk) return "asatool lint cvar did not pass";
    if (!lintStreamOk) return "asatool lint stream did not pass";
    if (!bunOk) return "bun unit tests did not pass";
    return true;
  });
});
