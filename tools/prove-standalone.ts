// Prove OpenARK.exe installs and removes the ASE patch without sidecar files.
import { mkdtempSync, mkdirSync, copyFileSync, writeFileSync, readFileSync, existsSync, rmSync, readdirSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { strict as assert } from "node:assert";

const source = resolve(process.argv[2] ?? "installer/target/release/ark-patcher.exe");
const root = mkdtempSync(join(tmpdir(), "OpenARK-proof-"));
try {
  const exe = join(root, "OpenARK.exe");
  copyFileSync(source, exe);
  const steam = join(root, "Steam");
  const game = join(steam, "steamapps/common/ARK");
  const bin = join(game, "ShooterGame/Binaries/Win64");
  mkdirSync(bin, { recursive: true });
  writeFileSync(join(bin, "ShooterGame.exe"), "fixture");
  const run = (action: string) => {
    const result = Bun.spawnSync([exe, "--cli", action, "--perf", "--game-dir", game,
      "--steam-root", steam, "--simulate-steam-stopped", "--json"],
      { cwd: root, env: { ...process.env, ARK_PATCHER_PAYLOAD_DIR: "" } });
    assert.equal(result.exitCode, 0, result.stderr.toString());
    return JSON.parse(result.stdout.toString());
  };
  assert.equal(run("install").perf_installed, true);
  const signed = join(bin, "ark-payload");
  const version = JSON.parse(readFileSync(join(signed, "state.json"), "utf8")).active_version;
  assert.ok(version > 0 && existsSync(join(bin, "d3d11.dll")));
  for (const ext of ["dll", "manifest.json"]) assert.ok(existsSync(join(signed, "payload-v" + version + "." + ext)));
  assert.equal(run("uninstall").perf_installed, false);
  assert.deepEqual(readdirSync(bin), ["ShooterGame.exe"]);
  console.log("Standalone install and removal passed for v" + version);
} finally {
  rmSync(root, { recursive: true, force: true });
}
