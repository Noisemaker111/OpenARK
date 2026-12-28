#!/usr/bin/env bash
# Makes blood-ark-client/functions anew from ARK's machine code and asks it every question ARK has answered:
#   bash tools/client-functions.sh [PART...]     parts to add to those the folder has
#   bash tools/client-functions.sh --asked       only builds and asks
# How it works: docs/client-answers.md. Nothing of ARK starts.
set -euo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.blood/bin:$HOME/.bun/bin:$PATH" TMPDIR=/var/tmp
at=${STOCK_ANSWERS_CACHE:-/var/tmp/stock-answers}
work=/var/tmp/client-functions
[ -e "$HOME/.openark/ase-dev/ARK/ShooterGame/Binaries/Win64/ShooterGame.pdb" ] ||
  bun -e 'const { fetchBoxEngine } = await import("./tools/pdb-fast.ts"); process.exit(fetchBoxEngine() ? 0 : 1)'
compgen -c llvm-undname >/dev/null || { sudo apt-get update -qq && sudo apt-get install -y -qq llvm >/dev/null; }
[ -x "$at/venv/bin/python" ] || python3 -m venv "$at/venv"
"$at/venv/bin/python" -c 'import iced_x86, capstone, unicorn' 2>/dev/null ||
  "$at/venv/bin/pip" install -q unicorn==2.1.4 capstone==5.0.7 iced-x86==1.21.0
rm -rf "$work"
mkdir -p "$work/answers" "$work/diffs"
# In a merge the made files are never settled by hand: main's side is taken, and they are made again below.
git ls-files -u --format='%(path)' blood-ark-client/functions | sort -u | while read -r file; do
  case $file in */frame.blood | */frame_tests.blood | */numbers.blood | */package.blood) continue ;; esac
  git checkout --theirs -- "$file" 2>/dev/null || true
  git add -A -- "$file"
done
make() { "$at/venv/bin/python" stock-answers/native_blood.py --why --leave "$work/differ.txt" "$@"; }
: >"$work/differ.txt"
[ "${1:-}" = --asked ] || make "$@"
blood pkg fetch >/dev/null
ask() {
  (cd blood-ark-client && blood build --dev -o "$work/client") || exit 1
  "$work/client" stock-answers "$work/answers" "$work/diffs" >"$work/said.txt" 2>&1 || { tail -20 "$work/said.txt"; exit 1; }
  "$at/venv/bin/python" - "$work" <<'END'
import re, subprocess, sys
from collections import defaultdict
from pathlib import Path

work = Path(sys.argv[1])
found = defaultdict(list)
for line in (work / "verdicts.tsv").read_text().splitlines()[1:]:
    name, _, same, differ, open_ = line.split("\t")[:5]
    found[name].append((int(same), int(differ), int(open_)))
held = lambda text: {n.split("#")[0] for n in re.findall(r'^        "(.+)" => \{', text, re.M)}
git = lambda *a: subprocess.run(["git", *a], capture_output=True, text=True).stdout
here = set().union(*(held(f.read_text()) for f in Path("blood-ark-client/functions").glob("*_tied.blood")))
trunk = set().union(*(held(git("show", "origin/main:" + f)) for f in git("ls-tree", "--name-only", "origin/main", "blood-ark-client/functions/").split() if f.endswith("_tied.blood")))
exact = {n for n in here if found[n] and all(s and not d and not o for s, d, o in found[n])}
wrong = sorted(n for n in here if any(d for _, d, _ in found[n]))
print(f"{len(here)} functions, {len(exact)} answer exactly as ARK, {len(wrong)} differ:", *wrong)
print("no whole answer yet:", *sorted(here - exact - set(wrong)))
print(f"trunk has {len(trunk)}, gone from them:", *sorted(trunk - here))
with (work / "differ.txt").open("a") as out:
    out.writelines(n + "\n" for n in wrong)
sys.exit(bool(wrong or trunk - here))
END
}
cp client-answers/answers/native-*.tsv "$work/answers/"
if ask "$@"; then exit 0; fi
# What answers otherwise than ARK is not kept: made again without it, and asked again.
[ "${1:-}" != --asked ] && [ -s "$work/differ.txt" ] || exit 1
echo "made again without those that differ"
make "$@"
ask "$@"
