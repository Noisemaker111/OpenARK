#!/usr/bin/env bash
# Builds the site and takes its pictures (see shots.ts). From web/:
#   compute --out 'shots/**' bash scripts/shots.sh <site folder|build> <fixtures.json> name=1440x900:/ ...
set -euo pipefail
command -v bun >/dev/null || curl -fsSL https://bun.sh/install | bash >/dev/null
export PATH="$HOME/.bun/bin:$PATH"
command -v google-chrome >/dev/null || {
  curl -fsSLo /tmp/chrome.deb https://dl.google.com/linux/direct/google-chrome-stable_current_amd64.deb
  sudo -n true 2>/dev/null && S=sudo || S=
  $S apt-get update -qq && $S apt-get install -y -qq /tmp/chrome.deb >/dev/null
}
site="$1" fixtures="$2"; shift 2
if [ "$site" = build ]; then
  bun install --frozen-lockfile >/dev/null
  bun run build 2>&1 | grep -iE "error|built" || true
  site=../static/dist
fi
bun scripts/shots.ts "$site" "$fixtures" shots "$@"
