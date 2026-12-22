//! Complete ARK: Survival Evolved creature catalog (vanilla + all official DLCs + variants)
//! for the all-dino glyph contact sheet, pairwise visual-uniqueness verification, and offline
//! single-dino live preview (`openark mod ui`).

use super::glyph_draw::draw_glyph_2d;
use super::{DinoGlyphSpec, GlyphDirection, GlyphTweaks, glyph_spec_for};
use crate::color::{Color, parse_hex_color};
use crate::draw_cmd::{DrawList, TextAlign, TextStyle};
use crate::geom::FontKind;

/// Every tameable base creature in ARK: Survival Evolved (Island, SE, Aberration, Extinction,
/// Genesis 1 & 2, Ragnarok, Valguero, Crystal Isles, Lost Island, Fjordur) plus iconic variants.
/// `(blueprint_class, display_name)`.
pub const ALL_ARK_DINOS: &[(&str, &str)] = &[
    // --- The Island ---
    ("Achatina_Character_BP_C", "Achatina"),
    ("Allo_Character_BP_C", "Allosaurus"),
    ("Angler_Character_BP_C", "Anglerfish"),
    ("Ankylo_Character_BP_C", "Ankylosaurus"),
    ("SpiderS_Character_BP_C", "Araneo"),
    ("Archa_Character_BP_C", "Archaeopteryx"),
    ("Argent_Character_BP_C", "Argentavis"),
    ("Arthro_Character_BP_C", "Arthropluera"),
    ("Baryonyx_Character_BP_C", "Baryonyx"),
    ("Basilosaurus_Character_BP_C", "Basilosaurus"),
    ("Toad_Character_BP_C", "Beelzebufo"),
    ("Sauropod_Character_BP_C", "Brontosaurus"),
    ("Turtle_Character_BP_C", "Carbonemys"),
    ("Carcha_Character_BP_C", "Carcharodontosaurus"),
    ("Carno_Character_BP_C", "Carnotaurus"),
    ("Beaver_Character_BP_C", "Castoroides"),
    ("Chalico_Character_BP_C", "Chalicotherium"),
    ("Compy_Character_BP_C", "Compy"),
    ("Daeodon_Character_BP_C", "Daeodon"),
    ("Dilo_Character_BP_C", "Dilophosaur"),
    ("Dimetro_Character_BP_C", "Dimetrodon"),
    ("Dimorph_Character_BP_C", "Dimorphodon"),
    ("Diplocaulus_Character_BP_C", "Diplocaulus"),
    ("Diplodocus_Character_BP_C", "Diplodocus"),
    ("Direbear_Character_BP_C", "Dire Bear"),
    ("Direwolf_Character_BP_C", "Direwolf"),
    ("Dodo_Character_BP_C", "Dodo"),
    ("Doed_Character_BP_C", "Doedicurus"),
    ("DungBeetle_Character_BP_C", "Dung Beetle"),
    ("Dunkle_Character_BP_C", "Dunkleosteus"),
    ("Eel_Character_BP_C", "Electrophorus"),
    ("Equus_Character_BP_C", "Equus"),
    ("Gallimimus_Character_BP_C", "Gallimimus"),
    ("Bee_Queen_Character_BP_C", "Giant Bee"),
    ("Gigant_Character_BP_C", "Giganotosaurus"),
    ("Bigfoot_Character_BP_C", "Gigantopithecus"),
    ("Hesperornis_Character_BP_C", "Hesperornis"),
    ("Hyaenodon_Character_BP_C", "Hyaenodon"),
    ("Ichthyornis_Character_BP_C", "Ichthyornis"),
    ("Dolphin_Character_BP_C", "Ichthyosaurus"),
    ("Iguanodon_Character_BP_C", "Iguanodon"),
    ("Kairuku_Character_BP_C", "Kairuku"),
    ("Kaprosuchus_Character_BP_C", "Kaprosuchus"),
    ("Kentro_Character_BP_C", "Kentrosaurus"),
    ("Liopleurodon_Character_BP_C", "Liopleurodon"),
    ("Lystro_Character_BP_C", "Lystrosaurus"),
    ("Mammoth_Character_BP_C", "Mammoth"),
    ("Manta_Character_BP_C", "Manta"),
    ("Stag_Character_BP_C", "Megaloceros"),
    ("Megalodon_Character_BP_C", "Megalodon"),
    ("Megalosaurus_Character_BP_C", "Megalosaurus"),
    ("Megalania_Character_BP_C", "Megalania"),
    ("Megatherium_Character_BP_C", "Megatherium"),
    ("Monkey_Character_BP_C", "Mesopithecus"),
    ("Microraptor_Character_BP_C", "Microraptor"),
    ("Mosa_Character_BP_C", "Mosasaurus"),
    ("Moschops_Character_BP_C", "Moschops"),
    ("Bat_Character_BP_C", "Onyc"),
    ("Otter_Character_BP_C", "Otter"),
    ("Oviraptor_Character_BP_C", "Oviraptor"),
    ("Sheep_Character_BP_C", "Ovis"),
    ("Pachy_Character_BP_C", "Pachy"),
    ("Pachyrhino_Character_BP_C", "Pachyrhinosaurus"),
    ("Paracer_Character_BP_C", "Paraceratherium"),
    ("Para_Character_BP_C", "Parasaur"),
    ("Pegomastax_Character_BP_C", "Pegomastax"),
    ("Pelagornis_Character_BP_C", "Pelagornis"),
    ("Phiomia_Character_BP_C", "Phiomia"),
    ("Plesiosaur_Character_BP_C", "Plesiosaur"),
    ("Procoptodon_Character_BP_C", "Procoptodon"),
    ("Ptero_Character_BP_C", "Pteranodon"),
    ("Scorpion_Character_BP_C", "Pulmonoscorpius"),
    ("Purlovia_Character_BP_C", "Purlovia"),
    ("Quetz_Character_BP_C", "Quetzal"),
    ("Raptor_Character_BP_C", "Raptor"),
    ("Rex_Character_BP_C", "Tyrannosaurus Rex"),
    ("Rhyniognatha_Character_BP_C", "Rhyniognatha"),
    ("Saber_Character_BP_C", "Sabertooth"),
    ("Sarco_Character_BP_C", "Sarco"),
    ("Spino_Character_BP_C", "Spinosaurus"),
    ("Stego_Character_BP_C", "Stegosaurus"),
    ("Tapejara_Character_BP_C", "Tapejara"),
    ("TerrorBird_Character_BP_C", "Terror Bird"),
    ("Therizino_Character_BP_C", "Therizinosaur"),
    ("Thylacoleo_Character_BP_C", "Thylacoleo"),
    ("BoaFrill_Character_BP_C", "Titanoboa"),
    ("Titanosaur_Character_BP_C", "Titanosaur"),
    ("Trike_Character_BP_C", "Triceratops"),
    ("Troodon_Character_BP_C", "Troodon"),
    ("Tusoteuthis_Character_BP_C", "Tusoteuthis"),
    ("WoollyRhino_Character_BP_C", "Woolly Rhino"),
    ("Yutyrannus_Character_BP_C", "Yutyrannus"),
    // --- Scorched Earth ---
    ("Jerboa_Character_BP_C", "Jerboa"),
    ("Moth_Character_BP_C", "Lymantria"),
    ("Mantis_Character_BP_C", "Mantis"),
    ("Camelsaurus_Character_BP_C", "Morellatops"),
    ("Phoenix_Character_BP_C", "Phoenix"),
    ("RockGolem_Character_BP_C", "Rock Elemental"),
    ("SpineyLizard_Character_BP_C", "Thorny Dragon"),
    ("Vulture_Character_BP_C", "Vulture"),
    ("Wyvern_Character_BP_Fire_C", "Fire Wyvern"),
    ("Wyvern_Character_BP_Lightning_C", "Lightning Wyvern"),
    ("Wyvern_Character_BP_Poison_C", "Poison Wyvern"),
    // --- Aberration ---
    ("Basilisk_Character_BP_C", "Basilisk"),
    ("LanternPug_Character_BP_C", "Bulbdog"),
    ("LanternBird_Character_BP_C", "Featherlight"),
    ("LanternLizard_Character_BP_C", "Glowtail"),
    ("Crab_Character_BP_C", "Karkinos"),
    ("CaveWolf_Character_BP_C", "Ravager"),
    ("Xenomorph_Character_BP_Male_Tamed_C", "Reaper King"),
    ("RockDrake_Character_BP_C", "Rock Drake"),
    ("MoleRat_Character_BP_C", "Roll Rat"),
    ("LanternGoat_Character_BP_C", "Shinehorn"),
    // --- Extinction ---
    ("Enforcer_Character_BP_C", "Enforcer"),
    ("Gacha_Character_BP_C", "Gacha"),
    ("GasBags_Character_BP_C", "Gasbags"),
    ("IceJumper_Character_BP_C", "Managarmr"),
    ("Mek_Character_BP_C", "Mek"),
    ("Scout_Character_BP_C", "Scout"),
    ("Owl_Character_BP_C", "Snow Owl"),
    ("Spindles_Character_BP_C", "Velonasaur"),
    ("DesertKaiju_Character_BP_C", "Desert Titan"),
    ("ForestKaiju_Character_BP_C", "Forest Titan"),
    ("IceKaiju_Character_BP_C", "Ice Titan"),
    // --- Genesis Part 1 ---
    ("SpaceWhale_Character_BP_C", "Astrocetus"),
    ("BogSpider_Character_BP_C", "Bloodstalker"),
    ("Shapeshifter_Small_Character_BP_C", "Ferox"),
    ("Cherufe_Character_BP_C", "Magmasaur"),
    ("GiantTurtle_Character_BP_C", "Megachelon"),
    // --- Genesis Part 2 ---
    ("SpaceDolphin_Character_BP_C", "Astrodelphis"),
    ("MilkGlider_Character_BP_C", "Maewing"),
    ("BrainSlug_Character_BP_C", "Noglin"),
    ("LionfishLion_Character_BP_C", "Shadowmane"),
    ("TekStrider_Character_BP_C", "Tek Stryder"),
    ("TekWyvern_Character_BP_C", "Voidwyrm"),
    // --- Free DLC Maps (Ragnarok, Valguero, Crystal Isles, Lost Island, Fjordur) ---
    ("Griffin_Character_BP_C", "Griffin"),
    ("Wyvern_Character_BP_Ice_C", "Ice Wyvern"),
    ("Deinonychus_Character_BP_C", "Deinonychus"),
    ("CrystalWyvern_Character_BP_Blood_C", "Blood Crystal Wyvern"),
    ("CrystalWyvern_Character_BP_Ember_C", "Ember Crystal Wyvern"),
    ("CrystalWyvern_Character_BP_Tropical_C", "Tropical Crystal Wyvern"),
    ("Tropeognathus_Character_BP_C", "Tropeognathus"),
    ("Amargasaurus_Character_BP_C", "Amargasaurus"),
    ("Dinopithecus_Character_BP_C", "Dinopithecus"),
    ("Sinomacrops_Character_BP_C", "Sinomacrops"),
    ("Andrewsarchus_Character_BP_C", "Andrewsarchus"),
    ("Desmodus_Character_BP_C", "Desmodus"),
    ("Fenrir_Character_BP_C", "Fenrir"),
    ("Fjordhawk_Character_BP_C", "Fjordhawk"),
    // --- Representative Variants (Tek, Aberrant, X, R — relate to base dino!) ---
    ("BionicRex_Character_BP_C", "Tek Rex"),
    ("BionicRaptor_Character_BP_C", "Tek Raptor"),
    ("BionicStego_Character_BP_C", "Tek Stego"),
    ("BionicPara_Character_BP_C", "Tek Parasaur"),
    ("BionicQuetz_Character_BP_C", "Tek Quetzal"),
    ("BionicGigant_Character_BP_C", "Tek Giga"),
    ("Ankylo_Character_BP_AB_C", "Aberrant Ankylo"),
    ("Spino_Character_BP_AB_C", "Aberrant Spino"),
    ("Megalosaurus_Character_BP_AB_C", "Aberrant Megalosaurus"),
    ("Dodo_Character_BP_AB_C", "Aberrant Dodo"),
    ("Volcano_Rex_Character_BP_C", "X-Rex"),
    ("Ocean_Megalodon_Character_BP_C", "X-Megalodon"),
    ("Snow_Argent_Character_BP_C", "X-Argentavis"),
    ("Rockwell_Gigant_Character_BP_C", "R-Giganotosaurus"),
    ("Eden_Bronto_Character_BP_C", "R-Brontosaurus"),
];

/// Applies optional live-reloadable per-species tweaks from `spell-book.json` to a `DinoGlyphSpec`.
pub fn apply_tweaks(mut spec: DinoGlyphSpec, tweaks: &GlyphTweaks) -> DinoGlyphSpec {
    if let Some(hex) = &tweaks.primary_hex {
        if let Some(c) = parse_hex_color(hex, 1.0) {
            spec.primary = c;
        }
    }
    if let Some(hex) = &tweaks.secondary_hex {
        if let Some(c) = parse_hex_color(hex, 1.0) {
            spec.secondary = c;
        }
    }
    if let Some(hex) = &tweaks.glow_hex {
        if let Some(c) = parse_hex_color(hex, 1.0) {
            spec.glow = c;
        }
    }
    if let Some(r) = tweaks.ring_count {
        spec.ring_count = r.clamp(1, 5);
    }
    if let Some(sp) = tweaks.spokes {
        spec.spokes = sp.clamp(3, 16);
    }
    spec
}

/// Renders the complete All-Dino Glyph Contact Sheet (all 160+ ARK dinos & variants on one clean sheet!).
pub fn draw_all_dinos_sheet(list: &mut DrawList, dir: GlyphDirection) {
    let w = list.clip_x;
    let h = list.clip_y;
    list.fill_rect(0.0, 0.0, w, h, Color::hex(0x0E0B09, 1.0));

    let header = format!(
        "SPELL BOOK — ALL {} ARK DINOS & VARIANTS ({})",
        ALL_ARK_DINOS.len(),
        dir.short_label().to_uppercase()
    );
    list.draw_styled_text(24.0, 24.0, &header, TextStyle::HeaderGoBold, FontKind::Big, 0.85, Color::hex(0xFFF0D0, 1.0), TextAlign::Left, true);
    list.draw_styled_text(
        24.0,
        48.0,
        "Hand-tuned centerpieces for iconic species + trait-driven procedural grammar for all creatures & modded dinos. Variants inherit base emblem + family frame.",
        TextStyle::HudShadowed,
        FontKind::Small,
        0.72,
        Color::hex(0xB8A890, 0.90),
        TextAlign::Left,
        true,
    );

    let cols = 14usize;
    let rows = ALL_ARK_DINOS.len().div_ceil(cols);
    let pad_x = 20.0;
    let top_y = 66.0;
    let cell_w = (w - pad_x * 2.0) / cols as f32;
    let cell_h = (h - top_y - 16.0) / rows as f32;
    let glyph_r = (cell_w.min(cell_h - 18.0) * 0.42).clamp(24.0, 46.0);

    for (i, &(cls, name)) in ALL_ARK_DINOS.iter().enumerate() {
        let col = i % cols;
        let row = i / cols;
        let x = pad_x + col as f32 * cell_w;
        let y = top_y + row as f32 * cell_h;
        let spec = glyph_spec_for(cls, Some(name));

        list.fill_rect(x + 2.0, y + 2.0, cell_w - 4.0, cell_h - 4.0, Color::rgba(0.08, 0.07, 0.06, 0.85));
        list.stroke_rect(x + 2.0, y + 2.0, cell_w - 4.0, cell_h - 4.0, 0.8, spec.primary.with_alpha(0.28));

        draw_glyph_2d(list, &spec, dir, x + cell_w * 0.5, y + (cell_h - 18.0) * 0.52, glyph_r, 0.6, true);
        list.draw_styled_text(
            x + cell_w * 0.5,
            y + cell_h - 11.0,
            name,
            TextStyle::HudShadowed,
            FontKind::Small,
            0.58,
            Color::hex(0xEDE2D0, 0.92),
            TextAlign::Center,
            true,
        );
    }
}

/// Computes a **100% COLOR-BLIND** structural shape fingerprint for a dino's glyph (pose/emblem,
/// locomotion ring geometry, size/ring count, outer motif, spoke cadence, inner rune-chord geometry).
/// Deliberately contains ZERO color channels so two dinos can never pass by being color-swaps!
pub fn glyph_shape_fingerprint(spec: &DinoGlyphSpec) -> [f32; 12] {
    let s = spec.rune_seed;
    let h0 = ((s & 0xFF) as f32) / 255.0;
    let h1 = (((s >> 8) & 0xFF) as f32) / 255.0;
    let h2 = (((s >> 16) & 0xFF) as f32) / 255.0;
    let h3 = (((s >> 24) & 0xFF) as f32) / 255.0;
    let chord_nodes = (3 + ((s as usize) % 4)) as f32 / 6.0;
    let chord_rot = (((s >> 6) & 0xFF) as f32) / 255.0;
    let tilt = (((s >> 20) & 0xF) as f32) / 15.0;
    let is_shattered = if spec.outer_motif == super::OuterMotif::TitanFissures { 1.0 } else { 0.0 };
    [
        spec.emblem as u32 as f32 / 28.0,
        spec.locomotion as u32 as f32 / 5.0,
        spec.size as u32 as f32 / 5.0,
        spec.outer_motif as u32 as f32 / 8.0,
        spec.ring_count as f32 / 4.0,
        spec.spokes as f32 / 12.0,
        is_shattered,
        chord_nodes,
        chord_rot,
        tilt,
        h0 * 0.5 + h1 * 0.5,
        h2 * 0.5 + h3 * 0.5,
    ]
}

/// Rasterizes a dino's glyph (`RunicGrimoire`) into a pure **monochrome** `size x size` binary
/// shape silhouette (ignoring ALL colors!) so we can verify Rex vs Giganotosaurus and every other
/// pair genuinely differ in pose, proportions, and ring behavior without color!
pub fn rasterize_monochrome_silhouette(spec: &DinoGlyphSpec, size: usize) -> Vec<u8> {
    use crate::draw_cmd::{BlendMode, DrawCmd};
    let mut mono = spec.clone();
    mono.primary = Color::rgba(1.0, 1.0, 1.0, 1.0);
    mono.secondary = Color::rgba(1.0, 1.0, 1.0, 1.0);
    mono.glow = Color::rgba(1.0, 1.0, 1.0, 1.0);
    mono.scorch = Color::rgba(0.0, 0.0, 0.0, 0.0);

    let mut list = DrawList::new(size as f32, size as f32);
    draw_glyph_2d(&mut list, &mono, GlyphDirection::RunicGrimoire, size as f32 * 0.5, size as f32 * 0.5, size as f32 * 0.44, 0.0, true);

    let mut buf = vec![0u8; size * size];
    let edge = |ax: f32, ay: f32, bx: f32, by: f32, px: f32, py: f32| (px - ax) * (by - ay) - (py - ay) * (bx - ax);
    for cmd in &list.cmds {
        if let DrawCmd::Triangle { tris, blend, .. } = cmd {
            if *blend == BlendMode::Additive {
                continue; // Compare structural solid strokes/emblems, not soft glow wash!
            }
            for t in tris {
                if t.iter().all(|v| v.color.a <= 0.05 || v.color.r.max(v.color.g).max(v.color.b) <= 0.05) {
                    continue; // The scorched disc under every glyph (black here) is not its shape.
                }
                let a = [t[0].x, t[0].y];
                let b = [t[1].x, t[1].y];
                let c = [t[2].x, t[2].y];
                let min_x = a[0].min(b[0]).min(c[0]).floor().max(0.0) as usize;
                let max_x = a[0].max(b[0]).max(c[0]).ceil().min((size - 1) as f32) as usize;
                let min_y = a[1].min(b[1]).min(c[1]).floor().max(0.0) as usize;
                let max_y = a[1].max(b[1]).max(c[1]).ceil().min((size - 1) as f32) as usize;
                let area = edge(a[0], a[1], b[0], b[1], c[0], c[1]);
                if area.abs() < 1e-4 {
                    continue;
                }
                for y in min_y..=max_y {
                    let py = y as f32 + 0.5;
                    for x in min_x..=max_x {
                        let px = x as f32 + 0.5;
                        let w0 = edge(b[0], b[1], c[0], c[1], px, py);
                        let w1 = edge(c[0], c[1], a[0], a[1], px, py);
                        let w2 = edge(a[0], a[1], b[0], b[1], px, py);
                        if (area > 0.0 && w0 >= 0.0 && w1 >= 0.0 && w2 >= 0.0)
                            || (area < 0.0 && w0 <= 0.0 && w1 <= 0.0 && w2 <= 0.0)
                        {
                            buf[y * size + x] = 1;
                        }
                    }
                }
            }
        }
    }
    buf
}

/// Jaccard / IoU shape dissimilarity between two pure monochrome silhouettes (`0.0` = identical, `1.0` = disjoint).
pub fn monochrome_shape_distance(a: &[u8], b: &[u8]) -> f32 {
    let mut inter = 0usize;
    let mut uni = 0usize;
    for (&x, &y) in a.iter().zip(b.iter()) {
        if x != 0 && y != 0 {
            inter += 1;
        }
        if x != 0 || y != 0 {
            uni += 1;
        }
    }
    if uni == 0 { 0.0 } else { 1.0 - (inter as f32 / uni as f32) }
}

/// Normalized Euclidean distance between two color-blind structural fingerprints.
pub fn fingerprint_distance(a: &[f32; 12], b: &[f32; 12]) -> f32 {
    let sq: f32 = a.iter().zip(b.iter()).map(|(x, y)| (x - y) * (x - y)).sum();
    (sq / 12.0).sqrt()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spell_book::VariantKind;

    #[test]
    fn rex_and_giganotosaurus_are_unmistakably_different_without_color() {
        let rex = glyph_spec_for("Rex_Character_BP_C", Some("Tyrannosaurus Rex"));
        let giga = glyph_spec_for("Gigant_Character_BP_C", Some("Giganotosaurus"));
        let sil_rex = rasterize_monochrome_silhouette(&rex, 64);
        let sil_giga = rasterize_monochrome_silhouette(&giga, 64);
        let shape_diff = monochrome_shape_distance(&sil_rex, &sil_giga);
        assert!(
            shape_diff > 0.35,
            "Rex and Giganotosaurus monochrome silhouettes are too alike (shape_diff={shape_diff:.3}, want > 0.35)!"
        );
        // Also verify all 5 showcase dinos are strongly distinct from each other WITHOUT color!
        let five = [
            ("Rex", "Rex_Character_BP_C"),
            ("Dodo", "Dodo_Character_BP_C"),
            ("Argentavis", "Argent_Character_BP_C"),
            ("Megalodon", "Megalodon_Character_BP_C"),
            ("Giganotosaurus", "Gigant_Character_BP_C"),
        ];
        let sils: Vec<(&str, Vec<u8>)> = five
            .iter()
            .map(|&(n, c)| (n, rasterize_monochrome_silhouette(&glyph_spec_for(c, Some(n)), 64)))
            .collect();
        for i in 0..sils.len() {
            for j in (i + 1)..sils.len() {
                let d = monochrome_shape_distance(&sils[i].1, &sils[j].1);
                assert!(d > 0.32, "showcase pair ({}, {}) too alike without color: {d:.3}", sils[i].0, sils[j].0);
            }
        }
    }

    #[test]
    fn every_dino_in_catalog_has_unique_distinct_glyph_and_variants_relate_to_base() {
        let specs: Vec<(&str, &str, DinoGlyphSpec, [f32; 12])> = ALL_ARK_DINOS
            .iter()
            .map(|&(cls, name)| {
                let sp = glyph_spec_for(cls, Some(name));
                let fp = glyph_shape_fingerprint(&sp);
                (cls, name, sp, fp)
            })
            .collect();

        // No duplicate class names in catalog.
        let mut seen = std::collections::HashSet::new();
        for &(cls, _, _, _) in &specs {
            assert!(seen.insert(cls), "duplicate catalog entry {cls}");
        }

        // Pairwise COLOR-BLIND uniqueness check across ALL base species: no two different dinos may
        // share near-identical shape/ring/pose structure!
        let mut min_dist = f32::INFINITY;
        let mut closest_pair = ("", "");
        for i in 0..specs.len() {
            for j in (i + 1)..specs.len() {
                // Skip comparing a variant directly against its own base (variants intentionally share the base's emblem!).
                if specs[i].2.species_key == specs[j].2.species_key {
                    continue;
                }
                let d = fingerprint_distance(&specs[i].3, &specs[j].3);
                if d < min_dist {
                    min_dist = d;
                    closest_pair = (specs[i].1, specs[j].1);
                }
            }
        }
        assert!(
            min_dist > 0.04,
            "closest pair {:?} had COLOR-BLIND shape distance {min_dist:.4} (too alike without color!)",
            closest_pair
        );

        // Variants (Tek Rex, X-Rex, Aberrant Ankylo, R-Giga) inherit their base dino's emblem + locomotion while adding variant identity.
        let rex = glyph_spec_for("Rex_Character_BP_C", None);
        let tek_rex = glyph_spec_for("BionicRex_Character_BP_C", None);
        let x_rex = glyph_spec_for("Volcano_Rex_Character_BP_C", None);
        assert_eq!(tek_rex.emblem, rex.emblem);
        assert_eq!(tek_rex.variant, VariantKind::Tek);
        assert_eq!(x_rex.emblem, rex.emblem);
        assert_eq!(x_rex.variant, VariantKind::XVariant);

        let giga = glyph_spec_for("Gigant_Character_BP_C", None);
        let r_giga = glyph_spec_for("Rockwell_Gigant_Character_BP_C", None);
        assert_eq!(r_giga.emblem, giga.emblem);
        assert_eq!(r_giga.variant, VariantKind::RVariant);

        // Modded dinos never seen before still get valid, distinct procedural glyphs automatically!
        let mod_a = glyph_spec_for("ModdedCrystalDragon_Character_BP_C", Some("Crystal Dragon"));
        let mod_b = glyph_spec_for("ModdedSwampFrog_Character_BP_C", Some("Swamp Frog"));
        assert!(!mod_a.hand_tuned && !mod_b.hand_tuned);
        assert!(fingerprint_distance(&glyph_shape_fingerprint(&mod_a), &glyph_shape_fingerprint(&mod_b)) > 0.15);
        // Also verify modded dinos differ in rendered monochrome silhouette!
        let sil_a = rasterize_monochrome_silhouette(&mod_a, 48);
        let sil_b = rasterize_monochrome_silhouette(&mod_b, 48);
        assert!(monochrome_shape_distance(&sil_a, &sil_b) > 0.25);
        let _ = specs.len();
    }
}
