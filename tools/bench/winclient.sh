#!/usr/bin/env bash
# The Windows ARK client on the VPS (Wine, headless): builds its game folder from the server install plus the client's own exe/PDB, and runs it.
#
#   winclient.sh setup     (re)build /srv/ark/winclient/game: the client exe, PDB and small
#                          config folders from upload/ (copied once from the PC by
#                          `bun tools/vps.ts client-sync`), everything else linked from the
#                          server install, which has the same files minus textures/meshes.
#   winclient.sh preflight <map> [testmap]
#                          millisecond preflight: verifies <map> is installed on the VPS
#                          client, a slot is free (or warm client reusable), RAM >= 4 GiB,
#                          and d3d11.dll exists. Exits 2 with PREFLIGHT_FAIL on failure.
#   winclient.sh env       print the env a run needs (WINEPREFIX, ARK_DIR)
#   winclient.sh run <script.txt> <testmap> [switches]
#                          the bench script joined to a testmap (see run() below);
#                          from the PC: `bun tools/vps.ts client <script> [--testmap <name>]`
#                          in a free slot (up to WINCLIENT_SLOTS=4 clients at once, each on
#                          its own testmap)
#   winclient.sh warm-up|warm-status|warm-down <testmap>
#   winclient.sh start|follow|stop <unit>   the pieces run() uses (unit winclient-<slot>-<x>)
#
# Nothing here writes into /srv/ark/server: Content, Mods and Win64 are real folders of
# symlinks, so the client's own downloads, logs and saves land in winclient/ only.
set -euo pipefail
ROOT=${WINCLIENT_ROOT:-/srv/ark/winclient}
SRV=${WINCLIENT_SRV:-/srv/ark/server}
GAME=${WINCLIENT_GAME:-$ROOT/game}
UP=$ROOT/upload
WORKSHOP=/srv/ark/Steam/steamapps/workshop/content/346110 # the server's SteamCMD downloads
DLL=${WINCLIENT_DLL:-/srv/ark/dev-build-dll/target/x86_64-pc-windows-msvc/release/d3d11.dll} # bun tools/vps.ts build dll
MEMINFO=${WINCLIENT_MEMINFO:-/proc/meminfo}
# Wine with fsync (wine-staging-tkg, Kron4ek/Wine-Builds, unpacked here): the system's
# Wine 9 sends every wait on an event through wineserver, and the engine's loader and task
# threads wait constantly (3,700 server calls a second during a map load, 2026-12-07).
# With WINEFSYNC=1 those waits are futexes in the kernel.
if [ -x "$ROOT/wine/bin/wine" ]; then export PATH="$ROOT/wine/bin:$PATH" WINEFSYNC=1; fi

# Deterministic failures that must stop the run immediately and never be retried.
DETERMINISTIC_FAILURE_RE='TravelFailure|PendingConnectionFailure|Failed to load package|Missing map|Invalid authentication token|There is already a player|ConnectionTimeout|ModDLCNotInstalled|PackageMissing|LoadMapFailure|Bad password|Invalid password|Wrong password|Password mismatch'

setup() {
  [ -f "$UP/ShooterGame.exe" ] && [ -f "$UP/ShooterGame.pdb" ] || { echo "no client exe/PDB in $UP: run 'bun tools/vps.ts client-sync' from the PC" >&2; exit 1; }
  mkdir -p "$GAME/Engine" "$GAME/ShooterGame/Binaries/Win64" "$GAME/ShooterGame/Saved"
  # Engine binaries as a tree of symlinks, except Steam: no Steam client runs on the VPS,
  # so steam_api64.dll is the Goldberg emulator (offline, its own Steam id).
  [ -d "$GAME/Engine/Binaries" ] || cp -as "$SRV/Engine/Binaries" "$GAME/Engine/Binaries"
  S=$GAME/Engine/Binaries/ThirdParty/Steamworks/Steamv132/Win64
  rm -f "$S/steam_api64.dll"
  cp "$ROOT/goldberg/release/steam_api64.dll" "$S/steam_api64.dll"
  mkdir -p "$S/steam_settings"
  echo 346110 > "$S/steam_appid.txt"
  echo 346110 > "$GAME/ShooterGame/Binaries/Win64/steam_appid.txt"
  echo arkbench > "$S/steam_settings/force_account_name.txt"
  # The game is built on Steamworks 1.32: the emulator must hand out those interface
  # versions, or calls land in the wrong slots (BIsSubscribed came back false and the
  # game quit). The list is read from the original DLL the server ships.
  strings -n 8 "$SRV/Engine/Binaries/ThirdParty/Steamworks/Steamv132/Win64/steam_api64.dll" |
    grep -E '_INTERFACE_VERSION[_0-9]+$|^Steam[A-Za-z]+[0-9]{3}$' | sort -u > "$S/steam_interfaces.txt"
  for d in Content Config Plugins GlobalShaderCache-PCD3D_SM4.bin GlobalShaderCache-PCD3D_SM5.bin; do ln -sfn "$UP/tree/Engine/$d" "$GAME/Engine/$d"; done
  ln -sfn "$UP/tree/ShooterGame/Config" "$GAME/ShooterGame/Config"
  for f in AssetRegistry.bin ShooterGame.uproject; do ln -sfn "$UP/tree/ShooterGame/$f" "$GAME/ShooterGame/$f"; done

  # Content: everything from the server's, but Mods is the client's own folder: the game
  # installs mods there itself (as from Steam) from the Workshop items the server's
  # SteamCMD already downloaded, which the emulator lists as subscribed
  # (steam_settings/mods/<id>). Nothing is linked, so an install never writes into the
  # live servers' Content/Mods.
  mkdir -p "$GAME/ShooterGame/Content/Mods"
  for e in "$SRV"/ShooterGame/Content/*; do
    n=$(basename "$e")
    [ "$n" = Mods ] && continue
    [ -e "$GAME/ShooterGame/Content/$n" ] || ln -s "$e" "$GAME/ShooterGame/Content/$n"
  done
  find "$GAME/ShooterGame/Content/Mods" -maxdepth 1 -type l -delete
  mkdir -p "$S/steam_settings/mods"
  for e in "$WORKSHOP"/*; do ln -sfn "$e" "$S/steam_settings/mods/$(basename "$e")"; done

  # Win64: the server's DLLs (the same files the client ships), the client's exe and PDB.
  W=$GAME/ShooterGame/Binaries/Win64
  for e in "$SRV"/ShooterGame/Binaries/Win64/*; do
    n=$(basename "$e")
    case "$n" in ShooterGameServer.*) continue ;; esac
    [ -e "$W/$n" ] || ln -s "$e" "$W/$n"
  done
  ln -sfn "$UP/ShooterGame.exe" "$W/ShooterGame.exe"
  ln -sfn "$UP/ShooterGame.pdb" "$W/ShooterGame.pdb"
  echo "client game folder ready: $GAME"
}

base_prefix() {
  [ ! -f "$ROOT/prefix/system.reg" ] || return 0
  # No display and no sound card: Wine's null drivers, so no Xvfb runs at all.
  export WINEPREFIX=$ROOT/prefix WINEDEBUG=-all
  wineboot -i >/dev/null 2>&1
  wine reg add 'HKCU\Software\Wine\Drivers' /v Graphics /d null /f >/dev/null 2>&1
  wine reg add 'HKCU\Software\Wine\Drivers' /v Audio /d '' /f >/dev/null 2>&1
  wineserver -w
  unset WINEPREFIX
}

# Slots: each client has its own Wine prefix (its own wineserver; system files hard-linked
# from the base prefix) and its own copy of the game folder (50 MB, nearly all symlinks),
# so clients on different testmaps run at once without sharing a wineserver or files.
SLOTS=${WINCLIENT_SLOTS:-4}
slot_dir() { echo "$ROOT/slots/$1"; }
slot_of() { local u=${1#winclient-}; echo "${u%%-*}"; } # unit winclient-<slot>-<time>

# Dynamic map discovery over Content/Maps, Content/Mods, and SeekFreeContent/Maps.
# Prints sorted installed map names (one per line) without hardcoding any map names.
list_installed_maps() {
  local roots=("$GAME/ShooterGame/Content/Maps" "$GAME/ShooterGame/Content/Mods" "$GAME/ShooterGame/SeekFreeContent/Maps")
  local root d name base exact cand found_list=()
  local shopt_nullglob
  shopt_nullglob=$(shopt -p nullglob || true)
  shopt -s nullglob
  for root in "${roots[@]}"; do
    [ -d "$root" ] || continue
    local is_mods=0
    [[ "$root" == */Content/Mods ]] && is_mods=1
    for d in "$root"/*/; do
      [ -d "$d" ] || continue
      name=$(basename "$d")
      case "$name" in TestMaps|PGARK|*_sharedassets) continue ;; esac
      local files=("$d"*.umap)
      [ "${#files[@]}" -gt 0 ] || continue
      # Gameplay mods under Content/Mods/<numeric-id> ship a single tiny entrypoint .umap;
      # actual Workshop map mods have multiple sublevel .umap files or a named DLC folder.
      if [ "$is_mods" -eq 1 ] && [[ "$name" =~ ^[0-9]+$ ]] && [ "${#files[@]}" -le 1 ]; then
        continue
      fi
      base=$name
      base=${base%SubMaps}
      base=${base%Official}
      local name_low="${name,,}" base_low="${base,,}" f fname stem stem_low
      exact=""
      cand=""
      for f in "${files[@]}"; do
        fname=${f##*/}
        stem=${fname%.umap}
        stem_low=${stem,,}
        if [ "$stem_low" = "$name_low" ] || [ "$stem_low" = "${name_low}_p" ] || [ "$stem_low" = "$base_low" ] || [ "$stem_low" = "${base_low}_p" ]; then
          exact=$stem
          break
        fi
        if [ -z "$cand" ] && [[ "$stem" != *_* ]]; then
          case "$stem_low" in
            staging*|grid*|perimeter*|obelisks*|masteribl*|landscape*|persistent*|riversandlakes*|bossarena*|mainmenu*|shooterentry*) ;;
            *) cand=$stem ;;
          esac
        fi
      done
      if [ -n "$exact" ]; then
        found_list+=("$exact")
      elif [ -n "$cand" ]; then
        found_list+=("$cand")
      else
        found_list+=("$base")
      fi
    done
  done
  eval "$shopt_nullglob"
  if [ "${#found_list[@]}" -gt 0 ]; then
    printf '%s\n' "${found_list[@]}" | sort -u
  fi
}

# find_installed_map <map>: prints the matched .umap or map folder path and returns 0 if
# <map> is installed under $GAME, or returns 1 if absent. Works dynamically for ANY map.
find_installed_map() {
  local raw="${1:-}"
  local req="${raw%.umap}"
  [ -n "$req" ] || return 1
  local low="${req,,}"
  case "$low" in mainmenu|shooterentry) return 1 ;; esac
  local stem="$req"
  if [[ "$low" == *_p ]]; then stem="${req:0:${#req}-2}"; fi
  local stem_low="${stem,,}"
  local want1="${low}.umap" want2="${stem_low}_p.umap"

  local shopt_nullglob
  shopt_nullglob=$(shopt -p nullglob || true)
  shopt -s nullglob
  local roots=("$GAME/ShooterGame/Content/Maps" "$GAME/ShooterGame/Content/Mods" "$GAME/ShooterGame/SeekFreeContent/Maps")
  local root d f fname fname_low name name_low base base_low dir_hit=""
  for root in "${roots[@]}"; do
    [ -d "$root" ] || continue
    # Check top-level .umap files and immediate map/mod subdirectories (pure bash globbing, <10 ms).
    for f in "$root"/*.umap "$root"/*/*.umap; do
      [ -f "$f" ] || continue
      fname=${f##*/}
      fname_low=${fname,,}
      if [ "$fname_low" = "$want1" ] || [ "$fname_low" = "$want2" ]; then
        eval "$shopt_nullglob"
        echo "$f"
        return 0
      fi
    done
    # Subdirectory match (e.g. Genesis2, Aberration, TheIslandSubMaps, FjordurOfficial)
    # that actually contains at least one .umap file.
    for d in "$root"/*/; do
      [ -d "$d" ] || continue
      name=$(basename "$d")
      case "$name" in TestMaps|*_sharedassets) continue ;; esac
      name_low="${name,,}"
      base=$name
      base=${base%SubMaps}
      base=${base%Official}
      base_low="${base,,}"
      if [ "$name_low" = "$low" ] || [ "$name_low" = "$stem_low" ] || [ "$base_low" = "$low" ] || [ "$base_low" = "$stem_low" ]; then
        local dfiles=("$d"*.umap "$d"*/*.umap)
        if [ "${#dfiles[@]}" -gt 0 ]; then
          dir_hit="${dfiles[0]}"
          eval "$shopt_nullglob"
          echo "$dir_hit"
          return 0
        fi
      fi
    done
  done
  eval "$shopt_nullglob"
  return 1
}

warm_meta() { echo "$ROOT/warm/$1.json"; }

# warm_is_healthy <testmap>: returns 0 when <testmap> already has an active warm client
# serving in a body with a fresh heartbeat (<= 20 s).
warm_is_healthy() {
  local tm="${1:-}" meta old_unit old_w serving in_body unix_s now_s
  [ -n "$tm" ] || return 1
  meta=$(warm_meta "$tm")
  [ -f "$meta" ] || return 1
  old_unit=$(jq -r .unit "$meta" 2>/dev/null || true)
  old_w=$(jq -r .win64 "$meta" 2>/dev/null || true)
  [ -n "$old_unit" ] && systemctl --user is-active --quiet "$old_unit" 2>/dev/null && [ -f "$old_w/ark-bench-status.json" ] || return 1
  serving=$(jq -r '.serving // false' "$old_w/ark-bench-status.json" 2>/dev/null || echo false)
  in_body=$(jq -r '.in_body // false' "$old_w/ark-bench-status.json" 2>/dev/null || echo false)
  unix_s=$(jq -r '.unix_s // 0' "$old_w/ark-bench-status.json" 2>/dev/null || echo 0)
  now_s=$(date +%s)
  [ "$serving" = true ] && [ "$in_body" = true ] && [ $((now_s - unix_s)) -le 20 ]
}

# preflight <map> [testmap]: fast (<100 ms) pre-launch check. Exits 2 with PREFLIGHT_FAIL
# (non-retryable) if map files are absent, no slot is free, free RAM is below budget, or
# the client DLL is missing/empty.
preflight() {
  local map="${1:-}" tm="${2:-}"
  [ -n "$map" ] || { echo "PREFLIGHT_FAIL: usage: winclient.sh preflight <map> [testmap]" >&2; return 2; }
  local t0_ms
  t0_ms=$(date +%s%3N 2>/dev/null || echo 0)

  # 1. Map installed check (general for any map).
  local matched=""
  if ! matched=$(find_installed_map "$map"); then
    local installed
    installed=$(list_installed_maps | awk 'NR>1{printf ", "} {printf "%s", $0}' || true)
    [ -n "$installed" ] || installed="(none found under $GAME/ShooterGame/Content)"
    echo "PREFLIGHT_FAIL: map '$map' is not installed on VPS client (installed: $installed)" >&2
    return 2
  fi

  # 2. Client DLL present and non-empty.
  if [ ! -s "$DLL" ]; then
    echo "PREFLIGHT_FAIL: client DLL missing or empty at $DLL (run 'bun tools/vps.ts build dll')" >&2
    return 2
  fi

  # If reusing an already-warm healthy client for this testmap, no new slot or RAM is needed.
  if [ -n "$tm" ] && warm_is_healthy "$tm"; then
    local dt=$(( $(date +%s%3N 2>/dev/null || echo 0) - t0_ms ))
    echo "[preflight] ok (${dt} ms): map=$map (${matched#$GAME/}) warm_reuse=$tm dll=$(basename "$DLL")"
    return 0
  fi

  # 3. Free client slot check.
  local free_slot="" n
  mkdir -p "$ROOT/slots"
  for n in $(seq 1 "$SLOTS"); do
    if [ -z "$(systemctl --user list-units --state=active,activating,deactivating --no-legend "winclient-$n-*" 2>/dev/null || true)" ] &&
       ( exec {fd}>"$ROOT/slots/$n.lock" && flock -n "$fd" ) 2>/dev/null; then
      free_slot=$n
      break
    fi
  done
  if [ -z "$free_slot" ]; then
    echo "PREFLIGHT_FAIL: all $SLOTS client slots are busy (WINCLIENT_SLOTS raises it)" >&2
    return 2
  fi

  # 4. Free RAM check (MemAvailable >= WINCLIENT_MIN_AVAIL_MB, default 4096 MiB).
  local min_mb=${WINCLIENT_MIN_AVAIL_MB:-4096}
  local avail_mb=0
  if [ -r "$MEMINFO" ]; then
    avail_mb=$(awk '/^MemAvailable:/ { printf "%d", int($2 / 1024) }' "$MEMINFO")
    if [ "${avail_mb:-0}" -lt "$min_mb" ]; then
      echo "PREFLIGHT_FAIL: insufficient free RAM (${avail_mb} MiB available < ${min_mb} MiB required; override WINCLIENT_MIN_AVAIL_MB)" >&2
      return 2
    fi
  fi

  local dt=$(( $(date +%s%3N 2>/dev/null || echo 0) - t0_ms ))
  echo "[preflight] ok (${dt} ms): map=$map (${matched#$GAME/}) free_slot=$free_slot avail_ram=${avail_mb}MiB dll=$(basename "$DLL")"
  return 0
}

# slot_ready <n>: the slot's prefix (made once) and a fresh game folder for this run.
slot_ready() {
  local d p g
  d=$(slot_dir "$1"); p=$d/prefix; g=$d/game
  base_prefix
  if [ ! -f "$p/system.reg" ]; then
    rm -rf "$p"; mkdir -p "$p"
    cp -al "$ROOT/prefix/drive_c" "$p/drive_c"
    rm -rf "$p/drive_c/users"; cp -a "$ROOT/prefix/drive_c/users" "$p/drive_c/users"
    cp -a "$ROOT/prefix/dosdevices" "$ROOT"/prefix/*.reg "$p/"
    cp -a "$ROOT/prefix/.update-timestamp" "$p/" 2>/dev/null || true
  fi
  rm -rf "$g"; cp -a "$GAME" "$g"
  rm -rf "$g/ShooterGame/Saved/Logs"; mkdir -p "$g/ShooterGame/Saved/Logs"
  # The map load blocks for ~6 minutes, and the client's own connection then times out
  # (300 s in DefaultEngine.ini) the moment the load ends: PendingConnectionFailure on
  # every first join (2026-12-07). Off-PC testmaps wait as long on the server side.
  local ini=$g/ShooterGame/Saved/Config/WindowsNoEditor/Engine.ini
  mkdir -p "$(dirname "$ini")"
  touch "$ini"
  awk -v s='[/Script/OnlineSubsystemUtils.IpNetDriver]' -v k='InitialConnectTimeout=1800.0\nConnectionTimeout=1800.0' '
    /^(InitialConnectTimeout|ConnectionTimeout)=/ { next }
    { sub(/\r$/, ""); print } $0 == s { print k; done = 1 }
    END { if (!done) print "\n" s "\n" k }' "$ini" > "$ini.tmp"
  mv "$ini.tmp" "$ini"
}

# start <unit> <args...>: ShooterGame.exe under Wine in a systemd job, in the unit's slot
# (unit winclient-<slot>-<anything>). RAM is limited with no swap so a runaway client is
# killed instead of pushing the live maps into swap (2026-12-07: a stuck client put 11 GB
# in swap before this). Prints the unit name.
start() {
  local unit=$1; shift
  local d; d=$(slot_dir "$(slot_of "$unit")")
  [ -d "$d/game" ] || slot_ready "$(slot_of "$unit")"
  WINEPREFIX=$d/prefix wineserver -k 2>/dev/null || true
  systemd-run --user --quiet --unit="$unit" --collect \
    -p MemoryMax="${WINCLIENT_RAM:-5G}" -p MemorySwapMax=0 -p OOMScoreAdjust=1000 -p Nice=10 -p TimeoutStopSec=10 \
    --working-directory="$d/game/ShooterGame/Binaries/Win64" \
    -E WINEPREFIX="$d/prefix" -E PATH -E WINEFSYNC="${WINEFSYNC:-0}" -E WINEDEBUG="${WINEDEBUG:--all}" -E "WINEDLLOVERRIDES=d3d11=n,b" \
    /bin/sh -c 'wine ShooterGame.exe "$@"; s=$?; wineserver -k; exit $s' sh "$@"
  echo "$unit"
}

# follow <unit>: the DLL's events as the game writes them, until the game exits.
follow() {
  local pid
  pid=$(systemctl --user show -p MainPID --value "$1")
  [ "$pid" != 0 ] || { echo "$1 is not running" >&2; return 1; }
  tail -n +1 -F --pid="$pid" "$(slot_dir "$(slot_of "$1")")/game/ShooterGame/Binaries/Win64/ark-render-diag.jsonl" 2>/dev/null
}

stop() { systemctl --user stop "$1" 2>/dev/null || true; WINEPREFIX=$(slot_dir "$(slot_of "$1")")/prefix wineserver -k 2>/dev/null || true; }

# last_client_error <win64_dir>: extract the real last error line from diag JSONL,
# ShooterGame.log, or ark-render.log when the client exits early.
last_client_error() {
  local w="$1" line=""
  if [ -f "$w/ark-render-diag.jsonl" ]; then
    line=$(jq -r 'select(.kind == "exit_requested" or .kind == "exception" or .kind == "failed" or .kind == "travel_failure" or .kind == "net_failure") | "\(.kind): \(.msg)"' "$w/ark-render-diag.jsonl" 2>/dev/null | tail -n 1 || true)
    if [ -n "$line" ]; then echo "$line"; return 0; fi
  fi
  local sg_log="$w/../../Saved/Logs/ShooterGame.log"
  if [ -f "$sg_log" ]; then
    line=$(grep -iE 'error|fatal|assert|travel|failure|missing|failed to load|exception' "$sg_log" 2>/dev/null | tail -n 1 || true)
    [ -n "$line" ] || line=$(grep -v '^[[:space:]]*$' "$sg_log" 2>/dev/null | tail -n 1 || true)
    if [ -n "$line" ]; then echo "ShooterGame.log: $line"; return 0; fi
  fi
  if [ -f "$w/ark-render.log" ]; then
    line=$(grep -iE 'error|fatal|fail|exception|crash|timeout' "$w/ark-render.log" 2>/dev/null | tail -n 1 || true)
    [ -n "$line" ] || line=$(grep -v '^[[:space:]]*$' "$w/ark-render.log" 2>/dev/null | tail -n 1 || true)
    if [ -n "$line" ]; then echo "ark-render.log: $line"; return 0; fi
  fi
  return 1
}

# Parse one diag JSONL line into "<kind>\t<msg>" (uses jq on VPS; falls back to python3/bun for local bash tests).
parse_diag_json() {
  if command -v jq >/dev/null 2>&1; then
    jq -r '[(.kind // ""), ((.msg // "") | gsub("[\r\n\t]+"; " "))] | @tsv' 2>/dev/null
  elif command -v python3 >/dev/null 2>&1; then
    python3 -c 'import json, re, sys
try:
  o = json.loads(sys.stdin.read())
  k = str(o.get("kind") or "")
  m = re.sub(r"[\r\n\t]+", " ", str(o.get("msg") or ""))
  print(f"{k}\t{m}")
except Exception:
  sys.exit(1)' 2>/dev/null
  else
    return 1
  fi
}

# watch_client <mode: warm|run> <win64_dir> <t0>: phase-progress watchdog reading diag JSONL
# from stdin. Heartbeats (alive|hitch|heartbeat|busy) NEVER reset wall-clock phase deadlines.
# Sets WATCH_VERDICT ("ok" or reason) and WATCH_EXIT_CODE (0=ok, 1=transient/timeout, 2=deterministic).
watch_client() {
  local mode="$1" wdir="$2" t0="$3"
  local boot_budget=${WINCLIENT_BOOT_BUDGET_S:-60}
  local menu_budget=${WINCLIENT_MENU_BUDGET_S:-60}
  local join_budget=${WINCLIENT_JOIN_BUDGET_S:-60}
  local load_budget=${WINCLIENT_LOAD_BUDGET_S:-600}
  local silence_budget=${WINCLIENT_SILENCE_BUDGET_S:-90}
  local run_budget=${WINCLIENT_RUN_BUDGET_S:-0}

  local phase="boot"
  local phase_start=$SECONDS
  local phase_budget=$boot_budget
  local phase_deadline=$((SECONDS + boot_budget))
  local join_t=-1
  local last_event_s=$SECONDS
  WATCH_VERDICT=""
  WATCH_EXIT_CODE=1

  local line rc parsed kind msg safe_msg now rem silence_rem wait_s
  while :; do
    now=$SECONDS
    if [ "$phase" != "in_world" ] && [ "$now" -ge "$phase_deadline" ]; then
      if [ "$phase" = "map_loading" ] && [ "$join_t" -ge 0 ]; then
        WATCH_VERDICT="phase 'map_loading' timed out after $((now - join_t)) s from join_sent (budget ${load_budget} s)"
      else
        WATCH_VERDICT="phase '${phase}' timed out after $((now - phase_start)) s (budget ${phase_budget} s)"
      fi
      WATCH_EXIT_CODE=1
      break
    fi
    if [ "$phase" = "in_world" ] && [ "$run_budget" -gt 0 ] && [ $((now - t0)) -ge "$run_budget" ]; then
      WATCH_VERDICT="run exceeded WINCLIENT_RUN_BUDGET_S (${run_budget} s)"
      WATCH_EXIT_CODE=1
      break
    fi
    silence_rem=$((last_event_s + silence_budget - now))
    if [ "$silence_rem" -le 0 ]; then
      WATCH_VERDICT="no event from the game for ${silence_budget} s (phase '${phase}'): hung"
      WATCH_EXIT_CODE=1
      break
    fi

    wait_s=$silence_rem
    if [ "$phase" != "in_world" ]; then
      rem=$((phase_deadline - now))
      [ "$rem" -lt "$wait_s" ] && wait_s=$rem
    elif [ "$run_budget" -gt 0 ]; then
      rem=$((t0 + run_budget - now))
      [ "$rem" -lt "$wait_s" ] && wait_s=$rem
    fi
    [ "$wait_s" -lt 1 ] && wait_s=1

    rc=0
    IFS= read -r -t "$wait_s" line || rc=$?
    if [ "$rc" -gt 128 ]; then
      # Timed out waiting for next line: loop top re-checks phase and silence deadlines.
      continue
    fi
    [ "$rc" -eq 0 ] || break

    now=$SECONDS
    # Re-check phase deadline BEFORE accepting heartbeat/event so continuous hitch spam
    # can never slip past the phase wall-clock budget.
    if [ "$phase" != "in_world" ] && [ "$now" -ge "$phase_deadline" ]; then
      if [ "$phase" = "map_loading" ] && [ "$join_t" -ge 0 ]; then
        WATCH_VERDICT="phase 'map_loading' timed out after $((now - join_t)) s from join_sent (budget ${load_budget} s)"
      else
        WATCH_VERDICT="phase '${phase}' timed out after $((now - phase_start)) s (budget ${phase_budget} s)"
      fi
      WATCH_EXIT_CODE=1
      break
    fi
    last_event_s=$now

    parsed=$(parse_diag_json <<<"$line") || continue
    IFS=$'\t' read -r kind msg <<<"$parsed"
    [ -n "$kind" ] || continue
    safe_msg=$(sed -E 's/(Password=)[^? ]+/\1***/g' <<<"$msg")

    # 1. Immediate (<1 s) failure checks in EVERY phase.
    case "$kind" in
      travel_failure)
        printf '[%5ds] [%s] %s: %s\n' $((now - t0)) "$phase" "$kind" "$safe_msg"
        WATCH_VERDICT="DETERMINISTIC_FAIL: travel_failure: $safe_msg"
        WATCH_EXIT_CODE=2
        break
        ;;
      net_failure)
        printf '[%5ds] [%s] %s: %s\n' $((now - t0)) "$phase" "$kind" "$safe_msg"
        if grep -qiE "$DETERMINISTIC_FAILURE_RE|BuildIdMismatch|OutdatedClient|OutdatedServer|TotalConversionIDMismatch|ModMisMatch|PGTerrainMismatch|FailureReceived|NetDriver" <<<"$msg"; then
          WATCH_VERDICT="DETERMINISTIC_FAIL: net_failure: $safe_msg"
          WATCH_EXIT_CODE=2
        else
          WATCH_VERDICT="net_failure: $safe_msg"
          WATCH_EXIT_CODE=1
        fi
        break
        ;;
      failed)
        printf '[%5ds] [%s] %s: %s\n' $((now - t0)) "$phase" "$kind" "$safe_msg"
        if grep -qiE "$DETERMINISTIC_FAILURE_RE|unknown step" <<<"$msg"; then
          WATCH_VERDICT="DETERMINISTIC_FAIL: $safe_msg"
          WATCH_EXIT_CODE=2
        else
          WATCH_VERDICT="$safe_msg"
          WATCH_EXIT_CODE=1
        fi
        break
        ;;
      exception)
        printf '[%5ds] [%s] %s: %s\n' $((now - t0)) "$phase" "$kind" "$safe_msg"
        WATCH_VERDICT="exception: $safe_msg"
        WATCH_EXIT_CODE=1
        break
        ;;
    esac

    if grep -qiE "$DETERMINISTIC_FAILURE_RE" <<<"$msg"; then
      printf '[%5ds] [%s] %s: %s\n' $((now - t0)) "$phase" "$kind" "$safe_msg"
      WATCH_VERDICT="DETERMINISTIC_FAIL: ${kind}: $safe_msg"
      WATCH_EXIT_CODE=2
      break
    fi

    if [ "$kind" = "bench" ] && [[ "$msg" == *"unknown step"* ]]; then
      printf '[%5ds] [%s] %s: %s\n' $((now - t0)) "$phase" "$kind" "$safe_msg"
      WATCH_VERDICT="DETERMINISTIC_FAIL: $safe_msg"
      WATCH_EXIT_CODE=2
      break
    fi

    # Bounce back to MainMenu after join_sent = travel failed / missing map / kicked.
    # Stale alive/hitch/heartbeat snapshots repeat cached MainMenu during handshake/load,
    # so only non-heartbeat events (bench, bench_at_menu, map, etc.) trigger bounce detection.
    if [ "$join_t" -ge 0 ]; then
      case "$kind" in
        alive|hitch|heartbeat|busy) ;;
        bench_at_menu)
          printf '[%5ds] [%s] %s: %s\n' $((now - t0)) "$phase" "$kind" "$safe_msg"
          WATCH_VERDICT="DETERMINISTIC_FAIL: bounced back to MainMenu after join_sent ($safe_msg)"
          WATCH_EXIT_CODE=2
          break
          ;;
        *)
          if grep -qi 'MainMenu' <<<"$msg"; then
            printf '[%5ds] [%s] %s: %s\n' $((now - t0)) "$phase" "$kind" "$safe_msg"
            WATCH_VERDICT="DETERMINISTIC_FAIL: bounced back to MainMenu after join_sent ($safe_msg)"
            WATCH_EXIT_CODE=2
            break
          fi
          ;;
      esac
    fi

    # 2. Terminal success events.
    if [ "$mode" = "warm" ] && [ "$kind" = "serve_ready" ]; then
      printf '[%5ds] [%s] %s: %s\n' $((now - t0)) "$phase" "$kind" "$safe_msg"
      WATCH_VERDICT=ok
      WATCH_EXIT_CODE=0
      break
    fi
    if [ "$mode" = "run" ] && [ "$kind" = "done" ]; then
      printf '[%5ds] [%s] %s: %s\n' $((now - t0)) "$phase" "$kind" "$safe_msg"
      WATCH_VERDICT=ok
      WATCH_EXIT_CODE=0
      break
    fi

    # 3. Noisy heartbeat events: NEVER reset phase deadlines.
    case "$kind" in
      alive|hitch|heartbeat)
        continue
        ;;
      busy)
        # Under Wine, LoadMap blocks the game thread synchronously after join_sent and emits
        # only `busy: game thread busy for N s`. Transition join_sent -> map_loading once,
        # anchored to join_t + load_budget (subsequent busy events NEVER extend the deadline).
        if [ "$phase" = "join_sent" ] && grep -qi 'game thread busy' <<<"$msg"; then
          phase="map_loading"
          phase_start=$now
          phase_budget=$load_budget
          phase_deadline=$((join_t + load_budget))
          printf '[%5ds] [map_loading] map load started (%s; budget %ds from join_sent)\n' $((now - t0)) "$safe_msg" "$load_budget"
        fi
        continue
        ;;
    esac

    # 4. Forward phase transitions (monotonic; never reset deadlines on repeated states).
    case "$phase" in
      boot)
        if [ "$kind" = "join" ] || { [ "$kind" = "bench" ] && [[ "$msg" == joining\ * ]]; }; then
          phase="join_sent"
          phase_start=$now
          join_t=$now
          phase_budget=$join_budget
          phase_deadline=$((now + join_budget))
        elif [ "$kind" = "bench_at_menu" ] || { [ "$kind" = "bench" ] && grep -qiE 'the game shows |at MainMenu|waiting on step 1: Join' <<<"$msg"; }; then
          phase="menu"
          phase_start=$now
          phase_budget=$menu_budget
          phase_deadline=$((now + menu_budget))
        fi
        ;;
      menu)
        if [ "$kind" = "join" ] || { [ "$kind" = "bench" ] && [[ "$msg" == joining\ * ]]; }; then
          phase="join_sent"
          phase_start=$now
          join_t=$now
          phase_budget=$join_budget
          phase_deadline=$((now + join_budget))
        fi
        ;;
      join_sent)
        if [ "$kind" = "bench" ]; then
          if grep -qi 'the game shows ' <<<"$msg" && ! grep -qiE 'the game shows (MainMenu|no map)' <<<"$msg"; then
            if [ "$mode" = "run" ] && grep -qi 'joined to a server' <<<"$msg"; then
              phase="in_world"
              phase_start=$now
            else
              phase="map_loading"
              phase_start=$now
              phase_budget=$load_budget
              phase_deadline=$((join_t + load_budget))
            fi
          elif grep -qi 'loading starts' <<<"$msg"; then
            phase="map_loading"
            phase_start=$now
            phase_budget=$load_budget
            phase_deadline=$((join_t + load_budget))
          fi
        fi
        ;;
      map_loading)
        if [ "$mode" = "run" ] && [ "$kind" = "bench" ] && grep -qi 'the game shows ' <<<"$msg" && ! grep -qiE 'the game shows (MainMenu|no map)' <<<"$msg"; then
          phase="in_world"
          phase_start=$now
        fi
        ;;
    esac

    printf '[%5ds] [%s] %s: %s\n' $((now - t0)) "$phase" "$kind" "$safe_msg"
  done

  if [ -z "$WATCH_VERDICT" ]; then
    local err_hint=""
    err_hint=$(last_client_error "$wdir" 2>/dev/null || true)
    if [ -n "$err_hint" ]; then
      WATCH_VERDICT="the game exited early in phase '${phase}' ($err_hint)"
      if grep -qiE "$DETERMINISTIC_FAILURE_RE" <<<"$err_hint"; then
        WATCH_VERDICT="DETERMINISTIC_FAIL: $WATCH_VERDICT"
        WATCH_EXIT_CODE=2
      fi
    else
      WATCH_VERDICT="the game exited early in phase '${phase}'"
    fi
  fi
}

# keep <Win64> <out>: the run's results out of the slot, the DLL and script out of the game.
keep() {
  for f in "$1"/ark-render* "$1"/ark-bench-results.txt "$1"/ark-session-report*; do
    if [ -e "$f" ]; then cp "$f" "$2/"; fi
  done
  rm -f "$1/d3d11.dll" "$1/ark-bench.txt"
}

# run <script.txt> <testmap> [switches...]: the bench script against a running testmap
# (made with `--offpc-client`), with the DLL from the VPS build. Prints the game's steps
# as they happen; results land in $ROOT/runs/<time>-<script>/ (path printed last).
# Exit 2 on preflight/deterministic failure, exit 1 on timeout/early-exit.
run() {
  local script=$1 tm=$2; shift 2
  local st W lockfd tm_map
  st=$(ark testmap status "$tm" --json) || { echo "no testmap $tm (ark testmap up $tm --offpc-client --wait)" >&2; exit 1; }
  [ "$(jq -r .state <<<"$st")" = online ] || { echo "testmap $tm is $(jq -r .state <<<"$st"), not online" >&2; exit 1; }
  [ "$(jq -r .offpc_client <<<"$st")" = true ] || { echo "testmap $tm turns the off-PC client away: make it with --offpc-client" >&2; exit 1; }
  tm_map=$(jq -r '.map // empty' <<<"$st")
  if [ -n "$tm_map" ]; then
    preflight "$tm_map" || exit $?
  fi
  # A free slot, held (flock) until this run ends. (-arknosample below: the 1 ms sampler
  # doubles a load under Wine, and these runs prove behaviour, not speed.)
  local slot="" n
  mkdir -p "$ROOT/slots"
  for n in $(seq 1 "$SLOTS"); do
    exec {lockfd}>"$ROOT/slots/$n.lock"
    # A client whose run() died (dropped ssh) may still be playing in a slot.
    if flock -n "$lockfd" && [ -z "$(systemctl --user list-units --state=active,activating,deactivating --no-legend "winclient-$n-*")" ]; then slot=$n; break; fi
    exec {lockfd}>&-
  done
  [ -n "$slot" ] || { echo "PREFLIGHT_FAIL: all $SLOTS client slots are busy (WINCLIENT_SLOTS raises it)" >&2; exit 2; }
  slot_ready "$slot"
  W=$(slot_dir "$slot")/game/ShooterGame/Binaries/Win64
  local out=$ROOT/runs/$(date +%Y-%m-%d-%H%M%S)-$(basename "$script" .txt)
  mkdir -p "$out"
  # Removed, never written through: Win64 is links to the server's files.
  rm -f "$W"/ark-render* "$W"/ark-bench* "$W"/ark-session-report* "$W/d3d11.dll"
  cp "$DLL" "$W/d3d11.dll"
  { echo "join 127.0.0.1:$(jq -r .game_port <<<"$st")?Password=$(jq -r .server_password <<<"$st")"
    echo "cmd EnableCheats $(jq -r .admin_password <<<"$st")"
    sed "s/{admin-password}/$(jq -r .admin_password <<<"$st")/g" "$script"; } > "$W/ark-bench.txt"
  local unit=winclient-$slot-$(date +%s)
  start "$unit" -arkbench -arkoffpc "-arkqport=$(jq -r .query_port <<<"$st")" -nosplash -NoBattlEye -noepic \
    -arkheadless -unattended -nosound -ResX=320 -ResY=180 -windowed -arknosample "$@" >/dev/null
  # Whoever started this run leaving (ssh -tt hangs up) stops this client, and only it.
  trap 'stop "$unit"; keep "$W" "$out"; exit 130' HUP INT TERM
  local t0=$SECONDS
  watch_client run "$W" "$t0" < <(follow "$unit")
  stop "$unit"
  keep "$W" "$out"
  grep -h '^result ' "$out/ark-bench-results.txt" 2>/dev/null || true
  echo "results: $out"
  if [ "$WATCH_VERDICT" != ok ]; then
    echo "FAILED: $WATCH_VERDICT" >&2
    exit "${WATCH_EXIT_CODE:-1}"
  fi
}

# warm-up <testmap> [switches...]: keep one headless Wine client in a body on <testmap>
# running `Step::Serve` (`ark-bench-status.json` + `ark-bench-req.txt`) so subsequent
# proofs take seconds instead of reloading the map. Returns as soon as `serve_ready` fires.
warm_up() {
  local tm=$1; shift
  local meta; meta=$(warm_meta "$tm")
  mkdir -p "$ROOT/warm" "$ROOT/slots"
  if [ -f "$meta" ]; then
    local old_unit old_w
    old_unit=$(jq -r .unit "$meta" 2>/dev/null || true)
    old_w=$(jq -r .win64 "$meta" 2>/dev/null || true)
    if warm_is_healthy "$tm"; then
      echo "[warm] client already in a body on $tm ($old_unit, $old_w)"
      cat "$old_w/ark-bench-status.json"
      return 0
    fi
    [ -n "$old_unit" ] && stop "$old_unit"
    rm -f "$meta"
  fi

  local st W slot="" n lockfd tm_map
  st=$(ark testmap status "$tm" --json) || { echo "no testmap $tm (ark testmap up $tm --offpc-client --wait)" >&2; exit 1; }
  [ "$(jq -r .state <<<"$st")" = online ] || { echo "testmap $tm is $(jq -r .state <<<"$st"), not online" >&2; exit 1; }
  [ "$(jq -r .offpc_client <<<"$st")" = true ] || { echo "testmap $tm turns the off-PC client away: make it with --offpc-client" >&2; exit 1; }
  tm_map=$(jq -r '.map // empty' <<<"$st")
  if [ -n "$tm_map" ]; then
    preflight "$tm_map" "$tm" || exit $?
  fi

  for n in $(seq 1 "$SLOTS"); do
    if [ -z "$(systemctl --user list-units --state=active,activating,deactivating --no-legend "winclient-$n-*")" ]; then
      exec {lockfd}>"$ROOT/slots/$n.lock"
      if flock -n "$lockfd"; then slot=$n; break; fi
      exec {lockfd}>&-
    fi
  done
  [ -n "$slot" ] || { echo "PREFLIGHT_FAIL: all $SLOTS client slots are busy (WINCLIENT_SLOTS raises it)" >&2; exit 2; }
  slot_ready "$slot"
  W=$(slot_dir "$slot")/game/ShooterGame/Binaries/Win64
  rm -f "$W"/ark-render* "$W"/ark-bench* "$W"/ark-session-report* "$W/d3d11.dll"
  cp "$DLL" "$W/d3d11.dll"
  {
    echo "join 127.0.0.1:$(jq -r .game_port <<<"$st")?Password=$(jq -r .server_password <<<"$st")"
    echo "cmd EnableCheats $(jq -r .admin_password <<<"$st")"
    echo "spawn"
    echo "serve"
  } > "$W/ark-bench.txt"
  local unit=winclient-$slot-warm-$tm
  local extra_args=("$@")
  # Under Wine, -onethread cuts cold map load from ~699 s to ~414 s by stopping 28 threads
  # from serializing on wineserver; opt out with -noonethread.
  local has_thread_flag=0
  for a in "${extra_args[@]}"; do
    [[ "$a" == "-onethread" || "$a" == "-noonethread" ]] && has_thread_flag=1
  done
  if [ "$has_thread_flag" -eq 0 ]; then extra_args=(-onethread "${extra_args[@]}"); fi
  start "$unit" -arkbench -arkoffpc "-arkqport=$(jq -r .query_port <<<"$st")" -nosplash -NoBattlEye -noepic \
    -arkheadless -unattended -nosound -ResX=320 -ResY=180 -windowed -arknosample "${extra_args[@]}" >/dev/null
  jq -n --arg unit "$unit" --arg slot "$slot" --arg win64 "$W" --arg tm "$tm" \
    '{unit:$unit,slot:($slot|tonumber),win64:$win64,testmap:$tm}' > "$meta.tmp"
  mv "$meta.tmp" "$meta"

  local t0=$SECONDS
  watch_client warm "$W" "$t0" < <(follow "$unit")
  if [ "$WATCH_VERDICT" != ok ]; then
    stop "$unit"
    rm -f "$meta" "$W/d3d11.dll" "$W/ark-bench.txt"
    echo "FAILED starting warm client on $tm: $WATCH_VERDICT" >&2
    exit "${WATCH_EXIT_CODE:-1}"
  fi
  echo "[warm] warm client ready on $tm in $((SECONDS - t0)) s (unit $unit, dir $W)"
}

warm_status() {
  local tm=$1 meta
  meta=$(warm_meta "$tm")
  if [ ! -f "$meta" ]; then
    echo '{"active":false}'
    return 0
  fi
  local unit w active=false status='null'
  unit=$(jq -r .unit "$meta")
  w=$(jq -r .win64 "$meta")
  if systemctl --user is-active --quiet "$unit" 2>/dev/null; then active=true; fi
  if [ -f "$w/ark-bench-status.json" ]; then status=$(cat "$w/ark-bench-status.json"); fi
  jq -n --argjson active "$active" --arg unit "$unit" --arg win64 "$w" --arg tm "$tm" --argjson status "$status" \
    '{active:$active,unit:$unit,win64:$win64,testmap:$tm,status:$status}'
}

warm_down() {
  local tm=$1 meta
  meta=$(warm_meta "$tm")
  if [ ! -f "$meta" ]; then
    echo "[warm] no warm client recorded for $tm"
    return 0
  fi
  local unit w
  unit=$(jq -r .unit "$meta")
  w=$(jq -r .win64 "$meta")
  if systemctl --user is-active --quiet "$unit" 2>/dev/null && [ -d "$w" ]; then
    local pid
    pid=$(systemctl --user show -p MainPID --value "$unit" 2>/dev/null || echo 0)
    printf '#id=shutdown\nquit\n' > "$w/ark-bench-req.txt.tmp"
    mv "$w/ark-bench-req.txt.tmp" "$w/ark-bench-req.txt"
    if [ -n "$pid" ] && [ "$pid" != 0 ]; then
      watch-run wait --pid "$pid" --stall 5 --quiet || true
    fi
  fi
  stop "$unit"
  rm -f "$w/d3d11.dll" "$w/ark-bench.txt" "$w/ark-bench-req.txt" "$w/ark-bench-status.json" "$meta"
  echo "[warm] stopped warm client on $tm ($unit)"
}

if [ "${WINCLIENT_SOURCE_ONLY:-0}" != 1 ]; then
  case "${1:-}" in
    setup) setup ;;
    preflight) shift; preflight "$@" ;;
    env) echo "WINEPREFIX=$ROOT/prefix ARK_DIR=$GAME" ;;
    start) shift; start "$@" ;;
    run) shift; run "$@" ;;
    warm-up) shift; warm_up "$@" ;;
    warm-status) shift; warm_status "$@" ;;
    warm-down) shift; warm_down "$@" ;;
    follow) follow "$2" ;;
    stop) stop "$2" ;;
    *) sed -n '2,20p' "$0"; exit 1 ;;
  esac
fi
