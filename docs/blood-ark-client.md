# OpenARK Blood Client (`blood-ark-client`)

Pure-Blood native ARK: Survival Evolved (UE 4.5) client backed by thin C11 shims (`c/wgpu_shim.c`, `c/win32_window.c`, `c/vorbis_shim.c`). Decodes real read-only cooked `.uasset`, `.umap`, `UWidgetBlueprint`, `USkeletalMesh`, `UAnimSequence`, `UTexture2D` (BGRA8/G8/DXT1/DXT5/BC5), and `USoundWave` assets directly from a Steam ARK install and connects live over UDP to `blood-ark-server`.

## What Works Today

- **Live UE 4.5 UDP Client (`net_client.blood`):** Handshake, `FNetGUIDCache` export decoding, `UActorChannel` replication for `ShooterCharacter`, `PlayerCharacterStatus` (Health/Stamina/O2/Food/Water/Weight/XP/Level/`bIsDead`), `PrimalInventory1`, `PrimalDinoCharacter` (`ReplicatedMovement`, species tag, HP/max HP, `bIsDead`, hurt sequence), `PrimalStructure`, and reliable RPCs:
  - Outbound: `ServerMove` (8), `ServerCraftItem` (259), `ServerEquipPawnItem` (269), `ServerMultiUse` (283), `ServerRequestInventoryUseItem` (308), `ServerRequestPlaceStructure` (314), `ServerRequestRespawnAtPoint` (321), `ServerSendChatMessage` (333), `ServerStartWeaponAltFire` (342), `ServerStartWeaponFire` (343), `ServerClearRider` (214).
  - Inbound: `ClientSetViewTarget` (75), `ClientAddActorItem` (122), `ClientChatMessage` (128), `ClientRemoveActorItem` (190), `ClientUpdateItemQuantity` (228), `ClientPlayHarvestAnim` (146).
  - Caps outbound `pending_acks` per UDP packet at 16 (retaining remainder) to avoid MTU overflow.
- **1:1 Cooked UMG HUD & Inventory (`hud.blood`, `inventory_ui.blood`, `umg_ui.blood`):** Wildcard's real `PlayerHUDNew_C`, `PlayerHUDStatusBarsWidget_C`, `Hub_C`, `InventoryMenu2_C`, and 3D `UI_PreviewWidget` survivor decoded from `Base_ExtraResourcesContainer_4.uasset` with exact Slate layout, sibling-scoped `CanvasPanel` ZOrder, clipping, hover/click hit-testing, clickable 10-slot hotbar (`1..9, 0` keys or mouse click, active even when Inventory is closed), double-click crafting & item consumption, and zero-quantity stack cleanup.
- **First-Person Cooked Held Tool & Swing (`viewmodel.blood`):** Loads real cooked weapon meshes (`StonePick`, `Hatchet`, `Torch` with additive flame shells, `TekRifle` with `_DE` emissive conduits, `Bow`) placed from posed `human_male_fpv.uasset` + `fvp_torch_wp_idle.uasset` socket transforms and weapon CDO offsets. In `--window` mode the viewmodel bank stays loaded and unarmed until a hotbar slot holding a real replicated tool/weapon is equipped, with melee swing and ranged recoil animations on left-click.
- **Real Cooked Wild Dinos & Combat/Respawn (`main.blood`, `ue4_anim.blood`, `ue4_skel.blood`):** Hardware-instanced animated Raptors (`raptor_new.uasset`) and Dodos (`dodo.uasset`) driven by live replicated `PrimalDinoCharacter` actors (pre-loaded before UDP connect so join doesn't stall), species-aware selection (`DINO_SPECIES_DODO` / `DINO_SPECIES_RAPTOR`), hit-flash tinting on HP drops, removal on death, and automatic `ServerRequestRespawnAtPoint` (RPC 321, cycling spawn regions `0..5`) player respawn recovery when HP hits 0.
- **Interactive Win32 Playtest (`playtest_win32.ps1`, `c/win32_window.c`):** Rising-edge latch (`key_latched`) preserves fast `PostMessage`/tap key and mouse events across poll frames. `playtest_win32.ps1` boots a local `blood-ark-server`, opens a real 1080p Win32 window, and drives LMB harvest → `I` → Crafting tab → double-click Stone Pick → Inventory tab → double-click Mejoberry → close `I` → click hotbar slot 1 → swing Stone Pick → click slot 2 → press `1` → `WM_CLOSE`.
- **World Streaming & Audio (`umap_world.blood`, `obelisk_sky.blood`, `structures_render.blood`, `ue4_audio.blood`):** Multi-tile TheIsland landscape LODs, SeekFree `.umap` static actors & HISM props, placed `PrimalStructure` actors, optional obelisk/supply drop/mounted Argentavis, and Ogg Vorbis `USoundWave` decoding.

## Common Commands

```powershell
# Run unit tests & typecheck (via Linux build host)
blood-t3 blood-ark-client -- test
blood-t3 blood-ark-client -- check

# Build native Windows executable (requires Clang + MSVC Build Tools + wgpu_native.dll)
Push-Location blood-ark-client; blood build --release -o C:\b\blood-ark-client.exe; Pop-Location

# Headless live-connected 1080p proof capture against blood-ark-server
blood-ark-server.exe serve --game-port 17787 --query-port 27027 --actors 16
blood-ark-client.exe island --out out-1080p.png --connect 127.0.0.1:17787 --inventory-tab 1

# Automated interactive 1080p Win32 survival playtest (pass -Actors 1 to avoid instant spawn-kills)
pwsh -NoProfile -ExecutionPolicy Bypass -File blood-ark-client\playtest_win32.ps1 -Actors 1

# Interactive Win32 window (RTX 3070 DX12/Vulkan, live UDP)
blood-ark-client.exe island --connect 127.0.0.1:17787 --window

# Standalone UMG UI preview (<2s)
blood-ark-client.exe render-umg hub --out umg-hub.png
blood-ark-client.exe render-umg crafting --out umg-crafting.png

# Inspect any cooked .uasset file
blood-ark-client.exe inspect "C:\...\stonepick_tpv_rig.uasset"
```

## Interactive Window Controls (`--window`)

- `WASD` / Arrow keys: move (`Shift` sprint, `Space` jump/swim up, `Ctrl`/`Q` swim down)
- Hold `RMB` + drag: camera look (or orbit 3D survivor preview when Inventory is open)
- `I`: toggle Inventory / Crafting Hub UI and unlock cursor
- `1..9`, `0` or click hotbar slot: equip hotbar slot (`ServerEquipPawnItem` RPC 269 + real cooked held tool swap)
- `LMB` (HUD mode): swing/harvest (`ServerStartWeaponAltFire` RPC 342) or fire ranged (`ServerStartWeaponFire` RPC 343)
- `LMB` single/double-click (UI mode): select / double-click craft recipe (`ServerCraftItem` RPC 259) or consume item (`ServerRequestInventoryUseItem` RPC 308)
- `Tab` / `C` (UI mode): cycle recipe / craft selected recipe
- `E`: mount / dismount replicated Argentavis (when `--mount-flyer` is enabled)
- `Esc`: close window cleanly

## Known Limits / Not Yet Wired

- Live server `spawn_initial_channels` currently sends the generic `PrimalDinoCharacter` archetype for non-stock clients, so species falls back to alternating Raptor/Dodo until archetype export paths carry the specific BP name.
- Running `blood-ark-server.exe serve` with its default synthetic herd (`--actors 1000`, no `--map-dir`) scatters aggressive wild dinos across the entire starter spawn area and all 6 respawn regions (`-400..900`), causing repeated spawn-kills/DeathBag drops (which exercises `ClientRemoveActorItem` and `ServerRequestRespawnAtPoint` cycling). Pass `--actors 1` when running the survival craft/eat/equip/swing playtest.
- Cooked `stonepick_fpv_rig.uasset` / `torch_fpv.uasset` bundle arms into one material section (`StonePick_colorize_MIC` / `torch_colorize_MIC`), so the client renders the pure single-material weapon meshes (`stonepick_tpv_rig.uasset`, `torch_tpv.uasset`) positioned via posed `human_male_fpv.uasset` + `fvp_torch_wp_idle.uasset`.
- Per-instance dino animation state switching (idle vs moving vs hurt vs death pose on separate GPU slots per animation clip) is next after single-clip herd instancing.
