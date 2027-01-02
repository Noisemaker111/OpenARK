#!/usr/bin/env bash
# Shared lookup for existing ARK client files. Sourced by tools/{effect-files,shader-answers,world-files}.sh.
# Lookup order: existing cache, persistent client box (~/.cache/openark/client-box), legacy box, then
# local/shared ARK installs ($ARK_DIR, $ARK_CONTENT, /srv/ark, ~/.openark/ase-dev, ~/ark-server, Steam).
# Nothing here downloads the full client archive.

ark_lower() { printf '%s' "$1" | tr '[:upper:]' '[:lower:]'; }

ark_box_cache() {
  printf '%s\n' "${OPENARK_CLIENT_BOX:-${HOME:?}/.cache/openark/client-box}"
}

# Complete persistent box first, then legacy /var/tmp box, else the canonical persistent location.
ark_existing_box() {
  local cache legacy
  cache=${OPENARK_CLIENT_BOX:-${HOME:?}/.cache/openark/client-box}
  legacy=/var/tmp/openark-client-box
  if [ -e "$cache/bundle/size" ]; then printf '%s\n' "$cache"; return 0; fi
  if [ -e "$legacy/bundle/size" ]; then printf '%s\n' "$legacy"; return 0; fi
  if [ -d "$cache" ]; then printf '%s\n' "$cache"; return 0; fi
  if [ -d "$legacy" ]; then printf '%s\n' "$legacy"; return 0; fi
  printf '%s\n' "$cache"
}

# Derive the ARK root from a content directory such as <root>/ShooterGame/Content.
ark_content_root() {
  local c=${1%/}
  [ -d "$c" ] || return 1
  case "$(ark_lower "$c")" in
    */shootergame/content) (cd "$c/../.." 2>/dev/null && pwd) ;;
    */content) (cd "$c/../.." 2>/dev/null && pwd) ;;
    *) return 1 ;;
  esac
}

# Existing local/shared ARK installs in priority order.
ark_install_roots() {
  local -a roots=()
  local r root seen=
  [ -z "${ARK_DIR:-}" ] || roots+=("${ARK_DIR%/}")
  if [ -n "${ARK_CONTENT:-}" ]; then
    roots+=("${ARK_CONTENT%/}")
    root=$(ark_content_root "${ARK_CONTENT%/}" || true)
    [ -z "$root" ] || roots+=("$root")
  fi
  roots+=(
    "${HOME:?}/.openark/ase-dev/ARK"
    "${HOME:?}/.openark/ase-dev"
    "/srv/ark/winclient"
    "/srv/ark/server"
    "/srv/ark"
    "${HOME:?}/ark-server"
    "${HOME:?}/.steam/steam/steamapps/common/ARK"
    "${HOME:?}/.steam/steam/steamapps/common/ARK (Stream)"
    "${HOME:?}/.local/share/Steam/steamapps/common/ARK"
    "${HOME:?}/.local/share/Steam/steamapps/common/ARK (Stream)"
  )
  for r in "${roots[@]}"; do
    [ -n "$r" ] && [ -d "$r" ] || continue
    case " $seen " in *" $r "*) continue ;; esac
    seen="$seen $r"
    printf '%s\n' "$r"
  done
}

# Every root that may contain an ARK layout (Engine/..., ShooterGame/...), install/cache first.
ark_client_roots() {
  local -a roots=()
  local r box seen=
  box=$(ark_existing_box)
  while IFS= read -r r; do roots+=("$r"); done < <(ark_install_roots)
  roots+=(
    "$box"
    "$box/bundle/files"
    "$box/files"
    "${HOME:?}/.cache/openark/client-box"
    "${HOME:?}/.cache/openark/client-box/bundle/files"
    "/var/tmp/openark-client-box/bundle/files"
  )
  for r in "${roots[@]}"; do
    [ -n "$r" ] && [ -d "$r" ] || continue
    case " $seen " in *" $r "*) continue ;; esac
    seen="$seen $r"
    printf '%s\n' "$r"
  done
}

# Prints an existing GlobalShaderCache-PCD3D_SM5.bin, preferring persistent/local/shared over anything remote.
ark_find_shader() {
  local cand root rel shared=${OPENARK_CLIENT_ASSETS:-/insta_volume/box-cache/openark-client-assets}
  for cand in \
    "${HOME:?}/.cache/openark/globalshadercache-pcd3d_sm5.bin" \
    "${HOME:?}/.cache/openark/Engine/GlobalShaderCache-PCD3D_SM5.bin" \
    "$shared/globalshadercache-pcd3d_sm5.bin" \
    "$shared/GlobalShaderCache-PCD3D_SM5.bin"; do
    if [ -f "$cand" ] && [ -s "$cand" ]; then printf '%s\n' "$cand"; return 0; fi
  done
  while IFS= read -r root; do
    for rel in \
      "Engine/GlobalShaderCache-PCD3D_SM5.bin" \
      "engine/globalshadercache-pcd3d_sm5.bin" \
      "Engine/Content/GlobalShaderCache-PCD3D_SM5.bin" \
      "engine/content/globalshadercache-pcd3d_sm5.bin" \
      "ShooterGame/Content/GlobalShaderCache-PCD3D_SM5.bin" \
      "shootergame/content/globalshadercache-pcd3d_sm5.bin" \
      "GlobalShaderCache-PCD3D_SM5.bin" \
      "globalshadercache-pcd3d_sm5.bin"; do
      cand=$root/$rel
      if [ -f "$cand" ] && [ -s "$cand" ]; then printf '%s\n' "$cand"; return 0; fi
    done
  done < <(ark_client_roots)
  return 1
}

# Links the cached shader path to whatever existing local/shared file is found. Never downloads.
ark_link_shader() {
  local shaders=${HOME:?}/.cache/openark/globalshadercache-pcd3d_sm5.bin found
  found=$(ark_find_shader) || return 1
  mkdir -p "$(dirname "$shaders")"
  [ "$found" = "$shaders" ] || ln -sf "$found" "$shaders"
  return 0
}

ark_ensure_zstd() {
  command -v zstd >/dev/null 2>&1 && return 0
  sudo -n apt-get install -y -q zstd >/dev/null 2>&1 || {
    sudo -n apt-get update -q >/dev/null 2>&1 && sudo -n apt-get install -y -q zstd >/dev/null 2>&1
  } || return 1
  command -v zstd >/dev/null 2>&1
}

# Streams ONLY the shader member from client.tar.zst, stopping as soon as tar finds it.
# The old `pieces` helper prefetched every 16 MB range in parallel (the whole 1.8 GB archive).
ark_fetch_shader_single() {
  local dest=${HOME:?}/.cache/openark/globalshadercache-pcd3d_sm5.bin
  local gateway tmp rc
  gateway=$(git config --get-urlmatch http.proxy https://github.com/ || true)
  if [ -z "$gateway" ]; then
    echo "GlobalShaderCache-PCD3D_SM5.bin missing from local/shared cache and no T3 gateway is available" >&2
    return 1
  fi
  if ! ark_ensure_zstd; then
    echo "GlobalShaderCache-PCD3D_SM5.bin missing and zstd is unavailable; populate ~/.cache/openark/client-box or set ARK_DIR/ARK_CONTENT" >&2
    return 1
  fi
  # shellcheck disable=SC1091
  source tools/private-files.sh
  mkdir -p "$(dirname "$dest")"
  tmp=$dest.$$.part
  rm -f "$tmp"
  echo "GlobalShaderCache-PCD3D_SM5.bin missing from shared cache; streaming only that file from client.tar.zst" >&2
  set +o pipefail
  curl -fsS --retry 5 --retry-connrefused "$from/client.tar.zst" 2>/dev/null |
    tar --zstd -xOf - --wildcards --occurrence=1 '*globalshadercache-pcd3d_sm5.bin' >"$tmp"
  rc=${PIPESTATUS[1]}
  set -o pipefail
  if [ "$rc" -eq 0 ] && [ -s "$tmp" ]; then
    mv "$tmp" "$dest"
    return 0
  fi
  rm -f "$tmp"
  echo "could not stream GlobalShaderCache-PCD3D_SM5.bin from client.tar.zst; populate ~/.cache/openark/client-box or set ARK_DIR/ARK_CONTENT" >&2
  return 1
}

# An existing complete client install (client shader + island landscape map), preferring local over cache.
ark_complete_client_root() {
  local root cand
  while IFS= read -r root; do
    local has_shader=0 has_land=0
    for cand in \
      "$root/Engine/GlobalShaderCache-PCD3D_SM5.bin" \
      "$root/engine/globalshadercache-pcd3d_sm5.bin" \
      "$root/ShooterGame/Content/GlobalShaderCache-PCD3D_SM5.bin" \
      "$root/shootergame/content/globalshadercache-pcd3d_sm5.bin"; do
      [ -f "$cand" ] && [ -s "$cand" ] && has_shader=1 && break
    done
    for cand in \
      "$root/ShooterGame/Content/Maps/TheIslandSubMaps/landscapesublevel.umap" \
      "$root/shootergame/content/maps/theislandsubmaps/landscapesublevel.umap"; do
      [ -e "$cand" ] && has_land=1 && break
    done
    if [ "$has_shader" = 1 ] && [ "$has_land" = 1 ]; then printf '%s\n' "$root"; return 0; fi
  done < <(ark_install_roots)
  return 1
}

# Makes a lower-case, hardlink/symlink tree of an ARK root (or content dir) at <dest>.
ark_link_lower_tree() { # <ark-root-or-content> <dest-root>
  local src=${1%/} dst=$2
  python3 -I - "$src" "$dst" <<'PY'
import os
import sys

src, dst = sys.argv[1], sys.argv[2]

def pick(root, *names):
    for name in names:
        p = os.path.join(root, name)
        if os.path.isdir(p):
            return p
    return None

content = pick(src, "ShooterGame/Content", "shootergame/content")
engine = pick(src, "Engine", "engine")
seekfree = pick(src, "ShooterGame/SeekFreeContent", "shootergame/seekfreecontent")
if content is None:
    base = os.path.basename(src).lower()
    if base in ("content", "seekfreecontent"):
        content = src
        up = os.path.dirname(src)
        root = os.path.dirname(up)
        engine = pick(root, "Engine", "engine")
        if base == "content":
            seekfree = pick(up, "SeekFreeContent", "seekfreecontent")
    else:
        root = src
        engine = pick(root, "Engine", "engine")

parts = []
if content:
    parts.append(("shootergame/content", content))
if seekfree:
    parts.append(("shootergame/seekfreecontent", seekfree))
if engine:
    parts.append(("engine", engine))
for top, base in parts:
    out_base = os.path.join(dst, top)
    for folder, _, files in os.walk(base):
        rel = os.path.relpath(folder, base)
        out = out_base if rel == "." else os.path.join(out_base, rel.lower())
        os.makedirs(out, exist_ok=True)
        for name in files:
            link = os.path.join(out, name.lower())
            if os.path.lexists(link):
                continue
            source = os.path.join(folder, name)
            try:
                os.link(source, link)
            except OSError:
                try:
                    os.symlink(source, link)
                except OSError:
                    pass
PY
}

# Seeds a cache directory (<dest>) from an existing local/shared ARK content tree when every wanted file is present.
# Wanted file lines are ARK relative paths (ShooterGame/Content/...) or `regex:<pattern>` lines.
ark_seed_from_local() { # <dest-dir> <wanted-list>
  local dest=$1 wanted=$2 root c work
  [ -e "$dest" ] && return 0
  local -a contents=()
  while IFS= read -r root; do
    for c in "$root/ShooterGame/Content" "$root/shootergame/content"; do
      [ -d "$c" ] || continue
      case " ${contents[*]-} " in *" $c "*) ;; *) contents+=("$c") ;; esac
    done
    case "$(basename "$root" | tr '[:upper:]' '[:lower:]')" in
      content|seekfreecontent)
        case " ${contents[*]-} " in *" $root "*) ;; *) contents+=("$root") ;; esac
        ;;
    esac
    if [ -d "$root/PrimalEarth" ] || [ -d "$root/primalearth" ]; then
      case " ${contents[*]-} " in *" $root "*) ;; *) contents+=("$root") ;; esac
    fi
  done < <(ark_install_roots)
  mkdir -p "$(dirname "$dest")"
  for c in "${contents[@]}"; do
    work=$dest.local.$$
    rm -rf "$work"
    if python3 -I - "$c" "$wanted" "$work" <<'PY'
import os
import re
import shutil
import sys

content, wanted_file, out = sys.argv[1:]
lines = [line.strip() for line in open(wanted_file, encoding="utf-8") if line.strip()]
index = {}
for folder, _, files in os.walk(content):
    rel = os.path.relpath(folder, content)
    for name in files:
        key = (("" if rel == "." else rel + "/") + name).lower().replace("\\", "/")
        index[key] = os.path.join(folder, name)

matched = []
for line in lines:
    if line.startswith("regex:"):
        try:
            rx = re.compile(line[6:], re.I)
        except re.error:
            sys.exit(2)
        found = []
        for key, src in index.items():
            if rx.search(key) or rx.search("shootergame/content/" + key):
                found.append(src)
        if not found:
            sys.exit(1)
        matched.append(("regex", found))
    else:
        rel = line.replace("\\", "/")
        key = rel[len("ShooterGame/Content/"):] if rel.lower().startswith("shootergame/content/") else rel
        src = index.get(key.lower())
        if not src:
            sys.exit(1)
        matched.append(("exact", [(rel, src)]))

os.makedirs(out, exist_ok=True)
for kind, items in matched:
    if kind == "exact":
        for rel, src in items:
            dst = os.path.join(out, rel)
            os.makedirs(os.path.dirname(dst), exist_ok=True)
            try:
                os.link(src, dst)
            except OSError:
                shutil.copy2(src, dst)
    else:
        for src in items:
            rel = os.path.relpath(src, content).replace("\\", "/")
            dst = os.path.join(out, "ShooterGame/Content", rel)
            os.makedirs(os.path.dirname(dst), exist_ok=True)
            try:
                os.link(src, dst)
            except OSError:
                shutil.copy2(src, dst)
PY
    then
      mv "$work" "$dest"
      return 0
    fi
    rm -rf "$work"
  done
  return 1
}
