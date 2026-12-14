#!/usr/bin/env bash
# The decompile job (`openark decompile gen`, run by `compute` on a Linux machine with the RAM for it):
# Ghidra headless imports job/in/<exe> with its PDB beside it (names, types, signatures), runs auto
# analysis, then job/ExportDecompiled.java writes every function as C into decompile/<target>/.
# Ghidra and a JDK come from their GitHub releases into ~/.cache/openark-decompile, once per machine.
set -euo pipefail
target="${1:?target (server|client)}"
exe="${2:?exe file name under job/in}"
here="$(cd "$(dirname "$0")" && pwd)"
repo="$(cd "$here/.." && pwd)"
cache="${XDG_CACHE_HOME:-$HOME/.cache}/openark-decompile"
ghidra_ver=12.2
ghidra_zip=ghidra_12.2_PUBLIC_20261016.zip
ghidra_url="https://github.com/NationalSecurityAgency/ghidra/releases/download/Ghidra_${ghidra_ver}_build/${ghidra_zip}"
jdk_url="https://github.com/adoptium/temurin25-binaries/releases/download/jdk-25.0.5.1%2B2/OpenJDK25U-jdk_x64_linux_hotspot_25.0.5.1_2.tar.gz"
mkdir -p "$cache"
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
mem_gb=$(( $(awk '/MemAvailable/{print $2}' /proc/meminfo) / 1048576 - 2 ))
[ "$mem_gb" -ge 8 ] || { echo "decompile: only ${mem_gb} GB available, need 8+"; exit 1; }
cpus=$(nproc)
out="$repo/decompile/$target"
rm -rf "$out" && mkdir -p "$out"
# The analyzed project (PDB applied) is kept next to the C, so one function can be decompiled again in
# seconds without re-analyzing the exe (openark-engine ignores decompile/*/project/). Ghidra refuses a
# project path with a "." element (the job runs under ~/.cache), so it is built in /tmp and moved after.
proj="$(mktemp -d /tmp/ghidra-proj-XXXXXX)"
echo "decompile: $exe on $cpus cores, ${mem_gb} GB heap -> $out"
t0=$(date +%s)
log="$out/ghidra.log"
: > "$log"
# Heartbeat every 30 s: elapsed, Ghidra's java RSS and CPU, log size, and the last thing Ghidra said, so a
# watcher always sees the job moving (Dec 14: the old filter hid every line but ERROR/REPORT for 80+ min).
(
  while sleep 30; do # watch-run: ok (a progress reporter on a timer, not a wait on any event)
    pid=$(pgrep -f 'ghidra\.Ghidra|GhidraLauncher' | head -1 || true)
    stat=$( [ -n "$pid" ] && ps -o rss=,pcpu= -p "$pid" 2>/dev/null | awk '{printf "java %.1f GB RSS, %s%% CPU", $1/1048576, $2}' || echo "java not running")
    last=$(grep -vE '^\s*$' "$log" 2>/dev/null | tail -1 | cut -c1-160 || true)
    lines=$(wc -l < "$log" 2>/dev/null || echo 0)
    echo "decompile heartbeat: $(( $(date +%s) - t0 )) s, $stat, log $lines lines | $last"
  done
) &
beat=$!
trap 'kill $beat 2>/dev/null || true' EXIT
# Every analyzer step, import and PDB step, the export's progress lines and errors stream live;
# the full log stays in $log.
GHIDRA_MAXMEM="${mem_gb}G" "$cache/ghidra_${ghidra_ver}_PUBLIC/support/analyzeHeadless" "$proj" job \
  -import "$here/in/$exe" -max-cpu "$cpus" -analysisTimeoutPerFile 43200 \
  -scriptPath "$here" -postScript ExportDecompiled.java "$out" 120 2>&1 \
  | grep --line-buffered -vE '^\s+/|Could not nest one or more instances' | tee "$log" \
  | grep --line-buffered -E 'ERROR|REPORT|Total Time|ExportDecompiled|decompile progress|ANALYZING|IMPORTING|Loading|PDB|Pdb|Applying'
echo "decompile: done in $(( $(date +%s) - t0 )) s"
test -s "$out/index.tsv"
mv "$proj" "$out/project"
du -sh "$out/project" | sed 's/^/decompile: kept the Ghidra project, /'
