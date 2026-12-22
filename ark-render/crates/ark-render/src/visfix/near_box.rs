//! The "too close to hidden-test" rule of `FetchVisibilityForPrimitives_Range<false>`, asked properly.
//!
//! Stock draws an object without asking whether anything hides it when its box crosses the *endless
//! plane* through the camera's near clip. A plant batch or building group that reaches past the
//! player's shoulder is therefore always drawn, mountain in front of it or not. A box can only defeat
//! the test when the camera's near rectangle is inside it, so this asks exactly that: is the camera
//! more than [`MARGIN`] outside the box on some axis? The replacement is self-contained code in the
//! same 118 bytes, with no pointer into the payload.

/// First byte after `cmp byte ptr [view + bHasNearClippingPlane], 0; je`, from the function start.
pub(super) const BRANCH_OFF: usize = 0x9B6;
/// Where both versions join again (`test al, al`), from the function start.
const JOIN_OFF: usize = 0xAE1;
/// Game units (cm). The near rectangle's corners are under 18 from the camera (near plane 10, widest
/// field of view at 16:9), so a camera this far outside a box always sees its front faces.
pub(super) const MARGIN: f32 = 30.0;

pub(super) type Branch = [u8; 118];

/// The stock bytes: `NearClippingPlane.PlaneDot(Origin) < -BoxPushOut(NearClippingPlane, Extent)`.
pub(super) const STOCK: Branch = [
    0xf3, 0x41, 0x0f, 0x10, 0xac, 0x24, 0xa4, 0x07, 0x00, 0x00, 0xf3, 0x41, 0x0f, 0x10, 0x94, 0x24,
    0xa0, 0x07, 0x00, 0x00, 0xf3, 0x41, 0x0f, 0x10, 0x9c, 0x24, 0xa8, 0x07, 0x00, 0x00, 0x0f, 0x28,
    0xe5, 0xf3, 0x0f, 0x59, 0x6a, 0x10, 0x0f, 0x28, 0xc2, 0x0f, 0x28, 0xcb, 0xf3, 0x0f, 0x59, 0x62,
    0x04, 0xf3, 0x0f, 0x59, 0x52, 0x0c, 0xf3, 0x0f, 0x59, 0x02, 0xf3, 0x0f, 0x58, 0xe0, 0xf3, 0x0f,
    0x59, 0x5a, 0x14, 0xf3, 0x0f, 0x59, 0x4a, 0x08, 0x41, 0x0f, 0x54, 0xe8, 0xf3, 0x0f, 0x58, 0xe1,
    0xf3, 0x41, 0x0f, 0x5c, 0xa4, 0x24, 0xac, 0x07, 0x00, 0x00, 0x41, 0x0f, 0x54, 0xd0, 0x41, 0x0f,
    0x54, 0xd8, 0xf3, 0x0f, 0x58, 0xea, 0xf3, 0x0f, 0x58, 0xeb, 0x41, 0x0f, 0x57, 0xea, 0x0f, 0x2f,
    0xec, 0xe9, 0xb2, 0x00, 0x00, 0x00,
];

/// `al = any axis of |Origin + PreViewTranslation| - Extent > MARGIN`; `rdx` = bounds, `r12` = view.
/// Writes only `eax` and `xmm0`-`xmm3`, which the stock branch writes too. A box with a broken
/// (NaN or infinite) size compares false and is drawn untested, as stock does.
pub(super) const fn inside_test() -> Branch {
    const CODE: [u8; 55] = [
        0x0f, 0x10, 0x02, // movups xmm0, [rdx]          Origin
        0x0f, 0x10, 0x4a, 0x0c, // movups xmm1, [rdx+0Ch]     BoxExtent
        0x41, 0x0f, 0x10, 0x94, 0x24, 0x84, 0x01, 0x00, 0x00, // movups xmm2, [r12+184h] PreViewTranslation
        0x0f, 0x58, 0xc2, // addps xmm0, xmm2
        0x0f, 0x57, 0xdb, // xorps xmm3, xmm3
        0x0f, 0x5c, 0xd8, // subps xmm3, xmm0
        0x0f, 0x5f, 0xc3, // maxps xmm0, xmm3            |camera to centre|
        0x0f, 0x5c, 0xc1, // subps xmm0, xmm1
        0x0f, 0x10, 0x0d, 0x11, 0x00, 0x00, 0x00, // movups xmm1, [rip+11h]  MARGIN x4, right after CODE
        0x0f, 0xc2, 0xc8, 0x01, // cmpltps xmm1, xmm0
        0x0f, 0x50, 0xc1, // movmskps eax, xmm1
        0xa8, 0x07, // test al, 7
        0x0f, 0x95, 0xc0, // setne al
        0xe9, 0, 0, 0, 0, // jmp JOIN
    ];
    let mut b = [0xCC; 118];
    let mut i = 0;
    while i < CODE.len() {
        b[i] = CODE[i];
        i += 1;
    }
    let jump = ((JOIN_OFF - BRANCH_OFF - CODE.len()) as u32).to_le_bytes();
    let margin = MARGIN.to_le_bytes();
    i = 0;
    while i < 16 {
        if i < 4 {
            b[CODE.len() - 4 + i] = jump[i];
        }
        b[CODE.len() + i] = margin[i % 4];
        i += 1;
    }
    b
}

pub(super) const INSIDE: Branch = inside_test();

#[cfg(all(test, windows, target_arch = "x86_64"))]
mod tests {
    use super::*;
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, PAGE_EXECUTE_READWRITE, VirtualAlloc};

    type Test = unsafe extern "C" fn(view: *const u8, bounds: *const f32) -> u8;

    /// The branch as a function: loads `r12`, `xmm8` (sign clear) and `xmm10` (sign) as the game does.
    fn callable(branch: &Branch) -> Test {
        let mut code = vec![0x41, 0x54, 0x4c, 0x8b, 0xe1]; // push r12; mov r12, rcx
        code.extend([0x48, 0x81, 0xec, 0x20, 0, 0, 0]); // sub rsp, 20h
        code.extend([0x44, 0x0f, 0x11, 0x04, 0x24, 0x44, 0x0f, 0x11, 0x54, 0x24, 0x10]); // spill xmm8, xmm10
        code.extend([0xb8, 0xff, 0xff, 0xff, 0x7f, 0x66, 0x44, 0x0f, 0x6e, 0xc0]); // mov eax, 7fffffffh; movd xmm8, eax
        code.extend([0xb8, 0, 0, 0, 0x80, 0x66, 0x44, 0x0f, 0x6e, 0xd0]); // mov eax, 80000000h; movd xmm10, eax
        let start = code.len();
        code.extend(branch);
        // Stock leaves the flags for a `seta al` three bytes before the join.
        code.resize(start + JOIN_OFF - BRANCH_OFF - 3, 0xCC);
        code.extend([0x0f, 0x97, 0xc0]); // seta al
        code.extend([0x44, 0x0f, 0x10, 0x04, 0x24, 0x44, 0x0f, 0x10, 0x54, 0x24, 0x10]);
        code.extend([0x48, 0x81, 0xc4, 0x20, 0, 0, 0, 0x41, 0x5c, 0xc3]); // add rsp; pop r12; ret
        unsafe {
            let p = VirtualAlloc(std::ptr::null(), code.len(), MEM_COMMIT, PAGE_EXECUTE_READWRITE).cast::<u8>();
            assert!(!p.is_null());
            std::ptr::copy_nonoverlapping(code.as_ptr(), p, code.len());
            game_toolkit::call::transmute_addr(p.addr())
        }
    }

    /// Camera at `eye` looking along unit `dir`, near plane 10 in front of it.
    fn view(eye: [f32; 3], dir: [f32; 3]) -> Vec<u8> {
        let mut v = vec![0u8; 0x800];
        let mut put = |at: usize, x: f32| v[at..at + 4].copy_from_slice(&x.to_le_bytes());
        for i in 0..3 {
            put(0x184 + 4 * i, -eye[i]);
            put(0x7a0 + 4 * i, -dir[i]);
        }
        put(0x7ac, -(0..3).map(|i| dir[i] * (eye[i] + dir[i] * 10.0)).sum::<f32>());
        v
    }

    fn bounds(o: [f32; 3], e: [f32; 3]) -> [f32; 7] {
        [o[0], o[1], o[2], e[0], e[1], e[2], (e[0] * e[0] + e[1] * e[1] + e[2] * e[2]).sqrt()]
    }

    #[test]
    fn a_wide_box_beside_the_player_is_tested_and_one_around_them_is_not() {
        let (stock, inside) = (callable(&STOCK), callable(&INSIDE));
        let v = view([1000.0, -2000.0, 300.0], [1.0, 0.0, 0.0]);
        let ask = |f: Test, b: [f32; 7]| unsafe { f(v.as_ptr(), b.as_ptr()) != 0 };
        let ahead = bounds([9000.0, -2000.0, 300.0], [500.0; 3]);
        let beside = bounds([1000.0, 6000.0, 300.0], [20000.0, 3000.0, 3000.0]);
        let around = bounds([0.0, 0.0, 0.0], [9000.0; 3]);
        assert!(ask(stock, ahead) && ask(inside, ahead));
        assert!(!ask(stock, beside) && ask(inside, beside), "the plants past the player's shoulder");
        assert!(!ask(stock, around) && !ask(inside, around));
        assert!(!ask(inside, bounds([f32::NAN; 3], [1.0; 3])) && !ask(inside, bounds([9e9; 3], [f32::INFINITY; 3])));
    }

    #[test]
    fn a_tested_box_never_holds_any_of_the_near_rectangle() {
        let inside = callable(&INSIDE);
        let mut seed = 1u32;
        let mut rnd = |lo: f32, hi: f32| {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            lo + (hi - lo) * (seed >> 8) as f32 / 16777216.0
        };
        let (mut yes, mut no) = (0, 0);
        for _ in 0..200_000 {
            let eye = [rnd(-3e5, 3e5), rnd(-3e5, 3e5), rnd(-3e4, 3e4)];
            let e = [rnd(0.0, 200.0), rnd(0.0, 200.0), rnd(0.0, 200.0)];
            let o = [eye[0] + rnd(-300.0, 300.0), eye[1] + rnd(-300.0, 300.0), eye[2] + rnd(-300.0, 300.0)];
            let v = view(eye, [1.0, 0.0, 0.0]);
            if unsafe { inside(v.as_ptr(), bounds(o, e).as_ptr()) } == 0 {
                no += 1;
                continue;
            }
            yes += 1;
            // Every point of the near rectangle, whichever way the camera faces, is within 18 of the eye.
            let gap = (0..3).map(|i| ((o[i] - eye[i]).abs() - e[i]).max(0.0).powi(2)).sum::<f32>().sqrt();
            assert!(gap > 18.0, "box {o:?} {e:?} is {gap} from {eye:?}");
        }
        assert!(yes > 10_000 && no > 10_000, "{yes} tested, {no} not");
    }
}
