// preserve.ts — Crash-safe preservation & restoration of a pre-existing d3d11.dll loader and ark-payload/ folder in Steam Win64.
import { existsSync, mkdirSync, readFileSync, renameSync, rmSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";

export const D3D11_BACKUP_NAME = "d3d11.dll.bench-backup";
export const PAYLOAD_BACKUP_NAME = "ark-payload.bench-backup";

export interface PreserveState {
  /** True when a pre-existing d3d11.dll loader was left untouched in-place for the run. */
  keepExistingD3d11: boolean;
  /** Backup filename inside binDir if a pre-existing d3d11.dll was temporarily replaced (--dll). */
  d3d11Backup: string | null;
  /** Backup directory name inside binDir if a pre-existing ark-payload/ was temporarily moved aside. */
  payloadBackup: string | null;
}

/**
 * Restores any loader / payload backup saved by an active or crashed run.
 * Safe to call repeatedly (idempotent).
 */
export function restoreExistingLoader(binDir: string, stateFile: string, opts: { keepPayload?: boolean } = {}): boolean {
  let state: PreserveState | null = null;
  if (existsSync(stateFile)) {
    try {
      state = JSON.parse(readFileSync(stateFile, "utf8")) as PreserveState;
    } catch {
      state = null;
    }
  }

  const d3d11Path = join(binDir, "d3d11.dll");
  const d3d11BakPath = join(binDir, state?.d3d11Backup ?? D3D11_BACKUP_NAME);
  const payloadPath = join(binDir, "ark-payload");
  const payloadBakPath = join(binDir, state?.payloadBackup ?? PAYLOAD_BACKUP_NAME);

  let didRestore = false;

  // 1. Restore or preserve d3d11.dll
  if (existsSync(d3d11BakPath)) {
    rmSync(d3d11Path, { force: true });
    renameSync(d3d11BakPath, d3d11Path);
    didRestore = true;
  } else if (state && !state.keepExistingD3d11) {
    rmSync(d3d11Path, { force: true });
  } else if (!state) {
    // No preserve manifest: never blindly delete an existing d3d11.dll if we did not record staging it.
  }

  // 2. Restore or clean temporary ark-payload/
  if (existsSync(payloadBakPath)) {
    rmSync(payloadPath, { recursive: true, force: true });
    renameSync(payloadBakPath, payloadPath);
    didRestore = true;
  } else if (state && !opts.keepPayload) {
    rmSync(payloadPath, { recursive: true, force: true });
  }

  if (existsSync(stateFile)) {
    rmSync(stateFile, { force: true });
  }
  return didRestore;
}

/**
 * Snapshots any pre-existing `d3d11.dll` and `ark-payload/` in `binDir` before a bench run stages
 * temporary files. If `d3d11.dll` already exists and `replaceDll` is false, `d3d11.dll` is left
 * completely untouched in-place (0 bytes written, SHA256 unchanged).
 */
export function snapshotExistingLoader(
  binDir: string,
  stateFile: string,
  opts: { replaceDll: boolean; keepPayload: boolean },
): PreserveState {
  // Recover from any earlier run that died before cleanup ran.
  if (existsSync(stateFile) || existsSync(join(binDir, D3D11_BACKUP_NAME)) || existsSync(join(binDir, PAYLOAD_BACKUP_NAME))) {
    restoreExistingLoader(binDir, stateFile, { keepPayload: opts.keepPayload });
  }

  const d3d11Path = join(binDir, "d3d11.dll");
  const d3d11BakPath = join(binDir, D3D11_BACKUP_NAME);
  const payloadPath = join(binDir, "ark-payload");
  const payloadBakPath = join(binDir, PAYLOAD_BACKUP_NAME);

  const hadD3d11 = existsSync(d3d11Path);
  let keepExistingD3d11 = false;
  let d3d11Backup: string | null = null;

  if (hadD3d11) {
    if (opts.replaceDll) {
      renameSync(d3d11Path, d3d11BakPath);
      d3d11Backup = D3D11_BACKUP_NAME;
    } else {
      keepExistingD3d11 = true;
    }
  }

  let payloadBackup: string | null = null;
  if (!opts.keepPayload && existsSync(payloadPath)) {
    renameSync(payloadPath, payloadBakPath);
    payloadBackup = PAYLOAD_BACKUP_NAME;
  }

  const state: PreserveState = { keepExistingD3d11, d3d11Backup, payloadBackup };
  mkdirSync(dirname(stateFile), { recursive: true });
  writeFileSync(stateFile, JSON.stringify(state, null, 2));
  return state;
}
