#!/usr/bin/env bash
# Print the Steam download list. With --record, capture a successful game-file
# test on an installed server, including assets opened through other assets.
#   cd blood-ark-client && bash ../tools/ark-test-files.sh --record line_rules blood test . -k 'a long text may break'
set -euo pipefail
dir=$(cd "$(dirname "$0")" && pwd)/ark-test-files
export LC_ALL=C
if [[ ${1:-} != --record ]]; then
  # The server tests enumerate the cooked classes, including their parents and
  # damage types. A trace from a partial install cannot include files it lacked.
  # Map scripts live in levels, which the individual test lists select below.
  awk -F '\t' '$4 == "ARK" && $1 != "map script" && $2 ~ /^\/Game\// {
    print "ShooterGame/Content/" substr($2, 7) ".uasset"
  }' "$dir/../../ark-server-list/content.tsv" | sort -u - "$dir"/*.txt "$@"
  exit
fi
name=$2
shift 2
[[ $name =~ ^[a-zA-Z0-9_-]+$ && $# -gt 0 ]] || exit 2
trace=$(mktemp)
next=$(mktemp "$dir/.$name.XXXXXX")
trap 'rm -f "$trace" "$next"' EXIT
root=$(realpath -e "${OPENARK_CONTENT:-/srv/ark/server/ShooterGame/Content}/../..")
strace -qq -f -yy -s 4096 -e trace=openat,openat2,open -o "$trace" -- "$@"
# The returned descriptor has the resolved path even for relative opens.
awk -v root="$root/" '
  / = [0-9]+<.*>$/ {
    sub(/^.* = [0-9]+</,""); sub(/>$/,"")
    if (index($0,root)==1 && (/\/(ShooterGame|Engine)\/Content\/.*\.(uasset|umap|brk)$/ || /\/ShooterGame\/Config\/DefaultInput\.ini$/))
      print substr($0,length(root)+1)
  }' "$trace" | sort -u > "$next"
[ -s "$next" ] || { echo "No ARK files opened under $root" >&2; exit 1; }
mv "$next" "$dir/$name.txt"
