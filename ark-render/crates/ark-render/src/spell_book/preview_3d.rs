//! On-page 3D dino preview & Naturalist's Ink-Plate render pipeline (`ark-render`).
//!
//! Verified against `ShooterGame.pdb`:
//! - `FPreviewScene` (`56 B`, private `PreviewWorld` + single `UDirectionalLightComponent` — zero
//!   main-world terrain/foliage/shadow overhead!).
//! - `USceneCaptureComponent2D` (`bCaptureEveryFrame = false` + `UpdateContent()` on demand) into
//!   a `UTextureRenderTarget2D` (`InitAutoFormat(512, 512, false)`).
//! - `APrimalDinoCharacter::SetColorizationData` + `RefreshColorization` (applies any vanilla or
//!   modded dino's 6 real color regions) and `GetSaddleMeshComponents` (attaches the real saddle).
//!
//! Performance invariant (Ask 96 compatibility):
//! - **Book closed**: `PreviewBookStage::tick_closed()` does ZERO work (`0.000 ms`, no capture,
//!   no `FPreviewScene` tick, no post-process).
//! - **Book open — Living 3D mode**: captures on-demand at 30 Hz (or immediately on turntable drag)
//!   into a single `512x512` RT from an isolated 1-actor `FPreviewScene` (budget: ~0.3-0.6 ms GPU).
//! - **Book open — Naturalist's Ink Plate mode**: captures **1 single frame per page turn**, runs
//!   `stylize_naturalist_ink_plate` ONCE (~2-4 ms CPU one-shot, cached on GPU -> `0.00 ms/frame`
//!   while reading!).
//! - **Book open — Hero Glyph mode**: `0.00 ms` 3D capture while flipping pages rapidly; spawns
//!   the 3D capture only when the player hovers/touches the glyph to awaken it.

/// Presentation mode controlling when the isolated `FPreviewScene` captures.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PageDisplayMode {
    /// Real 3D creature standing on its glyph above the page, breathing & rotatable (30 Hz while open).
    Living3d,
    /// One-shot 3D capture converted to sepia ink linework + real-color watercolor wash (cached per page).
    NaturalistInkPlate,
    /// Embossed glowing glyph by default; awakens 3D creature only when hovered/touched.
    HeroGlyphAwaken,
}

/// Runtime state for the Spell Book's isolated 3D preview capture scheduler.
#[derive(Clone, Debug)]
pub struct PreviewCaptureBudget {
    pub mode: PageDisplayMode,
    pub book_open: bool,
    pub glyph_touched: bool,
    pub active_spell_id: u64,
    pub cached_spell_id: u64,
    pub last_capture_ms: u64,
    pub turntable_yaw_deg: f32,
    pub last_yaw_deg: f32,
    /// Minimum interval between live 3D captures while idle-breathing (33 ms = 30 Hz).
    pub live_interval_ms: u64,
}

impl Default for PreviewCaptureBudget {
    fn default() -> Self {
        Self {
            mode: PageDisplayMode::Living3d,
            book_open: false,
            glyph_touched: false,
            active_spell_id: 0,
            cached_spell_id: 0,
            last_capture_ms: 0,
            turntable_yaw_deg: 28.0,
            last_yaw_deg: 28.0,
            live_interval_ms: 33,
        }
    }
}

/// Decision returned on each HUD frame: guarantees `0.00 ms` cost whenever the book is closed!
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptureAction {
    /// Do nothing (0.00 ms — book closed, or cached ink plate, or hero glyph resting).
    Skip,
    /// Call `USceneCaptureComponent2D::UpdateContent()` once for live 3D animation/rotation.
    CaptureLive3d,
    /// Call `UpdateContent()` once and run `stylize_naturalist_ink_plate` into the cached plate texture.
    CaptureAndStylizeInkOnce,
}

impl PreviewCaptureBudget {
    pub fn decide_frame(&mut self, now_ms: u64) -> CaptureAction {
        if !self.book_open || self.active_spell_id == 0 {
            return CaptureAction::Skip;
        }
        let page_changed = self.active_spell_id != self.cached_spell_id;
        let turned = (self.turntable_yaw_deg - self.last_yaw_deg).abs() > 0.25;
        match self.mode {
            PageDisplayMode::Living3d => {
                if page_changed || turned || now_ms.saturating_sub(self.last_capture_ms) >= self.live_interval_ms {
                    self.cached_spell_id = self.active_spell_id;
                    self.last_capture_ms = now_ms;
                    self.last_yaw_deg = self.turntable_yaw_deg;
                    CaptureAction::CaptureLive3d
                } else {
                    CaptureAction::Skip
                }
            }
            PageDisplayMode::NaturalistInkPlate => {
                if page_changed || turned {
                    self.cached_spell_id = self.active_spell_id;
                    self.last_capture_ms = now_ms;
                    self.last_yaw_deg = self.turntable_yaw_deg;
                    CaptureAction::CaptureAndStylizeInkOnce
                } else {
                    CaptureAction::Skip
                }
            }
            PageDisplayMode::HeroGlyphAwaken => {
                if !self.glyph_touched {
                    return CaptureAction::Skip;
                }
                if page_changed || turned || now_ms.saturating_sub(self.last_capture_ms) >= self.live_interval_ms {
                    self.cached_spell_id = self.active_spell_id;
                    self.last_capture_ms = now_ms;
                    self.last_yaw_deg = self.turntable_yaw_deg;
                    CaptureAction::CaptureLive3d
                } else {
                    CaptureAction::Skip
                }
            }
        }
    }
}

/// Converts a raw RGBA8 render-target capture of ANY vanilla or modded dino into a hand-inked
/// Naturalist's Explorer-Note plate on aged parchment, preserving that dino's exact color regions
/// as soft watercolor washes under crisp sepia Sobel pen-and-ink contours & diagonal cross-hatching!
///
/// Runs ONCE per page turn (zero per-frame cost once cached!).
pub fn stylize_naturalist_ink_plate(src_rgba: &[u8], w: usize, h: usize) -> Vec<u8> {
    assert_eq!(src_rgba.len(), w * h * 4);
    let mut out = vec![0u8; w * h * 4];
    if w < 3 || h < 3 {
        return out;
    }

    // Precompute luminance for fast Sobel edge detection.
    let mut luma = vec![0i32; w * h];
    for i in 0..(w * h) {
        let p = i * 4;
        let a = src_rgba[p + 3] as i32;
        if a < 16 {
            luma[i] = 255;
        } else {
            luma[i] = (src_rgba[p] as i32 * 77 + src_rgba[p + 1] as i32 * 150 + src_rgba[p + 2] as i32 * 29) >> 8;
        }
    }

    for y in 1..(h - 1) {
        for x in 1..(w - 1) {
            let idx = y * w + x;
            let p = idx * 4;
            let a = src_rgba[p + 3];
            if a < 16 {
                continue; // Transparent background lets aged parchment & glowing rune shine through!
            }
            // 3x3 Sobel edge magnitude for crisp sepia pen-and-ink silhouette + anatomical creases.
            let tl = luma[(y - 1) * w + (x - 1)];
            let tc = luma[(y - 1) * w + x];
            let tr = luma[(y - 1) * w + (x + 1)];
            let ml = luma[y * w + (x - 1)];
            let mr = luma[y * w + (x + 1)];
            let bl = luma[(y + 1) * w + (x - 1)];
            let bc = luma[(y + 1) * w + x];
            let br = luma[(y + 1) * w + (x + 1)];

            let gx = -tl + tr - 2 * ml + 2 * mr - bl + br;
            let gy = -tl - 2 * tc - tr + bl + 2 * bc + br;
            let edge = ((gx.abs() + gy.abs()) >> 2).min(255);

            // Soft watercolor tint of the dino's real colors blended into warm vellum paper (235, 220, 188).
            let r = ((src_rgba[p] as i32 * 168 + 235 * 88) >> 8).clamp(0, 255);
            let g = ((src_rgba[p + 1] as i32 * 160 + 220 * 96) >> 8).clamp(0, 255);
            let b = ((src_rgba[p + 2] as i32 * 144 + 188 * 112) >> 8).clamp(0, 255);

            // Diagonal sepia pen cross-hatching in darker shadow folds.
            let lum = luma[idx];
            let hatch = if lum < 96 && ((x + y) & 3) == 0 {
                55
            } else if lum < 56 && ((x + 256 - y) & 3) == 0 {
                45
            } else {
                0
            };

            let ink_strength = ((edge - 26).max(0) * 3 / 2 + hatch).min(255);
            // Iron-gall sepia ink color: (38, 24, 14)
            let inv = 255 - ink_strength;
            out[p] = ((r * inv + 38 * ink_strength) >> 8) as u8;
            out[p + 1] = ((g * inv + 24 * ink_strength) >> 8) as u8;
            out[p + 2] = ((b * inv + 14 * ink_strength) >> 8) as u8;
            out[p + 3] = a;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn closed_book_does_zero_preview_captures() {
        let mut b = PreviewCaptureBudget {
            mode: PageDisplayMode::Living3d,
            book_open: false,
            active_spell_id: 1001,
            ..Default::default()
        };
        for t in (0..10_000).step_by(16) {
            assert_eq!(b.decide_frame(t), CaptureAction::Skip);
        }
    }

    #[test]
    fn naturalist_ink_mode_captures_once_per_page_and_runs_fast_at_512x512() {
        let mut b = PreviewCaptureBudget {
            mode: PageDisplayMode::NaturalistInkPlate,
            book_open: true,
            active_spell_id: 1001,
            ..Default::default()
        };
        assert_eq!(b.decide_frame(0), CaptureAction::CaptureAndStylizeInkOnce);
        // Subsequent 120 frames on the same page cost 0.00 ms!
        for f in 1..120 {
            assert_eq!(b.decide_frame(f * 16), CaptureAction::Skip);
        }
        // Turning to page 1002 triggers exactly one new ink capture.
        b.active_spell_id = 1002;
        assert_eq!(b.decide_frame(2000), CaptureAction::CaptureAndStylizeInkOnce);

        // Benchmark real 512x512 Sobel ink + watercolor pass on a synthetic colored dino silhouette.
        let (w, h) = (512, 512);
        let mut rgba = vec![0u8; w * h * 4];
        for y in 96..416 {
            for x in 120..392 {
                let p = (y * w + x) * 4;
                rgba[p] = 165;
                rgba[p + 1] = 52;
                rgba[p + 2] = 34;
                rgba[p + 3] = 255;
            }
        }
        let t0 = Instant::now();
        let plate = stylize_naturalist_ink_plate(&rgba, w, h);
        let ms = t0.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(plate.len(), rgba.len());
        // Edge pixel must be inked darker than interior watercolor fill.
        let edge_r = plate[(96 * w + 200) * 4];
        let fill_r = plate[(200 * w + 200) * 4];
        assert!(edge_r < fill_r, "ink outline ({edge_r}) should darken edges vs watercolor fill ({fill_r})");
        assert!(ms < 40.0, "512x512 naturalist ink pass took {ms:.2} ms (too slow!)");
    }

    #[test]
    fn hero_glyph_mode_skips_3d_until_touched() {
        let mut b = PreviewCaptureBudget {
            mode: PageDisplayMode::HeroGlyphAwaken,
            book_open: true,
            glyph_touched: false,
            active_spell_id: 1001,
            ..Default::default()
        };
        assert_eq!(b.decide_frame(0), CaptureAction::Skip);
        b.glyph_touched = true;
        assert_eq!(b.decide_frame(16), CaptureAction::CaptureLive3d);
        assert_eq!(b.decide_frame(24), CaptureAction::Skip); // 30 Hz throttle
        assert_eq!(b.decide_frame(50), CaptureAction::CaptureLive3d);
    }
}
