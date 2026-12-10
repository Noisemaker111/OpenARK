# Wave 10 Proof: VRAM Budget Hysteresis — Live Hidden RTX 3070 A/B (`wave10-vram-hyst`)

One serialized, 100% hidden single-session A1/B1/A2/B2 hot-reload A/B on `TheIsland_WP` (`1920x1080`, DLSS Quality locked on both arms, Clouds + Lumen + VSM + Nanite ALL ON), client DLLs built from `aad425a`, grind at `4c2bfc0`:

```
compute run --need rtx3070 -- bun tools/grind.ts --ab --no-probe --hidden --tag wave10-vram-hyst
```

- `compute` leased the RTX 3070 in `933 ms` (Qwen4 yielded via `gpu-broker`, released on exit); whole run `220.8 s` held, command `218.1 s`.
- Records: `history/grind-ledger.jsonl` (`wave10-vram-hyst-stock`, `wave10-vram-hyst-patched`, ts `2026-12-10T06:57:22Z`). Raw per-window profiler: `.runs/grind/ab/ab-TheIsland_WP.jsonl` (local only).

**Verdict: speed PASS, visual PASS, safety PASS — VRAM gate FAIL (`90.2%` peak vs `<= 88%`).** `grind.ts` exited `3`. Not a `vram.rs` threshold bug (see §4), so no code was changed and no confirmation rerun was made.

---

## 1. Safety & isolation (all PASS)

| Check | Result |
| --- | --- |
| Hidden desktop | `ArkHiddenBench`, client PID `28684` |
| Isolation checks / windows on `WinSta0\Default` | **`35/35` checks, `defaultDesktopWindows = 0`** |
| Stray `ArkAscended*` processes on exit | **`0`** (`compute` tore down 112-process tree in `0.34 ms`, `0` left) |
| `VERSION.dll` left in Steam `Win64` | **removed** (`versionDllLeft: false`) |
| Hot-reload latency `B1 / A2 / B2` | `3.23 / 3.43 / 3.10 s` (`0` cold reboots between arms) |
| Layer-2 invariant traps | **`0`** |

## 2. Stock vs Patched (paired means, A = A1+A2, B = B1+B2)

| Metric | Stock | Patched | Delta |
| --- | ---: | ---: | ---: |
| **FPS (mean)** | `37.35` | **`40.14`** | **`+2.79` (`+7.5%`)** |
| **1% low FPS** | `26.74` | **`33.24`** | **`+6.50` (`+24.3%`)** |
| Frame p50 / p95 (ms) | `26.20 / 33.01` | **`24.88 / 27.26`** | `-1.32 / -5.75` (p95 `-17.4%`) |
| Max frame (ms) | `46.53` | **`33.87`** | `-12.66` |
| Hitches `>25 ms` | `711` | `534` | `-177` (`-24.9%`) |
| **GPU (ms)** | `23.28` | **`20.62`** | **`-2.66` (`-11.4%`)** |
| GT / RT / RHI (ms) | `10.65 / 6.16 / 5.21` | `10.55 / 5.94 / 5.02` | `-0.10 / -0.22 / -0.19` |
| CPU % / cores | `17.43% / 4.18` | `16.87% / 4.05` | `-0.56 pt / -0.13` |
| VRAM local (MB, mean) | `5,674` | `6,235` | **`+561` (`+9.9%`)** |
| DXGI budget (MB) | `7,128.4` | `7,062.1` | — |
| VRAM local / budget (mean) | `79.6%` | `88.3%` | `+8.7 pt` |
| VRAM peak / budget (gate) | `96.2%` (A1 spike) | **`90.2%`** | gate `<= 88%` → **FAIL** |
| VRAM spill (NonLocal MB) | `354.1` | `302.0` | `-52.1` (`-14.7%`) |
| RAM WS / Private (MB) | `6,726 / 10,689` | **`5,862`** / `11,153` | **WS `-864` (`-12.9%`)**, Priv `+463` |
| Streaming rate | `0 MB/s` | `0 MB/s` | — |
| Stream read p50 / p95 (µs) | `118,848 / 205,435` | `97,705 / 181,410` | `-17.8% / -11.7%` |

### Per-segment consistency (both rounds agree)

| Segment | Settle | FPS | GPU (ms) | VRAM (MB) |
| --- | ---: | ---: | ---: | ---: |
| A1 Stock | `39.1 s` | `37.49` | `23.34` | `5,917` |
| B1 Patched | `12.0 s` | `39.48` | `21.05` | `6,299` |
| A2 Stock | `12.0 s` | `37.22` | `23.23` | `5,431` |
| B2 Patched | `22.6 s` | `40.80` | `20.20` | `6,171` |

### GPU per-pass breakdown (ms)

| Pass | Stock | Patched | Delta |
| --- | ---: | ---: | ---: |
| Base + Nanite | `4.48` | `4.63` | `+0.15` |
| Shadows (VSM) | `2.67` | `4.56` | `+1.89` |
| Lumen GI | `4.18` | `4.09` | `-0.09` |
| Lumen reflections | `0.25` | `0.86` | `+0.61` |
| Clouds | `1.81` | `5.93` | **`+4.12`** |
| Fog / water | `0.26` | `0.42` | `+0.16` |
| DLSS + post | `1.15` | `1.20` | `+0.05` |
| Other | `1.49` | `1.52` | `+0.03` |
| Async compute | `17.79` | `17.23` | `-0.56` |
| Sum graphics | `13.18` | `14.06` | `+0.88` |

**Open question (honest):** frame GPU time fell `2.66 ms`, yet the per-pass timers *rose* (`+0.88 ms` graphics sum, clouds `+4.12 ms`). The same clouds jump showed in Wave 9 (`1.83 -> 5.18 ms`). Pass timers overlap async work, so they don't add up to frame GPU time. This needs its own look before any clouds/shadows change is credited or blamed.

## 3. Layer-3 visual & motion parity (PASS)

- Stock self-noise floor (A1 vs A2, `8x8` tiles, `1920x1080`): worst `0.7288`, p99 `0.5281`, p95 `0.4952`, mean `0.1162` → threshold `0.95`.
- Stock vs Patched: **PASS**, worst tile `0.7963 <= 0.95` (`0/32400` over, PSNR `17.3 dB`).
- Patched vs Stock-after: **PASS**, worst tile `0.7551 <= 0.95` (`0/32400` over, PSNR `15.28 dB`).
- Motion: **PASS**, `globalRatio = 0.982`, active tiles `10853/10217` (`106.2%`), stationary frozen `415/5951` (`7.0%`).

## 4. Why the `<= 88%` VRAM gate failed (root cause, from per-window profiler samples)

| Segment | Controller | `r.Streaming.PoolSize` | Allocated tex pool | VRAM / budget per 5 s window |
| --- | --- | ---: | ---: | --- |
| A1 Stock | off, UE `AdjustTexturePoolSizeBasedOnBudget=1` | `3,500` | `531–1,756` (sawtooth) | `69.4–96.2%` |
| B1 Patched | **1 shrink, then pinned** | **`1,200` (floor)** | `1,422` steady | `91.7, 90.4, 90.4, 90.2, 88.7, 88.6%` |
| A2 Stock | off | `3,500` | `382–1,753` (sawtooth) | `68.7–92.9%` |
| B2 Patched | **1 shrink, then pinned** | **`1,200` (floor)** | `1,426` steady | `87.6, 87.6, 87.9, 88.0, 87.9, 87.6, 87.3, 87.3%` |

- The controller does what it was designed to do. On the first post-reload sample (`92.1%` / `88.9%` pressure) it shrinks straight to `min_pool_mb = 1,200`, and it removes the Stock texture sawtooth (`382 ↔ 1,756 MB`, the `96.2%` spikes) in favour of a flat `~1,420 MB`.
- After that it is **pinned at its floor** (`shrinks: 1`, `grows: 0` for 30–40 s) while pressure stays above its own `85.5%` high-water mark. The streaming pool has nothing left to give: the remaining `~4.8 GB` local usage is non-texture-pool memory (Nanite, VSM, Lumen, clouds, render targets).
- B2 held `87.3–88.0%` throughout (under the gate). B1 settled from `91.7%` to `88.6%` but never got under `88%`; its peak sampled window is the `90.2%` that failed the gate.
- `vram.rs` thresholds (`is_spilling_pcie` at `95%`) aren't involved. The gate can't be reached by lowering `min_pool_mb` without bringing back the `382 MB` collapse and reload thrash that this controller exists to kill. So this is a design limit, not a threshold bug. Reaching `<= 88%` needs a second lever outside the texture pool. The ~`+561 MB` Patched-over-Stock mean is what to break down next.

## 5. Wave 9 → Wave 10 (same map, same method)

| | Wave 9 Patched (`9150935`) | Wave 10 Patched (`4c2bfc0`) |
| --- | ---: | ---: |
| FPS vs its Stock | `38.74 -> 32.59` (**`-15.9%`**) | `37.35 -> 40.14` (**`+7.5%`**) |
| 1% low vs its Stock | `28.72 -> 27.41` | `26.74 -> 33.24` |
| GPU vs its Stock | `22.30 -> 27.86 ms` | `23.28 -> 20.62 ms` |
| Patched VRAM / budget (mean) | `94.2%` | `88.3%` |

Patched used to lose to Stock because of the WDDM VRAM cliff. It now wins by `+7.5%` FPS and `+24.3%` 1% low, but still sits right at the `88%` line rather than comfortably under it.
