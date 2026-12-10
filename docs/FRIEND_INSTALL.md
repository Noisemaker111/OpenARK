# Friend 1-Click Thin-Client Install ("From Nothing to Playing")

Go from **zero files on disk** to playing on Jon's ARK server in **`25.6 GiB`** instead of **`212.5 GiB`** stock Steam (`88%` smaller), with automatic live mod sync (`ark-modsync`), live hot-reload, and **zero copyrighted game files** redistributed.

---

## For Friends: 3 Steps to Play

**What you need:** Windows 10/11 (64-bit), a Steam account that owns **ARK: Survival Ascended**, and **`>= 32 GiB`** free disk space (vs `220 GiB` stock).

1. **Unzip the installer folder** (`ark-installer.zip`) anywhere on your PC.
2. **Double-click `ark-installer.cmd`**
   - Verifies every bundled tool against `SHA256SUMS.txt` (stops immediately if anything was tampered with).
   - Installs the tiny streaming + mod-sync runtime into `<install-dir>\ark-live\`.
   - Syncs the server's active mods automatically via `ark-modsync`.
   - Signs into **your own Steam account** via `DepotDownloader` to pull only the `~25.6 GiB` slim base directly from Valve's SteamPipe CDN (`~2.74 GiB` core + `pakchunk0` base + `pakchunk99` `.utoc` + `700 KB` header sidecar).
3. **Double-click `Play-Jon-ARK.cmd`** whenever you want to play!
   - Re-verifies runtime SHA-256 hashes, syncs any new server mods, checks `GameUserSettings.ini` fluid/foliage settings, boots the local `$0` SteamPipe LRU proxy (`3 GiB` disk / `512 MiB` RAM `4.7 µs` mmap CAS), installs the session loader + payload, launches `ArkAscended.exe -NoBattlEye` straight into the server, and cleans up automatically when you exit.

---

## For Host / Maintainers: Pack, Setup & Verify Commands

### 1. Build the Redistributable Bundle (`dist/ark-installer/`)

Packages **only** our own binaries & scripts (`~3.1 MiB`, `0` game files) with a verified `SHA256SUMS.txt`:

```powershell
bun tools/install-thin.ts pack --server 35.212.87.112:7777 --modsync http://35.212.87.112:8790
```

Options: `--out <dir>` (default `dist/ark-installer`), `--game asa|ase`, `--cache-mb 3072`, `--ram-mb 512`, `--dry-run`, `--json`.

### 2. Run Deterministic 5-Stage CLI Setup (Automated / Power-User)

```powershell
# Full 5-stage friend onboarding (preflight -> Steam slim pull -> verified runtime -> ark-modsync -> Play-Jon-ARK.cmd)
bun tools/install-thin.ts setup --config dist/ark-installer/config.json --install-dir "$env:USERPROFILE\Games\ARK-Thin"

# Dry-run or skip Steam pull (when game files are already present / offline testing)
bun tools/install-thin.ts setup --config dist/ark-installer/config.json --install-dir "$env:USERPROFILE\Games\ARK-Thin" --skip-steam --dry-run
```

### 3. Verify Offline + Real Loopback `ark-modsync.exe` Proof

```powershell
bun test tools/install-thin.test.ts
```

Proves:
- `dist/ark-installer/` passes strict **zero copyrighted game files** compliance (allowlist + forbidden game extensions/binaries).
- Empty folder -> verified runtime binaries -> **real loopback `ark-modsync.exe serve`** mod download (bit-exact SHA-256) -> repaired `GameUserSettings.ini` -> ready `Play-Jon-ARK.cmd`.
- Tampered binary OR tampered `SHA256SUMS.txt` **fails closed** with `0` files installed.

---

## Bundle Layout (`dist/ark-installer/` — ~3.13 MiB, 0 Game Files)

```text
dist/ark-installer/
├── ark-installer.cmd            # 1 double-click Windows friend installer
├── Play-Jon-ARK.cmd             # 1 double-click daily launcher (modsync + INI check + proxy + cleanup)
├── config.json                  # Server IP:port, modsync URL, Steam AppID/Depot, cache limits
├── slim-filelist.txt            # Non-copyrighted DepotDownloader path filter for ~25.6 GiB slim base
├── README.txt                   # Plain-English 3-step quickstart
├── SHA256SUMS.txt               # SHA-256 checksums for every file in the bundle
└── bin/
    ├── asa_client_loader.dll    # Hot-reload VERSION.dll proxy loader
    ├── asa_client_prof.dll      # Client performance + virtual .ucas streaming payload
    ├── asa-client-stream.exe    # Local SteamPipe CDN proxy + 4.7 us mmap CAS
    └── ark-modsync.exe          # Live SHA-256 mod auto-downloader
```
