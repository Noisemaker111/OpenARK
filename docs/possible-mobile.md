# Possible Native Mobile OpenARK (Archived Exploratory Research Note)

> **Archived note:** Pre-Blood exploratory study. Active standalone client and server work now lives in `blood-ark-client/` and `blood-ark-server/`.

I dug into our actual game recordings, measured the current installation on your computer, and checked what modern mobile games require.

**I think native OpenARK on phones is considerably more realistic than I initially thought.** But I'd change our approach.

## 1. What we're actually using today

I analyzed 992 recorded in-game memory readings across six maps.

| Resource | Current OpenARK |
|---|---:|
| Original ARK installation benchmark | 338 GB |
| Tiny initial installation | 324 MB |
| Your current Tiny installation | 67 GB |
| Downloaded asset cache | 23.3 GB |
| Typical gameplay RAM | 5.1 GiB |
| Highest recorded gameplay RAM | 6.2 GiB |

The original installation figure comes from our benchmark inventory. The remaining measurements come from your installation and recorded sessions.

⚠️ Graphics memory wasn't recorded. That's a significant unknown because phones share memory between graphics and everything else.

## 2. What phones can already handle

| Device or game | Memory or download |
|---|---:|
| Google Pixel 9a | 8 GB RAM |
| Modern flagship Android phones | 12–16 GB RAM |
| Official ARK Ultimate Mobile Edition | 3.6 GB + 2 GB additional download |
| Steam Link on iPhone | 45.7 MB |

The official mobile version already demonstrates that ARK can run locally on phones.

Our ambition would be substantially greater. We want the **actual PC servers, characters, bases, dinosaurs and mods.**

Sources: [Google Pixel specifications](https://store.google.com/us/product/pixel_9a_specs?hl=en-US), [ARK Mobile](https://apps.apple.com/us/app/ark-ultimate-mobile-edition/id6639622324), [Android memory architecture](https://developer.android.com/topic/performance/memory-management).

## 3. Here's what I'd rethink

Our current streaming system downloads original PC game assets as needed. That solves initial installation size, but eventually accumulates enormous amounts of data.

I'd build a system that **automatically converts PC game content into optimized mobile content before the phone ever requests it.**

When a player approaches a dinosaur, their phone receives the appropriate version for its distance, screen resolution and hardware.

The same applies to every tree, building, weapon, structure and mod.

| Optimization | Proposed reduction target |
|---|---:|
| Texture storage | 8–32× |
| Distant model complexity | 20–100× |
| Animation data | 4–10× |
| Objects submitted for rendering | 5–20× |
| Memory occupied by inactive assets | 5–10× |

These are engineering targets that need benchmarking. They don't multiply together into an overall performance guarantee.

We could also use these improvements on low-end PCs.

## 4. The new performance targets

| Resource | Mobile target |
|---|---:|
| Initial installation | 200–500 MB |
| First playable session download | Under 2 GB |
| Typical retained storage | 5–10 GB |
| Total game memory, including graphics | 2–3 GB |
| Minimum target device | 6 GB RAM |
| Midrange performance | 30 FPS |
| Flagship performance | 60 FPS |
| Gameplay differences | Zero |

I'd make sustained performance after 30 minutes a requirement. Phones heat up and slow down considerably under sustained gaming loads.

## 5. How I'd actually build it

**Phase 1 — Optimize the content**

Build an automatic asset conversion system. Feed it original ARK assets and measure exactly how small we can make them while preserving their appearance and gameplay-relevant geometry.

**Phase 2 — Build a lightweight renderer**

Get a real section of The Island running on an Android phone. Include forests, water, animated dinosaurs and a large player base. Measure memory, temperature, battery and frame rate.

**Phase 3 — Connect to the existing server**

Make the phone understand the original ARK networking protocol. Use our existing offline comparison system to verify movement, inventory, combat and interactions.

This can progress independently of finishing the Blood server (`blood-ark-server/`).

**Phase 4 — Complete the mobile client**

Implement touch controls, character animation, building, riding, inventories, menus and mod compatibility. Preserve server-controlled gameplay and independently verify client-side behavior.

We would also need to resolve game ownership, asset distribution rights and mobile store requirements before public distribution.

---

## The biggest opportunity

I think we should treat OpenARK as three complementary projects.

- **OpenARK Server** — dramatically reduce the resources needed to simulate the game.
- **OpenARK Streaming** — dramatically reduce the resources needed to deliver the game.
- **OpenARK Client** — dramatically reduce the resources needed to render and play the game.

The third is the missing piece.

And if we pull that off, we're potentially opening ARK up to phones, tablets, inexpensive laptops, handhelds and integrated graphics, all playing together.

**I'd start by proving how much we can shrink and optimize the original assets.** That work benefits our existing PC client immediately and tells us whether the native mobile ambition is viable before committing to another enormous rewrite.
