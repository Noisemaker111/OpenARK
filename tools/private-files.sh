# Reads T3's private folder of ARK's files, for a script that sources this (tools/world-files.sh, tools/player-files.sh).
# They may never go on GitHub. The script says where its own things go, in $home.
# The box's git already goes through that gateway, with this box's own pass in the address.
gateway=$(git config --get-urlmatch http.proxy https://github.com/ || true)
[ -n "$gateway" ] || { echo "only a T3 box has the gateway this reads from" >&2; exit 1; }
from=${gateway%/}/files/noisemaker111/openark
# The server is a quarter of a second away, so one stream crawls; sixteen pieces at once do not.
export piece=16777216
length() { curl -fsSI "$from/$1" | tr -d '\r' | awk 'tolower($1) == "content-length:" { print $2 }'; }
pieces() { # <file> <its size>: the whole file on standard output
  # A command may end before the last piece is here, so all that came stays, and the next run goes on from the very byte.
  export parts=$home/pieces/$2-${1//\//_} url=$from/$1 size=$2
  mkdir -p "$parts"
  seq -w 0 1 999 | head -n $((($2 + piece - 1) / piece)) | xargs -P16 -I{} bash -c '
    first=$((10#{} * piece)) last=$((10#{} * piece + piece - 1)) tries=0
    [ "$last" -lt "$size" ] || last=$((size - 1))
    [ ! -e "$parts/{}" ] || exit 0
    touch "$parts/{}.part"
    while here=$(stat -c %s "$parts/{}.part"); [ $((first + here)) -le "$last" ]; do
      [ $((tries++)) -lt 8 ] || exit 1
      curl -fsS -r $((first + here))-"$last" "$url" >>"$parts/{}.part" || sleep 1
    done
    mv "$parts/{}.part" "$parts/{}"'
  cat "$parts"/???
  rm -rf "$parts"
}
