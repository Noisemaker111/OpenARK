#!/usr/bin/env bash
# The Windows ARK client on the VPS (Wine, headless): builds its game folder from the server install plus the client's own exe/PDB, and runs it.
#
#   winclient.sh setup     (re)build /srv/ark/winclient/game: the client exe, PDB and small
#                          config folders from upload/ (copied once from the PC by
#                          `bun tools/vps.ts client-sync`), everything else linked from the
#                          server install, which has the same files minus textures/meshes.
#   winclient.sh env       print the env a run needs (WINEPREFIX, ARK_DIR)
#   winclient.sh run <script.txt> <testmap> [switches]
#                          the bench script joined to a testmap (see run() below);
#                          from the PC: `bun tools/vps.ts client <script> [--testmap <name>]`
#                          in a free slot (up to WINCLIENT_SLOTS=4 clients at once, each on
#                          its own testmap)
#   winclient.sh start|follow|stop <unit>   the pieces run() uses (unit winclient-<slot>-<x>)
#
# Nothing here writes into /srv/ark/server: Content, Mods and Win64 are real folders of
# symlinks, so the client's own downloads, logs and saves land in winclient/ only.
set -euo pipefail
ROOT=/srv/ark/winclient
SRV=/srv/ark/server
GAME=$ROOT/game
UP=$ROOT/upload
WORKSHOP=/srv/ark/Steam/steamapps/workshop/content/346110 # the server's SteamCMD downloads
DLL=${WINCLIENT_DLL:-/srv/ark/dev-build-dll/target/x86_64-pc-windows-msvc/release/d3d11.dll} # bun tools/vps.ts build dll
# Wine with fsync (wine-staging-tkg, Kron4ek/Wine-Builds, unpacked here): the system's
# Wine 9 sends every wait on an event through wineserver, and the engine's loader and task
# threads wait constantly (3,700 server calls a second during a map load, 2026-12-07).
# With WINEFSYNC=1 those waits are futexes in the kernel.
if [ -x "$ROOT/wine/bin/wine" ]; then export PATH="$ROOT/wine/bin:$PATH" WINEFSYNC=1; fi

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

# run <script.txt> <testmap> [switches...]: the bench script against a running testmap
# (made with `--offpc-client`), with the DLL from the VPS build. Prints the game's steps
# as they happen; results land in $ROOT/runs/<time>-<script>/ (path printed last).
# Exit 1 when the script failed, the game quit early, or the game went silent.
# keep <Win64> <out>: the run's results out of the slot, the DLL and script out of the game.
keep() {
  for f in "$1"/ark-render* "$1"/ark-bench-results.txt "$1"/ark-session-report*; do
    if [ -e "$f" ]; then cp "$f" "$2/"; fi
  done
  rm -f "$1/d3d11.dll" "$1/ark-bench.txt"
}

run() {
  local script=$1 tm=$2; shift 2
  local st W lockfd
  st=$(ark testmap status "$tm" --json) || { echo "no testmap $tm (ark testmap up $tm --offpc-client --wait)" >&2; exit 1; }
  [ "$(jq -r .state <<<"$st")" = online ] || { echo "testmap $tm is $(jq -r .state <<<"$st"), not online" >&2; exit 1; }
  [ "$(jq -r .offpc_client <<<"$st")" = true ] || { echo "testmap $tm turns the off-PC client away: make it with --offpc-client" >&2; exit 1; }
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
  [ -n "$slot" ] || { echo "all $SLOTS client slots are busy (WINCLIENT_SLOTS raises it)" >&2; exit 1; }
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
  local t0=$SECONDS verdict="" line kind
  # The DLL writes a line at least every 5 s while the game lives; 90 s of silence is a hang.
  while :; do
    local rc=0
    IFS= read -r -t 90 line || rc=$?
    if [ $rc -gt 128 ]; then verdict="no event from the game for 90 s: hung"; break; fi
    [ $rc -eq 0 ] || break
    kind=$(jq -r .kind <<<"$line" 2>/dev/null) || continue
    case "$kind" in
      alive|hitch|heartbeat|busy) continue ;;
      failed) verdict=$(jq -r .msg <<<"$line") ;;
      done) [ -n "$verdict" ] || verdict=ok ;;
    esac
    printf '[%5ds] %s: %s\n' $((SECONDS - t0)) "$kind" "$(jq -r .msg <<<"$line" | sed -E 's/(Password=)[^? ]+/\1***/g')"
  done < <(follow "$unit")
  stop "$unit"
  keep "$W" "$out"
  grep -h '^result ' "$out/ark-bench-results.txt" 2>/dev/null || true
  [ -n "$verdict" ] || verdict="the game exited before the script finished"
  echo "results: $out"
  [ "$verdict" = ok ] || { echo "FAILED: $verdict"; exit 1; }
}

warm_meta() { echo "$ROOT/warm/$1.json"; }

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
    if [ -n "$old_unit" ] && systemctl --user is-active --quiet "$old_unit" 2>/dev/null && [ -f "$old_w/ark-bench-status.json" ]; then
      local serving in_body unix_s now_s
      serving=$(jq -r '.serving // false' "$old_w/ark-bench-status.json" 2>/dev/null || echo false)
      in_body=$(jq -r '.in_body // false' "$old_w/ark-bench-status.json" 2>/dev/null || echo false)
      unix_s=$(jq -r '.unix_s // 0' "$old_w/ark-bench-status.json" 2>/dev/null || echo 0)
      now_s=$(date +%s)
      if [ "$serving" = true ] && [ "$in_body" = true ] && [ $((now_s - unix_s)) -le 20 ]; then
        echo "[warm] client already in a body on $tm ($old_unit, $old_w)"
        cat "$old_w/ark-bench-status.json"
        return 0
      fi
    fi
    [ -n "$old_unit" ] && stop "$old_unit"
    rm -f "$meta"
  fi

  local st W slot="" n lockfd
  st=$(ark testmap status "$tm" --json) || { echo "no testmap $tm (ark testmap up $tm --offpc-client --wait)" >&2; exit 1; }
  [ "$(jq -r .state <<<"$st")" = online ] || { echo "testmap $tm is $(jq -r .state <<<"$st"), not online" >&2; exit 1; }
  [ "$(jq -r .offpc_client <<<"$st")" = true ] || { echo "testmap $tm turns the off-PC client away: make it with --offpc-client" >&2; exit 1; }

  for n in $(seq 1 "$SLOTS"); do
    if [ -z "$(systemctl --user list-units --state=active,activating,deactivating --no-legend "winclient-$n-*")" ]; then
      exec {lockfd}>"$ROOT/slots/$n.lock"
      if flock -n "$lockfd"; then slot=$n; break; fi
      exec {lockfd}>&-
    fi
  done
  [ -n "$slot" ] || { echo "all $SLOTS client slots are busy (WINCLIENT_SLOTS raises it)" >&2; exit 1; }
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

  local t0=$SECONDS verdict="" line kind
  while :; do
    local rc=0
    IFS= read -r -t 90 line || rc=$?
    if [ $rc -gt 128 ]; then verdict="no event from the game for 90 s: hung"; break; fi
    [ $rc -eq 0 ] || break
    kind=$(jq -r .kind <<<"$line" 2>/dev/null) || continue
    case "$kind" in
      alive|hitch|heartbeat|busy) continue ;;
      failed) verdict=$(jq -r .msg <<<"$line"); break ;;
      bench)
        local bmsg; bmsg=$(jq -r .msg <<<"$line")
        if [[ "$bmsg" == *"unknown step"* ]]; then verdict="$bmsg"; break; fi
        ;;
      serve_ready) verdict=ok; printf '[%5ds] %s: %s\n' $((SECONDS - t0)) "$kind" "$(jq -r .msg <<<"$line")"; break ;;
    esac
    printf '[%5ds] %s: %s\n' $((SECONDS - t0)) "$kind" "$(jq -r .msg <<<"$line" | sed -E 's/(Password=)[^? ]+/\1***/g')"
  done < <(follow "$unit")
  if [ "$verdict" != ok ]; then
    stop "$unit"
    rm -f "$meta" "$W/d3d11.dll" "$W/ark-bench.txt"
    echo "FAILED starting warm client on $tm: ${verdict:-exited early}" >&2
    exit 1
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
    printf '#id=shutdown\nquit\n' > "$w/ark-bench-req.txt.tmp"
    mv "$w/ark-bench-req.txt.tmp" "$w/ark-bench-req.txt"
    local i
    for i in $(seq 1 25); do
      systemctl --user is-active --quiet "$unit" 2>/dev/null || break
      sleep 0.2
    done
  fi
  stop "$unit"
  rm -f "$w/d3d11.dll" "$w/ark-bench.txt" "$w/ark-bench-req.txt" "$w/ark-bench-status.json" "$meta"
  echo "[warm] stopped warm client on $tm ($unit)"
}

case "${1:-}" in
  setup) setup ;;
  env) echo "WINEPREFIX=$ROOT/prefix ARK_DIR=$GAME" ;;
  start) shift; start "$@" ;;
  run) shift; run "$@" ;;
  warm-up) shift; warm_up "$@" ;;
  warm-status) shift; warm_status "$@" ;;
  warm-down) shift; warm_down "$@" ;;
  follow) follow "$2" ;;
  stop) stop "$2" ;;
  *) sed -n '2,16p' "$0"; exit 1 ;;
esac
