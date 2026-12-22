// OpenARK Mod Studio V6 WGSL Shaders:
// - GPU 8-bone linear-blend vertex skinning (static rest-pose VBs, zero CPU skin loops!)
// - 2048x2048 PCF directional sun shadows (static + skinned + alpha-tested cutout)
// - Full PBR GGX + exact ARK creature colorization + normal maps + dual-scale sand & wet shoreline
// - Animated tropical ocean (multi-octave wave normals, depth absorption, shoreline foam, sun glints)
// - Pre-baked GPU carved-relief rune shader (bevel normal embossing, counter-rotation, spark reveal lip)
// - Sculpted 3D monolith blades, floating halo ring, fractured rock slabs, spiralling additive ribbons
// - Atmospheric Southern Islet sky dome + crisp cumulus clouds + distant haze
// - Soft radial billboarded particles + tight HDR bloom + ACES filmic tonemap + cached ark-ui overlay

struct GlobalUniform {
    view_proj: mat4x4<f32>,
    light_vp: mat4x4<f32>,
    cam_pos: vec4<f32>,        // xyz, w=time_s
    sun_dir: vec4<f32>,        // xyz normalized toward sun, w=sun_intensity
    sun_color: vec4<f32>,      // rgb, w=exposure
    fog_color: vec4<f32>,      // rgb, w=fog_density
    sky_zenith: vec4<f32>,     // rgb, w=ambient_scale
    sky_horizon: vec4<f32>,    // rgb, w=spot_kind (0=beach,1=jungle,2=redwood,3=cave)
    point_pos: vec4<f32>,      // xyz world pos, w=radius_uu
    point_color: vec4<f32>,    // rgb, w=intensity
    screen: vec4<f32>,         // w, h, inv_w, inv_h
};

@group(0) @binding(0) var<uniform> g: GlobalUniform;
@group(0) @binding(1) var shadow_tex: texture_depth_2d;
@group(0) @binding(2) var shadow_samp: sampler_comparison;
@group(0) @binding(3) var lin_samp: sampler;

struct MatUniform {
    model: mat4x4<f32>,
    c0: vec4<f32>,
    c1: vec4<f32>,
    c2: vec4<f32>,
    c3: vec4<f32>,
    c4: vec4<f32>,
    c5: vec4<f32>,
    tint_alpha: vec4<f32>,     // rgb tint, w=alpha_cutout (0/1)
    emissive_mask: vec4<f32>,  // rgb emissive, w=has_mask (0/1)
    flags: vec4<f32>,          // x=has_normal, y=has_surface_l, z=has_roughness, w=metallic
    params: vec4<f32>,         // x=spec_strength, y=base_roughness, z=mode, w=opacity
    extra: vec4<f32>,          // rune/wind params: x=reveal_01, y=spin_rad, z=pulse, w=wind_sway
};

@group(1) @binding(0) var<uniform> mat: MatUniform;
@group(1) @binding(1) var tex_diffuse: texture_2d<f32>;
@group(1) @binding(2) var tex_mask: texture_2d<f32>;
@group(1) @binding(3) var tex_normal: texture_2d<f32>;
@group(1) @binding(4) var tex_surface: texture_2d<f32>;

struct BoneUniform {
    mats: array<mat4x4<f32>, 192>,
};
@group(2) @binding(0) var<uniform> bones: BoneUniform;

struct VsIn {
    @location(0) pos: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) tangent: vec4<f32>,
    @location(3) uv: vec2<f32>,
};

struct VsSkinnedIn {
    @location(0) pos: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) tangent: vec4<f32>,
    @location(3) uv: vec2<f32>,
    @location(4) j0: vec4<u32>,
    @location(5) w0: vec4<f32>,
    @location(6) j1: vec4<u32>,
    @location(7) w1: vec4<f32>,
};

struct VsOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) world_pos: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) tangent: vec4<f32>,
    @location(3) uv: vec2<f32>,
    @location(4) light_clip: vec4<f32>,
};

fn skin_pos(p: vec3<f32>, j0: vec4<u32>, w0: vec4<f32>, j1: vec4<u32>, w1: vec4<f32>) -> vec3<f32> {
    let p4 = vec4<f32>(p, 1.0);
    var acc = vec3<f32>(0.0);
    let tw = w0.x + w0.y + w0.z + w0.w + w1.x + w1.y + w1.z + w1.w;
    if tw < 1e-4 {
        return p;
    }
    acc += (bones.mats[j0.x] * p4).xyz * w0.x;
    acc += (bones.mats[j0.y] * p4).xyz * w0.y;
    acc += (bones.mats[j0.z] * p4).xyz * w0.z;
    acc += (bones.mats[j0.w] * p4).xyz * w0.w;
    acc += (bones.mats[j1.x] * p4).xyz * w1.x;
    acc += (bones.mats[j1.y] * p4).xyz * w1.y;
    acc += (bones.mats[j1.z] * p4).xyz * w1.z;
    acc += (bones.mats[j1.w] * p4).xyz * w1.w;
    return acc / tw;
}

fn skin_dir(v: vec3<f32>, j0: vec4<u32>, w0: vec4<f32>, j1: vec4<u32>, w1: vec4<f32>) -> vec3<f32> {
    let v4 = vec4<f32>(v, 0.0);
    var acc = vec3<f32>(0.0);
    let tw = w0.x + w0.y + w0.z + w0.w + w1.x + w1.y + w1.z + w1.w;
    if tw < 1e-4 {
        return v;
    }
    acc += (bones.mats[j0.x] * v4).xyz * w0.x;
    acc += (bones.mats[j0.y] * v4).xyz * w0.y;
    acc += (bones.mats[j0.z] * v4).xyz * w0.z;
    acc += (bones.mats[j0.w] * v4).xyz * w0.w;
    acc += (bones.mats[j1.x] * v4).xyz * w1.x;
    acc += (bones.mats[j1.y] * v4).xyz * w1.y;
    acc += (bones.mats[j1.z] * v4).xyz * w1.z;
    acc += (bones.mats[j1.w] * v4).xyz * w1.w;
    return normalize(acc);
}

@vertex
fn vs_shadow(in: VsIn) -> @builtin(position) vec4<f32> {
    let wp = (mat.model * vec4<f32>(in.pos, 1.0)).xyz;
    return g.light_vp * vec4<f32>(wp, 1.0);
}

@vertex
fn vs_shadow_skinned(in: VsSkinnedIn) -> @builtin(position) vec4<f32> {
    let wp = skin_pos(in.pos, in.j0, in.w0, in.j1, in.w1);
    return g.light_vp * vec4<f32>(wp, 1.0);
}

@vertex
fn vs_main(in: VsIn) -> VsOut {
    var out: VsOut;
    var lp = in.pos;
    // Gentle tropical ocean-breeze sway on palm frond tips (mat.extra.w > 0).
    if mat.extra.w > 0.001 {
        let sway = sin(g.cam_pos.w * 1.45 + lp.x * 0.015 + lp.y * 0.012) * mat.extra.w * (1.0 - in.uv.y);
        lp.x += sway;
        lp.y += sway * 0.65;
        lp.z += cos(g.cam_pos.w * 1.85 + lp.x * 0.02) * mat.extra.w * 0.35 * (1.0 - in.uv.y);
    }
    let wp = (mat.model * vec4<f32>(lp, 1.0)).xyz;
    let wn = normalize((mat.model * vec4<f32>(in.normal, 0.0)).xyz);
    let wt = normalize((mat.model * vec4<f32>(in.tangent.xyz, 0.0)).xyz);
    out.world_pos = wp;
    out.clip = g.view_proj * vec4<f32>(wp, 1.0);
    out.normal = wn;
    out.tangent = vec4<f32>(wt, in.tangent.w);
    out.uv = in.uv;
    out.light_clip = g.light_vp * vec4<f32>(wp, 1.0);
    return out;
}

@vertex
fn vs_skinned(in: VsSkinnedIn) -> VsOut {
    var out: VsOut;
    let wp = skin_pos(in.pos, in.j0, in.w0, in.j1, in.w1);
    let wn = skin_dir(in.normal, in.j0, in.w0, in.j1, in.w1);
    let wt = skin_dir(in.tangent.xyz, in.j0, in.w0, in.j1, in.w1);
    out.world_pos = wp;
    out.clip = g.view_proj * vec4<f32>(wp, 1.0);
    out.normal = wn;
    out.tangent = vec4<f32>(wt, in.tangent.w);
    out.uv = in.uv;
    out.light_clip = g.light_vp * vec4<f32>(wp, 1.0);
    return out;
}

// ARK's exact creature master material colorization shader.
fn ark_colorize(diffuse: vec3<f32>, mask: vec3<f32>) -> vec3<f32> {
    let r = mask.r;
    let gr = mask.g;
    let b = mask.b;
    let w0 = clamp(r - gr - b, 0.0, 1.0);
    let w1 = clamp(gr - r - b, 0.0, 1.0);
    let w2 = clamp(b - r - gr, 0.0, 1.0);
    let w3 = min(gr, r);
    let w4 = min(b, gr);
    let w5 = min(b, r);
    let paint = w0 * mat.c0.rgb + w1 * mat.c1.rgb + w2 * mat.c2.rgb
              + w3 * mat.c3.rgb + w4 * mat.c4.rgb + w5 * mat.c5.rgb;
    let lit = paint * diffuse;
    let avg = (lit.r + lit.g + lit.b) / 3.0;
    let white = min(b, min(gr, r));
    let claimed = clamp(white + max(r, max(gr, b)), 0.0, 1.0);
    let boosted = clamp((lit - vec3<f32>(avg)) * 1.2 + vec3<f32>(avg), vec3<f32>(0.0), vec3<f32>(1.0));
    return diffuse * (1.0 - claimed) + boosted * claimed;
}

fn sample_shadow(light_clip: vec4<f32>, ndl: f32) -> f32 {
    let proj = light_clip.xyz / max(light_clip.w, 1e-5);
    let uv = vec2<f32>(proj.x * 0.5 + 0.5, 0.5 - proj.y * 0.5);
    if uv.x <= 0.01 || uv.x >= 0.99 || uv.y <= 0.01 || uv.y >= 0.99 || proj.z <= 0.0 || proj.z >= 1.0 {
        return 1.0;
    }
    let bias = max(0.0014 * (1.0 - ndl), 0.00045);
    let texel = 1.0 / 2048.0;
    var sum = 0.0;
    for (var y = -1; y <= 1; y = y + 1) {
        for (var x = -1; x <= 1; x = x + 1) {
            sum = sum + textureSampleCompare(
                shadow_tex,
                shadow_samp,
                uv + vec2<f32>(f32(x), f32(y)) * texel,
                proj.z - bias,
            );
        }
    }
    return sum / 9.0;
}

fn rot2(p: vec2<f32>, a: f32) -> vec2<f32> {
    let s = sin(a);
    let c = cos(a);
    return vec2<f32>(p.x * c - p.y * s, p.x * s + p.y * c);
}

fn hash2(p: vec2<f32>) -> f32 {
    return fract(sin(dot(p, vec2<f32>(127.1, 311.7))) * 43758.5453123);
}

fn vnoise(p: vec2<f32>) -> f32 {
    let i = floor(p);
    let f = fract(p);
    let u = f * f * (3.0 - 2.0 * f);
    return mix(
        mix(hash2(i), hash2(i + vec2<f32>(1.0, 0.0)), u.x),
        mix(hash2(i + vec2<f32>(0.0, 1.0)), hash2(i + vec2<f32>(1.0, 1.0)), u.x),
        u.y,
    );
}

fn fbm(p: vec2<f32>) -> f32 {
    var v = 0.0;
    var a = 0.5;
    var q = p;
    for (var i = 0; i < 4; i = i + 1) {
        v = v + a * vnoise(q);
        q = q * 2.03 + vec2<f32>(13.1, 7.7);
        a = a * 0.5;
    }
    return v;
}

fn eval_pbr(
    albedo: vec3<f32>,
    N: vec3<f32>,
    world_pos: vec3<f32>,
    light_clip: vec4<f32>,
    spec_in: f32,
    rough_in: f32,
    metallic: f32,
    emissive: vec3<f32>,
) -> vec3<f32> {
    let to_eye = normalize(g.cam_pos.xyz - world_pos);
    let sun_dir = normalize(g.sun_dir.xyz);
    let ndl = max(dot(N, sun_dir), 0.0);
    let shadow = sample_shadow(light_clip, ndl);

    let sky_f = N.z * 0.5 + 0.5;
    let ground_bounce = select(vec3<f32>(0.14, 0.10, 0.055), vec3<f32>(0.06, 0.07, 0.09), g.sky_horizon.w > 2.5);
    let ambient = mix(ground_bounce, g.sky_zenith.rgb, sky_f) * g.sky_zenith.w;

    let H = normalize(sun_dir + to_eye);
    let a = rough_in * rough_in;
    let a2 = max(a * a, 0.002);
    let ndh = max(dot(N, H), 0.0);
    let denom = ndh * ndh * (a2 - 1.0) + 1.0;
    let D = a2 / max(3.14159265 * denom * denom, 1e-5);
    let f0 = mix(vec3<f32>(0.04), albedo, metallic);
    let F = f0 + (vec3<f32>(1.0) - f0) * pow(1.0 - max(dot(to_eye, H), 0.0), 5.0);
    let kD = (vec3<f32>(1.0) - F) * (1.0 - metallic);
    let sun_col = g.sun_color.rgb * g.sun_dir.w;
    var color = (kD * albedo * (ambient + sun_col * ndl * shadow))
              + sun_col * F * (D * ndl * shadow * spec_in * 0.72);

    // Dynamic carved-rune golden bounce light illuminating Dodo feathers, monoliths, and boots.
    let pl_vec = g.point_pos.xyz - world_pos;
    let pl_dist = length(pl_vec);
    let pl_rad = max(g.point_pos.w, 1.0);
    if pl_dist < pl_rad && g.point_color.w > 0.001 {
        let L = pl_vec / max(pl_dist, 1e-4);
        let att = pow(clamp(1.0 - pl_dist / pl_rad, 0.0, 1.0), 2.0) / (1.0 + 0.00006 * pl_dist * pl_dist);
        let p_ndl = max(dot(N, L), 0.0);
        let pH = normalize(L + to_eye);
        let p_spec = pow(max(dot(N, pH), 0.0), mix(52.0, 6.0, rough_in)) * spec_in * 0.75;
        color += g.point_color.rgb * g.point_color.w * att * (albedo * p_ndl * 1.55 + vec3<f32>(p_spec));
    }

    // Soft cool sky Fresnel rim for crisp UE4 figure-ground separation.
    let rim = pow(1.0 - max(dot(N, to_eye), 0.0), 3.2) * max(N.z * 0.5 + 0.5, 0.12);
    color += g.sky_horizon.rgb * rim * 0.14;
    color += emissive;

    // Subtle aerial perspective haze.
    let dist = length(g.cam_pos.xyz - world_pos);
    let fog = 1.0 - exp(-dist * g.fog_color.w);
    return mix(color, g.fog_color.rgb, clamp(fog, 0.0, 0.88));
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let mode = mat.params.z;

    // mode 1: translucent decal / contact AO / scorch
    if mode > 0.5 && mode < 1.5 {
        let s = textureSample(tex_diffuse, lin_samp, in.uv);
        let alpha = s.a * mat.params.w;
        if alpha < 0.004 { discard; }
        return vec4<f32>(s.rgb * mat.tint_alpha.rgb + mat.emissive_mask.rgb, alpha);
    }

    // mode 2: additive curved 3D energy ribbon / halo fin / beacon ring
    if mode > 1.5 && mode < 2.5 {
        let s = textureSample(tex_diffuse, lin_samp, vec2<f32>(in.uv.x * 1.5 - g.cam_pos.w * 0.9, in.uv.y));
        // Soft tapered edges across ribbon width (uv.y = 0..1) and ends (extra.x = end fade)
        let edge_v = sin(clamp(in.uv.y, 0.0, 1.0) * 3.14159265);
        let streak = 0.55 + 0.45 * sin(in.uv.x * 16.0 - g.cam_pos.w * 5.2);
        let core = pow(edge_v, 1.35) * mix(0.65, 1.0, s.r);
        let a = core * streak * mat.params.w;
        if a < 0.005 { discard; }
        return vec4<f32>(mat.tint_alpha.rgb * (0.9 + 0.9 * pow(edge_v, 2.2)) * a, a);
    }

    // mode 4: radial charred ground scorch decal melting straight into beach sand
    if mode > 3.5 && mode < 4.5 {
        let s = textureSample(tex_diffuse, lin_samp, in.uv);
        let d = length(in.uv * 2.0 - vec2<f32>(1.0));
        let radial = smoothstep(0.95, 0.24, d);
        let lum = dot(s.rgb, vec3<f32>(0.299, 0.587, 0.114));
        let burn = clamp((1.0 - lum) * 1.2 + 0.20, 0.0, 1.0);
        let alpha = s.a * radial * burn * mat.params.w;
        if alpha < 0.004 { discard; }
        return vec4<f32>(s.rgb * mat.tint_alpha.rgb, alpha);
    }

    // mode 5: solid sculpted monolith / shard with glowing molten gold cracks
    if mode > 4.5 && mode < 5.5 {
        let s = textureSample(tex_diffuse, lin_samp, in.uv);
        let to_eye = normalize(g.cam_pos.xyz - in.world_pos);
        var N = normalize(in.normal);
        if dot(N, to_eye) < -0.1 { N = -N; }
        let seam = smoothstep(0.68, 0.96, abs(in.uv.x * 2.0 - 1.0)) + smoothstep(0.82, 0.98, in.uv.y);
        let em = mat.emissive_mask.rgb * clamp(seam, 0.0, 1.2) * (0.75 + 0.45 * mat.extra.z);
        return vec4<f32>(eval_pbr(s.rgb * mat.tint_alpha.rgb, N, in.world_pos, in.light_clip, mat.params.x, mat.params.y, mat.flags.w, em), 1.0);
    }

    // mode 7: GPU carved-relief ground rune shader (0 ms CPU per frame!)
    // Samples pre-baked `tex_diffuse` (base strokes) + `tex_mask` (glow strokes) with
    // counter-rotation, progressive radial/angular ignition sweep + hot spark lip,
    // and finite-difference bevel bump lighting etched INTO the sand!
    if mode > 6.5 && mode < 7.5 {
        let centered = in.uv * 2.0 - vec2<f32>(1.0);
        let r = length(centered);
        if r > 0.99 { discard; }
        let ang = atan2(centered.y, centered.x); // -pi..pi
        let ang01 = fract((ang + 3.14159265) / 6.2831853);
        let r_uv = rot2(in.uv - vec2<f32>(0.5), mat.extra.y) + vec2<f32>(0.5);

        let base_s = textureSample(tex_diffuse, lin_samp, r_uv);
        let glow_s = textureSample(tex_mask, lin_samp, r_uv);

        let reveal = clamp(mat.extra.x, 0.0, 1.0);
        // Outer rings burn radially in an energetic sweep; center emblem emerges smoothly.
        let sweep = select(ang01, fract(ang01 * 2.0), r < 0.56);
        let is_emblem = smoothstep(0.32, 0.14, r);
        let draw_mask = mix(
            smoothstep(reveal + 0.04, reveal - 0.03, sweep * 0.85 + r * 0.15),
            smoothstep(0.28, 0.72, reveal),
            is_emblem,
        );
        // Hot molten lip right along the leading carving edge!
        let lip = (1.0 - is_emblem) * exp(-pow((sweep * 0.85 + r * 0.15 - reveal) / 0.038, 2.0)) * step(0.02, reveal) * step(reveal, 0.98);

        // Finite-difference carved bevel normal from stroke alpha.
        let e = 1.0 / 512.0;
        let ax = textureSample(tex_diffuse, lin_samp, r_uv + vec2<f32>(e, 0.0)).a
               + textureSample(tex_mask, lin_samp, r_uv + vec2<f32>(e, 0.0)).a
               - textureSample(tex_diffuse, lin_samp, r_uv - vec2<f32>(e, 0.0)).a
               - textureSample(tex_mask, lin_samp, r_uv - vec2<f32>(e, 0.0)).a;
        let ay = textureSample(tex_diffuse, lin_samp, r_uv + vec2<f32>(0.0, e)).a
               + textureSample(tex_mask, lin_samp, r_uv + vec2<f32>(0.0, e)).a
               - textureSample(tex_diffuse, lin_samp, r_uv - vec2<f32>(0.0, e)).a
               - textureSample(tex_mask, lin_samp, r_uv - vec2<f32>(0.0, e)).a;
        let bevel_n = normalize(vec3<f32>(-ax * 2.2, -ay * 2.2, 1.0));
        let bevel_lit = max(dot(bevel_n, normalize(g.sun_dir.xyz)), 0.15);

        // Recessed shadow groove right around bright carved strokes makes the rune sit IN the sand.
        let stroke_a = max(base_s.a, glow_s.a) * draw_mask * mat.params.w;
        let groove_a = clamp(base_s.a * 1.15, 0.0, 1.0) * draw_mask * mat.params.w;
        if stroke_a < 0.006 && lip < 0.01 { discard; }

        let pulse = 0.85 + 0.35 * sin(g.cam_pos.w * 3.4 - r * 7.5) * mat.extra.z;
        let stone = base_s.rgb * bevel_lit * 0.92;
        let gold_glow = glow_s.rgb * mat.tint_alpha.rgb * (0.95 + 0.65 * mat.extra.z) * pulse;
        let spark_lip = vec3<f32>(1.8, 1.15, 0.38) * lip * max(base_s.a, glow_s.a) * 1.6;
        let col = mix(stone, gold_glow, clamp(glow_s.a * 1.25, 0.0, 1.0)) + spark_lip;
        return vec4<f32>(col, max(groove_a * 0.92, glow_s.a * draw_mask * mat.params.w * 0.98));
    }

    // Standard mipmapped PBR + dual-scale sand/wet-shoreline (mode 6)
    let diff_s = textureSample(tex_diffuse, lin_samp, in.uv);
    if mat.tint_alpha.w > 0.5 && diff_s.a < 0.333 {
        discard;
    }

    var albedo = diff_s.rgb;
    if mode > 5.5 && mode < 6.5 {
        // Dual-scale macro sand break-up completely eliminates flat repetitive tiling!
        let macro_uv = rot2(in.uv * 0.23, 0.68) + vec2<f32>(0.37, 0.19);
        let macro_s = textureSample(tex_diffuse, lin_samp, macro_uv).rgb;
        let sand_patch = fbm(in.world_pos.xy * 0.0032);
        albedo = mix(albedo, macro_s * 0.92, 0.38 + 0.22 * sand_patch);
        albedo *= 0.88 + 0.24 * sand_patch;
    }
    if mat.emissive_mask.w > 0.5 {
        let mask_s = textureSample(tex_mask, lin_samp, in.uv).rgb;
        albedo = ark_colorize(albedo, mask_s);
    }
    albedo = albedo * mat.tint_alpha.rgb;

    let to_eye = normalize(g.cam_pos.xyz - in.world_pos);
    var N = normalize(in.normal);
    if dot(N, to_eye) < -0.15 {
        N = -N;
    }
    if mat.flags.x > 0.5 {
        let ns = textureSample(tex_normal, lin_samp, in.uv).rgb;
        let xy = ns.xy * 2.0 - vec2<f32>(1.0);
        let z = sqrt(max(1.0 - dot(xy, xy), 0.0));
        let T = normalize(in.tangent.xyz - N * dot(in.tangent.xyz, N));
        let B = cross(N, T) * in.tangent.w;
        N = normalize(T * xy.x + B * xy.y + N * z);
    }

    var spec = mat.params.x;
    var rough = mat.params.y;
    if mat.flags.y > 0.5 {
        let s = textureSample(tex_surface, lin_samp, in.uv);
        spec = s.r * 0.60;
        rough = clamp(s.b, 0.34, 0.94);
    } else if mat.flags.z > 0.5 {
        let r = textureSample(tex_surface, lin_samp, in.uv).r;
        rough = clamp(r, 0.28, 0.95);
    }

    // Wet shoreline sand band where the ocean laps the beach!
    if mode > 5.5 && mode < 6.5 && g.sky_horizon.w < 0.5 {
        let tide = sin(g.cam_pos.w * 1.15 + in.world_pos.x * 0.004) * 3.2;
        let wet = smoothstep(14.0 + tide, -2.0 + tide, in.world_pos.z);
        albedo = mix(albedo, albedo * vec3<f32>(0.54, 0.49, 0.44), wet * 0.85);
        rough = mix(rough, 0.14, wet);
        spec = mix(spec, 0.78, wet);
    }

    return vec4<f32>(eval_pbr(albedo, N, in.world_pos, in.light_clip, spec, rough, mat.flags.w, mat.emissive_mask.rgb), 1.0);
}

// ---------------------------------------------------------------------------
// Real animated tropical ocean (waves, depth absorption, shoreline foam, glints)
// ---------------------------------------------------------------------------
fn terrain_h_approx(p: vec2<f32>) -> f32 {
    let shore_y = 285.0 + sin(p.x * 0.0018) * 75.0 + cos(p.x * 0.0009) * 45.0;
    let d = p.y - shore_y;
    if d <= 0.0 {
        return max(0.0, -d * 0.04);
    }
    return -d * 0.145 - 0.00004 * d * d;
}

fn fbm2(p: vec2<f32>) -> f32 {
    return vnoise(p) * 0.65 + vnoise(p * 2.07 + vec2<f32>(13.1, 7.7)) * 0.35;
}

@fragment
fn fs_ocean(in: VsOut) -> @location(0) vec4<f32> {
    let p = in.world_pos.xy;
    let t = g.cam_pos.w;
    let depth = max(-4.0 - terrain_h_approx(p), 0.0);

    let e = 14.0;
    let w = fbm2(p * 0.0055 + vec2<f32>(t * 0.16, -t * 0.11)) * 0.65
          + fbm2(p * 0.0135 - vec2<f32>(t * 0.24, t * 0.18)) * 0.35;
    let wx = fbm2((p + vec2<f32>(e, 0.0)) * 0.0055 + vec2<f32>(t * 0.16, -t * 0.11)) * 0.65
           + fbm2((p + vec2<f32>(e, 0.0)) * 0.0135 - vec2<f32>(t * 0.24, t * 0.18)) * 0.35;
    let wy = fbm2((p + vec2<f32>(0.0, e)) * 0.0055 + vec2<f32>(t * 0.16, -t * 0.11)) * 0.65
           + fbm2((p + vec2<f32>(0.0, e)) * 0.0135 - vec2<f32>(t * 0.24, t * 0.18)) * 0.35;
    let N = normalize(vec3<f32>((w - wx) * 2.8, (w - wy) * 2.8, 1.0));

    let to_eye = normalize(g.cam_pos.xyz - in.world_pos);
    let sun_dir = normalize(g.sun_dir.xyz);
    let fresnel = 0.04 + 0.96 * pow(1.0 - max(dot(N, to_eye), 0.0), 4.0);

    let shallow = vec3<f32>(0.08, 0.44, 0.46);
    let deep = vec3<f32>(0.015, 0.12, 0.26);
    let water_body = mix(shallow, deep, 1.0 - exp(-depth * 0.022));

    let refl = reflect(-to_eye, N);
    let sky_r = mix(g.sky_horizon.rgb, g.sky_zenith.rgb, clamp(refl.z, 0.0, 1.0));
    var col = mix(water_body, sky_r * 0.95, clamp(fresnel * 0.92, 0.08, 0.92));

    // Crisp sun-path glitter specular.
    let H = normalize(sun_dir + to_eye);
    let glint = pow(max(dot(N, H), 0.0), 220.0) * 5.5 + pow(max(dot(N, H), 0.0), 32.0) * 0.22;
    col += g.sun_color.rgb * glint;

    // Animated frothy white shoreline foam lapping onto the wet sand!
    let wave_lap = sin(t * 1.45 - depth * 0.26 + fbm(p * 0.015) * 4.5);
    let shore_foam = smoothstep(22.0, 0.0, depth) * smoothstep(-0.35, 0.65, wave_lap + (1.0 - depth / 22.0) * 0.75);
    let foam_noise = smoothstep(0.32, 0.78, fbm(p * 0.032 + vec2<f32>(t * 0.1, 0.0)));
    let foam = clamp(shore_foam * (0.45 + 0.55 * foam_noise), 0.0, 0.92);
    col = mix(col, vec3<f32>(0.90, 0.94, 0.96), foam);

    // Distance atmospheric horizon blend.
    let dist = length(g.cam_pos.xyz - in.world_pos);
    let fog = 1.0 - exp(-dist * 0.00018);
    col = mix(col, g.sky_horizon.rgb * 0.96, clamp(fog, 0.0, 0.92));

    let alpha = smoothstep(0.0, 2.2, depth + 0.4);
    return vec4<f32>(col, alpha);
}

// ---------------------------------------------------------------------------
// Sky dome (full-screen triangle)
// ---------------------------------------------------------------------------
struct SkyOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) ndc: vec2<f32>,
};

@vertex
fn vs_fullscreen(@builtin(vertex_index) vid: u32) -> SkyOut {
    var pos = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -3.0),
        vec2<f32>(-1.0, 1.0),
        vec2<f32>(3.0, 1.0),
    );
    var out: SkyOut;
    out.clip = vec4<f32>(pos[vid], 0.9999, 1.0);
    out.ndc = pos[vid];
    return out;
}

struct SkyUniform {
    inv_vp: mat4x4<f32>,
};
@group(1) @binding(0) var<uniform> sky_u: SkyUniform;

@fragment
fn fs_sky(in: SkyOut) -> @location(0) vec4<f32> {
    let p_far = sky_u.inv_vp * vec4<f32>(in.ndc, 1.0, 1.0);
    let dir = normalize(p_far.xyz / p_far.w - g.cam_pos.xyz);
    let up = clamp(dir.z, 0.0, 1.0);
    var col = mix(g.sky_horizon.rgb, g.sky_zenith.rgb, pow(up, 0.46));

    if g.sky_horizon.w < 0.5 {
        if dir.z < 0.0 {
            let ocean = vec3<f32>(0.03, 0.22, 0.36);
            col = mix(g.sky_horizon.rgb * 0.85, ocean, clamp(-dir.z * 9.0, 0.0, 1.0));
        } else {
            let uv = dir.xy / max(dir.z + 0.06, 0.06) * 2.15 + vec2<f32>(g.cam_pos.w * 0.008, 0.0);
            let c = smoothstep(0.42, 0.74, fbm(uv));
            let sun_glow = max(dot(dir, normalize(g.sun_dir.xyz)), 0.0);
            let cloud_col = mix(vec3<f32>(0.84, 0.90, 0.98), vec3<f32>(1.42, 1.36, 1.24), sun_glow);
            col = mix(col, cloud_col, c * smoothstep(0.0, 0.06, dir.z) * 0.92);
        }
    }

    let sdot = max(dot(dir, normalize(g.sun_dir.xyz)), 0.0);
    col += g.sun_color.rgb * (pow(sdot, 18.0) * 0.28 + pow(sdot, 360.0) * 4.5);
    return vec4<f32>(col, 1.0);
}

// ---------------------------------------------------------------------------
// Particles (billboarded quads with radial soft edges)
// ---------------------------------------------------------------------------
struct PIn {
    @location(0) pos: vec3<f32>,
    @location(1) uv: vec2<f32>,
    @location(2) color: vec4<f32>,
    @location(3) local_uv: vec2<f32>,
    @location(4) soft_edge: f32,
};

struct POut {
    @builtin(position) clip: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) color: vec4<f32>,
    @location(2) local_uv: vec2<f32>,
    @location(3) soft_edge: f32,
};

@group(1) @binding(0) var p_tex: texture_2d<f32>;

@vertex
fn vs_particle(in: PIn) -> POut {
    var out: POut;
    out.clip = g.view_proj * vec4<f32>(in.pos, 1.0);
    out.uv = in.uv;
    out.color = in.color;
    out.local_uv = in.local_uv;
    out.soft_edge = in.soft_edge;
    return out;
}

@fragment
fn fs_particle(in: POut) -> @location(0) vec4<f32> {
    let s = textureSample(p_tex, lin_samp, in.uv);
    let d = length(in.local_uv * 2.0 - vec2<f32>(1.0));
    let radial = mix(1.0, smoothstep(1.0, 0.14, d) * smoothstep(1.0, 0.35, d), in.soft_edge);
    let col = s.rgb * in.color.rgb * radial;
    let a = s.a * in.color.a * radial;
    if a < 0.005 { discard; }
    return vec4<f32>(col, a);
}

// ---------------------------------------------------------------------------
// Post-process: ACES filmic tonemap + crisp HDR bloom + cached ark-ui overlay
// ---------------------------------------------------------------------------
@group(0) @binding(0) var hdr_tex: texture_2d<f32>;
@group(0) @binding(1) var ui_tex: texture_2d<f32>;
@group(0) @binding(2) var post_samp: sampler;

struct PostUniform {
    params: vec4<f32>, // x=exposure, y=bloom_strength, z=inv_w, w=inv_h
};
@group(0) @binding(3) var<uniform> post_u: PostUniform;

fn aces_tonemap(x: vec3<f32>) -> vec3<f32> {
    return clamp((x * (2.51 * x + 0.03)) / (x * (2.43 * x + 0.59) + 0.14), vec3<f32>(0.0), vec3<f32>(1.0));
}

fn linear_to_srgb(c: vec3<f32>) -> vec3<f32> {
    let lo = c * 12.92;
    let hi = 1.055 * pow(max(c, vec3<f32>(0.0)), vec3<f32>(1.0 / 2.4)) - vec3<f32>(0.055);
    return select(hi, lo, c <= vec3<f32>(0.0031308));
}

@fragment
fn fs_post(in: SkyOut) -> @location(0) vec4<f32> {
    let uv = vec2<f32>(in.ndc.x * 0.5 + 0.5, 0.5 - in.ndc.y * 0.5);
    let base = textureSample(hdr_tex, post_samp, uv).rgb;

    let step = vec2<f32>(post_u.params.z, post_u.params.w) * 4.0;
    var bloom = vec3<f32>(0.0);
    var offsets = array<vec2<f32>, 8>(
        vec2<f32>(1.0, 0.0), vec2<f32>(-1.0, 0.0), vec2<f32>(0.0, 1.0), vec2<f32>(0.0, -1.0),
        vec2<f32>(1.4, 1.4), vec2<f32>(-1.4, 1.4), vec2<f32>(1.4, -1.4), vec2<f32>(-1.4, -1.4),
    );
    for (var i = 0; i < 8; i = i + 1) {
        let s = textureSample(hdr_tex, post_samp, uv + offsets[i] * step).rgb;
        let lum = dot(s, vec3<f32>(0.2126, 0.7152, 0.0722));
        bloom += max(s - vec3<f32>(1.45), vec3<f32>(0.0)) * clamp(lum, 0.0, 2.4);
    }
    bloom /= 8.0;

    let hdr = (base + bloom * post_u.params.y) * post_u.params.x;
    var col = aces_tonemap(hdr);
    col = linear_to_srgb(col);

    let ui = textureSample(ui_tex, post_samp, uv);
    col = mix(col, ui.rgb, ui.a);
    return vec4<f32>(col, 1.0);
}
