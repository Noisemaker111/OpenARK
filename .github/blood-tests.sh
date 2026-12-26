#!/usr/bin/env bash
# `bash .github/blood-tests.sh <job>` runs the Blood tests of one job of checks.yml. warm.yml runs the very same command on trunk:
# Blood keeps what it knows only for the tests it was last asked for, so a job starts warm only from its own command's state.
set -uo pipefail
case "$1" in
  blood)
    # Every other member of the workspace, read from it, so that a new package is never left out.
    # By name (`-k`): naming a package itself also runs every test elsewhere that uses it.
    which=()
    while IFS= read -r pkg; do
      [ -n "$pkg" ] && which+=("-k" "${pkg}.")
    done < <(grep -oP '"\K[^", ]+(?=")' workspace.blood | while read -r d; do grep -m1 -oP '^ *name: *"\K[^"]+' "$d/package.blood"; done | grep -vx blood_ark_server)
    which+=("--skip-tag" "game-files" "--skip-tag" "native-build") ;;
  blood-native) which=("--tag" "native-build") ;; # each builds a real library with the Blood compiler
  blood-server) which=("-k" "blood_ark_server." "--skip-tag" "game-files") ;;
  *) echo "no such job: $1"; exit 2 ;;
esac
# Code that does not compile makes `blood test` hang without a word; `blood check` names the error.
timeout 200 blood test "${which[@]}" || { code=$?; timeout 80 blood check; exit $code; }
