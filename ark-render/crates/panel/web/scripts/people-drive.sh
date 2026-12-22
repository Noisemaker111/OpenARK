#!/usr/bin/env bash
# Builds the panel and drives its People page in a hidden Chrome (see people-drive.ts).
# From the repository root: compute --out 'ark-render/crates/panel/web/shots/**' bash ark-render/crates/panel/web/scripts/people-drive.sh [panel.json] [status.json]
set -euo pipefail
command -v bun >/dev/null || curl -fsSL https://bun.sh/install | bash >/dev/null
export PATH="$HOME/.bun/bin:$PATH"
command -v google-chrome >/dev/null || {
  curl -fsSLo /tmp/chrome.deb https://dl.google.com/linux/direct/google-chrome-stable_current_amd64.deb
  sudo -n true 2>/dev/null && S=sudo || S=
  $S apt-get update -qq && $S apt-get install -y -qq /tmp/chrome.deb >/dev/null
}
config="${1:-}"
[ -z "$config" ] || config="$(realpath "$config")"
status="${2:-}"
[ -z "$status" ] || status="$(realpath "$status")"
cargo build --quiet --manifest-path ark-render/Cargo.toml -p ark-panel --bin ark
target=$(cargo metadata --no-deps --format-version 1 --manifest-path ark-render/Cargo.toml | sed 's/.*"target_directory":"\([^"]*\)".*/\1/')
cd ark-render/crates/panel/web
bun scripts/people-drive.ts "$target/debug/ark" shots $config $status
