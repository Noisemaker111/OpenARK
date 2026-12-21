// Shared test-host workspace for the installer probes (`installer-join`, `update-button`): the installer is a
// standalone Windows-only workspace outside ark-render's, so `vps build` cannot build it. These helpers sync this
// checkout's installer sources (plus the path deps and the three files its tests `include_str!` from ark-loader) to a
// persistent workspace on the test host and cross-compile `ark-patcher` for x86_64-pc-windows-msvc there, with the
// same cargo env `vps build dll` uses for d3d11.dll (rust-lld against the host's xwin MSVC libs, kache via the host
// cargo config). Nothing builds on the PC that runs the probe.
import { spawnSync } from "node:child_process";
import { join, resolve } from "node:path";
import { shQuote, sshRun } from "../../ark-render/tools/lib/ssh.ts";
import { cargoEnv } from "../../ark-render/tools/vps/build.ts";

const root = resolve(import.meta.dir, "../..");

/** Persistent sync workspace on the test host (like dev-build-dll for the client DLL), so repeat probes rebuild warm. */
export const INSTALLER_WS = "/srv/ark/dev-build-installer";
/** The built exe in that workspace (profile fast, the ark-render inner-loop profile). */
export const INSTALLER_EXE = `${INSTALLER_WS}/target/x86_64-pc-windows-msvc/fast/ark-patcher.exe`;

/** Tar operands (repo-relative) that make up the installer workspace on the test host. */
export function installerSyncOperands(): string[] {
  return [
    "installer",
    "helpers/ark-contracts",
    "helpers/steam-content",
    // payload_release_tests.rs include_str!s these three from the loader crates.
    "ark-render/crates/ark-loader/src/local_swap.rs",
    "ark-render/crates/ark-loader/signing-pubkey.txt",
    "ark-render/crates/ark-loader-abi/src/lib.rs",
  ];
}

/** Syncs this checkout's installer sources to the test host workspace. */
export async function syncInstallerWorkspace(say: (s: string) => void): Promise<boolean> {
  const t = spawnSync(
    "tar",
    [
      "-cf",
      "-",
      "--exclude=installer/target",
      "--exclude=helpers/ark-contracts/target",
      "--exclude=helpers/steam-content/target",
      ...installerSyncOperands(),
    ],
    { cwd: root, maxBuffer: 1 << 28 },
  );
  if (t.status !== 0 || !t.stdout?.length) {
    say(`tar of the installer sources failed (exit ${t.status}): ${String(t.stderr ?? "").slice(0, 400)}`);
    return false;
  }
  const r = await sshRun(`mkdir -p ${shQuote(INSTALLER_WS)} && tar -xf - -C ${shQuote(INSTALLER_WS)}`, { input: t.stdout as Buffer });
  if (r.status !== 0) {
    say(`syncing the installer sources to the test host failed (exit ${r.status})`);
    return false;
  }
  say(`synced installer sources (${(t.stdout.length / 1024).toFixed(0)} KB) to ${INSTALLER_WS}`);
  return true;
}

/** The remote cross-build script for ark-patcher (`tag` stamps OPENARK_RELEASE_TAG, the app version build.rs embeds). */
export function buildInstallerScript(tag?: string): string {
  const env = cargoEnv({ triple: "x86_64-pc-windows-msvc", framePointers: false }, "fast", INSTALLER_WS);
  const stamp = tag ? `OPENARK_RELEASE_TAG=${tag} ` : "";
  return `set -eu
cd ${shQuote(INSTALLER_WS)}
export CARGO_TARGET_DIR=${shQuote(`${INSTALLER_WS}/target`)}
${env} ${stamp}nice -n 5 cargo build --profile fast --target x86_64-pc-windows-msvc --manifest-path installer/Cargo.toml -p ark-patcher --bin ark-patcher
echo "BUILT_EXE $(sha256sum ${shQuote(INSTALLER_EXE)} | cut -d' ' -f1) $(stat -c%s ${shQuote(INSTALLER_EXE)}) ${shQuote(INSTALLER_EXE)}"`;
}

/** Cross-builds this checkout's OpenARK.exe on the test host; the returned sha256/size are of that exact file. */
export async function buildInstallerExe(say: (s: string) => void, tag?: string): Promise<{ sha256: string; size: number } | null> {
  say(`cross-building ark-patcher for x86_64-pc-windows-msvc on the test host${tag ? ` stamped ${tag}` : ""}`);
  const r = await sshRun(`bash -c ${shQuote(buildInstallerScript(tag))}`, { capture: true });
  const text = `${r.stdout}${String(r.stderr ?? "")}`;
  const built = text.match(/^BUILT_EXE ([0-9a-f]{64}) (\d+) /m);
  if (r.status !== 0 || !built) {
    say(`installer cross-build FAILED (exit ${r.status}):\n${text.split("\n").slice(-30).join("\n")}`);
    return null;
  }
  return { sha256: built[1]!, size: Number(built[2]) };
}

/** Downloads one text file from the test-host run dir (status JSONs, listings), or null when it is not there. */
export async function fetchRunFile(remote: string): Promise<string | null> {
  const r = await sshRun(`cat ${shQuote(remote)}`, { capture: true });
  return r.status === 0 ? String(r.stdout) : null;
}

export { root as installerProbeRoot };
