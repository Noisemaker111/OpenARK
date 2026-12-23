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

## Recommended Next Steps

1. **Full `ark-panel` Blood switch (Linux):**
   - Port remaining `/api/status`, `/api/settings`, `/api/auth/*` (Google OAuth + session cookies behind Caddy), `/api/map/*` RCON actions, and static SPA asset serving into `blood/panel/`.
   - Keep a `friends.json` export hook (atomic write on `friends` mutations) so existing Linux ARK server hooks (`arkfix`/`livemods`) keep reading `/srv/ark/friends.json` seamlessly until server-side hooks move off JSON.
2. **Windows `OpenARK.exe` Blood app:**
   - Once the Windows `blood.exe` bootstrap lands, create `blood/app/` using `pkg/ui` (`ui.app.run`) and share `blood/panel`'s blinded friends check token + `PanelApi.Client` + `blood/cli`'s mod packager directly in one Blood workspace.
3. **Wire `openark-cli` into `openark` CLI:**
   - Add the remaining `hygiene-check` checks (`offset-lint`, `capability-map`, `have-map`, `panel-dist`) so `openark hygiene-check` can run natively in ~100 ms instead of >1 s in Bun.
