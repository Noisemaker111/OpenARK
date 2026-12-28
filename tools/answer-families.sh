#!/usr/bin/env bash
# Print the functions and count their actual input rows, including functions with none.
set -euo pipefail
cd "$(dirname "$0")/.."
case ${1:-client} in client|stock) ;; *) echo 'expected client or stock' >&2; exit 2;; esac
printf 'family\tfunction\tquestions\n'
export LC_ALL=C
awk -F '\t' '
  FNR == 1 { family=FILENAME; sub(/^.*\//,"",family); sub(/\.tsv$/,"",family) }
  /^# / { count[family FS substr($1,3)] += 0; next }
  NF == 4 && (family FS $1) in count { count[family FS $1]++ }
  END { for (f in count) print f FS count[f] }
' "${1:-client}-answers"/answers/*.tsv | sort
