// paths.ts — Repo/game path helpers for OpenARK tools.
// Env-overridable Steam/game locations mirror the established conventions:
// ARK_DIR = ASE install, ASA_DIR/ARK_ASA_DIR = ASA install, STEAM_ROOT = Steam root.
import path from "node:path";
import { fileURLToPath } from "node:url";

export type EnvMap = Record<string, string | undefined>;

/**
 * Repository root. With no argument, resolves relative to this file
 * (`tools/kit/paths.ts` -> repo root). With a module URL/path inside the repo
 * (e.g. a file under `tools/kit/`), resolves two levels above its directory.
 */
export function repoRoot(fromUrl?: string | URL): string {
  if (fromUrl === undefined) return path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..", "..");
  const raw = fromUrl instanceof URL ? fileURLToPath(fromUrl) : fromUrl.startsWith("file:") ? fileURLToPath(fromUrl) : fromUrl;
  const dir = raw.endsWith(".ts") || raw.endsWith(".js") || raw.endsWith(".mjs") ? path.dirname(path.resolve(raw)) : path.resolve(raw);
  return path.resolve(dir, "..", "..");
}

/** Human-readable byte size (binary units), matching tools/openark-shared.ts. */
export function humanSize(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KiB`;
  if (bytes < 1024 * 1024 * 1024) return `${(bytes / (1024 * 1024)).toFixed(2)} MiB`;
  return `${(bytes / (1024 * 1024 * 1024)).toFixed(2)} GiB`;
}

export interface EngineDirs {
  root: string;
  games: string;
  helpers: string;
  asaRender: string;
  arkRender: string;
  tools: string;
}

/** Canonical in-repo engine/product directories under the repo root. */
export function engineDirs(root: string = repoRoot()): EngineDirs {
  return {
    root,
    games: path.join(root, "games"),
    helpers: path.join(root, "helpers"),
    asaRender: path.join(root, "asa-render"),
    arkRender: path.join(root, "ark-render"),
    tools: path.join(root, "tools"),
  };
}

export const DEFAULT_STEAM_ROOT = "C:\\Program Files (x86)\\Steam";
export const ASA_STEAM_DIR_NAME = "ARK Survival Ascended";
export const ASE_STEAM_DIR_NAME = "ARK";

function envNonEmpty(env: EnvMap, key: string): string | undefined {
  const v = env[key]?.trim();
  return v ? v : undefined;
}

/** Steam install root: `OPENARK_STEAM_ROOT` / `STEAM_ROOT` override, else the default Windows path. */
export function steamRoot(env: EnvMap = process.env): string {
  return envNonEmpty(env, "OPENARK_STEAM_ROOT") ?? envNonEmpty(env, "STEAM_ROOT") ?? DEFAULT_STEAM_ROOT;
}

/** ASA (Ascended) install dir: `ARK_ASA_DIR` / `ASA_DIR` override, else under the Steam root. */
export function asaGameDir(env: EnvMap = process.env): string {
  return envNonEmpty(env, "ARK_ASA_DIR") ?? envNonEmpty(env, "ASA_DIR")
    ?? path.join(steamRoot(env), "steamapps", "common", ASA_STEAM_DIR_NAME);
}

/** ASE (Evolved) install dir: `ARK_DIR` override, else under the Steam root. */
export function aseGameDir(env: EnvMap = process.env): string {
  return envNonEmpty(env, "ARK_DIR")
    ?? path.join(steamRoot(env), "steamapps", "common", ASE_STEAM_DIR_NAME);
}

/** ASA client executable under the ASA install dir. */
export function asaExe(env: EnvMap = process.env): string {
  return path.join(asaGameDir(env), "ShooterGame", "Binaries", "Win64", "ArkAscended.exe");
}

/** ASE server executable under the ASE install dir. */
export function aseServerExe(env: EnvMap = process.env): string {
  return path.join(aseGameDir(env), "ShooterGame", "Binaries", "Win64", "ShooterGameServer.exe");
}
