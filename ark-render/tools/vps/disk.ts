// VPS disk guard: a free-space floor, LRU workspace pruning, and old-release pruning for /srv/ark.
//
// Why: on Dec 13 2026 the VPS disk hit 0 free because every agent worktree seeded a full
// multi-GB copy of the main target/ (see build.ts `syncPrelude`). Live map saves share this
// disk, so builds must refuse to run below a floor instead of filling it. Measured Dec 13:
// seeding cost 4,518,285,481 bytes and 4.8 s per worktree; an empty-start `arkfix` build
// (kache supplying the registry crates) finished in 9.7 s with a 128 MB target/.
import { shQuote } from "../lib/ssh.ts";

/** Refuse a VPS build below this much free space on `/` (GiB). Live saves must always have room. */
export const MIN_FREE_GB = 40;
export const MIN_FREE_KB = MIN_FREE_GB * 1024 * 1024;

/** LRU cap on `/srv/ark/dev-build-wt-*` workspace dirs (every flavor: plain, -dll, -live). */
export const MAX_WORKTREE_WORKSPACES = 12;

/** Oldest-first release dirs kept beyond the ones live.json/prev.json/current.json reference. */
export const KEEP_RELEASES = 3;

/** Never pruned, whatever the disk pressure: the three shared main workspaces. */
export const KEEP_WORKSPACES = ["/srv/ark/dev-build", "/srv/ark/dev-build-dll", "/srv/ark/dev-build-live"] as const;

/** How long a build may queue for its own workspace's build lock before refusing (seconds). */
export const BUILD_LOCK_TIMEOUT_S = 900;

export const WORKTREE_GLOB = "/srv/ark/dev-build-wt-*";
export const RELEASES_DIR = "/srv/ark/releases";

export interface DiskSnapshot {
  freeBytes: number;
  totalBytes: number;
  workspaces: number;
  workspaceBytes: number;
  releasesBytes: number;
}

/** Parses the `DISK ...` line from `diskStatusScript()` output; null when absent/malformed. */
export function parseDiskSnapshot(out: string): DiskSnapshot | null {
  const m = out.match(/^DISK free_bytes=(\d+) total_bytes=(\d+) workspaces=(\d+) workspace_bytes=(\d+) releases_bytes=(\d+)\s*$/m);
  if (!m) return null;
  return { freeBytes: Number(m[1]), totalBytes: Number(m[2]), workspaces: Number(m[3]), workspaceBytes: Number(m[4]), releasesBytes: Number(m[5]) };
}

const gib = (bytes: number) => `${(bytes / 1024 ** 3).toFixed(1)} GiB`;

/** One `vps info` line: free space against the floor, workspace count/size, releases size. */
export function formatDiskLine(s: DiskSnapshot): string {
  const below = s.freeBytes < MIN_FREE_GB * 1024 ** 3 ? " — BELOW FLOOR" : "";
  return `Disk:    ${gib(s.freeBytes)} free of ${gib(s.totalBytes)} (floor ${MIN_FREE_GB} GiB)${below} · ${s.workspaces} workspaces, ${gib(s.workspaceBytes)} · releases ${gib(s.releasesBytes)}`;
}

/** Bash for `vps info`: one `DISK ...` line with free/total, workspace count+size, releases size. */
export const DISK_STATUS_SCRIPT = `
dg_line=$(df -kP / | tail -n 1)
dg_total=$(printf '%s' "$dg_line" | awk '{print $2}')
dg_free=$(printf '%s' "$dg_line" | awk '{print $4}')
dg_count=0; dg_bytes=0
for dg_d in ${WORKTREE_GLOB}; do
  [ -d "$dg_d" ] || continue
  dg_count=$((dg_count + 1))
  dg_s=$(du -sb "$dg_d" 2>/dev/null | cut -f1)
  dg_bytes=$((dg_bytes + ${"$"}{dg_s:-0}))
done
dg_rel=0
[ -d ${RELEASES_DIR} ] && dg_rel=$(du -sb ${RELEASES_DIR} 2>/dev/null | cut -f1)
echo "DISK free_bytes=$((dg_free * 1024)) total_bytes=$((dg_total * 1024)) workspaces=$dg_count workspace_bytes=$dg_bytes releases_bytes=${"$"}{dg_rel:-0}"
`.trim();

/**
 * Shared bash helpers for the guard and `vps prune`. Uses globals set by the caller:
 * `DG_LABEL` (log prefix), `DG_FLOOR_KB`, `DG_RELEASE_MODE` ("floor" | "always"), `DG_DRY_RUN` (1|0).
 * A workspace is in use when its build lock is held (new-code builds hold it for the whole
 * remote script) or any process's cwd is inside it (old-code builds, `vps sh` sessions).
 */
export const DISK_BASH_FUNCS = `
dg_free_kb() { df -kP / | tail -n 1 | awk '{print $4}'; }
dg_ws_stamp() {
  local dg_d=$1 dg_s=0 dg_t dg_f
  for dg_f in "$dg_d/.last-used" "$dg_d/ark-render/.last-used" "$dg_d"; do
    [ -e "$dg_f" ] || continue
    dg_t=$(stat -c %Y "$dg_f" 2>/dev/null || echo 0)
    [ "$dg_t" -gt "$dg_s" ] && dg_s=$dg_t
  done
  echo "$dg_s"
}
dg_ws_in_use() {
  local dg_d=$1 dg_p dg_t dg_lock
  [ -d "$dg_d" ] || return 1
  for dg_lock in "$dg_d/.build.lock" "$dg_d/ark-render/.build.lock"; do
    if [ -e "$dg_lock" ] && ! flock -n "$dg_lock" true 2>/dev/null; then return 0; fi
  done
  for dg_p in /proc/[0-9]*/cwd; do
    dg_t=$(readlink "$dg_p" 2>/dev/null) || continue
    case "$dg_t" in "$dg_d"|"$dg_d"/*) return 0;; esac
  done
  return 1
}
dg_prune_releases() {
  local dg_root=${RELEASES_DIR} dg_refs dg_name dg_d dg_m dg_f dg_i=0
  DG_RELEASES_PRUNED=0
  [ -d "$dg_root" ] || return 0
  dg_refs=$(grep -hoE '"(release_sha|previous_live_sha|sha)": *"[^"]+"' "$dg_root/live.json" "$dg_root/prev.json" "$dg_root/current.json" 2>/dev/null | cut -d'"' -f4 | sort -u || true)
  dg_list=$(for dg_d in "$dg_root"/*/; do
    dg_name=$(basename "$dg_d")
    case "$dg_name" in *[!0-9a-f]*|'') continue;; esac
    [ \${#dg_name} -ge 7 ] || continue
    if printf '%s\\n' "$dg_refs" | grep -qx "$dg_name"; then continue; fi
    echo "$(stat -c %Y "$dg_d") $dg_d"
  done | sort -rn)
  while read -r dg_m dg_d; do
    [ -n "$dg_d" ] || continue
    dg_i=$((dg_i + 1))
    [ "$dg_i" -le ${KEEP_RELEASES} ] && continue
    if [ "\${DG_RELEASE_MODE:-floor}" = "floor" ] && [ "$(dg_free_kb)" -ge "$DG_FLOOR_KB" ]; then break; fi
    if [ "\${DG_DRY_RUN:-0}" = "1" ]; then
      echo "[\${DG_LABEL:-vps}] would prune old release $dg_d"
    else
      rm -rf "$dg_d"
      echo "[\${DG_LABEL:-vps}] pruned old release $dg_d"
    fi
    DG_RELEASES_PRUNED=$((DG_RELEASES_PRUNED + 1))
  done <<< "$dg_list"
  dg_list=$(ls -1t "$dg_root"/ark-*-* 2>/dev/null || true)
  dg_i=0
  for dg_f in $dg_list; do
    dg_i=$((dg_i + 1))
    [ "$dg_i" -le 5 ] && continue
    if [ "\${DG_RELEASE_MODE:-floor}" = "floor" ] && [ "$(dg_free_kb)" -ge "$DG_FLOOR_KB" ]; then break; fi
    if [ "\${DG_DRY_RUN:-0}" = "1" ]; then
      echo "[\${DG_LABEL:-vps}] would prune old release binary $dg_f"
    else
      rm -f "$dg_f"
      echo "[\${DG_LABEL:-vps}] pruned old release binary $dg_f"
    fi
    DG_RELEASES_PRUNED=$((DG_RELEASES_PRUNED + 1))
  done
}
`.trim();

export interface DiskGuardOpts {
  /** Prune workspaces idle longer than this (minutes). */
  idleMinutes: number;
}

/**
 * Bash prepended to every remote build script (via `syncPrelude`): takes this workspace's
 * build lock for the whole script, prunes other workspaces oldest-first when they are idle,
 * over the LRU cap, or needed to clear the free-space floor, then prunes old releases, and
 * refuses (exit 1, plain message) when still below the floor. Expects `$WS` already set.
 * The three main workspaces and the build's own workspace are never pruned here.
 */
export function diskGuardPrelude(label: string, opts: DiskGuardOpts): string {
  const keepCase = KEEP_WORKSPACES.map((k) => shQuote(k)).join("|");
  return `
DG_LABEL=${shQuote(label)}
DG_FLOOR_KB=${MIN_FREE_KB}
DG_RELEASE_MODE=floor
DG_DRY_RUN=0
${DISK_BASH_FUNCS}
mkdir -p "$WS"
touch "$WS/.last-used"
exec 9>"$WS/.build.lock"
if ! flock -w ${BUILD_LOCK_TIMEOUT_S} 9; then echo "[$DG_LABEL] REFUSED: timed out after ${BUILD_LOCK_TIMEOUT_S}s waiting for the build lock on $WS — another build is running there; retry when it finishes" >&2; exit 1; fi
dg_own_top="$WS"; case "$dg_own_top" in */ark-render) dg_own_top="\${dg_own_top%/ark-render}";; esac
dg_now=$(date +%s)
dg_free=$(dg_free_kb)
dg_pruned=0
dg_list=$(for dg_d in ${WORKTREE_GLOB}; do [ -d "$dg_d" ] || continue; echo "$(dg_ws_stamp "$dg_d") $dg_d"; done | sort -n)
dg_count=$(printf '%s\\n' "$dg_list" | grep -c . || true)
while read -r dg_stamp dg_d; do
  [ -n "$dg_d" ] || continue
  [ "$dg_d" = "$dg_own_top" ] && continue
  case "$dg_d" in ${keepCase}) continue;; esac
  dg_age_min=$(( (dg_now - dg_stamp) / 60 ))
  dg_reason=""
  if [ "$dg_age_min" -ge ${opts.idleMinutes} ]; then dg_reason="idle ${"${dg_age_min}"}m";
  elif [ "$dg_count" -gt ${MAX_WORKTREE_WORKSPACES} ] && [ "$dg_age_min" -ge 2 ]; then dg_reason="over workspace cap ${MAX_WORKTREE_WORKSPACES}";
  elif [ "$dg_free" -lt "$DG_FLOOR_KB" ]; then dg_reason="disk floor"; fi
  [ -n "$dg_reason" ] || continue
  if dg_ws_in_use "$dg_d"; then echo "[$DG_LABEL] keeping $dg_d in use (build running)" ; continue; fi
  dg_sz=$(du -sb "$dg_d" 2>/dev/null | cut -f1)
  rm -rf "$dg_d"
  dg_count=$((dg_count - 1))
  dg_pruned=$((dg_pruned + 1))
  echo "[$DG_LABEL] pruned workspace $dg_d ($dg_reason, ${"$"}{dg_sz:-0} bytes)"
  dg_free=$(dg_free_kb)
done <<< "$dg_list"
if [ "$dg_free" -lt "$DG_FLOOR_KB" ]; then
  dg_prune_releases
  dg_free=$(dg_free_kb)
fi
if [ "$dg_free" -lt "$DG_FLOOR_KB" ]; then
  echo "[$DG_LABEL] REFUSED: only $(awk -v k="$dg_free" 'BEGIN{printf "%.1f", k/1048576}') GB free on / (floor ${MIN_FREE_GB} GB) after pruning $dg_pruned workspace(s) and \${DG_RELEASES_PRUNED:-0} release(s). Live map saves share this disk — free space with 'openark vps prune --all --releases' and retry." >&2
  exit 1
fi
`;
}

export interface PruneScriptOpts {
  /** Glob of workspace dirs to consider. */
  pattern: string;
  /** Dirs never pruned (in addition to KEEP_WORKSPACES). */
  keep: string[];
  idleMinutes: number;
  dryRun: boolean;
  releases: boolean;
}

/** Bash for `vps prune`: idle workspace pruning honoring build locks, plus optional release pruning. */
export function pruneWorkspacesScript(opts: PruneScriptOpts): string {
  const keepCase = [...KEEP_WORKSPACES, ...opts.keep].map((k) => shQuote(k)).join("|");
  return `
set -euo pipefail
DG_LABEL=prune
DG_FLOOR_KB=${MIN_FREE_KB}
DG_RELEASE_MODE=always
DG_DRY_RUN=${opts.dryRun ? 1 : 0}
${DISK_BASH_FUNCS}
dg_pruned=0
dg_now=$(date +%s)
for dg_d in ${opts.pattern}; do
  [ -d "$dg_d" ] || continue
  case "$dg_d" in ${keepCase}) continue;; esac
  if dg_ws_in_use "$dg_d"; then echo "[prune] keeping $dg_d in use (build running)"; continue; fi
  dg_stamp=$(dg_ws_stamp "$dg_d")
  dg_age_min=$(( (dg_now - dg_stamp) / 60 ))
  [ "$dg_age_min" -ge ${opts.idleMinutes} ] || continue
  dg_sz=$(du -sh "$dg_d" 2>/dev/null | cut -f1 || echo "?")
  if [ "$DG_DRY_RUN" = "1" ]; then
    echo "[prune] would remove $dg_d ($dg_sz)"
  else
    rm -rf "$dg_d"
    echo "[prune] removed $dg_d ($dg_sz)"
  fi
  dg_pruned=$((dg_pruned + 1))
done
${opts.releases ? "dg_prune_releases\n" : ""}echo "[prune] ${opts.dryRun ? "matched" : "pruned"} $dg_pruned workspace(s) idle > ${opts.idleMinutes} min\${DG_RELEASES_PRUNED:+ and $DG_RELEASES_PRUNED release(s)}"
df -h / | tail -n 1
`;
}
