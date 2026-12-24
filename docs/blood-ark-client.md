# OpenARK Blood Client (`blood-ark-client`)

Pure-Blood native ARK: Survival Evolved (UE 4.5) client backed by thin C11 shims (`c/wgpu_shim.c`, `c/dxbc_wgsl.c`, `c/win32_window.c`, `c/vorbis_shim.c`). Decodes real read-only cooked `.uasset`, `.umap`, `UWidgetBlueprint`, `USkeletalMesh`, `UAnimSequence`, `UTexture2D` (BGRA8/G8/DXT1/DXT5/BC5), `USoundWave`, and cooked DXBC (`GlobalShaderCache-PCD3D_SM5.bin` + material `.uasset`s) assets directly from a Steam ARK install and connects live over UDP to `blood-ark-server`.

## What Works Today

- **Live UE 4.5 UDP Client (`net_client.blood`):** Handshake, `FNetGUIDCache` export decoding, `UActorChannel` replication for `ShooterCharacter`, `PlayerCharacterStatus` (Health/Stamina/O2/Food/Water/Weight/XP/Level/`bIsDead`), `PrimalInventory1`, `PrimalDinoCharacter` (`ReplicatedMovement`, species tag, HP/max HP, `bIsDead`, hurt sequence), `PrimalStructure`, and reliable RPCs:
  - Outbound: `ServerMove` (8), `ServerCraftItem` (259), `ServerEquipPawnItem` (269), `ServerMultiUse` (283), `ServerRequestInventoryUseItem` (308), `ServerRequestPlaceStructure` (314), `ServerRequestRespawnAtPoint` (321), `ServerSendChatMessage` (333), `ServerStartWeaponAltFire` (342), `ServerStartWeaponFire` (343), `ServerClearRider` (214).
  - Inbound: `ClientSetViewTarget` (75), `ClientAddActorItem` (122), `ClientChatMessage` (128), `ClientRemoveActorItem` (190), `ClientUpdateItemQuantity` (228), `ClientPlayHarvestAnim` (146).
  - Caps outbound `pending_acks` per UDP packet at 16 (retaining remainder) to avoid MTU overflow.
- **1:1 Cooked UMG HUD & Inventory (`hud.blood`, `inventory_ui.blood`, `umg_ui.blood`):** Wildcard's real `PlayerHUDNew_C`, `PlayerHUDStatusBarsWidget_C`, `Hub_C`, `InventoryMenu2_C`, and studio-lit 3D `UI_PreviewWidget` survivor (`preview_skylight_bg`) decoded from `Base_ExtraResourcesContainer_4.uasset` with exact Slate layout, `URendererSettings::GetDPIScaleBasedOnSize` (`SmallestCurve` from `DefaultEngine.ini`), `UUI_Hub::RecenterHub`, visual-glyph vertical centering inside `StatWidget_C` stat bars, active/dim `INVENTORY`/`CRAFTING` tab coloring, flush-bottom `UpdateQuickBarScaling` 10-slot hotbar, sibling-scoped `CanvasPanel` ZOrder, clipping, hover/click hit-testing, double-click crafting & item consumption, and zero-quantity stack cleanup.
- **First-Person Cooked Hands, Held Tools & 5-Emitter `TorchFire_FPV` (`viewmodel.blood`, `c/wgpu_shim.c`):** Renders Wildcard's real cooked `human_male_fpv.uasset` arms/hands (with `human_male_fpv_d/m/n` skin colorization/normal maps and glowing left-wrist `male_implant_d/n` Specimen Implant; open shoulder caps culled) posed by real cooked `UAnimSequence` clips (`fvp_torch_wp_idle/swing`, `fpv_tekrifle-idle`, `fpv_bow_wp_idle`). Matching FPV weapon meshes (`stonepick_fpv_rig`, `hatchet_fpv`, `torch_fpv`, `tekrifle_fpv_rig`) inherit all 76 arm/hand bones via `evaluate_master_pose_cs` and drive weapon-only joints (`torch_jnt`, `hatchet_jnt`) directly from the animation track or `r_wrist1` grip. Real 3D weapon textures for Torch (`Torch_colorize_d`, `Torch_colorize_m`, `torch_N`) and Hatchet (`Hatchet_colorize_d`, `Hatchet_colorize_m`) stream directly from SeekFree `meshbundle.uasset` tinted by real cooked `hud_torch_colorize_mic.uasset`. Torch flame renders all **5** real cooked `TorchFire_FPV` emitters (`Smoke` `smoke_64_2048_01`, `Heat Distortion` `heatNormals_01` translucent behind sky/fire, plus `Fire Licks Erode` `fire_4_512_01`, `Core` `fire_64_2048_01`, and `Embers` `embers_4_256_01` additive) seated inside the torch prongs with zero rosy sky halo and zero background rock clipping. In `--window` mode the viewmodel bank stays loaded and unarmed until a hotbar slot holding a real replicated tool/weapon is equipped.
- **Real Cooked Wild Dinos, ColorSets & Combat/Respawn (`main.blood`, `dino_colors.blood`, `ue4_anim.blood`, `ue4_skel.blood`):** Hardware-instanced animated Raptors (`raptor_new.uasset`) and Dodos (`dodo.uasset`) driven by live replicated `PrimalDinoCharacter` actors (pre-loaded before UDP connect so join doesn't stall), species-aware selection (`DINO_SPECIES_DODO` / `DINO_SPECIES_RAPTOR`), real Wildcard palettes decoded from `DinoColorSet_*.uasset` (`ColorSetDefinitions[0..5]` fixed-size `StructProperty` array) + 100 `ColorDefinitions` read from SeekFree `PrimalGameData_BP` (`Default__COREMEDIA_PrimalGameData_BP_C`), hit-flash tinting on HP drops, removal on death, `live_dino_coords:` stdout summary for shot framing, and automatic `ServerRequestRespawnAtPoint` (RPC 321, cycling spawn regions `0..5`) player respawn recovery when HP hits 0. Default first-person spawn looks down the open sunlit South-East coastline toward palms, cliffs, and turquoise ocean.
- **Runtime UE 4.5 DXBC → WGSL Shader Transpiler & Deferred Pipeline (`c/dxbc_wgsl.c`, `c/dxbc_wgsl.h`, `c/wgpu_shim.c`):** Extracts real cooked D3D11 SM5 bytecode from `Engine/GlobalShaderCache-PCD3D_SM5.bin` and cooked material `.uasset`s and transpiles it to WGSL at startup (including SM5 `OP_SWITCH`/`OP_CASE`/`OP_DEFAULT`/`OP_ENDSWITCH`, signed `OP_IADD`, and `OP_DISCARD`). All **15** runtime shaders (11 live frame shaders + 4 startup Bruneton precompute shaders) execute Wildcard's real DXBC live on the GPU (**0** `derived-audit` concrete smells repo-wide, **0** `[NOT-1:1][HANDWRITTEN]` shader warnings):
  - **Deferred world pipeline (5-MRT G-buffer + 2048² shadow depth + 16³ 3D LUT + Bruneton Atmosphere LUTs):** `FShadowProjectionPS1false` (60 SM5 ops → `LightAttenuationTexture` `t5`), `TDeferredLightPSfalsefalsefalsefalsefalse` (305 SM5 ops, directional PBR sunlight, GGX specular & real sun shadows), `TDynamicSkyLightDiffusePS` (57 SM5 ops, SH irradiance), `TAtmosphericFogPS<EAtmosphereRenderFlag::E_EnableAll>` (540 SM5 ops backed by startup DXBC `FAtmosphereTransmittancePS` / `FAtmosphereIrradiance1PS` / `FAtmosphereInscatter1PS` / `FAtmosphereCopyInscatter1PS` LUTs), `FPostProcessTonemapPS0` (67 SM5 ops, filmic tonemap + 3D LUT), and real cooked masked foliage cutout (`sphere_bushe_leaf_matinst_3` `PS[3]`, 7 SM5 ops `OP_DISCARD @ 0.33333`) for both shadow depth and `DDM_MaskedOnly` Early-Z G-buffer passes. Ocean binds real cooked `water_n.uasset`, `causticsmask_2k.uasset`, `underwater_reflection_rgbm.uasset`, and `waterfoam.uasset` into the G-buffer so DXBC `TDeferredLightPS` + `TDynamicSkyLightDiffusePS` drive wave specular sparkles and sky reflection.
  - **UI pipeline:** `TSlateElementPSDefaultfalsetruefalsefalse` (21 ops), `TSlateElementPSDistanceFieldFontfalsetruetruefalse` (25 ops, crisp 4x supersampled anti-aliased SDF without forced black outline), `TSlateElementPSFontfalsetruefalsefalse` (19 ops), `TSlateElementPSBorderfalsetruefalsefalse` (33 ops), and enabled `TSlateMaterialShaderPSDefaultfalse` (`match_index=1`, 78 SM5 ops from `PanelBackgroundAnimation.uasset` with sRGB `Big_Background` hex atlas for true dark teal-navy translucent glass).
  - Minimal geometry/texture MRT pack adapters (`ARK_DEPTH_ADAPTER_WGSL`, `ARK_GBUF_WORLD_WGSL`, `ARK_GBUF_LAND_WGSL`, `ARK_GBUF_OCEAN_WGSL`) contain zero hand-written lighting, fog, Fresnel, or tonemapping math and drive all parameters from C/Blood uniforms.
- **Loud `[NOT-1:1][HANDWRITTEN]` Parity Telemetry (`not_1to1.blood`, `c/wgpu_shim.c`):** Every remaining hand-written WGSL shader pass, fallback RGB table, hardcoded viewmodel catalog/offset/skin palette, or simplified emitter prints `[NOT-1:1][HANDWRITTEN] <subsystem>: <reason>` on first execution and emits a ranked `[NOT-1:1 SUMMARY]` tally on exit so no fake can hide silently. `compute_swing_pose_offset`'s fake sine-wave and `extract_fpv_socket_transform_from_cs`'s fudge clamps have been deleted.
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

- **Remaining `[NOT-1:1][HANDWRITTEN]` runtime items & honest parity gaps (printed on every run):**
  - `derived-audit` concrete smells: **0 repo-wide** (all 15 active shaders execute transpiled UE 4.5 DXBC; 0 hand-written lighting/fog/tonemapping WGSL shaders remain).
  - `fpv_camera_offset`: manual framing offsets (loaded from `weapon_catalog.blood`) and `is_hidden_fpv_shoulder_bone` shoulder culling (Tek Rifle left forearm cross-section is still slightly visible near bottom-left edge).
  - `torch_material` / `hatchet_material`: `meshbundle.uasset` stores inline 64×64 mips (`.splt` hi-res not decoded) tinted by SeekFree mask + real cooked `hud_torch_colorize_mic.uasset`.
  - Ocean & shallow beach parity: ocean still uses a single flat water mesh (no Gerstner vertex waves, screen-space refraction, or SSR yet), and the foreground shallow seabed still shows `TheIsland`'s broad foliage/sand landscape splat tiles through the clear shallow water.
  - `TorchFire_FPV` emitters execute all 5 cooked sprite/scroll textures (`smoke_64_2048_01`, `heatNormals_01`, `fire_4_512_01`, `fire_64_2048_01`, `embers_4_256_01`) as billboarded SubUV quads rather than a full Cascade GPU particle simulator.
- **UE 4.5 / ARK UI Fundamentals Audit (`ShooterGame.pdb` + cooked UMG):**
  - **Already matched:** 9-slice `DrawAs=Box` pixel-snapped margins (`FSlateElementBatcher::AddBoxElement @ 0x142399190`), `DrawAs=Border` edge tiling (`AddBorderElement @ 0x1423a3650`), `FLinearColor::ToFColor(true)` display-gamma split, `SBorder::OnPaint` triple tint, inherited `RenderOpacity`, font drop-shadow pass, `SEditableText` hint-color quirk, `FSlateRect` hardware scissor clipping, sibling-scoped `CanvasPanelSlot::ZOrder`, enabled `PanelBackgroundAnimation` (`match_index=1`, 78 ops) with sRGB hex atlas for deep dark teal-navy translucent glass, crisp non-outlined `TSlateElementPSDistanceFieldFontfalsetruetruefalse`, `URendererSettings::GetDPIScaleBasedOnSize` (`SmallestCurve`), `UUI_Hub::RecenterHub`, visual-glyph vertical centering in `StatWidget_C` bars, active/dim `INVENTORY`/`CRAFTING` tab coloring, studio-lit 3D Survivor preview, and flush-bottom `UpdateQuickBarScaling` 10-slot hotbar.
  - **Still to wire:** Live server replication of `FreeEngramPoints` (`EngramButtonPoints` badge `"1"` hides at 0 points per `UUI_Hub::Tick_Implementation`) and per-widget `FSlateFontInfo.EnableOutlineAndGlowInShader` switching.
- **Cleared across slices (25 → 0 concrete smells repo-wide):**
  - Data-driven `weapon_catalog.blood` (`item_icon_registry()`, `default_weapon_catalog()`, `parse_primal_item_cdo_meta`) replaced all 12 per-weapon branch tables across `viewmodel.blood`, `hud.blood`, `inventory_ui.blood`, and `main.blood`.
  - Real cooked `MaterialInstanceConstant` readers (`read_mic_vector_params`, `load_human_male_mic_palette`, `load_tek_rifle_mic_palette`, `load_torch_mic_palette`) replaced `FPV_HUMAN_SKIN_PALETTE`, `human_palette`, `TORCH_COLORIZE_PALETTE`, and Tek Rifle hardcoded RGBs; deleted `dino_palette_fallback_only`.
  - Real cooked `MI_Obelisk_E*` (from `obelisks.umap`), `MI_SupplyCrateEmissiveFlash_*`, and `DinoColorSet_Argent`/`DinoColorSet_Ptero` replaced all 3 `obelisk_sky.blood` color/palette tables.
  - Real cooked `theisland.umap` `MapSkySettings` (`AtmosphericFog_1`, `DirectionalLight`, `SkyLight1`, `WeatherGlobalOutdoorrFog`) + `C_Sky_Zenith_Color.uasset` / `c_sky_horizon_color.uasset` (`eval_curve_linear_color_uasset`, 27B `FRichCurveKey`) replaced `SkyParams.from_time_of_day` / `ark_golden_hour`.
  - Softened held Torch HDR firelight (`4.8` → `1.45`, real linear `Color(255,175,110)`) to eliminate orange hand clipping.
  - Replaced all 4 remaining hand-written WGSL shaders (`ARK_SHADOW_WGSL`, `ARK_WGSL`, `ARK_LANDSCAPE_WGSL`, `ARK_OCEAN_WGSL`) with real transpiled `TDeferredLightPSfalsefalsefalsefalsefalse` + `TDynamicSkyLightDiffusePS` + `FPostProcessTonemapPS0` + `water_n.uasset` ocean waves.
- Live server `spawn_initial_channels` currently sends the generic `PrimalDinoCharacter` archetype for non-stock clients, so species falls back to alternating Raptor/Dodo until archetype export paths carry the specific BP name.
- Running `blood-ark-server.exe serve` with its default synthetic herd (`--actors 1000`, no `--map-dir`) scatters aggressive wild dinos across the entire starter spawn area and all 6 respawn regions (`-400..900`), causing repeated spawn-kills/DeathBag drops (which exercises `ClientRemoveActorItem` and `ServerRequestRespawnAtPoint` cycling). Pass `--actors 1` when running the survival craft/eat/equip/swing playtest.
- `meshbundle.uasset` stores inline 64×64 mips for `Torch_colorize_d/m`, `torch_N`, and `Hatchet_colorize_d/m` (higher mips live in external `.splt` streaming files not yet wired in `read_streamed_texture2d_export`), while `StonePick`, `TekRifle`, `Human_Male_FPV`, and `fire_64_2048_01` load full-resolution standalone textures.
- `bow` currently has no standalone `bow_fpv.uasset` mesh, so it falls back to `bow_tpv_rig.uasset` positioned via socket transforms.
- Per-instance dino animation state switching (idle vs moving vs hurt vs death pose on separate GPU slots per animation clip) is next after single-clip herd instancing.
