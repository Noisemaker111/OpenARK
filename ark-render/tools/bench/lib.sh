# Shared by the Linux server bench scripts (bench.sh, fixes-ab.sh, tickrate.sh, ...):
#   . "$(dirname "$0")/lib.sh"
# They drive a running map through libarkbench.so (arkbench.c): write <map>.ctl, read
# the one line per second it appends to <map>.stats. Waits follow those lines as they
# arrive, so they end on the server's own seconds and stop at once if it does.
D=/srv/ark/bench
# Map units per degree of latitude/longitude, to spread fake players over each map's land.
declare -A SCALE=([TheIsland]=8000 [Ragnarok]=13100 [Aberration_P]=8000 [Extinction]=6850 [Genesis]=10500 [Gen2]=14500)

# A testmap's bench name is test-<name> (ark testmap up sets ARK_BENCH to it).
map_pid() {
  case $1 in
    test-*)
      local tm=${1#test-}
      if [ -r "/srv/ark/testmaps/$tm/child.pid" ]; then
        cat "/srv/ark/testmaps/$tm/child.pid"
      else
        systemctl --user show -p MainPID --value "ark-test-$tm" 2>/dev/null || true
      fi
      ;;
    *) systemctl show -p MainPID --value "ark-map@$1" ;;
  esac
}

# N fake player lines spread over map M's land (same spots every run).
spots() { # map n
  awk -v n="$2" -v s="${SCALE[$1]:-8000}" 'BEGIN { srand(7); for (i = 0; i < n; i++) printf "player %.0f %.0f 0\n", (20 + rand() * 60 - 50) * s, (20 + rand() * 60 - 50) * s }'
}

# Replaces map M's control lines. `stats 1` keeps the per-second lines coming while a
# bench runs; reset_ctl leaves it out, so an idle cluster's stats files don't grow.
set_ctl() { # map lines...
  local m=$1; shift
  printf '%s\n' "stats 1" "$@" | sudo -u ark tee "$D/$m.ctl" >/dev/null
}

# Back to how the panel started the map: its own idle switch, no fake players, no stats.
reset_ctl() { # map
  echo "idle $(tr '\0' ' ' < "/proc/$(map_pid "$1")/cmdline" | grep -c nitradotest2)" | sudo -u ark tee "$D/$1.ctl" >/dev/null
}

# Prints the next N stats lines of map M as the server writes them (one per second of
# its ticking). Returns 1 if the server stops first.
next_stats() { # map n
  local m=$1 n=$2 got
  got=$(tail -n0 --pid="$(map_pid "$m")" -F "$D/$m.stats" 2>/dev/null | head -n "$n")
  [ -n "$got" ] && printf '%s\n' "$got"
  [ "$(printf '%s' "$got" | grep -c '')" -ge "$n" ]
}

# Waits N seconds of the server's ticking (settling after a control change).
settle() { # map n
  next_stats "$1" "$2" >/dev/null || { echo "ark-map@$1 stopped" >&2; return 1; }
}

# Game-process CPU in clock ticks, for a share of one core over a window.
proc_cpu() { awk '{print $14 + $15}' "/proc/$(map_pid "$1")/stat"; }

ROW_HEAD=$(printf '%-26s %8s %8s %8s %8s %8s %6s' setup ticks/s "work ms" "p99 ms" "gap ms" "gt_cpu" CPU)
# Records map M for N of its seconds and prints one row under ROW_HEAD: ticks per
# second, mean and worst-second p99 work per tick, gap between ticks (the most a
# player's input waits), game-thread CPU per tick, and the process's CPU (of one core).
row() { # map label seconds
  local m=$1 c0 c1 t0 lines
  c0=$(proc_cpu "$m"); t0=$(date +%s.%N)
  lines=$(next_stats "$m" "$3") || { printf '%-26s %s\n' "$2" "server stopped"; return 1; }
  c1=$(proc_cpu "$m")
  printf '%s\n' "$lines" | awk -v l="$2" -v cpu="$(awk -v a="$c0" -v b="$c1" -v t0="$t0" -v hz="$(getconf CLK_TCK)" -v now="$(date +%s.%N)" 'BEGIN { printf "%d", (b - a) / hz / (now - t0) * 100 }')" '
    { n++; f += $2; w += $3 * $2; if ($4 > p) p = $4; g += $6 * $2; c += $10 * $2 }
    END { if (!f) { printf "%-26s no ticks\n", l; exit }
      printf "%-26s %8.1f %8.2f %8.1f %8.2f %8.2f %5d%%\n", l, f / n, w / f / 1000, p / 1000, g / f / 1000, c / f / 1000, cpu }'
}
