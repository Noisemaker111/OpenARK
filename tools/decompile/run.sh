#!/usr/bin/env bash
# The decompile job (`openark decompile gen`, run by `compute` on a Linux machine with the RAM for it):
# Ghidra headless imports job/in/<exe> with its PDB beside it (names, types, signatures), runs auto
# analysis, then job/ExportDecompiled.java writes every function as C into decompile/<target>/.
# Ghidra and a JDK come from their GitHub releases into ~/.cache/openark-decompile, once per machine.
set -euo pipefail
target="${1:?target (server|client)}"
here="$(cd "$(dirname "$0")" && pwd)"
# The exe name is found here, not passed on the command line: a game exe name as an argument
# (ShooterGame.exe) makes compute's OS guess pin the job to Windows, though Ghidra only reads it.
case "$target" in
  client) exe=ShooterGame.exe ;;
  server) exe=ShooterGameServer.exe ;;
  *) echo "decompile: invalid target $target" >&2; exit 2 ;;
esac
if [ "${2:-}" = stream ]; then
  [ -s "$here/project.tgz" ] && [[ "${3:-}" =~ ^[0-9a-f]{64}$ ]] || { echo "missing project or executable hash" >&2; exit 1; }
else
  for input in "$exe" "${exe%.exe}.pdb"; do
    [ -s "$here/in/$input" ] || { echo "decompile: missing or empty $input" >&2; exit 1; }
  done
fi
repo="$(cd "$here/.." && pwd)"
cache="${XDG_CACHE_HOME:-$HOME/.cache}/openark-decompile"
ghidra_ver=12.2
ghidra_zip=ghidra_12.2_PUBLIC_20261016.zip
ghidra_url="https://github.com/NationalSecurityAgency/ghidra/releases/download/Ghidra_${ghidra_ver}_build/${ghidra_zip}"
jdk_url="https://github.com/adoptium/temurin25-binaries/releases/download/jdk-25.0.5.1%2B2/OpenJDK25U-jdk_x64_linux_hotspot_25.0.5.1_2.tar.gz"
mkdir -p "$cache"
avail_gb=$(( $(awk '/MemAvailable/{print $2}' /proc/meminfo) / 1048576 ))
exe_mb=$(( $(stat -c%s "$here/in/$exe" 2>/dev/null || echo 0) / 1048576 ))
min_gb=8
[ "$exe_mb" -ge 50 ] && min_gb=36
[ "$avail_gb" -ge "$min_gb" ] || { echo "decompile: only ${avail_gb} GB available, need ${min_gb}+ for ${exe} (${exe_mb} MB)"; exit 1; }
# Ghidra 12.2 needs Java 25 (Ghidra/application.properties application.java.min).
if ! command -v java >/dev/null || ! java -version 2>&1 | grep -qE 'version "(2[5-9]|[3-9][0-9])'; then
  if [ ! -x "$cache/jdk/bin/java" ]; then
    echo "decompile: fetching a JDK 25"
    rm -rf "$cache/jdk" && mkdir -p "$cache/jdk"
    curl -fsSL "$jdk_url" | tar -xz -C "$cache/jdk" --strip-components=1
  fi
  export JAVA_HOME="$cache/jdk" PATH="$cache/jdk/bin:$PATH"
fi
if [ ! -x "$cache/ghidra_${ghidra_ver}_PUBLIC/support/analyzeHeadless" ]; then
  echo "decompile: fetching Ghidra $ghidra_ver"
  curl -fsSL -o "$cache/$ghidra_zip" "$ghidra_url"
  echo "decompile: unpacking Ghidra $ghidra_ver"
  if command -v unzip >/dev/null; then
    (cd "$cache" && unzip -q -o "$ghidra_zip" && rm -f "$ghidra_zip")
  else
    (cd "$cache" && python3 -m zipfile -e "$ghidra_zip" . && rm -f "$ghidra_zip")
  fi
fi
if [ "${2:-}" = stream ]; then
  proj="$(mktemp -d /tmp/ghidra-proj-XXXXXX)"
  trap 'rm -rf -- "$proj"' EXIT
  tar -xzf "$here/project.tgz" -C "$proj" job.gpr job.rep
  sed -i -E "s/(NAME=\"OWNER\" TYPE=\"string\" VALUE=\")[^\"]*/\1$(id -un)/" "$proj/job.rep/project.prp"
  cpus=$(nproc)
  [ "$cpus" -le 10 ] || cpus=10
  echo "Saved project, batch range [$4,$5), up to $cpus cores"
  GHIDRA_HEADLESS_MAXMEM=9G timeout 105m "$cache/ghidra_${ghidra_ver}_PUBLIC/support/analyzeHeadless" "$proj" job \
    -process "$exe" -noanalysis -readOnly -max-cpu "$cpus" -scriptPath "$here" \
    -postScript ExportDecompiled.java "$repo/result" 60 "$3" stream "$4" "$5" 2>&1 | tee "$proj/job.log"
  grep -q 'STREAM COMPLETE' "$proj/job.log"
  exit
fi
# Leave real headroom for OS + native C++ decompile workers (Dec 15: 27.2 GB Java + 8 workers OOM'd a 32 GB VM, exit 137).
if [ "$avail_gb" -ge 44 ]; then
  analyze_gb=$(( avail_gb - 12 ))
  [ "$analyze_gb" -gt 48 ] && analyze_gb=48
else
  analyze_gb=$(( avail_gb * 3 / 4 ))
fi
decompile_gb=$(( avail_gb / 2 ))
[ "$decompile_gb" -gt 24 ] && decompile_gb=24
[ "$decompile_gb" -lt 8 ] && decompile_gb=8
cpus=$(nproc)
out="$repo/decompile/$target"
rm -rf "$out" && mkdir -p "$out"
# The analyzed project (PDB applied) is kept next to the C, so one function can be decompiled again in
# seconds without re-analyzing the exe (openark-engine ignores decompile/*/project/). Ghidra refuses a
# project path with a "." element (the job runs under ~/.cache), so it is built in /tmp and moved after.
proj="$(mktemp -d /tmp/ghidra-proj-XXXXXX)"
echo "decompile: $exe on $cpus cores, ${avail_gb} GB avail (analyze ${analyze_gb}G, export ${decompile_gb}G) -> $out"
t0=$(date +%s)
log="$out/ghidra.log"
: > "$log"
# Heartbeat every 30 s: elapsed, Ghidra's java + native decompile worker RSS/CPU, log size, and last line.
(
  while sleep 30; do # watch-run: ok (a progress reporter on a timer, not a wait on any event)
    pid=$(pgrep -f 'ghidra\.Ghidra|GhidraLauncher' | head -1 || true)
    stat=$( [ -n "$pid" ] && ps -o rss=,pcpu= -p "$pid" 2>/dev/null | awk '{printf "java %.1f GB RSS, %s%% CPU", $1/1048576, $2}' || echo "java not running")
    dstat=$(pgrep -x decompile >/dev/null 2>&1 && ps -o rss= -p "$(pgrep -x decompile | paste -sd, -)" 2>/dev/null | awk '{s+=$1; n++} END {printf ", %d decomp %.1f GB", n, s/1048576}' || true)
    last=$(grep -vE '^\s*$' "$log" 2>/dev/null | tail -1 | cut -c1-160 || true)
    lines=$(wc -l < "$log" 2>/dev/null || echo 0)
    echo "decompile heartbeat: $(( $(date +%s) - t0 )) s, ${stat}${dstat}, log $lines lines | $last"
  done
) &
beat=$!
trap 'kill $beat 2>/dev/null || true' EXIT
filter_re='ERROR|REPORT|Total Time|secs$|ExportDecompiled|decompile progress|ANALYZING|IMPORTING|Loading|PDB|Pdb|Applying'
# Pass 1: import with PDB, run full auto-analysis, save the project and exit so analysis heap is freed.
GHIDRA_MAXMEM="${analyze_gb}G" "$cache/ghidra_${ghidra_ver}_PUBLIC/support/analyzeHeadless" "$proj" job \
  -import "$here/in/$exe" -max-cpu "$cpus" -analysisTimeoutPerFile 43200 2>&1 \
  | grep --line-buffered -vE '^\s+/|Could not nest one or more instances' | tee -a "$log" \
  | grep --line-buffered -E "$filter_re"
echo "decompile: analysis saved in $(( $(date +%s) - t0 )) s; starting parallel C export"
# Pass 2: open the saved project read-only in a fresh JVM so parallel C++ decompile workers have ample RAM.
GHIDRA_MAXMEM="${decompile_gb}G" "$cache/ghidra_${ghidra_ver}_PUBLIC/support/analyzeHeadless" "$proj" job \
  -process "$exe" -noanalysis -readOnly -max-cpu "$cpus" \
  -scriptPath "$here" -postScript ExportDecompiled.java "$out" 120 2>&1 \
  | grep --line-buffered -vE '^\s+/|Could not nest one or more instances' | tee -a "$log" \
  | grep --line-buffered -E "$filter_re"
echo "decompile: done in $(( $(date +%s) - t0 )) s"
test -s "$out/index.tsv"
mv "$proj" "$out/project"
du -sh "$out/project" | sed 's/^/decompile: kept the Ghidra project, /'
