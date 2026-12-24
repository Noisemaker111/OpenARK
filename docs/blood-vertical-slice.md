# Blood Vertical Slice: `ark-panel` + `openark-cli` Proof

First real compiling, tested, benchmarked Blood (`v0.0.19`) replacement slice for OpenARK on Linux x86-64.

## What Was Built

Workspace root: `blood/workspace.blood` (locked via `blood/package.lock`, 10 verified dependencies, zero external C libraries).

### 1. `blood/panel/` (`openark_panel` -> `openark-panel`)
Implements a vertical slice of OpenARK's private server panel and Source RCON using `@derive(http.Api)`, `pkg/sql` + `pkg/sql.sqlite` (`pkg/bsqlite` WAL engine), `@derive(std.Json)`, `std.crypto.sha256`, and `std.sys.Net`:

- **`GET /api/health`**: returns JSON service readiness, cluster name, and live SQLite friend count.
- **`POST /api/friends/check`**: matches `ark-panel` / `ark-contracts/src/friends.rs`'s blinded pre-join contract byte-for-byte (`SHA-256("openark-friends-check-v1:<salt>:<steam_id>")` verified against `sha256sum`: `4a787eb37728d1d441dc4adf614adf9ac8a2a2dd65e0bdd54deeb2a66eb0e2a0`), constant-time compare, `Cache-Control: no-store`, rejects raw SteamIDs with `400`, returns `503` (`unavailable`) when marked damaged.
- **`GET /api/friends`**, **`POST /api/friends/add`**, **`POST /api/friends/remove`**, **`POST /api/friends/allow`**: cookie-gated (`ark_session`), returning `401` when signed out, `403` for non-owner roles, and persisting friends + sessions + config in SQLite (`bsqlite`).
- **Source RCON (`blood/panel/rcon.blood`)**: LE32 packet framing (`rcon_encode_packet`, `rcon_decode_packet`), command-line `RCONPort`/`ServerAdminPassword` extraction, `ListPlayers` parser, and `rcon_command_at` TCP client over `std.sys.Net`.

### 2. `blood/cli/` (`openark_cli` -> `openark-cli`)
Implements two fast OpenARK developer CLIs using `pkg/walk`, `pkg/regex`, `pkg/zip`, and `std.json`:

- **`openark-cli hygiene-check [repo_root] [--json]`**: single-pass walk + regex scan covering `root-docs-only`, `doc-drift` (5 banned phrases), `rails` ratchet (`transmute`, `as *const|*mut`, `0x10000` validity literals vs `tools/hygiene-rails-baseline.json`), `#[cfg(test)]`-stripping `heuristics` ratchet vs `tools/hygiene-heuristics-baseline.json`, and hand-built non-null `FString` scan.
- **`openark-cli mod-pack <input_dir> <output.zip>`**: deterministic ZIP archive builder (`pkg/walk` + `pkg/zip`, Stored for tiny files, Deflated otherwise).

## Verification Results

All checks ran on Linux x86-64 with Blood `0.0.19` (`#5e13f0cd`) and Clang `18.1.3`:

- `blood check --all-errors`: `ok: check`
- `blood lint panel/ cli/`: `ok: 0 lint findings`
- `blood test`: `ok` — **8/8 passed, 0 failed, 0 skipped, 0 refused**:
  - Blinded token + SteamID64 + constant-time eq + exact SHA-256 parity test
  - Full `PanelApi` lifecycle (`health`, `401`/`403` auth gating, CRUD, blinded pre-check, damaged `503`, open server) via `http.Call.Loopback` + `sql.sqlite.Memory` (**zero sockets, zero disk**)
  - `bsqlite` WAL persistence across close/reopen via `sql.sqlite.Open("/panel-test.db", .{})` on `std.sys.MemFs` (**zero disk**)
  - Source RCON framing, command-line parser, `ListPlayers` parser, and live TCP loopback auth-success + wrong-password-refused test over `std.sys.Net.Live` + `std.tasks.PoolTasks`
  - `hygiene-check` clean + violation suites and `mod-pack` deterministic ZIP round-trip on `std.sys.MemFs` (**zero disk**)
- **Live HTTP smoke test**: ran compiled `openark-panel serve` against a real SQLite WAL file and verified `GET /api/health` (`200`), `GET /api/friends` signed-out (`401`), `POST /api/friends/add` (`200`), `GET /api/friends` owner (`200`), `POST /api/friends/check` with blinded token (`200`, `Cache-Control: no-store`, `{"status":"allowed"}`), and raw SteamID (`400`) over `curl`.

## Head-to-Head Benchmarks (Linux x86-64)

Same Linux dev host (Blood `0.0.19`, Clang `18.1.3`, Bun `1.4.5`, Rust `cargo` release). All runtime timings are medians of 5 runs against a real 1,426-file OpenARK checkout (870 `.rs` files).

| Metric | Blood (`openark-cli` / `openark-panel`) | Current OpenARK (Bun / Rust) | Delta |
|---|---:|---:|---|
| `hygiene-check` runtime (same 5 checks: docs, rails, heuristics, FString) | **97 ms** (`90–114 ms`) | **312 ms** (`286–328 ms`, Bun subset) | **3.2x faster** |
| `hygiene-check` runtime vs full `bun tools/openark.ts hygiene-check` | **97 ms** (5 checks; omits git diff/map/panel-dist) | **1,184 ms** (`1,083–1,340 ms`, Bun full) | **12.2x faster** (subset vs full) |
| `mod-pack` ZIP build (276 files, 3.94 MB raw -> 999 KB DEFLATE) | **48 ms** (`47–51 ms`) | N/A (new native zip path) | Sub-50 ms deterministic ZIP |
| Cold release build (`openark-cli`, fresh store, warm obj cache) | **5.34 s** (`5,338 ms`) | N/A (Bun interpreted; ~100 MB runtime) | 1.42 MB self-contained binary |
| Cold release build (`openark-panel`, first-ever obj compile / fresh store warm obj cache) | **45.75 s** / **16.52 s** | **68.31 s** (Rust `cargo build --release -p ark-panel`) | **1.5x–4.1x faster** |
| `--dev` build (`openark-cli` / `openark-panel`) | **7.25 s** / **22.29 s** | — | Slower than release when release obj cache is warm |
| No-op incremental check | **62 ms** (`blood check`) | **86 ms** (`cargo check -p ark-panel`) | **1.4x faster** |
| 1-line incremental check (`cli/hygiene.blood`) | **229 ms** (`blood check`) | — | Sub-quarter-second |
| 1-line incremental check (`panel/api.blood`) | **1,424 ms** (`1,409 ms` w/ `BLOOD_DAEMON=1`) | **1,048 ms** (`cargo check -p ark-panel`) | ~1.35x slower right now (derive + `http`/`bsqlite` graph) |
| 1-line incremental native test (`blood test cli/hygiene.blood`) | **8.51 s** | — | Native relink dominates small test runs |
| Stripped binary size (`openark-cli`) | **1.42 MB** (`1,424,888 B`) | Bun runtime + TS tree | Single static-feel executable |
| Stripped binary size (`openark-panel`) | **6.08 MB** (`6,077,608 B`) | Rust `ark-panel` (axum + tokio + argon2 + flate2) | Includes HTTP/1.1+2, TLS, SQLite engine, RCON |

## Real Blood Wins Observed

1. **Zero-socket, zero-disk integration testing is first-class.** Composing `provide { std.sys.MemFs } { provide { sql.sqlite.Open("/panel-test.db", .{}) } { provide { PanelApiLive, PanelApi.App } { provide { http.Call.Loopback } { ... } } } }` exercises real HTTP routing, JSON serialization, cookie extraction, and SQLite WAL persistence across database reopen with zero OS files or ports.
2. **One declaration for server + client (`@derive(http.Api)`).** `PanelApi` generated both `PanelApi.App` (served by `http.serve`) and `PanelApi.Client` (used over `http.Call.Loopback` and HTTP), eliminating route/schema drift.
3. **Linearity caught a real concurrency bug at compile time.** Using `?` inside a `scope` before `Task.join_ok(move srv)` failed check with `linear_not_consumed`, forcing us to capture `try rcon_command_at(...)` and join `srv` on every path.
4. **Explicit capability auditing.** `blood pkg add` prints the exact `Dep { caps }` and transitive `Grant { via }` entries needed; zero hidden network/filesystem authority.
5. **High-signal linter.** `blood lint` caught `unwired_export`, `needless_clone`, `unmarked_copy`, `silent_catch`, and `empty_catch_swallow` with actionable fix messages.

## Real Blood Sharp Edges & Caveats Observed

1. **Crypto & TLS are pre-alpha and unaudited.** Blood explicitly warns that `std.crypto` and `pkg/tls` are not audited for production. For `ark-panel`, keep HTTPS terminated at Caddy (already true in OpenARK) and carefully handle password hashing (Argon2) and OAuth tokens before production cutover.
2. **`try` -> `Result` only accepts single-error calls.** Calling `try f()` when `f` has two failure types (e.g. `std.num.parse_u64` failing `{ Malformed, Overflow }`, or `http.serve` failing `{ IoError, RouteConflict }`) is rejected unless you wrap into `Option<T>` or match with explicit `catch` arms. Also, `catch` does not accept typed binders (`e: Err =>`).
3. **Bare `blood lint` lints transitive external packages.** Running `blood lint` at workspace root emits advice diagnostics for `bsqlite`, `http`, and `tls`. Scoping to `blood lint panel/ cli/` cleanly checks only project code (`0 lint findings`).
4. **Linear handles cannot be moved into `fork { ... }`.** A `std.os.Fd` listener had to be borrowed inside `fork` (leveraging `Shareable`) with `defer close_quiet` outside `scope`, or transferred via `Channel`.
5. **Direct dep vs `Grant` rule.** Putting `sql` in both `deps` and `grants` (`via: ["bsqlite", "sql"]`) fails lock verification (`a direct dependency's authority stays on its Dep edge, not a grant`).
6. **`panel/api.blood` incremental check is ~1.4 s** (even with `BLOOD_DAEMON=1`) compared to 229 ms on `cli/hygiene.blood`, likely due to `@derive(http.Api)` expansion + `http`/`bsqlite` dependency surface. Still fast, but worth watching as the panel grows.

## Phase 2 Progress (Full `hygiene-check` Parity + `ark-panel` Core Endpoints)

### 1. `blood/cli/` — Full 11/11 `hygiene-check` Parity
Added the remaining gates (`blood/cli/offset_lint.blood`, `blood/cli/maps_check.blood`, `blood/cli/stock_drift.blood`) so `openark-cli hygiene-check` now runs all 11 checks from `tools/openark.ts hygiene-check`:
- `root-docs-only`, `doc-drift:README.md`, `doc-drift:AGENTS.md`
- `offset:scan` (`git merge-base HEAD origin/main` + `git diff -U0 --no-renames` with moved-line cancellation)
- `rails:count`, `heuristics:count`, `drift:count` (`tools/hygiene-drift-baseline.json`, exact 552 uncited float literals across 40 files)
- `fstring:scan` (exact 1,118 `.rs` files)
- `capability-map` (`README.md` `"## What OpenARK does"` live path & command verification across `openark`, `vps`, `ark`, `OpenARK.exe`, `bun run`)
- `have-map` (`tools/have-map.json` domain paths, Cargo crate names, and `startWith` commands)
- `panel-dist` (`ark-render/crates/panel/static/dist` freshness via git status/log/ancestor check, with `mtime` fallback outside git)

Head-to-head parity & benchmark on real OpenARK `origin/main` (1,971 files, 1,118 `.rs` files, Linux x86-64 dev host, 5-run median):
- **Parity:** `11/11` checks, `0` detail diffs, identical exit code (`0` clean; `1` on injected raw-offset + dirty-web edit with exact same 3 failure IDs and line number `1209`).
- **Speed (warm git index):** **119 ms** median (`114–136 ms`) in Blood vs **647 ms** median (`611–749 ms`) in Bun (**5.4x faster**; **327 ms** vs **828 ms** on cold fresh-worktree index).
- **Stripped binary size:** `1.88 MB` (`1,878,168 B`).

### 2. `blood/panel/` — Core Panel APIs, Role Boundaries, `#31` Guard, `friends.json` Export, and SPA Serving
- **`GET /api/me` & `GET /api/status`**: authenticated caller role flags, SQLite-backed map status table, join info (blanking `join.password` for all non-owners).
- **`GET /api/settings` & `PUT /api/settings`**:
  - Role-filtered visibility (`owner` sees `server_password`, `admin_password`, `extra_args`; `kept_friend` when `roles_on == false` sees `server_password` only; `friend` / `manager` / `helper` see nulls).
  - **Strict `#31` owner-only `server_password` guard**: rejects any non-owner (`kept_friend`, `friend`, `manager`) attempting to overwrite `server_password` (or `admin_password`/`extra_args`/`query_port`/`roles_on`) with `403 Forbidden` before mutating SQLite, while allowing unchanged or empty `server_password` alongside gameplay rate updates.
- **`POST /api/map/{map}/{action}`**: `save`, `players`, `broadcast`, `rcon`, `start`, `stop`, `restart` wired through a `RconExec` service (`RconExecLive` over `std.sys.Net`, `RconExecMock` in loopback tests) with per-action role checks.
- **Atomic `friends.json` export hook**: writes exact `ark_contracts::friends::FriendsList` schema v1 JSON (integer `steam_id`, `version: 1`, `salt`, `entries`) via temp file + `std.sys.Fs.rename` on every `friends_add`/`friends_remove`/`friends_allow`, keeping `arkfix` and `livemods` 100% compatible without overwriting damaged stores.
- **Static SPA serving**: serves `index.html` on `/`, `/access`, `/ark`, `/server/{id}` (`Content-Type: text/html; charset=utf-8`, `Cache-Control: no-store`) and strictly sanitized `/assets/{file}` (`app.js`, `app.css`, images, fonts, JSON; rejects `..`, leading `.`, and non-allowlisted extensions with `404`).
- **Verification**: `blood check --all-errors` (`ok`), `blood lint panel/ cli/` (`0 lint findings`), `blood test` (**9/9 passed, 0 failed**), stripped `openark-panel` binary `6.23 MB` (`6,231,456 B`), and live `openark-panel serve` `curl` smoke check against the real 1.17 MB Vite bundle and atomic `friends.json` export.

### Phase 3 Progress (People/Roles/Invites, Real Linux HostOps, Google OAuth2/PKCE)

1. **People, roles, and one-use invite links (`blood/panel/people.blood`, Ask 113 parity):**
   - SQLite-backed `people`, `sessions` (with `email`/`person_id` + safe column migration), `oauth_states`, and `audit_log` tables.
   - Live grant resolution on every request: role changes (`PUT /api/people/{id}`, `POST /api/v1/people/set`) take effect on the very next click; removing a person (`DELETE /api/people/{id}`, `POST /api/v1/people/remove`) ends all their sessions immediately (`401`); per-server grants isolate non-ARK owners (`403` on ARK routes while `/api/me` shows `ark: false, own: false`).
   - Enforces Ask 113 invariants: Owner role requires an email address (`400`), last all-server Owner cannot be removed or demoted (`400`), non-owners see redacted `people` lists (`can_change: false`, no emails or invite status), audit trail written on every mutation (`GET /api/audit` owner-only).
   - One-use 7-day invite links (`GET/POST /invite/{token}`, `GET/POST /api/invites`, `POST /api/v1/people/link`): only SHA-256 token hashes are stored, `GET /invite/{token}` sets `Cache-Control: no-store` + `Referrer-Policy: no-referrer`, expired/reused/guessed tokens return `403`, and relinking immediately invalidates the prior token.
2. **Real Linux host process/map status & control (`blood/panel/host.blood`):**
   - `HostOps` service interface with `HostOpsLive` (reads systemd `is-enabled`, `is-active`, `show`, cgroup v2 `memory.stat` `anon` MiB + `cpu.stat` `usage_usec`, `/proc/<pid>/status` fallback, `/proc/uptime`, validates `ark-map@<map>.service` unit names before `systemctl start|stop|restart`, parses `panel.json` / `live-servers.json`) and `HostOpsDbMock` (zero-side-effect SQLite mock for loopback tests).
   - `/api/status` merges live `HostOps.map_status` metrics with RCON `ListPlayers` (`"online"` + players vs `"starting"` when active without RCON vs `"stopped"`).
   - `/api/map/{map}/{start|stop|restart}` saves via RCON when active and invokes `HostOps.unit_action`.
3. **Google OAuth2/PKCE auth boundary (`blood/panel/oauth.blood`):**
   - `OAuthClient` service interface with `OAuthClientCurl` (invokes audited OS `curl --config <0600-temp-file>` with `defer` unlink so secrets never appear in `/proc/<pid>/cmdline` and Blood's unaudited `pkg/tls` is never used) and `OAuthClientMock` for offline tests.
   - Implements `GET /api/auth/info` (`allow_password_login: false` default), `GET /auth/google` (RFC 7636 PKCE S256 + `ark_oauth_state` `HttpOnly; Secure; SameSite=Lax` cookie + `307`), `GET /auth/google/callback` (constant-time state check, 600s TTL, one-use consumption, verified-email gate, one-use `ark_invite` email binding, `ark_session` cookie + state/invite cookie clear), `POST /auth/logout` + `POST /api/logout`, and `GET /api/me`.
4. **Verification (Linux x86-64, Blood `0.0.19`):**
   - `blood check --all-errors`: `ok: check`
   - `blood lint panel/ cli/`: `ok: 0 lint findings`
   - `BLOOD_RT_SCRUB=1 blood test --release`: **12/12 passed, 0 failed, 0 skipped, 0 refused** (covering owner/manager/helper/friend/kept_friend/elsewhere/removed/signed-out boundaries, #31 guard, expired + reused invites, RFC 7636 PKCE + OAuth replay/unverified/email-pinned invite flows, Linux cgroup/`/proc`/`live-servers` parsers, WAL reopen, and TCP RCON loopback).
   - Compiled release binary: `openark-panel` (`6.42 MB` / `6,734,232 B` stripped).
   - Live `openark-panel serve` smoke test verified real read-only `HostOpsLive` stats against systemd (`ark-map@TheIsland.service` & `ark-map@Ragnarok.service`), live `/api/people` + one-use `/invite/{token}` + immediate delete revocation + `/api/audit` + `/auth/logout` + real Vite SPA + `/auth/google` PKCE `307` redirect.

### Phase 4 Progress (Static Assets + Gzip, INI/live-settings Apply, Mods/Backups, Client/Atlas/Live-Truth/SSE, CSRF & `.token` Auth, and Legacy State Importer)

1. **Static Asset Completeness + Gzip (`blood/panel/client_routes.blood`, `blood/panel/api.blood`):**
   - Added `/icons/{file}` and `/maps-art/{file}` with strict filename sanitization (`sanitize_media_asset`: ASCII alnum/`-`/`_`/`.`, max 96 bytes, rejects `..`, leading `.`, path separators, and non-allowlisted extensions with `404`), `Cache-Control: public, max-age=604800`, and `Accept-Encoding: gzip` support for `.json` metadata.
   - Added `Accept-Encoding: gzip` negotiation (`accepts_gzip`, honoring `gzip;q=0` refusal) using Blood's `std.compress.gzip.compress` across `/assets/{file}`, SPA shell routes (`/`, `/access`, `/ark`, `/server/{id}`), `/api/map/{map}/atlas.json`, `/api/live-truth`, and `/api/client/*` endpoints (`>= 1 KiB` threshold, `Vary: Accept-Encoding`), plus verbatim `.dll.gz` precompressed streaming on `/api/client/dll` and `/api/client/payload/v/{ver}/dll`.
2. **Cluster Settings / INI Apply, Mods, Backups & Loopback Dynamic Config (`blood/panel/ini.blood`, `blood/panel/host.blood`):**
   - Wired atomic `GameUserSettings.ini` (`[ServerSettings]`, `[MessageOfTheDay]`), `Game.ini` (`[/script/shootergame.shootergamemode]`, `[ModInstaller]`), `Engine.ini` (`[/Script/OnlineSubsystemUtils.IpNetDriver]` with `NetServerMaxTickRate` + `1800.0` connect timeouts), and `live-settings.kv` (`OpenARKHiddenEngrams`, `OpenARKAutoEngrams`, `OpenARKAutoEngramsIncludeTek`, hot-reloadable scalars + `PerLevelStatsMultiplier_*`, excluding restart-only keys) updates on `PUT /api/settings`, strictly preserving unrelated INI sections verbatim.
   - Wired `RconExec.exec(..., "ForceUpdateDynamicConfig")` on active maps during settings apply and added loopback-only `GET /internal/dynamic-config` (rejecting `X-Forwarded-For` with `403`).
   - Added `GET /api/mods/status` (including `always_ours_violations` for retired Workshop `1428596566`), `POST /api/mods/add`, `POST /api/mods/remove` (writing `live-mods.txt` + `Game.ini` atomically), `GET /api/backups`, `POST /api/cluster/backup` (`SaveWorld` + `HostOps.create_backup`), and owner-only `POST /api/backups/{name}/{restore|delete}` with strict `valid_backup_name` traversal protection.
3. **Client Feed, Diagnostics Ingest, Atlas, Live-Truth, SSE & CLI Auth (`blood/panel/client_routes.blood`, `blood/panel/api.blood`):**
   - Added `/api/client/info`, `/api/client/dll`, `/api/client/payload/latest`, `/api/client/payload/v/{ver}/manifest`, `/api/client/payload/v/{ver}/dll`, `POST /api/client/status` (16 KiB cap, `X-Ark-Report-Token`), `POST /api/client-report` (256 KiB cap, `X-Ark-Report-Token`), and opt-in `POST /api/diag-report` (256 KiB cap, `schema == 1`, `source == "client"`, `dr-` + 16 hex `install_id`, UTC `YYYY-MM-DD.jsonl` storage).
   - Added `GET /api/map/{map}/atlas.json` (gzip-aware, `Cache-Control: no-cache`), `GET /api/live-truth` (live receipt + drift detection with `normalize_setting_value` and non-owner password redaction), and `GET /api/events` (`text/event-stream; charset=utf-8`, `X-Accel-Buffering: no`, `retry: 4000`, `event: status`, `event: live_truth`, `: ping`).
   - Enforced `X-Ark-Panel` CSRF header on all browser-cookie mutating endpoints (`403` when absent) and added `Authorization: Bearer <token>` matching `<ark_dir>/.token` (`ct_eq`) + `X-Ark-Actor` audit attribution for `ark` CLI parity.
4. **One-Time Idempotent Legacy State Importer (`blood/panel/migrate.blood`, `openark-panel migrate`):**
   - Added `openark-panel migrate <legacy_ark_dir> <db_path>` converting legacy `panel.json` (cluster/game settings, official + custom maps, mods, admins, people or legacy `owner_emails`/`friend_emails` fallback) + `sessions.json` (skipping expired sessions) + `friends.json` (salt + allowed/removed records) into `openark-panel.db` without modifying source files; repeated runs are 100% idempotent.
5. **Verification (Linux x86-64, Blood `0.0.19`):**
   - `blood check --all-errors`: `ok: check` (`64 ms` warm no-op check)
   - `blood lint` on all 11 explicit `.blood` files in `blood/panel/`: `ok: 0 lint findings`
   - `BLOOD_RT_SCRUB=1 blood test --release`: **16/16 passed, 0 failed, 0 skipped, 0 refused**
   - Compiled release binary: `openark-panel` (`7.23 MiB` / `7,577,968 B` stripped; `55.1 s` release build, `99 ms` warm cached build).
   - Live shadow-port smoke test on the Linux build host (isolated temp `/tmp` state dir, zero touches to live `/srv/ark`) verified idempotent double-run `openark-panel migrate`, live gzipped `/assets/app.js` + `/api/map/TheIsland/atlas.json` + precompressed `/api/client/payload/v/1022/dll` (`gzip -t` valid), `/icons/*` & `/maps-art/*` + traversal `404`, `X-Ark-Panel` CSRF `403` vs `.token` Bearer `200`, atomic INI preservation (`[StructuresPlus]` intact) + `live-settings.kv`, `/internal/dynamic-config` loopback gate, `/api/diag-report`, `/api/live-truth`, `/api/events` SSE, `/api/mods/status`, and `/api/cluster/backup` + `/api/backups`.

## Current State (after cutover)

Phases 1-4 above are a historical log; where they disagree with this section, this section is current.

- **Blood `openark-panel` is live in production.** `ark-panel.service` runs it (`ark-render/crates/panel/deploy/install.sh` falls back to the Rust panel only when the Blood binary is absent). On 2026-12-23 the public `/api/health` answered as `openark-panel-blood` `0.4.0`.
- **`/api/events` is a persistent SSE stream** (`blood/panel/live_runtime.blood`, `PanelExchange`): heartbeats, push on status/settings changes and a client cap. This replaces the `retry: 4000` reconnect described in Phase 4.
- **Every command in the old panel's `/api/v1` table is served** (`GET /api/v1` lists them; `blood/panel/commands.blood` is the table, `cmd_routes.blood` the routes), with the old arguments, roles and response shapes, plus the website's matching `/api/...` routes. The `ark` command on the box talks to it unchanged. Merged is not deployed: production has these once `openark-panel` is rebuilt and `ark-panel` restarted.
  - `panel.json` is the source of truth for settings, mods, templates and the map list. A save rewrites it and refreshes the SQLite copy; INI files are generated by `ark` at start or handover, as before.
  - `start` and `restart` run `ark handover`; `stop`, backup, restore and `update` run inside the panel as jobs (`jobs.blood`; `job wait` follows them). Process commands (`testmap`, `release`, `gate`, `wait`...) run `ark <words>`.
  - `password` answers `400`: this panel signs people in with Google or invite links only.
- **`openark-cli hygiene-check` is wired into `tools/openark.ts`** (`tools/openark-native.ts`): `openark hygiene-check` uses the native binary when installed and falls back to Bun otherwise (or for `--tighten`, or with `OPENARK_CLI_RUNTIME=bun`).
- **Desktop app:** the Blood app is at `openark-blood-ui/`; its release status is in [README.md](../README.md).

### Still Missing

1. **A mod change does not mount on a running map.** It is saved and applies at the map's next restart.
2. **The old panel's background watchers:** automatic client payload feed (`client-feed` moves it by hand), boot-mods watcher, settings drift watcher and `@bob` chat watcher.
3. **Website routes not ported:** `/api/diagnostics`, `/api/metrics/*`, `/api/analytics`, `/api/client-timeline`, `/api/login`, `/api/bob`, hub actions beyond the disabled overview, and the `pack.zip` / `jonspatch.zip` client packagers.
4. **No recorded live proof** of the command routes against production, the Google OAuth round trip, a panel-driven map start/stop, a live settings apply or restoring a real backup. The command routes were driven by the real `ark` command against an isolated instance with fake maps, RCON and `systemctl`.
5. **Restarting `ark-panel` while a job runs** signals the job's child processes too (the unit uses the default `KillMode`).
