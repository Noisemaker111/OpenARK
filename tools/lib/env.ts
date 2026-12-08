// Shared ARK_DIR, VPS host, canonical stage testmap naming, worktree-safe pdbscan resolution, and vps.ts info snapshot.
import { spawnSync } from "node:child_process";
import { existsSync } from "node:fs";
import { join, resolve } from "node:path";
import { muxHealthy, readMuxState, REPO, shQuote, SSH_HOST, sshRun } from "./ssh.ts";

export const WINCLIENT = "/srv/ark/winclient";
export const WINCLIENT_TS = `${WINCLIENT}/winclient.ts`;
export const STAGING_ARKFIX_SO = "/srv/ark/gate/staging/libarkfix.so";
export const DEFAULT_ARK_DIR = "C:\\Program Files (x86)\\Steam\\steamapps\\common\\ARK";
export const DEFAULT_VPS_IP = "77.216.152.253";

export const WINDOWS_ONLY_TESTS = [
  "ark-panel::pack::tests::generated_powershell_*",
  "ark-render",
  "arkpdb",
  "dxbc",
] as const;

export function resolveArkDir(): string {
  const candidates = [
    process.env.ARK_DIR,
    DEFAULT_ARK_DIR,
    "D:\\SteamLibrary\\steamapps\\common\\ARK",
  ];
  for (const c of candidates) {
    if (c && existsSync(c)) return c;
  }
  return process.env.ARK_DIR || DEFAULT_ARK_DIR;
}

export function arkWin64Dir(arkDir = resolveArkDir()): string {
  return join(arkDir, "ShooterGame", "Binaries", "Win64");
}

const vpsIpCache = new Map<string, string>();
export function resolveVpsIp(sshHost = SSH_HOST): string {
  if (process.env.ARK_VPS_IP) return process.env.ARK_VPS_IP;
  const hit = vpsIpCache.get(sshHost);
  if (hit) return hit;
  const res = spawnSync("ssh", ["-G", sshHost], { encoding: "utf8" });
  const line = (res.stdout || "").split(/\r?\n/).find((l) => l.startsWith("hostname "));
  const ip = line ? line.slice("hostname ".length).trim() : DEFAULT_VPS_IP;
  const finalIp = ip || DEFAULT_VPS_IP;
  vpsIpCache.set(sshHost, finalIp);
  return finalIp;
}

/** Canonical staging testmap name for a cluster map (`Valguero_P` -> `stage-valguerop`). */
export function stageTestmapName(mapArg: string): string {
  return `stage-${mapArg.toLowerCase().replace(/[^a-z0-9]/g, "")}`;
}

/** Resolves the main repository checkout from either the main checkout or any git worktree. */
export function mainCheckout(repoDir = REPO): string {
  const r = spawnSync("git", ["-C", repoDir, "rev-parse", "--path-format=absolute", "--git-common-dir"], {
    encoding: "utf8",
  });
  const common = r.status === 0 ? r.stdout.trim() : "";
  return common ? resolve(common, "..") : repoDir;
}

export interface PdbscanLocation {
  path: string;
  exists: boolean;
  fromMainCheckout: boolean;
}

/**
 * Resolves `pdbscan.exe` from any git worktree: prefers the current checkout's build,
 * then falls back to the main checkout's `target/release/pdbscan.exe` via `--git-common-dir`.
 */
export function resolvePdbscanPath(repoDir = REPO, mainDir = mainCheckout(repoDir)): PdbscanLocation {
  const binName = process.platform === "win32" ? "pdbscan.exe" : "pdbscan";
  const local = join(repoDir, "target", "release", binName);
  if (existsSync(local)) return { path: local, exists: true, fromMainCheckout: false };
  const main = join(mainDir, "target", "release", binName);
  if (existsSync(main)) return { path: main, exists: true, fromMainCheckout: resolve(mainDir) !== resolve(repoDir) };
  return { path: main, exists: false, fromMainCheckout: resolve(mainDir) !== resolve(repoDir) };
}

export interface LiveMapInfo {
  map: string;
  active: boolean;
  pid: number | null;
  arkfix: {
    sha256?: string;
    gen?: number;
    ok?: boolean;
    hot_swap?: boolean;
    hot_swapped?: boolean;
    error?: string;
  } | null;
  livemods: {
    sha256?: string;
    gen?: number;
    ok?: boolean;
  } | null;
  pending_change: boolean;
  last_rollback: boolean;
}

export interface WarmClientInfo {
  testmap: string;
  unit: string;
  serving: boolean;
  in_body: boolean;
  map: string | null;
  age_s: number | null;
}

export interface VpsRemoteInfo {
  host: string;
  mem_available_mb: number | null;
  mem_total_mb: number | null;
  swap_used_mb: number | null;
  wine_installed_maps: string[];
  missing_cluster_maps: string[];
  live_maps: LiveMapInfo[];
  warm_clients: WarmClientInfo[];
  payload: {
    version: number | null;
    sha256: string | null;
    note: string | null;
    size: number | null;
  } | null;
  tools: Record<string, string | null>;
}

export interface VpsInfoSnapshot {
  elapsed_ms: number;
  vps: VpsRemoteInfo | null;
  local: {
    repo: string;
    main_checkout: string;
    ark_dir: string;
    ark_dir_exists: boolean;
    d3d11_installed: boolean;
    ssh_mux_alive: boolean;
    pdbscan: PdbscanLocation;
    windows_only_tests: readonly string[];
  };
}

const PY_VPS_INFO = `
import json, os, re, shutil, time

def read_json(p):
    try:
        with open(p, "r", encoding="utf-8") as f:
            return json.load(f)
    except Exception:
        return None

def pid_alive(pid):
    try:
        return pid > 0 and os.path.isdir(f"/proc/{pid}")
    except Exception:
        return False

# 1. Free RAM from /proc/meminfo
mem = {}
try:
    with open("/proc/meminfo") as f:
        for line in f:
            parts = line.split()
            if len(parts) >= 2:
                mem[parts[0].rstrip(":")] = int(parts[1]) // 1024
except Exception:
    pass
mem_total = mem.get("MemTotal")
mem_avail = mem.get("MemAvailable")
swap_used = (mem["SwapTotal"] - mem["SwapFree"]) if ("SwapTotal" in mem and "SwapFree" in mem) else None

# 2. Installed Wine client maps (same dynamic rules as winclient.ts)
game = "/srv/ark/winclient/game"
ignored_dirs = re.compile(r"^(TestMaps|PGARK|.*_sharedassets)$", re.I)
ignored_stems = re.compile(r"^(Staging|Grid|Perimeter|Obelisks|MasterIBL|Landscape|Persistent|RiversAndLakes|BossArena|MainMenu|ShooterEntry)", re.I)
wine_maps = set()
for root, is_mods in [
    (os.path.join(game, "ShooterGame", "Content", "Maps"), False),
    (os.path.join(game, "ShooterGame", "Content", "Mods"), True),
    (os.path.join(game, "ShooterGame", "SeekFreeContent", "Maps"), False),
]:
    if not os.path.isdir(root):
        continue
    for name in os.listdir(root):
        sub = os.path.join(root, name)
        if not os.path.isdir(sub) or ignored_dirs.match(name):
            continue
        umaps = sorted(f for f in os.listdir(sub) if f.lower().endswith(".umap") and os.path.isfile(os.path.join(sub, f)))
        if not umaps:
            continue
        if is_mods and name.isdigit() and len(umaps) <= 1:
            continue
        base = re.sub(r"(SubMaps|Official)$", "", name, flags=re.I)
        exact = None
        cand = None
        for f in umaps:
            stem = f[:-5]
            sl = stem.lower()
            if sl in (name.lower(), name.lower() + "_p", base.lower(), base.lower() + "_p"):
                exact = stem
                break
            if cand is None and "_" not in stem and not ignored_stems.match(stem):
                cand = stem
        wine_maps.add(exact or cand or base)
wine_installed = sorted(wine_maps)
wine_lower = {m.lower() for m in wine_installed}
wine_stems = {m[:-2].lower() if m.lower().endswith("_p") else m.lower() for m in wine_installed}

# 3. Live cluster maps
live_maps = []
maps_root = "/srv/ark/maps"
if os.path.isdir(maps_root):
    for m in sorted(os.listdir(maps_root)):
        mdir = os.path.join(maps_root, m)
        if not os.path.isdir(mdir):
            continue
        pid = None
        try:
            pid = int(open(os.path.join(mdir, "child.pid")).read().strip())
        except Exception:
            pass
        active = pid_alive(pid) if pid else False
        af = read_json(os.path.join(mdir, "arkfix-loaded.json"))
        lm = read_json(os.path.join(mdir, "livemods-loaded.json"))
        live_maps.append({
            "map": m,
            "active": active,
            "pid": pid if active else None,
            "arkfix": None if not af else {
                "sha256": (af.get("sha256") or "")[:12],
                "gen": af.get("gen"),
                "ok": af.get("ok"),
                "hot_swap": af.get("hot_swap"),
                "hot_swapped": af.get("hot_swapped"),
                "error": af.get("error"),
            },
            "livemods": None if not lm else {
                "sha256": (lm.get("sha256") or "")[:12],
                "gen": lm.get("gen"),
                "ok": lm.get("ok"),
            },
            "pending_change": os.path.isfile(os.path.join(mdir, "pending-change.json")),
            "last_rollback": os.path.isfile(os.path.join(mdir, "last-rollback.json")),
        })

missing_cluster = []
for lm in live_maps:
    ml = lm["map"].lower()
    ms = ml[:-2] if ml.endswith("_p") else ml
    if ml not in wine_lower and ms not in wine_stems:
        missing_cluster.append(lm["map"])

# 4. Warm clients
warm_clients = []
warm_root = "/srv/ark/winclient/warm"
now_s = int(time.time())
if os.path.isdir(warm_root):
    for fn in sorted(os.listdir(warm_root)):
        if not fn.endswith(".json"):
            continue
        meta = read_json(os.path.join(warm_root, fn))
        if not meta:
            continue
        w64 = meta.get("win64", "")
        st = read_json(os.path.join(w64, "ark-bench-status.json")) if w64 else None
        age = (now_s - int(st.get("unix_s", 0))) if (st and st.get("unix_s")) else None
        warm_clients.append({
            "testmap": meta.get("testmap") or fn[:-5],
            "unit": meta.get("unit") or "",
            "serving": bool(st and st.get("serving") and age is not None and age <= 20),
            "in_body": bool(st and st.get("in_body")),
            "map": st.get("map") if st else None,
            "age_s": age,
        })

# 5. Active client payload
pl = read_json("/srv/ark/client/payload-latest.json")
payload = None if not pl else {
    "version": pl.get("version"),
    "sha256": (pl.get("sha256") or "")[:12] or None,
    "note": pl.get("note"),
    "size": pl.get("size"),
}

# 6. Tool PATH check
tools = {
    "bun": shutil.which("bun"),
    "cargo": shutil.which("cargo"),
    "watch_run": shutil.which("watch-run"),
    "ark": shutil.which("ark") or ("/srv/ark/bin/ark" if os.path.isfile("/srv/ark/bin/ark") else None),
    "jq": shutil.which("jq"),
    "wine": "/srv/ark/winclient/wine/bin/wine" if os.path.isfile("/srv/ark/winclient/wine/bin/wine") else shutil.which("wine"),
}

print(json.dumps({
    "mem_available_mb": mem_avail,
    "mem_total_mb": mem_total,
    "swap_used_mb": swap_used,
    "wine_installed_maps": wine_installed,
    "missing_cluster_maps": missing_cluster,
    "live_maps": live_maps,
    "warm_clients": warm_clients,
    "payload": payload,
    "tools": tools,
}))
`.trim();

export async function collectVpsInfo(opts?: { offline?: boolean }): Promise<VpsInfoSnapshot> {
  const t0 = performance.now();
  const mainDir = mainCheckout(REPO);
  const arkDir = resolveArkDir();
  const pdbscan = resolvePdbscanPath(REPO, mainDir);
  const muxState = readMuxState();
  const muxOk = muxState ? await muxHealthy(muxState) : false;

  let vps: VpsRemoteInfo | null = null;
  if (!opts?.offline) {
    const r = await sshRun(`python3 -c ${shQuote(PY_VPS_INFO)}`, { capture: true });
    if (r.status === 0 && String(r.stdout).trim()) {
      const parsed = JSON.parse(String(r.stdout).trim()) as Omit<VpsRemoteInfo, "host">;
      vps = { host: resolveVpsIp(), ...parsed };
    }
  }

  return {
    elapsed_ms: Math.round(performance.now() - t0),
    vps,
    local: {
      repo: REPO,
      main_checkout: mainDir,
      ark_dir: arkDir,
      ark_dir_exists: existsSync(arkDir),
      d3d11_installed: existsSync(join(arkWin64Dir(arkDir), "d3d11.dll")),
      ssh_mux_alive: muxOk || Boolean(vps),
      pdbscan,
      windows_only_tests: WINDOWS_ONLY_TESTS,
    },
  };
}

export function formatVpsInfo(info: VpsInfoSnapshot): string {
  const lines: string[] = [];
  if (info.vps) {
    const v = info.vps;
    const ram =
      v.mem_available_mb !== null && v.mem_total_mb !== null
        ? `${(v.mem_available_mb / 1024).toFixed(1)} / ${(v.mem_total_mb / 1024).toFixed(1)} GiB free` +
          (v.swap_used_mb ? ` (swap ${v.swap_used_mb} MiB)` : "")
        : "unknown";
    lines.push(`VPS (${v.host}, ${info.elapsed_ms} ms): RAM ${ram}`);
    lines.push(
      `  Wine maps: ${v.wine_installed_maps.join(", ") || "(none)"}` +
        (v.missing_cluster_maps.length ? `  [missing live: ${v.missing_cluster_maps.join(", ")}]` : ""),
    );
    if (v.payload) {
      lines.push(
        `  Payload:   v${v.payload.version ?? "?"} (${v.payload.sha256 ?? "?"}${v.payload.note ? ` — ${v.payload.note}` : ""})`,
      );
    }
    if (v.live_maps.length) {
      lines.push("  Live maps:");
      for (const m of v.live_maps) {
        const state = m.active ? `up(pid=${m.pid})` : "down";
        const af = m.arkfix
          ? `arkfix=${m.arkfix.sha256 || "?"} g${m.arkfix.gen ?? "?"}${m.arkfix.ok === false ? " FAIL" : m.arkfix.hot_swapped ? " hot" : m.arkfix.hot_swap ? " swap-ready" : ""}`
          : "arkfix=none";
        const lm = m.livemods
          ? `livemods=${m.livemods.sha256 || "?"} g${m.livemods.gen ?? "?"}${m.livemods.ok === false ? " FAIL" : ""}`
          : "livemods=none";
        const flags = [m.pending_change ? "pending" : "", m.last_rollback ? "rollback" : ""].filter(Boolean).join(",");
        lines.push(`    ${m.map.padEnd(14)} ${state.padEnd(15)} ${af.padEnd(32)} ${lm}${flags ? ` [${flags}]` : ""}`);
      }
    }
    if (v.warm_clients.length) {
      const ws = v.warm_clients
        .map((w) => `${w.testmap}(${w.serving && w.in_body ? `ready ${w.map ?? ""}` : `stale age=${w.age_s ?? "?"}s`})`)
        .join(", ");
      lines.push(`  Warm:      ${ws}`);
    }
  } else {
    lines.push(`VPS: offline (${info.elapsed_ms} ms)`);
  }
  const l = info.local;
  lines.push(
    `Local: pdbscan=${l.pdbscan.exists ? l.pdbscan.path : `MISSING (${l.pdbscan.path})`}` +
      (l.pdbscan.fromMainCheckout ? " (via main checkout)" : ""),
  );
  lines.push(
    `  ARK_DIR=${l.ark_dir} (${l.ark_dir_exists ? "ok" : "missing"}, d3d11=${l.d3d11_installed ? "INSTALLED" : "clean"}) mux=${l.ssh_mux_alive ? "warm" : "cold"}`,
  );
  lines.push(`  Windows-only tests (skipped by vps.ts test): ${l.windows_only_tests.join(", ")}`);
  return lines.join("\n");
}

export async function cmdInfo(args: string[]) {
  const asJson = args.includes("--json");
  const offline = args.includes("--offline");
  const info = await collectVpsInfo({ offline });
  console.log(asJson ? JSON.stringify(info, null, 2) : formatVpsInfo(info));
}
