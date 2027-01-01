# Blood ARK Client — What Works and What Doesn't

For new work follow the [translation workflow](translation.md) and [verify the complete player action](scores.md#before-assigning-a-feature). Historical implementation notes below describe earlier revisions.

`blood-ark-client/` is the standalone ARK: Survival Evolved (UE 4.5) client in **Blood**, replacing the paused Rust client rewrite (`ark-render/`). It reads the local Steam ARK install read-only. It is **not** a drop-in replacement for stock `ShooterGame.exe`. Controls, RPC list, Windows playtest and current limits are in [blood-ark-client.md](blood-ark-client.md); this page is the summary and the gap list.

Package `blood_ark_client` `0.2.0`: 78 `.blood` files (tests included) with `0` custom C renderer/transpiler lines (only thin C11 FFI bridges for `wgpu-native`, the Win32 window and the sound card).

## Implementation overview

- **Cooked asset decoding** (`ue4_mesh.blood`, `ue4_skel.blood`, `ue4_anim.blood`, `ue4_audio.blood`): `.uasset` packages, static and skeletal meshes, animations, BC/BGRA textures, landscape heightmaps and cooked sounds.
- **Real `.umap` world** (`umap_world.blood`): TheIsland landscape tiles read from `landscapesublevel.umap`, plus placed meshes and instanced foliage from SeekFree sublevels. The default `island` view is a region of the south-east coastline, not the whole map.
- **3D renderer** (`renderer.blood`, `gpu_renderer.blood`, `gpu_encode.blood` over thin `c/wgpu_ffi.c` → `wgpu-native`): zero-alloc `@derive(std.SoA)` actors, obelisk and sky, underwater life, structures and first-person viewmodels.
- **UI from cooked UMG** (`umg_ui.blood`, `inventory_ui.blood`, `hud.blood`): `UWidgetBlueprint` trees and `UFont` SDF text, with Slate layout, clipping and batching ported from decompiled UE 4.5 functions (cited by address in the source). The `PanelBackgroundAnimation` UI material shader is transcribed from its cooked DXBC.
- **Inventory, Crafting and Hotbar:** synced over live RPCs (`ServerCraftItem`, `ServerEquipPawnItem`, `ServerRequestInventoryUseItem`), with a 3D survivor preview in the inventory screen.
- **Survival loop:** first-person cooked tools with swing and recoil, live dino and player vitals, and automatic respawn.
- **Live UDP connection to `blood-ark-server`** (`net_client.blood`): handshake, `ServerMove`, actor replication, weapon fire and harvest, crafting, chat and disconnect. This is exercised against a test `blood-ark-server` on loopback, not the live cluster.

## Checking the client

Use [offline comparisons](scores.md#before-assigning-a-feature) and the [client list](scores.md#everything-the-real-client-does) for current gaps. This historical overview cannot establish which features work together today.

## Areas to check

- **Full material translation:** only selected cooked shaders are reproduced; most materials do not execute their real DXBC.
- **`AnimBlueprint` state machines**, IK and mounted pose logic.
- **Whole-map world composition and streaming** while moving.
- **Interactive window off Windows:** `--window` is Win32 only; Linux renders to PNG.
- **Stock and official servers:** check stock compatibility through offline connection and message handling. BattlEye-enabled servers block third-party clients, and Steam auth tickets are not implemented.

The original Slice 1 proof and its benchmarks against `ark-render/` are in this file's git history.
