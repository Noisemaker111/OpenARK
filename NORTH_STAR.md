# OpenARK North Star Contract (Immutable — Never Drift!)

Updated: 2026-12-11 (Locked by Jon)

## 1. The Non-Negotiable Goal

One tiny Win32 app (`OpenARK.exe`, `432×312` px) covering **both ARK: Survival Ascended (ASA) and ARK: Survival Evolved (ASE)** that delivers:

1. **`200+ FPS` (`<= 5.0 ms` GPU frame time, `<= 3.7 GiB` VRAM on RTX 3070 1080p) with 1:1 visual fidelity & unmodified native Slate UI/hotbar/mods on top.**
2. **Optional `<0.65 GiB` separate-folder streaming (`<Game> (Stream)`)** — never shrinks, mutates, or deletes an existing Steam install.
3. **Ultra-low-RAM bare-metal dedicated servers (`147.135.6.166`)** running both games cleanly.

## 2. Hard Physics Floor (Prevents Dead-End Pivots Forever)

- `200 FPS` requires **`<= 5.0 ms` total GPU frame time**.
- Native UE 5.8.3 D3D12 executes `250–400` RDG passes at **`16.3–20.4 ms` GPU** (`46–60 FPS`).
- **Any approach that replays UE5's `250–400` RDG passes 1-to-1 (native D3D12, `vkd3d-proton`, or pass-by-pass DXIL translation) is physically locked to `>= 16 ms` GPU and CANNOT reach `200+ FPS`.** Never pivot back to them!
- **Our clean-sheet 6-pass Rust Vulkan 1.3 3D renderer (`asa-render/crates/ark-vk-renderer` + `asa-render/crates/ark-renderer-host` + `cutover.rs`)** already skips UE5's `250–400` RDG passes, keeps unmodified native Slate UI (`DedicatedRgba8Redirect`) on top, and measured **`3.20 ms` GPU / `108–129 FPS` / `-2.70 GiB` VRAM** on the RTX 3070.
- **Hard Rule:** NEVER freeze, abandon, or delete the `3.20 ms` Rust Vulkan 3D renderer because of fixable visual-parity bugs! Always diagnose the exact failing region and fix the specific visual or perf bug.

## 3. Mandatory Fast Lint & Measurement Loop (Zero Playing It By Ear)

Every visual or performance change on the custom Rust Vulkan 3D renderer MUST be measured with our fast deterministic tools before & after:

1. **84 ms Hot-Reload Regional Parity (`render-dev.ts` + `ark_vk_replay --pair`):** Reports exact per-region scores (`all`, `sky_clouds`, `obelisk`, `hands_1p`, `rocks_L`, `beach_shadow`, `water`, `trees_R`: SSIM, CIELAB `ΔE`, HFx, Edge Corr, Contrast, `dLuma`) + 3-panel `ΔE` contact sheet in `<0.1 s`.
2. **Strict Pixel-Diff & Audit Gate (`ark-render-lint` `E001`–`E010`):** Verifies 8×8 worst-tile parity and catches silent rendering regressions.
3. **Hard GPU Budget Check (`<= 5.0 ms` GPU / `<= 3.7 GiB` VRAM on RTX 3070 1080p):** Every visual fix MUST check that GPU time stays on the `200+ FPS` (`<= 5.0 ms`) trajectory.

## 4. Execution Discipline (`Stage N.1 / N.2 / N.3`)

- **Neon Lead** reads the regional contact sheet & GPU breakdown, diagnoses exact root causes (`what's wrong -> exact fix spec`), and plans parallel stages labeled **`Stage N` -> `N.1`, `N.2`, `N.3`** (with Agent `Neon`/`Ember`, location, and owned files).
- **`$0` `ember-router/muse-ember-1.1` (high)** executes small, crystal-clear, targeted specs in parallel isolated worktrees (`3–10 min` each), proving tests + parity + GPU budget — never open-ended 4-hour debug loops.
- Everything that works merges straight to `main` (prune merged worktrees immediately via `openark prune-worktrees --branch <branch> --apply`).
