# ARK: Survival Ascended (ASA) Dedicated Server — Binary & Engine Recon

All facts below were measured directly from the downloaded Windows x64 dedicated server binary (`Steam AppID 2430930`, BuildID `27074209`, ARK Version `98.28`) using `bun tools/recon.ts` and `target/release/asatool.exe`. Re-run `bun tools/recon.ts` after any game update.

## 1. Binary Identity & Engine Version

| Property | Measured Value |
| --- | --- |
| Binary | `ShooterGame\Binaries\Win64\ArkAscendedServer.exe` |
| Steam AppID / BuildID | `2430930` / `27074209` (Depot `2430931`, `12.32 GB` on disk) |
| Engine Version (UTF-16 string) | **`5.8.3-843717+++ARK1+Rel-1.97`** (Unreal Engine **5.8.3**) |
| ARK Version (runtime log) | **`98.28`** |
| File Size / Image Size | `205.62 MB` (`215,606,888 B`) / `210.28 MB` (`0xD247000`), ImageBase `0x140000000` |
| Sections | `.text` `144.27 MB`, `.rdata` `46.52 MB`, `.data` `7.60 MB` (`2.95 MB` raw), `.pdata` `7.29 MB` (**637,016** functions), `.reloc` `4.20 MB` |
| Debug Symbols / PDB | **NO PDB shipped.** RSDS CodeView record points to `ArkAscendedServer.pdb` (`GUID=928B04216AD776F295C4C0BA8FE8209A`, Age `1`); zero `.pdb` or `.dbg` files on disk |
| MSVC RTTI | **Disabled** (`/GR-` shipping build: `0` `.?AVUWorld@@` / `.?AVAActor@@` / `.?AVFChaosScene@@` hits). Runtime class inspection relies on UE5's `GUObjectArray` / `UClass` / `FNamePool` reflection |
| PE Exports | `196` exports (all `UE::Mutable::Private` serialization helpers) |
| Content Store (`Content\Paks`) | **`10.98 GB`** total: `12` `.ucas` (`9.56 GB`), `11` `.pak` (`1.39 GB`), `12` `.utoc` (`0.03 GB`) — UE5 Zen/IoStore container format |

## 2. Subsystems, Allocators, Physics & Third-Party Dependencies

### Memory Allocators
- **`tbbmalloc.dll` is statically imported** (`4` functions: `scalable_aligned_malloc`, `scalable_free`, `scalable_aligned_realloc`, `scalable_msize`) and shipped side-by-side (`tbbmalloc.dll` `0.10 MB`, `tbb12.dll` `0.32 MB`).
- **`FMallocBinned2` and `FMallocBinned3`** are compiled directly into `ArkAscendedServer.exe` (`MallocBinned2.cpp` + `MallocBinned3.cpp`, per-thread caches for allocations `<= 32768 B`, `MallocBinned.PerThreadCaches`).
- **`Mimalloc`** is also compiled in (`0x90AF428`), and `-ansimalloc` is supported on the CLI.
- **Runtime Virtual Memory signature (live `VirtualQueryEx`):** `ArkAscendedServer.exe` commits **100,000+ separate `64 KB–1 MB` `MEM_PRIVATE` regions** (`6.78+ GB` in `64 KB–1 MB` blocks alone), matching UE5 `FMallocBinned2`/`FMallocBinned3` 64 KB OS-page pool allocations (each `VirtualAlloc` creates a distinct kernel VAD entry).

### Physics Engine
- **Chaos Physics** is the active engine (`443` `p.Chaos.*` CVars, `97` `Chaos.Solver` strings, `FChaosScene`, `p.Chaos.Solver.Iterations.{Position,Velocity,Projection}`). Only `4` legacy `PhysX` strings remain.

### Networking, Replication & Third-Party Bloat in Dedicated Server
- **Replication:** Both `UReplicationGraph` (`43` wide / `17` ascii hits) and UE5 `UIris` / `ReplicationSystem` (`10` wide / `12` ascii hits) are compiled in.
- **Online / Anti-Cheat / Modding:**
  - `EOSSDK-Win64-Shipping.dll` (`147` delay-load imports; `RedpointEOS` subdir) — Epic Online Services crossplay/session ownership validation.
  - `steam_api64.dll` (`13` delay-load imports) + `steamclient64.dll` (`25.55 MB` in `Win64`).
  - `cfcore` (CurseForge mod SDK `1.47.0`, compiled into exe: `C:\j\workspace\RelA\Projects\ShooterGame\Plugins\cfcore\...`).
  - `BattlEye` (`ArkAscended_BE.exe` `1.23 MB`, `BattlEye/` subdir; disabled via `-NoBattlEye`).
- **Client/Editor/Cloud baggage linked into the dedicated server binary:**
  - `discord_partner_sdk.dll` (`480` delay-load imports!)
  - `aws-cpp-sdk-s3.dll` (`287` delay-load imports) + `aws-cpp-sdk-core.dll` (`10`)
  - `d3d12.dll` (`4` delay-load), `dxgi.dll` (`2` static), `OPENGL32.dll` (`6` static), `DSOUND.dll` (`6` static), `DirectML.dll` (`1` delay-load), `GFSDK_Aftermath_Lib.x64.dll` (`26` delay-load — NVIDIA GPU crash dumps in a server!)
  - `SDL3.dll` (`2.57 MB`) and 12 Boost DLLs (including `boost_python311-mt-x64.dll`), plus `HoudiniEngine` strings.

## 3. Cleanest Proxy DLL Hijack Points (for Future Hot-Swap Loader)

`ArkAscendedServer.exe` statically imports `41` DLLs (`13` delay-loaded). `d3d11.dll` is **NOT** imported (server links DX12/DXGI only). Top zero-conflict proxy DLL candidates placed next to `ArkAscendedServer.exe`:

| Candidate DLL | Import Type | # Imports | Exact Imported Functions | Assessment |
| --- | --- | ---: | --- | --- |
| **`VERSION.dll`** | Static (System32) | **6** | `VerQueryValueW/A`, `GetFileVersionInfoW/A`, `GetFileVersionInfoSizeW/A` | **#1 Recommended Loader Hook.** Loaded before `WinMain` by Windows DLL search order, zero graphics/audio/network side-effects, trivial 6-export forwarder to `C:\Windows\System32\version.dll`, works identically on dedicated server and client. |
| **`dxgi.dll`** | Static (System32) | **2** | `CreateDXGIFactory1`, `CreateDXGIFactory2` | Minimal surface (2 functions), ideal if we want a unified client+server DX12/DXGI proxy, though `VERSION.dll` is safer on headless servers without GPU drivers. |
| **`tbbmalloc.dll`** | Static (local `Win64`) | **4** | `scalable_aligned_malloc`, `scalable_free`, `scalable_aligned_realloc`, `scalable_msize` | Already in `Win64\`! Enables a drop-in custom allocator proxy (`mimalloc` / `jemalloc` / page-returning allocator) without even hooking `GMalloc` if `FMallocTBB` is active. |
| **`WINHTTP.dll`** | Static (System32) | **11** | `WinHttpOpen`, `WinHttpSendRequest`, etc. | Clean fallback, larger export surface. |
| **`dbghelp.dll`** | Delay-load | **21** | `SymInitializeW`, etc. | Delay-loaded only (fires late/on crash) — unsuitable for early boot injection. |

## 4. Key Engine Globals & Entry Points (`BuildID 27074209`)

Reproducible via `target/release/asatool.exe globals <exe>` and `bun tools/recon.ts` (never hardcode without re-verifying on patch):

| Symbol / Subsystem | Verified Anchor String | Function Range (RVA) | Key Data Globals (RVA) |
| --- | --- | --- | --- |
| **`GWorld`** | `"    SeamlessTravel FlushLevelStreaming "` & `"SaveWorldInRoot"` | `[0x31DC0C0..0x31DD78F]` & `[0x550C380..0x550CCDE]` | **`0xC394688`** (confirmed in both xrefs) |
| **`GConfig`** | `"RCONEnabled"`, `"AltSaveDirectoryName="`, `"gc.MaxObjectsInGame"` | `[0x55104A0..0x5519C99]` (`AShooterGameMode::InitGame`) | **`0xC201310`** |
| **`SaveWorld`** | `"World Save Complete. Took: %f"` | **`[0x537ACD0..0x537CE3C]`** (`8,556 B`) | `0xC3938B0`, `0xC4D65D8`, `0xC4D65E0` |
| **`GUObjectArray` / GC Init** | `"gc.MaxObjectsInGame"`, `"gc.MaxObjectsNotConsideredByGC"` | `[0x1650B50..0x1650C69]` (`281 B`) | `0xC2ECC84`, `0xC2ECCB0`, `0xC2ECD80` |
| **`TryCollectGarbage`** | `"TryCollectGarbage: Failed to acquire GC lock..."` | `[0x157BFD1..0x157C003]` (`50 B`) | `0xC2EA7D0` |
| **`FNamePool` Init** | `"ByteProperty"`, `"FNamePool.DuplicateHardcodedName"` | `[0x1441520..0x1445163]` (`15,427 B`) | Inlined in init block |
| **`FMallocBinned3` Free/Realloc** | `"FMallocBinned3 Attempt to free/realloc..."` | `[0x12E0910..0x12E0BF2]`, `[0x12E4811..0x12E49C0]` | `0xC1D5DC0`, `0xC1D83A0` (`PerThreadCaches`) |
| **`FTickTaskManager`** | `"Dumps all tick functions registered with FTickTaskManager to log."` | `[0x3130E30..0x3130F3B]` (calls `0x3130F50`) | `0xC38E500..0xC38E520` |
| **`FChaosScene`** | `"FChaosScene"`, `"p.Chaos.Solver.Iterations.*"` | `[0x223D270..0x223D291]`, `[0x105BC00..0x105C1CA]` | `0xBF040B4` (Position), `0xBF040B8` (Velocity), `0xBF040BC` (Projection) |
| **Startup Completion** | `"Full Startup: %.2f seconds"` | `[0x4270FE3..0x42713D6]` (`1,011 B`) | `0xC201328`, `0xC391BF8` |
| **Wildcard Perf Tunables** | `"ServerPerformanceTunables Dynamic: avgFPS=..."` | `str 0xA71F080..0xA71F3B0` | `0xC4D6BC0` (`ark.ServerFPSScalar`) |

## 5. Verified Command-Line Switches & Parser Quirks

- **Present in binary (`31` verified):** `AltSaveDirectoryName=`, `NoBattlEye`, `NoHangDetection`, `NoTransferFromFiltering`, `ClusterId=`, `ClusterDirOverride=`, `ServerGameLog`, `ServerRCONOutputTribeLogs`, `UseDynamicConfig`, `ActiveEvent=`, `ForceRespawnDinos`, `PreventHibernation`, `NoDinos`, `WinLiveMaxPlayers=`, `MaxPlayers=`, `ServerAdminPassword=`, `Port=`, `QueryPort=`, `RCONPort=`, `mods=`, `DisableDinoDecayPvE`, `UseCache`, `nosteamclient`, `unattended`, `log`, `nullrhi`, `ansimalloc`, `EnableIdlePlayerKick`, `crossplay`, `ServerPlatform=`, `NoWildBabies`.
- **URL Parser Quirk (empirically confirmed):** `ServerAdminPassword=` parses greedily to the end of the URL string. Any `?Option=...` placed after `?ServerAdminPassword=...` is swallowed into the password itself! Always place `?ServerAdminPassword=<pw>` **last** in the map URL.
- **RCON Protocol Quirk (empirically confirmed):** ASA's RCON server emits unsolicited `type=0` packets with body `"Keep Alive"` while commands execute; clients must filter `"Keep Alive"` packets and match `type=0` replies rather than relying solely on echoed request IDs.
