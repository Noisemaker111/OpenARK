// Cargo manifests for a remote VPS build workspace (one per checkout, see build.ts devWorkspace).
import { shQuote } from "../lib/ssh.ts";

/** Remote workspace manifest. `incremental = false` lets VPS `sccache` cache every crate across all worktrees. */
export const WORKSPACE_TOML = [
  "[workspace]",
  'resolver = "3"',
  "members = [@MEMBERS@]",
  "exclude = [@EXCLUDE@]",
  "",
  "[workspace.lints.rust]",
  'warnings = "deny"',
  "",
  "[profile.release]",
  'debug = "line-tables-only"',
  "",
  "[profile.fast]",
  'inherits = "dev"',
  "debug = 0",
  "opt-level = 0",
  "incremental = false",
  "",
].join("\n");

/**
 * Bash, run inside the remote workspace, that writes its Cargo.toml (and the parent manifest for
 * `../helpers`, `../games`) only when it changed. Every `crates/*` with its own `[workspace]` is
 * excluded whether or not this target lists it (Dec 14: `vps build livemods` failed this way).
 */
export function workspaceManifestScript(members: string[]): string {
  return `MEMBERS=""
EXCLUDE=""
for m in ${members.join(" ")}; do
  case "$m" in ../*) continue ;; esac
  [ -f "$m/Cargo.toml" ] || continue
  # A path dependency with its own [workspace] (e.g. crates/ark-net-fast under arkfix) must be excluded, not a member.
  if grep -q '^\\[workspace\\]' "$m/Cargo.toml"; then EXCLUDE="$EXCLUDE\${EXCLUDE:+, }\\"$m\\""; else MEMBERS="$MEMBERS\${MEMBERS:+, }\\"$m\\""; fi
done
# Every crate dir with its own [workspace] is excluded, listed member or not: a member's path dep
# (livemods' arkfix -> crates/ark-net-fast) otherwise fails with "multiple workspace roots found".
for t in crates/*/Cargo.toml; do
  [ -f "$t" ] && grep -q '^\\[workspace\\]' "$t" || continue
  d=\${t%/Cargo.toml}
  case "$EXCLUDE" in *"\\"$d\\""*) ;; *) EXCLUDE="$EXCLUDE\${EXCLUDE:+, }\\"$d\\"" ;; esac
done
PARENT_M=""
for p in ../helpers/*/Cargo.toml ../games/evolved/*/Cargo.toml; do [ -f "$p" ] && PARENT_M="$PARENT_M\${PARENT_M:+, }\\"\${p#../}\\"" && PARENT_M="\${PARENT_M%/Cargo.toml\\"}\\""; done
PARENT_TOML=$(printf '[workspace]\nresolver = "3"\nmembers = [%s]\n\n[workspace.lints.rust]\nwarnings = "deny"\n' "$PARENT_M")
if [ -n "$PARENT_M" ] && { [ ! -f ../Cargo.toml ] || [ "$(cat ../Cargo.toml)" != "$PARENT_TOML" ]; }; then printf '%s\n' "$PARENT_TOML" > ../Cargo.toml; fi
NEW_TOML=${shQuote(WORKSPACE_TOML)}
NEW_TOML="\${NEW_TOML/@MEMBERS@/$MEMBERS}"
NEW_TOML="\${NEW_TOML/@EXCLUDE@/$EXCLUDE}"
if [ ! -f Cargo.toml ] || [ "$(cat Cargo.toml)" != "$NEW_TOML" ]; then
  printf '%s' "$NEW_TOML" > Cargo.toml
fi
`;
}
