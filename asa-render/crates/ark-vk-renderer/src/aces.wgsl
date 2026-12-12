// Exact UE 5.8.3 ACES filmic pipeline (Mode B), ported verbatim from
// `combine_lut/aces.rs::film_tonemap` at UE defaults (6500K, tint 0, black clip 0,
// white clip 0.04): sRGB->AP0 -> RRT glow -> RRT red modifier -> AP0->ACEScg ->
// RRT 0.96 desat -> log10 -> chained piecewise-quadratic log splines (8+14 segs)
// -> 0.02084201*(10^y - 0.02) -> blue correction (lum^-0.0189) -> AP1->sRGB ODT.
// Returns linear sRGB; caller encodes sRGB (hardware for *UnormSrgb targets,
// else linear_to_srgb_ch) exactly once. Defaults make white-balance identity.
// Segment selection unrolled (identical breakpoints/coefficients to aces.rs;
// avoids dynamic array indexing in the hot post pass).
fn ue58_spline_stage1(x: f32) -> f32 {
    if (x <= -5.2601776) { return -4.0; }
    if (x >= 4.6738124) { return 4.0; }
    var y = 0.0;
    y = select(y, -4.0 + 0.0 * (x - -5.2601776) + 0.1859704 * (x - -5.2601776) * (x - -5.2601776), x >= -5.2601776 && x < -3.7550275);
    y = select(y, -3.5786884 + 0.5598269 * (x - -3.7550275) + 0.4037789 * (x - -3.7550275) * (x - -3.7550275), x >= -3.7550275 && x < -2.2498775);
    y = select(y, -1.8213133 + 1.7753224 * (x - -2.2498775) + -0.0748505 * (x - -2.2498775) * (x - -2.2498775), x >= -2.2498775 && x < -0.7447275);
    y = select(y, 0.6812412 + 1.55 * (x - -0.7447275) + -0.1858337 * (x - -0.7447275) * (x - -0.7447275), x >= -0.7447275 && x < 1.0614525);
    y = select(y, 2.8745775 + 0.8787017 * (x - 1.0614525) + -0.1921294 * (x - 1.0614525) * (x - 1.0614525), x >= 1.0614525 && x < 1.9657348);
    y = select(y, 3.5120625 + 0.5312232 * (x - 1.9657348) + -0.1931468 * (x - 1.9657348) * (x - 1.9657348), x >= 1.9657348 && x < 2.8676324);
    y = select(y, 3.8340621 + 0.1828259 * (x - 2.8676324) + -0.0501051 * (x - 2.8676324) * (x - 2.8676324), x >= 2.8676324 && x < 3.7752604);
    y = select(y, 3.958724 + 0.0918723 * (x - 3.7752604) + -0.0511224 * (x - 3.7752604) * (x - 3.7752604), x >= 3.7752604 && x < 4.6738124);
    return y;
}

fn ue58_spline_stage2(x: f32) -> f32 {
    if (x <= -2.5406237) { return -1.6989699602127075; }
    if (x >= 3.0024767) { return 1.6812411546707153 + 0.04 * (x - 3.0024767); }
    var y = 0.0;
    y = select(y, -1.69897 + 0.0 * (x - -2.5406237) + 0.5217727 * (x - -2.5406237) * (x - -2.5406237), x >= -2.5406237 && x < -2.0803573);
    y = select(y, -1.5884351 + 0.4803088 * (x - -2.0803573) + 0.0654487 * (x - -2.0803573) * (x - -2.0803573), x >= -2.0803573 && x < -1.6200908);
    y = select(y, -1.3535 + 0.5405565 * (x - -1.6200908) + 0.2726047 * (x - -1.6200908) * (x - -1.6200908), x >= -1.6200908 && x < -1.1598244);
    y = select(y, -1.04695 + 0.7914981 * (x - -1.1598244) + 0.1239113 * (x - -1.1598244) * (x - -1.1598244), x >= -1.1598244 && x < -0.699558);
    y = select(y, -0.6564 + 0.9055625 * (x - -0.699558) + 0.0858646 * (x - -0.699558) * (x - -0.699558), x >= -0.699558 && x < -0.2392916);
    y = select(y, -0.22141 + 0.9846037 * (x - -0.2392916) + -0.0171163 * (x - -0.2392916) * (x - -0.2392916), x >= -0.2392916 && x < 0.2209748);
    y = select(y, 0.228144 + 0.9688476 * (x - 0.2209748) + 0.0338417 * (x - 0.2209748) * (x - 0.2209748), x >= 0.2209748 && x < 0.6812412);
    y = select(y, 0.6812412 + 1.0 * (x - 0.6812412) + -0.194835 * (x - 0.6812412) * (x - 0.6812412), x >= 0.6812412 && x < 1.0128464);
    y = select(y, 0.9914219 + 0.8707834 * (x - 1.0128464) + -0.201689 * (x - 1.0128464) * (x - 1.0128464), x >= 1.0128464 && x < 1.3444514);
    y = select(y, 1.258 + 0.7370213 * (x - 1.3444514) + -0.4769833 * (x - 1.3444514) * (x - 1.3444514), x >= 1.3444514 && x < 1.6760565);
    y = select(y, 1.44995 + 0.4206811 * (x - 1.6760565) + -0.2760046 * (x - 1.6760565) * (x - 1.6760565), x >= 1.6760565 && x < 2.0076616);
    y = select(y, 1.5591 + 0.2376321 * (x - 2.0076616) + -0.1391391 * (x - 2.0076616) * (x - 2.0076616), x >= 2.0076616 && x < 2.3392665);
    y = select(y, 1.6226 + 0.1453536 * (x - 2.3392665) + -0.0922631 * (x - 2.3392665) * (x - 2.3392665), x >= 2.3392665 && x < 2.6708717);
    y = select(y, 1.6606545 + 0.0841638 * (x - 2.6708717) + -0.0665909 * (x - 2.6708717) * (x - 2.6708717), x >= 2.6708717 && x < 3.0024767);
    return y;
}

fn ue58_rrt_glow(c_in: vec3f) -> vec3f {
    let r = c_in.r;
    let g = c_in.g;
    let b = c_in.b;
    let spr = sqrt((b - g) * (b - g) + (g - r) * (g - r) + (r - b) * (r - b));
    let t = r + g + b + 1.75 * spr;
    if (t == 0.0) { return c_in; }
    let avg = t / 3.0;
    let mx = max(r, max(g, b));
    let mn = min(r, min(g, b));
    let sat = (max(mx, 1e-10) - max(mn, 1e-10)) / max(mx, 0.01);
    let u = (sat - 0.4) * 5.0;
    let w = max(1.0 - 0.5 * abs(u), 0.0);
    let sgn = select(select(-1.0, 1.0, u > 0.0), 0.0, u == 0.0);
    let amt0 = 0.025 * (1.0 + sgn * (1.0 - w * w));
    var amt = amt0;
    if (avg > 0.05333333) { amt = amt0 * (0.24 / t - 0.5); }
    if (avg > 0.16) { amt = 0.0; }
    return c_in * (1.0 + amt);
}

fn ue58_rrt_red_modifier(c_in: vec3f) -> vec3f {
    let r = c_in.r;
    let g = c_in.g;
    let b = c_in.b;
    let num = 1.7320507764816284 * (g - b);
    let den = 2.0 * r - g - b;
    var h: f32;
    if (den == 0.0 && num < 0.0) {
        h = -0.6666667461395264;
    } else if (den == 0.0 && num >= 0.0) {
        h = 4.6666669845581055;
    } else {
        let a = atan(num / den);
        var ang = a;
        if (den < 0.0 && num >= 0.0) { ang = a + 3.141592653589793; }
        if (den < 0.0 && num < 0.0) { ang = a - 3.141592653589793; }
        h = ang * 1.6976526975631714 + 2.0;
    }
    let hc = clamp(h, 0.0, 4.0);
    let seg = i32(min(hc, 3.0));
    let t = hc - f32(seg);
    let s1 = select(0.0, 1.0, seg == 1);
    let s2 = select(0.0, 1.0, seg == 2);
    let s3 = select(0.0, 1.0, seg == 3);
    let d338 = s1 * 0.75;
    let d340 = s1 * 0.25;
    let d345 = s1 + 0.5;
    let d346 = -1.5 - d338;
    let d348 = 1.0 - d340;
    let c0 = d345 * s2 + (0.25 - s1);
    let c1 = d346 * s2 + d338;
    let c2 = d338 - d338 * s2;
    let c3 = d348 * s2 + d340;
    let k0 = (-0.25 - c0) * s3 + c0;
    let k1 = (0.75 - c1) * s3 + c1;
    let k2 = (-0.75 - c2) * s3 + c2;
    let k3 = (0.25 - c3) * s3 + c3;
    let hadj = k0 * t * t * t + k1 * t * t + k2 * t + k3;
    let mx = max(r, max(g, b));
    let mn = min(r, min(g, b));
    let sat2 = (max(mx, 1e-10) - max(mn, 1e-10)) / max(mx, 0.01);
    let r3 = r + hadj * 0.18 * sat2 * (0.03 - r);
    return vec3f(max(r3, 0.0), max(g, 0.0), max(b, 0.0));
}

fn ue58_film_tonemap(rgb_in: vec3f) -> vec3f {
    let x = max(rgb_in, vec3f(0.0));
    let ap0_0 = 0.43963298201560974 * x.x + 0.38298869132995605 * x.y + 0.1773783266544342 * x.z;
    let ap0_1 = 0.08977644145488739 * x.x + 0.8134394288063049 * x.y + 0.09678412973880768 * x.z;
    let ap0_2 = 0.017541170120239258 * x.x + 0.11154655367136002 * x.y + 0.8709122538566589 * x.z;
    var ap0_ = vec3f(ap0_0, ap0_1, ap0_2);
    var c = ue58_rrt_red_modifier(ue58_rrt_glow(ap0_));
    let ap1raw_0 = 1.4514392614364624 * c.x + -0.2365107536315918 * c.y + -0.21492856740951538 * c.z;
    let ap1raw_1 = -0.07655377686023712 * c.x + 1.17622971534729 * c.y + -0.09967592358589172 * c.z;
    let ap1raw_2 = 0.008316148072481155 * c.x + -0.006032449658960104 * c.y + 0.9977163076400757 * c.z;
    var ap1raw_ = vec3f(ap1raw_0, ap1raw_1, ap1raw_2);
    let ap1_sat_in = max(ap1raw_, vec3f(0.0));
    let cs_0 = 0.970889151096344 * ap1_sat_in.x + 0.02696327120065689 * ap1_sat_in.y + 0.0021475807297974825 * ap1_sat_in.z;
    let cs_1 = 0.010889148339629173 * ap1_sat_in.x + 0.9869632720947266 * ap1_sat_in.y + 0.0021475807297974825 * ap1_sat_in.z;
    let cs_2 = 0.010889148339629173 * ap1_sat_in.x + 0.02696327120065689 * ap1_sat_in.y + 0.96214759349823 * ap1_sat_in.z;
    var cs_ = vec3f(cs_0, cs_1, cs_2);
    let lg = (log2(max(cs_, vec3f(1.1754943508222875e-38))) * 0.3010299956639812);
    let v = vec3f(
        exp2(ue58_spline_stage2(ue58_spline_stage1(lg.r)) * 3.321928094887362),
        exp2(ue58_spline_stage2(ue58_spline_stage1(lg.g)) * 3.321928094887362),
        exp2(ue58_spline_stage2(ue58_spline_stage1(lg.b)) * 3.321928094887362),
    );
    let out_pre = v * 0.020842017605900764 - vec3f(0.0004168403393123299);
    let lum = max(
        v.r * 0.005673795938491821 + v.g * 0.014049223624169827 + v.b * 0.001118997810408473 - 0.0004168403393123299,
        1e-10,
    );
    let f = pow(lum, -0.018899977207183838);
    let scaled = out_pre * f;
    let srgb_0 = 1.6047533750534058 * scaled.x + -0.531080961227417 * scaled.y + -0.07367248833179474 * scaled.z;
    let srgb_1 = -0.10208246111869812 * scaled.x + 1.108134150505066 * scaled.y + -0.006051670294255018 * scaled.z;
    let srgb_2 = -0.003267111722379923 * scaled.x + -0.07275542616844177 * scaled.y + 1.0760225057601929 * scaled.z;
    var srgb_ = vec3f(srgb_0, srgb_1, srgb_2);
    return clamp(srgb_, vec3f(0.0), vec3f(1.0));
}

