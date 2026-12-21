// Each rig slot's own Steam identity, and the servers it can join with it.
//
// Every rig slot runs the Goldberg Steam emulator with its own fake Steam ID (openark-rig-1 /
// openark-rig-2), so the rig never shares Jon's Steam session. A Goldberg ticket never validates
// with Steam: ARK hands it to Steam, Steam never answers, and the server drops the client after
// ~4 s with "Invalid authentication token". Only testmaps with `offpc_client` keep such a client
// (crates/offpc clears the failed-auth list each GameSession tick). Every testmap gets that by
// default (panel `testmap up`, `--no-offpc-client` opts out), and `rig.ts openark game join`
// also accepts a verified local rust-loop clone, which runs without Steam.
import { existsSync, mkdirSync, readFileSync, renameSync, statSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { readState } from "../rust-loop.ts";
import {
  goldbergSteamDir,
  installGoldbergIdentity,
  isGoldbergIdentityInstalled,
  rigSlotIdentity,
} from "../../ark-render/tools/bench/goldberg.ts";
import { resolveVpsIp } from "../../ark-render/tools/lib/env.ts";
import { defaultRigHome, type RigSlotName, slotPaths } from "./lease.ts";

const root = resolve(import.meta.dir, "../..");
/** The game host's address (`ARK_VPS_IP`, else the `ark` ssh alias's configured address). */
export const GAME_HOST = resolveVpsIp();
const VPS_GOLDBERG_DLL = "/srv/ark/winclient/goldberg/release/steam_api64.dll";
const VPS_TESTMAP_REGISTRY = "/srv/ark/testmaps/registry.json";

/**
 * The fake Steam ID a slot's Goldberg emulator forces (`steam_settings/force_steamid.txt` next to
 * `steam_api64.dll`), or null when the ARK copy uses real Steam.
 */
export function goldbergSteamId(arkDir: string): string | null {
  try {
    return readFileSync(join(goldbergSteamDir(arkDir), "steam_settings", "force_steamid.txt"), "utf8").trim() || null;
  } catch {
    return null;
  }
}

/** Local cached Goldberg `steam_api64.dll` (from the VPS winclient tree on first use; never in Git). */
export function goldbergCachePath(home: string = defaultRigHome()): string {
  return join(home, "goldberg", "steam_api64.dll");
}

/** Ensures the Goldberg DLL is cached under the rig home, pulling it from the game host once. */
export function ensureGoldbergDll(home: string = defaultRigHome(), log: (s: string) => void = console.log): string {
  const dst = goldbergCachePath(home);
  if (existsSync(dst) && statSync(dst).size >= 500_000) return dst;
  mkdirSync(resolve(dst, ".."), { recursive: true });
  log(`fetching Goldberg steam_api64.dll from the game host (${VPS_GOLDBERG_DLL})`);
  const b64 = vpsSh(`base64 -w0 ${VPS_GOLDBERG_DLL}`).split(/\r?\n/).reduce((a, l) => (l.length > a.length ? l : a), "");
  const bytes = Buffer.from(b64.trim(), "base64");
  if (bytes.length < 500_000) throw new Error(`Goldberg steam_api64.dll from the game host is only ${bytes.length} bytes`);
  const tmp = `${dst}.${process.pid}.tmp`;
  writeFileSync(tmp, bytes);
  renameSync(tmp, dst);
  return dst;
}

/**
 * Gives `slot`'s ARK copy its own Goldberg identity (distinct account, Steam ID and listen port).
 * The Valve DLL is kept as `steam_api64.orig.dll`. Never touches Jon's Tiny or Steam install.
 */
export function ensureSlotIdentity(
  slot: RigSlotName,
  opts: { home?: string; srcTiny?: string; goldbergDll?: string; log?: (s: string) => void } = {},
): void {
  const home = opts.home ?? defaultRigHome();
  const log = opts.log ?? console.log;
  const dir = slotPaths(slot, home).dir;
  const id = rigSlotIdentity(slot);
  const dll = opts.goldbergDll ?? ensureGoldbergDll(home, log);
  if (isGoldbergIdentityInstalled(dir, id, dll)) return;
  const orig = opts.srcTiny ? join(goldbergSteamDir(opts.srcTiny), "steam_api64.dll") : undefined;
  const res = installGoldbergIdentity(dir, dll, id, { origDllPath: orig && existsSync(orig) ? orig : undefined });
  log(`[${slot}] Steam identity ${res.accountName} (${res.steamId}, port ${res.listenPort}, ${res.interfaces} interfaces)`);
}

/** The server an `openark` command line joins (`join <server>`, `game join <addr>`, `game goto server:<addr>`), or null. */
export function joinTarget(args: string[]): string | null {
  if (args[0] === "join") return args.slice(1).find((a) => !a.startsWith("-")) ?? null;
  if (args[0] !== "game") return null;
  if (args[1] === "join") return args.slice(2).find((a) => !a.startsWith("-")) ?? null;
  if (args[1] === "goto") {
    const goal = args.slice(2).find((a) => a.startsWith("server:"));
    return goal ? goal.slice("server:".length) : null;
  }
  return null;
}

export interface TestmapRow {
  name: string;
  query_port: number;
  offpc_client?: boolean;
}

/**
 * Why a Goldberg slot must not join `target`, or null when it can: only a game-host testmap with
 * `offpc_client` keeps a client whose Steam ticket fails.
 */
export function joinRefusal(target: string, testmaps: TestmapRow[], steamId: string): string | null {
  const why = `this slot runs a Goldberg Steam identity (${steamId}) whose ticket never validates, so only --offpc-client testmaps keep it`;
  const m = /^\[?([^\]]+?)\]?:(\d+)$/.exec(target.trim());
  if (!m) return `refusing to join '${target}': a server name is a live map; ${why}. Join a testmap by host:query_port`;
  const [, host, port] = m;
  if (host !== GAME_HOST) return `refusing to join ${target}: ${why}, and those run on ${GAME_HOST}`;
  const tm = testmaps.find((t) => t.query_port === Number(port));
  if (!tm) {
    return `refusing to join ${target}: no testmap answers on query port ${port} (a live map or nothing); ${why}. Bring one up: openark vps testmap up <name> --owner <who> --wait`;
  }
  if (!tm.offpc_client) {
    return `refusing to join ${target}: testmap '${tm.name}' was started without offpc_client (--no-offpc-client or before it became the default); ${why}. Recreate it: openark vps testmap down ${tm.name} --force, then up again`;
  }
  return null;
}

type RegistryEntry = { query_port: number; offpc_client?: boolean; server_password?: string };

function fetchRegistry(): Record<string, RegistryEntry> {
  const out = vpsSh(`cat ${VPS_TESTMAP_REGISTRY}`);
  const start = out.indexOf("{");
  if (start < 0) throw new Error(`no testmap registry from the game host:\n${out.slice(-400)}`);
  return (JSON.parse(out.slice(start)) as { maps?: Record<string, RegistryEntry> }).maps ?? {};
}

/** The game host's testmap registry, as rows. */
export function fetchTestmaps(): TestmapRow[] {
  return Object.entries(fetchRegistry()).map(([name, e]) => ({ name, query_port: e.query_port, offpc_client: e.offpc_client }));
}

/**
 * What `game join --testmap <name>` joins: host:query_port and the testmap's server password, from the registry
 * itself (Dec 14: a rig join failed "Invalid Server Password" until the worker dug the password out of status JSON).
 */
export function testmapJoinOf(name: string, maps: Record<string, RegistryEntry>): { target: string; password: string } {
  const e = maps[name];
  if (!e) throw new Error(`no testmap '${name}' on ${GAME_HOST} (up: ${Object.keys(maps).join(", ") || "none"}); bring one up: openark vps testmap up ${name} --owner <who> --wait`);
  return { target: `${GAME_HOST}:${e.query_port}`, password: e.server_password ?? "" };
}

export function testmapJoin(name: string): { target: string; password: string } {
  return testmapJoinOf(name, fetchRegistry());
}

function vpsSh(cmd: string): string {
  const p = Bun.spawnSync(["bun.exe", join(root, "tools", "openark.ts"), "vps", "sh", "--cmd", cmd], {
    cwd: root,
    env: { ...process.env, MSYS_NO_PATHCONV: "1" },
    stdout: "pipe",
    stderr: "pipe",
  });
  if (p.exitCode !== 0) throw new Error(`openark vps sh '${cmd}' failed (${p.exitCode}): ${p.stderr.toString().trim().slice(-400)}`);
  return p.stdout.toString();
}

/** Throws with the reason when `slot`'s Goldberg identity cannot join what `args` joins. */
export function assertJoinable(arkDir: string, args: string[], rows: () => TestmapRow[] = fetchTestmaps): void {
  const target = joinTarget(args);
  const id = target ? goldbergSteamId(arkDir) : null;
  if (!target || !id) return;
  if (target.startsWith("127.0.0.1:")) {
    verifiedClonePort(target);
    return;
  }
  const why = joinRefusal(target, rows(), id);
  if (why) throw new Error(why);
}

/** Verify both bound sockets and process identity before sending any recorded input. */
export function verifiedClonePort(target: string): number {
  const loop = readState(root);
  if (loop?.savePath && target === `127.0.0.1:${loop.ports.query}` &&
      Number.isSafeInteger(loop.pid) && Number.isSafeInteger(loop.ports.query) &&
      Number.isSafeInteger(loop.ports.game)) {
    const check = Bun.spawnSync(["powershell.exe", "-NoProfile", "-Command",
      `$ErrorActionPreference='Stop'; foreach ($port in ${loop.ports.query},${loop.ports.game}) {
        Get-NetUDPEndpoint -LocalAddress 127.0.0.1 -LocalPort $port -OwningProcess ${loop.pid} | Out-Null
      }; (Get-Process -Id ${loop.pid}).Path`]);
    if (check.exitCode === 0 && check.stdout.toString().trim().toLowerCase() ===
        join(root, "target", "rust-loop-scratch", "ark-server.exe").toLowerCase()) return loop.ports.game;
  }
  throw new Error(`refusing to join ${target}: no matching running rust-loop clone`);
}
