//! Row-major FogOfWar UpdateBuffer LUT replacement.

// ---------------------------------------------------------------------------
#[inline]
pub(super) fn fog_delta_byte(brush_r: u8, alpha: f32) -> u8 {
    // Matches MSVC FMath::CeilToInt(brush_r * alpha) -> (-0.5f - 2.0f * v) rounded to int >> 1 negated.
    let v = (brush_r as f32) * alpha;
    let rounded = (-0.5f32 - (v + v)).round_ties_even() as i32;
    (-(rounded >> 1)) as u8
}

pub(super) unsafe extern "system" fn fast_update_buffer(
    buf: *mut u8,
    w: i32,
    h: i32,
    brush: *const u32,
    bw: i32,
    bh: i32,
    cx: i32,
    cy: i32,
    alpha: f32,
) {
    if buf.is_null() || brush.is_null() || w <= 0 || h <= 0 || bw <= 0 || bh <= 0 {
        return;
    }
    let x0 = cx - (bw / 2);
    let y0 = cy - (bh / 2);
    let bx_start = (-x0).max(0);
    let bx_end = bw.min(w - x0);
    let by_start = (-y0).max(0);
    let by_end = bh.min(h - y0);
    if bx_start >= bx_end || by_start >= by_end {
        return;
    }
    let mut lut = [0u8; 256];
    let mut any_nonzero = false;
    for i in 0..256 {
        let d = fog_delta_byte(i as u8, alpha);
        lut[i] = d;
        any_nonzero |= d != 0;
    }
    if !any_nonzero {
        return;
    }
    let w_usize = w as usize;
    let bw_usize = bw as usize;
    let bx0 = bx_start as usize;
    let count_x = (bx_end - bx_start) as usize;
    let dst_x0 = (x0 + bx_start) as usize;
    for by in by_start..by_end {
        let dst_row = unsafe { buf.add((y0 + by) as usize * w_usize + dst_x0) };
        let src_row = unsafe { (brush as *const u8).add((by as usize) * bw_usize * 4 + bx0 * 4 + 2) };
        for i in 0..count_x {
            let r = unsafe { *src_row.add(i * 4) };
            let add = lut[r as usize];
            if add != 0 {
                let p = unsafe { dst_row.add(i) };
                unsafe { *p = (*p).saturating_add(add) };
            }
        }
    }
}

// ---------------------------------------------------------------------------
// 6. Movement-gated `AShooterPlayerController::Tick_SearchForPOIs` (9.8% GT at base-3000)
// Runs a massive PhysX `GeomOverlapMulti_PhysX` sphere query over every base structure

#[cfg(test)]
mod tests {
    use super::*;
    
    #[test]
    fn fast_update_buffer_matches_stock_formula_and_clips() {
        let (w, h, bw, bh) = (16i32, 16i32, 7i32, 7i32);
        let mut expected = vec![10u8; (w * h) as usize];
        let mut actual = expected.clone();
        let mut brush = vec![0u32; (bw * bh) as usize];
        for i in 0..brush.len() {
            let r = ((i * 37) % 256) as u32;
            brush[i] = r << 16; // FColor layout in UE4: B, G, R (+2), A
        }
        let alpha = 0.35f32;
        for &(cx, cy) in &[(0, 0), (8, 8), (15, 14)] {
            // Exact stock column-major scalar reference
            let x0 = cx - bw / 2;
            let y0 = cy - bh / 2;
            for bx in 0..bw {
                for by in 0..bh {
                    let r = ((brush[(by * bw + bx) as usize] >> 16) & 0xff) as u8;
                    let add = fog_delta_byte(r, alpha);
                    let dx = x0 + bx;
                    let dy = y0 + by;
                    if dx >= 0 && dx < w && dy >= 0 && dy < h {
                        let idx = (dy * w + dx) as usize;
                        expected[idx] = ((expected[idx] as i32 + add as i32).clamp(0, 255)) as u8;
                    }
                }
            }
            unsafe { fast_update_buffer(actual.as_mut_ptr(), w, h, brush.as_ptr(), bw, bh, cx, cy, alpha) };
            assert_eq!(actual, expected);
        }
    }

}
