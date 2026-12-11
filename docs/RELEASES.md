# Branches, releases and secrets

Decided 2026-12-11 by Jon: one public repository, one trunk, and one way for players to get OpenARK.
This file is the only place that says how code reaches players. Other docs link here.

## Branches and trunk

- `main` on GitHub (`Noisemaker111/OpenARK`) is trunk. A version is a commit on `main`.
- Every change is made on a branch, pushed, and merged by pull request once the **Check** workflow
  (`.github/workflows/check.yml`: root `bun run check` plus both engines' TypeScript) is green.
  A repository rule refuses direct pushes to `main`.
- The pull request title is the change's release note, so write it for players.

## Releases

- Releases happen only when Jon says so, from a named commit on `main`. There is no timer and no
  release branch. A release ships every merge since the last one, so merge only what is ready.
- `openark release --bump minor|patch` (or GitHub → Actions → Release → Run workflow on `main`)
  gates that exact commit, builds `OpenARK.exe`, proves it in an empty folder against a throwaway
  Steam tree, tags `vX.Y.Z`, and publishes a GitHub Release whose only assets are `OpenARK.exe`
  and `OpenARK.exe.sha256`. Run on any other branch, the workflow is a rehearsal that skips the tag
  and the publish. (The Release workflow lands with the `release-pipeline` pull request; until it
  merges there are no releases.)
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
