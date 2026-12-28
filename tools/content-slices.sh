# For scripts that read what many of the game's files say, from ARK's free server, a slice at a time, so that the files never lie
# on disk together. A run that is cut off goes on where it was. Nothing of ARK starts. Sourced with `to` set to the folder of
# the notes; `only`, when set, is the command that keeps of each file what is wanted.
mkdir -p "${to:?}/parts"
[ -w /opt/depotdownloader ] || { sudo mkdir -p /opt/depotdownloader && sudo chown "$USER" /opt/depotdownloader; }
files() { sed -e 's#^/Game/#ShooterGame/Content/#' -e 's#^/Engine/#Engine/Content/#' -e 's#$#.uasset#' | sort -u; }
listed() { grep -P "^$1\t/" ark-client-list/stock.tsv | grep -wF "$2" | cut -f2 | sed 's/ (.*//' | files; } # <family> <kind of part>
read_part() { # <name>, its files listed in parts/<name>
  local at=$to/parts/${1:?}
  [ ! -e "$at.jsonl" ] || return 0
  rm -rf "${at:?}.files" "${at:?}.files.part"
  ARK_SERVER_DIR=$at.files ARK_FILES=$at ARK_MODS=" " bash tools/runner-content.sh
  # Two of the ending's films hold 100 MB of moving bones each, which is more than a box can take apart: they are named instead.
  (cd "$at.files" && find . -name '*.uasset' -size +60M) >>"$to/too-big"
  find "$at.files" -name '*.uasset' -size -60M -print0 | xargs -0 -n 40 openark asset dump --json | ${only:-cat} >"$at.tmp"
  rm -rf "${at:?}.files"
  mv "$at.tmp" "$at.jsonl"
}
