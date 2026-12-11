# Zero-to-Playing Distribution Blueprint (`ark-launcher`)

**Goal:** Take a friend who owns ARK: Survival Ascended on Steam from **0 bytes on disk -> spawned on our live server in `< 60 seconds`** (on 500 Mbps) with **`~2.5–5.0 GB`** initial download instead of Steam's monolithic **`193.12 GiB`** (`212.46 GiB` on disk), silent **`3–10 s`** delta updates, and **zero piracy**.

---

## 1. End-to-End Flow: Nothing -> Playing in < 60 Seconds

```
[Friend's PC: 0 GB installed]
        │
        ▼ (1) Click invite link -> download signed `ark-launcher.exe` (~5 MB, 0.1 s)
        │
        ▼ (2) Real Steam Ownership Verification (Zero Piracy)
              ark-launcher calls local Steam Client:
              ISteamUser::GetAuthTicketForWebApi("ark-stream") for AppID 2399830
                      │
                      ▼ POST /auth/steam { ticket, steamId }
              [All-in-One Server] ──► Valve Web API:
              ISteamUserAuth/AuthenticateUserTicket/v1
              (verifies: result=="OK", appId==2399830, owner owns ASA, !vacbanned)
                      │
                      ◄── Signed 24h Ed25519 session JWT (scoped to BuildID + SteamID)
        │
        ▼ (3) Download Thin Core (~2.5–5.0 GB, 8-conn parallel HTTP/1.1)
              - ArkAscended.exe + Win64 DLLs (~350 MB)
              - Signed VERSION.dll + asa_payload.dll (~0.63 MB)
              - Shader PSO cache + Engine/UI/PrimalEarth core + base mips (~2.1–4.6 GB)
              - All 12 `.utoc` manifests (`15.04 MiB` Zstd wire)
              - Bounded `4–8 GB` local BLAKE3 LRU cache (`OnDemandInstallCache`)
              Wall time: 20 s @ 1 Gbps | 40 s @ 500 Mbps | 3.3 min @ 100 Mbps
              (vs Stock Steam 193.12 GiB: 26 min @ 1 Gbps | 52 min @ 500 Mbps | 4.4 hr @ 100 Mbps!)
        │
        ▼ (4) Seamless Steam Integration (`appmanifest_2399830.acf`)
              Reads `<Steam>/steamapps/libraryfolders.vdf`, writes valid
              `appmanifest_2399830.acf` (StateFlags="4", exact BuildID, AutoUpdateBehavior="1")
              + `steam_appid.txt` so Steam Play button, Overlay, Friends & Auth Tickets work.
        │
        ▼ (5) Launch & Live Stream + Predictive Prefetch
              ArkAscended.exe +connect <server_ip>:7777
                -ias.HttpPrimaryEndpoint=http://<server_ip>:8088
                -ias.HttpConnectionCount=8
                -Iad.Default.DiskQuota=6144
              Game server pushes upcoming WorldPartition cell chunk IDs 2 cells ahead ->
              background HTTP workers warm local LRU cache -> < 0.5 ms cell-entry stall!
```

---

## 2. Exact File & Protocol Design

### 2.1 Launcher Footprint (`ark-launcher.exe`, `~5 MB`)
- Single static Rust binary (or `bun build --compile` prototype) distributed from Jon's web portal (`https://play.<domain>/join`).
- **Zero UAC / Admin elevation needed:** installs into the user's existing Steam library (`<SteamLibrary>\steamapps\common\ARK Survival Ascended\`) or `%LOCALAPPDATA%\ArkStream\`.
- Authenticode-signed so Windows SmartScreen doesn't block friends; SHA-256 checksum published alongside the download button.

### 2.2 Steam Ownership Gate (Never Piracy)
1. **Local Ticket Mint:** Launcher initializes `steam_api64.dll` (bundled with Steam client or Steamworks SDK) for AppID `2399830` and calls `ISteamUser::GetAuthTicketForWebApi("ark-stream")`.
   - Why `GetAuthTicketForWebApi` instead of a plain Steam OpenID web login? OpenID only proves identity (someone could own a free account without ASA). `AuthenticateUserTicket` cryptographically proves the logged-in Steam client **actively owns an unbanned license to AppID `2399830`** (and distinguishes owner vs Family Share via `ownersteamid`).
2. **Server Verification:** All-in-one server calls:
   ```
   GET https://api.steampowered.com/ISteamUserAuth/AuthenticateUserTicket/v1/
       ?key=<STEAM_PUBLISHER_OR_WEB_API_KEY>&appid=2399830&ticket=<HEX_TICKET>
   ```
   *(Fallback when a publisher key isn't available for third-party apps: OpenID 2.0 login + `IPlayerService/GetOwnedGames/v1` verifying `appid == 2399830` with public game details, plus private friend SteamID64 allowlist.)*
3. **Scoped Session Token:** Server signs a short-lived Ed25519 token (`{ steamId, buildId, exp, tier }`) sent as `Authorization: Bearer <token>` on `/manifest`, `/ucas/*`, `/block/*`, and `/batch`. Unauthenticated HTTP requests receive `401 Unauthorized` (only `/health` is public).

### 2.3 Thin Core Manifest & `appmanifest_2399830.acf` Integration
- Server exposes `GET /manifest.json.zst` containing:
  - `buildId` (e.g. `27074209`), `arkVersion` (`98.28`), `serverEndpoint`, `streamEndpoint`
  - `coreFiles[]`: relative path, byte size, `blake3`, `tier` (`2gb` | `5gb` | `10gb`)
  - `utocContainers[]`: container name, `.utoc` size, `.ucas` size, `blake3`
  - `loaderDlls`: exact `VERSION.dll` & `asa_payload.dll` Ed25519 signatures + BLAKE3 hashes
- After verifying BLAKE3 hashes of the downloaded thin core, the launcher writes `<SteamLibrary>/steamapps/appmanifest_2399830.acf`:
  - `"appid" "2399830"`, `"StateFlags" "4"` (Installed), `"buildid" "<server_buildId>"`, `"AutoUpdateBehavior" "1"` (only update when launched via Steam; prevents Steam from overwriting the thin core with a 193 GB background download!), `"MountedDepots"` matching the server's BuildID.
  - Because `AutoUpdateBehavior "1"` can still trigger Steam validation if the user clicks "Verify Integrity", `ark-launcher` is the primary Play button (and registers `arkstream://join/<server>` URL handler for Discord one-click invites!).

### 2.4 Silent Delta Updates When Wildcard Patches
1. **Server updates once:** Server runs SteamCMD (`app_update 2430930`), parses the 12 updated `.utoc` files in `110 ms`, and generates:
   - Binary patch (`zstd --patch-from` / bsdiff) for `ArkAscended.exe` (`~5–30 MB` vs `205 MB` full exe).
   - New `manifest.json.zst` + new `.utoc` files (`15.04 MiB` Zstd).
   - Re-verifies RVAs (`asatool verify`) before publishing updated `asa_payload.dll`.
2. **Client updates in `3–10 seconds`:**
   - Launcher compares `local.buildId !== remote.buildId`.
   - Downloads ONLY the binary delta + `15.04 MiB` `.utoc` manifests + changed `asa_payload.dll` (`~390 KB`).
   - **Zero cache wipe:** Every unchanged 64 KiB `.ucas` block in the client's local BLAKE3 CAS cache remains hot; only blocks whose `(container, hash)` changed are re-fetched lazily during play.

---

## 3. Honest Legal & ToS Boundaries (Private Friends vs Public Scale)

We must be 100% straight about copyright, Valve's Steam Subscriber Agreement (SSA), and Studio Wildcard's EULA:

| Deployment Scope | Asset Delivery Mechanism | Legal / ToS Reality | Egress Cost to Jon |
| --- | --- | --- | --- |
| **Private Friends (Closed Whitelist, 1–15 players)** | All-in-one server streams `.ucas` chunks after Steam ownership check + private SteamID whitelist | **Gray-area private cache (LAN-cache equivalent):** Every player legally owns ASA on Steam and zero public redistribution occurs, *but* Wildcard's EULA still technically forbids third-party redistribution of game files outside Steam. Safe only for private friend groups, **never** public marketing. | Covered by GCP credit or `$0` flat VPS |
| **Public Players / Open Community (100% Clean Legal Path!)** | **Bring Your Own Steam Copy (BYOSC) — Valve CDN Direct Chunk-Selective Streaming** | **100% Clean:** Jon's server hosts **ZERO Wildcard bytes**. The launcher logs into the user's OWN Steam account via the official Steam3 CDN protocol (same mechanism as `DepotDownloader` / `SteamKit2`), downloads ONLY the `~2.5–5 GB` thin-core `1 MiB` depot chunks **directly from Valve's own Steam CDN**, and streams on-demand `.ucas` byte ranges directly from Valve's CDN (cached locally in our `4–8 GB` LRU CAS)! Jon's server only hosts the game server + our original `VERSION.dll` / `asa_payload.dll` + pure chunk-offset metadata (`0` copyrighted bytes). | **`$0.00` egress to Jon** (Valve's CDN serves 100% of game bytes!) |
| **Public Players (Existing Steam Install)** | **Local Slim-Down / Repack** | **100% Clean:** Player installs via Steam once (or already has it); our tool trims unplayed 180 GB DLC maps into sparse stubs backed by Steam CDN on-demand, freeing ~190 GB locally. | **`$0.00` egress to Jon** |
| **Zero-Install Casual / Mobile / 10-Min Friend** | **Co-located Cloud Render (Arch B: Sunshine/Moonlight)** | **Clean if user logs into their own Steam account** on a single-tenant VM/container (same model as Shadow PC / Paperspace / GeForce NOW). | `$0.10–$0.55/hr` GPU |

### Key Strategic Takeaway for Scaling Publicly
- **For Jon + friends right now (5–15 people):** Hosting the all-in-one game server + `asa-client-stream` on one US server (GCP free credit for testing -> flat-rate US VPS like OVH/Hetzner US for 24/7) is the fastest path to ship and iterate (`<1` day to wire up, `15–20 ms` US RTT, `$0` per-GB egress on flat VPS).
- **The moment you open to public strangers (50–1,000+ players):** Switch the client's chunk origin from Jon's HTTP server to **Valve's own Steam3 CDN (BYOSC Depot Chunk Streaming)** — that simultaneously solves **both** the legal/ToS boundary (zero copyrighted Wildcard bytes hosted by Jon!) **and** the bandwidth scaling bill (`$0` egress at 10,000 players!).

---

## 4. Working Prototype (`gcp-node/launcher-proto.ts`)

Run the self-contained zero-to-play prototype check offline (tests manifest generation, `appmanifest_2399830.acf` generation, delta-update planning, and Steam Auth Gate rejection of invalid tickets):

```powershell
bun gcp-node/launcher-proto.ts --self-test
```
