# How to Tweak the Spell Book (Plain-English Guide)

Everything about how the Spell Book looks, sounds, and behaves lives in one plain JSON file called **`spell-book.json`**. Both the server and your game reload it automatically when you save it — **no need to restart ARK or the server**.

- **Server rules & defaults**: put `spell-book.json` in your map's live folder (next to `live-settings.kv`).
- **Your own visual/sound tweaks**: put `spell-book.json` next to `ShooterGame.exe` (your Tiny/game `Win64` folder). Changes appear within half a second.

---

## 1. Turn It On & Rename the Book (One Line!)

The Spell Book starts **off by default** until you enable it. To turn it on or rename it (for example to *"Dino Grimoire"* or *"Spell (Dino) Book"*), edit just two lines:

```json
{
  "enabled": true,
  "book_name": "Spell Book"
}
```

---

## 2. Switch Between the 3 Glyph & Book Styles Live

Change `"direction"` inside `"glyph"` to switch both the book layout and the 3D rising glyph style on the fly:

- `"runic_grimoire"` — Carved heraldic seals, habitat rune rings, ground-eruption pillars, and a leather two-page spell book *(default)*.
- `"astral_star_map"` — Full-body star constellations, gimbaled brass astrolabe orbits, and a midnight celestial card atlas.
- `"primal_tek_relic"` — Hard-edged faceted origami shards, ARK Obelisk diamond locks, rising laser scan-plane, and an ARK glass command slate.

---

## 3. Tweak Glyph Size, Timing, Brightness & Lighting

```json
{
  "glyph": {
    "direction": "runic_grimoire",
    "scale": 1.0,
    "rise_secs": 1.15,
    "linger_secs": 1.35,
    "brightness": 1.0,
    "light_intensity": 5200.0,
    "light_radius_uu": 900.0,
    "show_scorch_underlay": true,
    "show_pillars": true,
    "show_motes": true
  }
}
```

- **`scale`**: `1.0` is default; `1.5` makes every glyph 50% bigger on the ground.
- **`rise_secs` / `linger_secs`**: how fast the glyph erupts out of the ground and how long it glows afterward.
- **`light_intensity` / `light_radius_uu`**: how brightly the glyph lights up dark caves, snow, and nearby ground (`900` = 9 meters).

---

## 4. Customize Any Single Dino's Glyph

Add an entry under `"species_overrides"` using the dino's name or class (works for modded dinos too!):

```json
{
  "species_overrides": {
    "rex": {
      "primary_hex": "#FF3B1F",
      "secondary_hex": "#FFD166",
      "glow_hex": "#FFF3B0",
      "ring_count": 4,
      "spokes": 10,
      "scale_mult": 1.2
    }
  }
}
```

---

## 5. Change Sounds, Cooldowns, Costs & Server Rules

```json
{
  "engram_level": 15,
  "engram_points": 8,
  "sounds": {
    "enabled": true,
    "volume": 0.85,
    "cast_sound": "/Game/PrimalEarth/Sound/SFX/Obelisk/Obelisk_Teleport_Cue.Obelisk_Teleport_Cue",
    "capture_sound": "/Game/PrimalEarth/Sound/SFX/Items/Cryopod_Capture_Cue.Cryopod_Capture_Cue",
    "page_turn_sound": "/Game/PrimalEarth/Sound/UI/UI_Note_Open_Cue.UI_Note_Open_Cue"
  },
  "rules": {
    "cast_cooldown_secs": 1.5,
    "capture_range_uu": 2400.0,
    "release_range_uu": 2800.0,
    "max_stored_per_book": 500,
    "allow_capture_babies": true,
    "allow_release_boss_arena": false,
    "enemy_structure_range_foundations": 10.0,
    "keep_saddle": true,
    "keep_inventory": true,
    "keep_buffs": true,
    "mating_cooldown_ticks_in_book": true,
    "prevent_dupe_id": true,
    "cast_cost_items": [],
    "excluded_classes": []
  }
}
```

- **Add a cast cost**: put items in `cast_cost_items`, e.g. `[{"item_class": "PrimalItemResource_ElementDust_C", "quantity": 5}]`. Leave `[]` for free casts.
- **Block specific dinos**: add names to `excluded_classes`, e.g. `["Titanosaur", "Boss"]`.

---

## 6. Preview Any Dino's Glyph Without Starting ARK

To see what any dino (vanilla, variant, or modded!) looks like with your current `spell-book.json` tweaks in ~2 seconds:

```powershell
$env:OPENARK_SPELLBOOK_DINO = "Rex_Character_BP_C"
$env:OPENARK_SPELLBOOK_SETTINGS = "spell-book.json"
$env:OPENARK_SPELLBOOK_OUT = "target/ui-preview/my-rex.png"
bun tools/openark.ts mod ui spellbook-dir-a
```

To regenerate the full contact sheet of every dino in ARK on one image:

```powershell
bun tools/openark.ts mod ui spellbook-all-dinos
```
