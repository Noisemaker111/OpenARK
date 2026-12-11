# Branches, releases and secrets

Decided 2026-12-11 by Jon: one public repository, one trunk, and one way for players to get OpenARK.
This file is the only place that says how code reaches players. Other docs link here.

## Branches and trunk

- `main` on GitHub (`Noisemaker111/OpenARK`) is trunk. A version is a commit on `main`.
- Commit directly to `main` (no pull-request ceremony); the fast **Check** workflow
  (`.github/workflows/check.yml`: root `bun run check` plus both engines' TypeScript) runs on
  every push. Write commit messages for players: they become the release notes.

## Releases

- Releases happen only when Jon says so, from a named commit on `main`. There is no timer and no
  release branch. A release ships every merge since the last one, so merge only what is ready.
- `bun tools/openark.ts release --bump minor|patch` (or GitHub → Actions → Release → Run workflow
  on `main`) gates that exact commit, builds `OpenARK.exe`, proves it in an empty folder against a
  throwaway Steam tree, tags `vX.Y.Z`, and publishes a GitHub Release whose only assets are
  `OpenARK.exe` and `OpenARK.exe.sha256`. The pipeline is `.github/workflows/release.yml` plus the
  `release` command above; the command's `--dry-run` prints the next tag, commit SHA and the exact
  `gh workflow run` command without mutating git or triggering Actions. Run on any other branch —
  or with `dry_run=true` — the workflow is a rehearsal that skips the tag and the publish.
- Players download `OpenARK.exe` from <https://github.com/Noisemaker111/OpenARK/releases/latest>.
  It installs, updates and removes everything itself and updates itself from the latest release.
  There is no zip and nobody is ever asked to drop a DLL anywhere.
- Releases only move forward. Undoing a change is a revert merged into `main`, then a release.

## Secrets

- Live passwords and signing keys never enter Git, tests or docs. Operators keep them in
  `~/.openark/secrets/` (`asa-rcon-password`, `ase-join-password`); CI reads Actions secrets.
- Tools read the live ASA admin/RCON password from `ASA_RCON_PASSWORD` or
  `~/.openark/secrets/asa-rcon-password` and refuse to deploy or connect without one.
- The ASE join password lives in the panel (`/srv/ark/panel.json`); change it in the panel, which
  rewrites every map's launch script and hands each map over without downtime.
- A password that ever reached Git is rotated, not just deleted: both 2026-12-10 values were
  rotated on 2026-12-11 before the repository went public.
