# `asa-client-stream.exe` — Zero-CLI Daemon, `ark-stream.json` Auto-Loader & Lifecycle

`asa-client-stream.exe` (`client-stream/`) is the standalone UE 5.8.3 IoStore streaming proxy and persistent L2 disk LRU cache for **Product 2 (`live-stream`)** on ARK: Survival Ascended. When installed alongside `ArkAscended.exe` by `ark-patcher` (`ShooterGame\Binaries\Win64\`), players click **Play** normally in Steam (`-arkstream`) with zero environment variables or wrapper scripts.

---

## 1. Zero-CLI `ark-stream.json` Auto-Configuration

When invoked without explicit `--origin` and `--listen` (or `--bind`) flags — including with zero arguments (`asa-client-stream.exe`), flag-only arguments (`asa-client-stream.exe --watch-pid <pid>`), `daemon`/`proxy` subcommands, or explicit `--from-config [path]` — `asa-client-stream.exe` automatically reads sibling `<exe_dir>/ark-stream.json`.

### Supported `ark-stream.json` Schema

Matches the exact JSON emitted by `crates/ark-patcher/src/patcher.rs::generate_stream_config_json` plus optional daemon overrides:

| Field | Type | Default | Description |
| --- | --- | --- | --- |
| `schema_version` | `u32` (optional) | `1` | Must be `1` if present (fail-closed on unsupported versions) |
| `product` | `string` (optional) | `"live-stream"` | Product identifier from `ark-patcher` |
| `game` | `string` (optional) | `"asa"` | Game short id (`"asa"`) |
| `managed_by` | `string` (optional) | `"ark-patcher"` | Informational owner metadata |
| `version` | `string` (optional) | — | Patcher version |
| `stream_enabled` | `bool` (optional) | `true` | **Fail-closed:** if `false`, refuses to start with exit code `1` |
| `perf_hooks_enabled` | `bool` (optional) | — | Recorded by `ark-patcher` when `client-perf` is also active |
| `origin_url` | `string` | *(required)* | Upstream HTTP Range origin (e.g. `http://127.0.0.1:8088`) |
| `listen_addr` | `string` (optional) | `"127.0.0.1:18791"` | Local HTTP proxy bind address (`host:port` or `http://host:port`) |
| `cache_dir` | `string` (optional) | `<config_dir>/ark-stream-cache` | Persistent L2 CAS directory (`blocks.cas`, `lru_index.{bin,json}`, `readahead_hazard.json`); relative paths resolve against `ark-stream.json`'s parent directory |
| `cache_mb` | `u64` (optional) | `3072` | Disk LRU cap in MiB (must be `> 0`) |
| `ram_mb` | `u64` (optional) | `512` | Hot RAM tier budget in MiB (must be `> 0`) |
| `virtual_container` | `string` (optional) | `"pakchunk99-Windows.ucas"` | Virtual container hint written by `ark-patcher` |
| `utoc_path` | `string` (optional) | auto-discover | Optional explicit `.utoc` file override |
| `paks_dir` | `string` (optional) | `../../Content/Paks` | Optional explicit `Paks` directory override |
| `force_origin` | `bool` (optional) | `false` | Force upstream proxy even when local `.ucas` exists |
| `readahead` | `bool` (optional) | `true` | Enable predictive sequential readahead workers |

### Configuration Precedence (`CLI > env > ark-stream.json > defaults`)

| Setting | CLI Flag | Environment Variable | `ark-stream.json` | Default |
| --- | --- | --- | --- | --- |
| Config file | `--from-config [path]` | `ASA_STREAM_CONFIG` | `<exe_dir>/ark-stream.json` | auto when `--origin` or `--listen` omitted |
| Origin URL | `--origin <url>` | `ASA_STREAM_ORIGIN` | `origin_url` | *(required; fail-closed)* |
| Listen addr | `--listen <addr>` (`--bind`) | `ASA_STREAM_LISTEN` (`ASA_STREAM_BIND`) | `listen_addr` | `127.0.0.1:18791` |
| Cache dir | `--cache-dir <dir>` | `ASA_STREAM_CACHE_DIR` (`ASA_VIRTUAL_UCAS_CACHE_DIR`) | `cache_dir` | `<base_dir>/ark-stream-cache` |
| Cache MiB | `--cache-mb <n>` | `ASA_STREAM_CACHE_MB` | `cache_mb` | `3072` |
| RAM MiB | `--ram-mb <n>` | `ASA_STREAM_RAM_MB` | `ram_mb` | `512` |
| Single `.utoc` | `--utoc <path>` | `ASA_STREAM_UTOC` | `utoc_path` | auto-discover |
| Paks dir | `--paks-dir <dir>` | `ASA_STREAM_PAKS_DIR` | `paks_dir` | `../../Content/Paks` |
| Force origin | `--force-origin` / `--no-force-origin` | `ASA_STREAM_FORCE_ORIGIN` | `force_origin` | `false` |
| Readahead | `--readahead` / `--no-readahead` | `ASA_STREAM_READAHEAD` | `readahead` | `true` |
| Watch PID | `--watch-pid <pid>` | `ASA_STREAM_WATCH_PID` | — | `None` |

### Fail-Closed Diagnostics

Startup fails closed with exit code `1` and an actionable diagnostic on `stderr` when:
- `ark-stream.json` is empty, syntactically invalid JSON, not a JSON object, or has wrong field types.
- `schema_version` is present and not `1`.
- `stream_enabled` is `false`.
- `origin_url` is missing, empty, or uses an invalid URL/scheme.
- `listen_addr` is not a valid `host:port`, or `cache_mb == 0`, or `ram_mb == 0`.
- `--watch-pid` is `0` or non-numeric.
- No sibling `ark-stream.json` exists and no `--origin` / `ASA_STREAM_ORIGIN` was supplied.

Legacy callers passing both explicit `--origin` and `--listen`/`--bind` (without `--from-config`) continue to run without requiring or reading a sibling `ark-stream.json`.

---

## 2. Fast `/health` Readiness & Single-Instance Reuse

`GET /health` returns a pre-serialized JSON body with HTTP `200 OK` (zero per-request allocations):

```json
{
  "ok": true,
  "service": "asa-client-stream",
  "pid": 12345,
  "listen_addr": "127.0.0.1:18791",
  "origin_url": "http://127.0.0.1:8088",
  "containers": 1,
  "watch_pid": 6789
}
```

Before binding `listen_addr` (and on `AddrInUse` simultaneous-launch races):
1. `asa-client-stream.exe` probes `GET /health` on `listen_addr` (normalizing wildcard binds like `0.0.0.0` to loopback).
2. If an existing `asa-client-stream` instance responds `200 OK` with the same canonicalized `origin_url` (trailing slash & host-case insensitive), the new process logs reuse and **exits cleanly with code `0`** — eliminating port-bind clashes on rapid game restarts.
3. If `listen_addr` is served by `asa-client-stream` pointing at a **different** `origin_url` (or by an unrelated HTTP service), startup **fails closed** with exit code `1` and a clear diagnostic.

---

## 3. Event-Driven Parent-PID Auto-Shutdown (`--watch-pid <pid>`)

When launched with `--watch-pid <pid>` (or `ASA_STREAM_WATCH_PID=<pid>`):
- **Windows:** Opens the parent process handle early via Win32 `OpenProcess(SYNCHRONIZE, FALSE, pid)` and blocks a dedicated watcher thread in kernel `WaitForSingleObject(handle, INFINITE)` — **zero polling sleeps, 0% idle CPU**.
- **Linux:** Uses `pidfd_open(pid, 0)` + `poll(POLLIN, -1)` (event-driven kernel wait, zero polling sleeps).
- If the watched PID has already exited before attach (`ERROR_INVALID_PARAMETER` / `ESRCH`), the daemon exits cleanly with code `0` immediately without binding or lingering.
- The instant `ArkAscended.exe` terminates, `WaitForSingleObject` wakes immediately, stops the HTTP listener, flushes L2 cache metadata atomically (`lru_index.bin`, `lru_index.json`, and `readahead_hazard.json`), closes all handles, and exits with code `0` — zero stray background daemons.

---

## 4. CLI Usage & Verification

```bash
# Zero-CLI Steam companion launch (reads sibling <exe_dir>/ark-stream.json)
asa-client-stream.exe
asa-client-stream.exe --watch-pid <ArkAscendedPid>

# Explicit config path or overrides (CLI > env > ark-stream.json > defaults)
asa-client-stream.exe --from-config C:\path\to\ark-stream.json --listen 127.0.0.1:18791

# Offline & live loopback test suite (0 warnings)
CARGO_TARGET_DIR=client-stream/target cargo test --manifest-path client-stream/Cargo.toml

# Release binary build (picked up automatically by tools/pack-patcher.ts)
CARGO_TARGET_DIR=client-stream/target cargo build --release --manifest-path client-stream/Cargo.toml
```

### Verified Proof Summary

- **Offline & live loopback tests (`cargo test`):** `28/28` passed (`22` unit + `6` integration in `client-stream/tests/daemon_lifecycle.rs`), `0` warnings on both Windows (`x86_64-pc-windows-msvc`) and Linux (`x86_64-unknown-linux-gnu`).
- **`--watch-pid` event-driven shutdown latency (including atomic flush of `lru_index.bin`, `lru_index.json`, and `readahead_hazard.json`):** `66.35–66.65 ms` on Windows (`OpenProcess(SYNCHRONIZE)` + `WaitForSingleObject`, `<100 ms` bar), `0.72 ms` on Linux (`pidfd_open` + `poll`), `0` stray processes left.
- **Release binary:** `client-stream/target/release/asa-client-stream.exe` — `1,820,672` bytes (`1.74 MiB`), `0` warnings, auto-discovered by `tools/pack-patcher.ts` (`payloads/asa/asa-client-stream.exe`).

