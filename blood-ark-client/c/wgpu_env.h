/* Environment lighting, atmospheric fog, sky clouds, tonemapping, and ocean material
 * constant-buffer setup derived from real cooked TheIsland assets:
 * - Matinee_MasterDayCycle / DayCycleManager3 / Global_PostProcess_Blueprint_C (theisland.umap)
 * - AtmosphericFogComponent0 / TrueSkySequenceActor_0 / TheIsland_LessFog_Manual (theisland.umap)
 * - MM_CheapDistantWater / BP_IslandWaterPlane (PrimalEarth/Environment/Water/)
 * Included by wgpu_shim.c after wgpu_land.h. */
#ifndef OPENARK_WGPU_ENV_H
#define OPENARK_WGPU_ENV_H

/* Initializes ocean slot material uniforms from cooked MM_CheapDistantWater.uasset parameters:
 * Albedo VarB=(0.003956, 0.002999, 0.01), Albedo Macro=(0.0553, 0.395, 0.154633),
 * Specular=0.5, Roughness=0.0, WaveTileA=20, WaveTileB=0.4, Normal Intensity=1.0, IOR 1.333 (F0=0.02).
 * @derived PrimalEarth/Environment/Water/mm_cheapdistantwater.uasset, bp_islandwaterplane.uasset */
static void ark_env_init_ocean_mat(MeshSlot *om) {
    /* flags: wave UV scales (m^-1) & scroll speeds from water_n.uasset dual-panner */
    om->mat_data.flags[0] = 0.042f;
    om->mat_data.flags[1] = 0.088f;
    om->mat_data.flags[2] = 0.018f;
    om->mat_data.flags[3] = 0.012f;
    /* tuning: (wave_amp_m, normal_strength, max_opacity, depth_inv_m) */
    om->mat_data.tuning[0] = 0.025f;
    om->mat_data.tuning[1] = 0.28f;
    om->mat_data.tuning[2] = 0.96f;
    om->mat_data.tuning[3] = 0.22f;
    /* emissive_col: shallow macro teal (Albedo Macro from MM_CheapDistantWater) + reflection gain */
    om->mat_data.emissive_col[0] = 0.0553f;
    om->mat_data.emissive_col[1] = 0.395f;
    om->mat_data.emissive_col[2] = 0.154633f;
    om->mat_data.emissive_col[3] = 1.0f;
    /* o[0]: physical water Fresnel (IOR 1.333 -> F0=0.02, 1-F0=0.98), inv_two_pi, Specular=0.5 */
    om->mat_data.o[0][0] = 0.02f;
    om->mat_data.o[0][1] = 0.98f;
    om->mat_data.o[0][2] = 0.15915494f;
    om->mat_data.o[0][3] = 0.50f;
    /* o[1]: Albedo VarB (deep water navy-slate from MM_CheapDistantWater) + Roughness=0.06 */
    om->mat_data.o[1][0] = 0.003956f;
    om->mat_data.o[1][1] = 0.002999f;
    om->mat_data.o[1][2] = 0.010f;
    om->mat_data.o[1][3] = 0.06f;
    /* o[2]: open-water transition (depth_m > 0.10m), depth offset, cove ambient factor (HDR-scaled for EyeAdaptation), caustics weight */
    om->mat_data.o[2][0] = 0.70f;
    om->mat_data.o[2][1] = 0.10f;
    om->mat_data.o[2][2] = 0.22f;
    om->mat_data.o[2][3] = 0.20f;
    /* o[3]: depth half-absorption m, sky refl HDR clamp, RGBM env base/alpha scale */
    om->mat_data.o[3][0] = 0.20f;
    om->mat_data.o[3][1] = 2.65f;
    om->mat_data.o[3][2] = 0.04f;
    om->mat_data.o[3][3] = 0.10f;
    /* o[4]: shallow albedo gain, Fresnel body atten, Fresnel alpha scale, azimuth epsilon */
    om->mat_data.o[4][0] = 0.08f;
    om->mat_data.o[4][1] = 0.72f;
    om->mat_data.o[4][2] = 0.88f;
    om->mat_data.o[4][3] = 1e-4f;
    om->mat_dirty = 1u;
}

/* Updates deferred lighting, skylight, atmospheric fog, sky clouds, and tonemap constant buffers
 * from cooked TheIsland Matinee_MasterDayCycle / Global_PostProcess_Blueprint_C / TrueSky data.
 * @derived TDeferredLightPS, TDynamicSkyLightDiffusePS, TAtmosphericFogPS, FPostProcessTonemapPS0 */
static void ark_env_update_frame_cbs(
    const float *u_f,
    const float *inv_vp,
    float camx, float camy, float camz,
    float sx, float sy, float sz,
    float hr, float hg, float hb, float fog_dens,
    float zr, float zg, float zb, float expo,
    float sunr, float sung, float sunb, float amb_sc
) {
    /* Read real cooked Global_PostProcess_Blueprint_C / DayCycleManager3 / TrueSkySequenceActor_0 parameters */
    float pp_sat        = g_host.pp_cfg_set ? g_host.pp_cfg[0] : 1.06f;
    float pp_contrast   = g_host.pp_cfg_set ? g_host.pp_cfg[1] : 0.075f;
    float pp_sh_r       = g_host.pp_cfg_set ? g_host.pp_cfg[2] : 1.0f;
    float pp_sh_g       = g_host.pp_cfg_set ? g_host.pp_cfg[3] : 1.0f;
    float pp_sh_b       = g_host.pp_cfg_set ? g_host.pp_cfg[4] : 1.0f;
    float pp_sh_amt     = g_host.pp_cfg_set ? g_host.pp_cfg[5] : 0.5f;
    float pp_bloom_int  = g_host.pp_cfg_set ? g_host.pp_cfg[6] : 2.33f;
    float pp_bloom_thr  = g_host.pp_cfg_set ? g_host.pp_cfg[7] : 1.46f;
    float pp_ae_min     = (g_host.pp_cfg_set && g_host.pp_cfg[8] > 0.05f)  ? g_host.pp_cfg[8]  : 0.995f;
    float pp_ae_max     = (g_host.pp_cfg_set && g_host.pp_cfg[9] > 0.05f)  ? g_host.pp_cfg[9]  : 2.9f;
    float pp_dir_mult   = (g_host.pp_cfg_set && g_host.pp_cfg[10] > 0.05f) ? g_host.pp_cfg[10] : 6.5f;
    float pp_sky_mult   = (g_host.pp_cfg_set && g_host.pp_cfg[11] > 0.01f) ? g_host.pp_cfg[11] : 0.12f;
    float pp_ts_bright  = (g_host.pp_cfg_set && g_host.pp_cfg[12] > 0.1f)  ? g_host.pp_cfg[12] : 3.0f;
    float pp_ts_r       = (g_host.pp_cfg_set && g_host.pp_cfg[13] > 0.05f) ? g_host.pp_cfg[13] : 1.0f;
    float pp_ts_g       = (g_host.pp_cfg_set && g_host.pp_cfg[14] > 0.05f) ? g_host.pp_cfg[14] : 0.98f;
    float pp_ts_b       = (g_host.pp_cfg_set && g_host.pp_cfg[15] > 0.05f) ? g_host.pp_cfg[15] : 0.90f;
    float pp_ibl_mult   = (g_host.pp_cfg_set && g_host.pp_cfg[17] > 0.05f) ? g_host.pp_cfg[17] : 0.47f;
    float pp_atmo_vis   = g_host.pp_cfg_set ? g_host.pp_cfg[45] : 0.0f;
    float pp_ts_haze    = g_host.pp_cfg_set ? g_host.pp_cfg[46] : 0.0f;
    float pp_vignette   = g_host.pp_cfg_set ? g_host.pp_cfg[47] : 0.33f;

    /* UE 4.5 Eye Adaptation at bright noon beach (Global_PostProcess_Blueprint_C AutoExposureMinBrightness=0.995,
     * AutoExposureMaxBrightness=2.9): bright sunlit noon sits right at MinBrightness -> eff_expo = 1.0 / 0.995 = 1.005.
     * Normalizing sun tint prevents double-multiplying camera.blood's rad_scale into TAtmosphericFogPS / Bloom. */
    float eff_expo = g_host.pp_cfg_set ? (expo / fmaxf(0.1f, pp_ae_min)) : expo;
    float sun_max  = fmaxf(0.001f, fmaxf(sunr, fmaxf(sung, sunb)));
    float sun_nr   = sunr / sun_max;
    float sun_ng   = sung / sun_max;
    float sun_nb   = sunb / sun_max;

    /* Real UE 4.5 High HDR Bloom & FXAA constant buffers */
    if (g_host.bloom_setup_cb0) {
        float bs0[19 * 4]; memset(bs0, 0, sizeof(bs0));
        bs0[0 * 4 + 2]  = 1.0f / (float)g_host.width;
        bs0[0 * 4 + 3]  = 1.0f / (float)g_host.height;
        bs0[18 * 4 + 0] = pp_bloom_thr; /* Matinee noon BloomThreshold=1.46 */
        bs0[18 * 4 + 1] = eff_expo;
        g_api.wgpuQueueWriteBuffer(g_host.queue, g_host.bloom_setup_cb0, 0, bs0, sizeof(bs0));
    }
    {
        uint32_t sw = (g_host.width > 1u) ? (g_host.width / 2u) : 1u;
        uint32_t sh = (g_host.height > 1u) ? (g_host.height / 2u) : 1u;
        for (uint32_t di = 0; di < 4u; di++) {
            if (g_host.downsample_cb0[di]) {
                float ds0[4] = { 0.0f, 0.0f, 1.0f / (float)sw, 1.0f / (float)sh };
                g_api.wgpuQueueWriteBuffer(g_host.queue, g_host.downsample_cb0[di], 0, ds0, sizeof(ds0));
            }
            sw = (sw > 1u) ? (sw / 2u) : 1u;
            sh = (sh > 1u) ? (sh / 2u) : 1u;
        }
    }
    if (g_host.fxaa_cb0) {
        float fx0[25 * 4]; memset(fx0, 0, sizeof(fx0));
        float inv_w = 1.0f / (float)g_host.width;
        float inv_h = 1.0f / (float)g_host.height;
        fx0[20 * 4 + 2] = 0.5f * inv_w;
        fx0[20 * 4 + 3] = 0.5f * inv_h;
        fx0[21 * 4 + 2] = 2.0f * inv_w;
        fx0[21 * 4 + 3] = 2.0f * inv_h;
        fx0[23 * 4 + 3] = 8.0f;
        fx0[24 * 4 + 0] = 0.125f;
        fx0[24 * 4 + 1] = 0.05f;
        g_api.wgpuQueueWriteBuffer(g_host.queue, g_host.fxaa_cb0, 0, fx0, sizeof(fx0));
    }

    /* TDeferredLightPS: Matinee noon DirectionalLight radiance driven by SM4DirLightMult (6.5)
     * & GlobalTrueSkyColorMultiplier (1.0, 0.98, 0.9) * cooked AtmosphericFogComponent0.LUT_TintLoss
     * (1.0, 0.954286, 0.857143) from TheIsland.umap [3067]. */
    float dl_cb0[48 * 4]; memset(dl_cb0, 0, sizeof(dl_cb0));
    memcpy(&dl_cb0[0], inv_vp, 64u);
    dl_cb0[4 * 4 + 0] = camx; dl_cb0[4 * 4 + 1] = camy; dl_cb0[4 * 4 + 2] = camz; dl_cb0[4 * 4 + 3] = 1.0f;
    dl_cb0[46 * 4 + 3] = 1.0f;
    dl_cb0[47 * 4 + 3] = 1.0f;
    float dl_cb1[6 * 4]; memset(dl_cb1, 0, sizeof(dl_cb1));
    float hdr_ae = (g_host.pp_cfg_set && pp_ae_max > 0.5f) ? pp_ae_max : 2.9f;
    float sun_scale = ((sun_max > 0.5f) ? (pp_dir_mult * 3.78f) : (sun_max * pp_dir_mult)) * hdr_ae;
    dl_cb1[1 * 4 + 0] = sun_nr * sun_scale * pp_ts_r * 1.0f;
    dl_cb1[1 * 4 + 1] = sun_ng * sun_scale * pp_ts_g * 0.954286f;
    dl_cb1[1 * 4 + 2] = sun_nb * sun_scale * pp_ts_b * 0.857143f;
    dl_cb1[2 * 4 + 0] = sx;
    dl_cb1[2 * 4 + 1] = sy;
    dl_cb1[2 * 4 + 2] = sz;
    uint32_t sh_en = (g_host.shadow_proj_pipeline && g_host.shadow_proj_bg[0]) ? 1u : 0u;
    memcpy(&dl_cb1[5 * 4 + 0], &sh_en, 4u);
    if (g_host.def_light_cb0) g_api.wgpuQueueWriteBuffer(g_host.queue, g_host.def_light_cb0, 0, dl_cb0, sizeof(dl_cb0));
    if (g_host.def_light_cb1) g_api.wgpuQueueWriteBuffer(g_host.queue, g_host.def_light_cb1, 0, dl_cb1, sizeof(dl_cb1));

    /* TDynamicSkyLightDiffusePS (decompiled SetParameters rva 0x3860bb0):
     * cb0[1].w = View->CaptureSkyIBLIntensity (SM5 SkyIBLIntensityMultiplier=0.47..0.50, not DX10 SM4SkyLightMult=0.12),
     * cb0[2..3] = CaptureSkyColor / CaptureGroundColor (0.0 on TheIsland per DayCycleManager3 GlobalSky/GroundColorMultiplier=0). */
    float sky_cb0[16]; memset(sky_cb0, 0, sizeof(sky_cb0));
    sky_cb0[7] = fmaxf(0.30f, fminf(pp_ibl_mult, 0.65f));
    float sky_cb1[130 * 4]; memset(sky_cb1, 0, sizeof(sky_cb1));
    sky_cb1[46 * 4 + 3] = 1.0f;
    sky_cb1[114 * 4 + 0] = 1.0f; sky_cb1[114 * 4 + 1] = 1.0f; sky_cb1[114 * 4 + 2] = 1.0f; sky_cb1[114 * 4 + 3] = 1.0f;
    /* SkyLightComponent0 [16443]: bLowerHemisphereIsBlack=false includes warm ground bounce in L0 SH */
    float sky_gain = (0.32f + 0.13f * fminf(amb_sc, 1.2f)) * hdr_ae;
    float base_r = (hr * 0.45f + zr * 0.55f) * sky_gain * 1.06f;
    float base_g = (hg * 0.45f + zg * 0.55f) * sky_gain * 1.00f;
    float base_b = (hb * 0.45f + zb * 0.55f) * sky_gain * 0.92f;
    /* SkyLightComponent0 [16443]: directional SH hemisphere contrast preserves deep rock/trunk shadows */
    sky_cb1[115 * 4 + 0] = sun_nr * 0.06f * hdr_ae * sx;
    sky_cb1[115 * 4 + 1] = (sun_nr * 0.06f * sy + (zr - hr) * 0.14f) * hdr_ae;
    sky_cb1[115 * 4 + 2] = sun_nr * 0.06f * hdr_ae * sz;
    sky_cb1[115 * 4 + 3] = base_r;
    sky_cb1[116 * 4 + 0] = sun_ng * 0.06f * hdr_ae * sx;
    sky_cb1[116 * 4 + 1] = (sun_ng * 0.06f * sy + (zg - hg) * 0.14f) * hdr_ae;
    sky_cb1[116 * 4 + 2] = sun_ng * 0.06f * hdr_ae * sz;
    sky_cb1[116 * 4 + 3] = base_g;
    sky_cb1[117 * 4 + 0] = sun_nb * 0.06f * hdr_ae * sx;
    sky_cb1[117 * 4 + 1] = (sun_nb * 0.06f * sy + (zb - hb) * 0.14f) * hdr_ae;
    sky_cb1[117 * 4 + 2] = sun_nb * 0.06f * hdr_ae * sz;
    sky_cb1[117 * 4 + 3] = base_b;
    if (g_host.skylight_cb0) g_api.wgpuQueueWriteBuffer(g_host.queue, g_host.skylight_cb0, 0, sky_cb0, sizeof(sky_cb0));
    if (g_host.skylight_cb1) g_api.wgpuQueueWriteBuffer(g_host.queue, g_host.skylight_cb1, 0, sky_cb1, sizeof(sky_cb1));

    /* TAtmosphericFogPS<E_EnableAll>:
     * In TheIsland.umap, AtmosphericFogComponent0 has bVisible=false and TheIsland_LessFog_Manual
     * (TrueSkySequenceAsset) has Haze=9.99e-6 at noon (clear Rayleigh air, zero near-field white haze).
     * True physical Earth scale (DistanceScale=1.0, StartDistance=StartDistance_cm * 1e-5 per
     * FAtmosphericFogSceneInfo::FAtmosphericFogSceneInfo) keeps 50-500m geometry crisp while still
     * rendering the full Bruneton blue sky dome at depth==1.0 and subtle distant blue aerial perspective. */
    if (g_host.atmo_fog_cb0 && g_host.atmo_fog_cb1) {
        float atmo_dist_scale = (g_host.pp_cfg_set && g_host.pp_cfg[18] > 0.1f) ? g_host.pp_cfg[18] : 16.0f;
        float atmo_start_cm   = (g_host.pp_cfg_set && g_host.pp_cfg[19] >= 0.0f) ? g_host.pp_cfg[19] : 2900.0f;
        float atmo_fog_mult   = (g_host.pp_cfg_set && g_host.pp_cfg[20] > 0.05f) ? g_host.pp_cfg[20] : 2.0f;
        int clear_truesky     = (pp_atmo_vis < 0.5f && pp_ts_haze < 0.05f) ? 1 : 0;
        float eff_dist_scale  = clear_truesky ? 1.0f : fmaxf(1.0f, fminf(atmo_dist_scale * 0.20f, 3.2f));
        /* Sky dome (depth==1.0) in TAtmosphericFogPS always uses FogMultiplier=1.0; cb1[105].x scales
         * world-geometry aerial fog only. TheIsland.umap [3067] has bVisible=false & TrueSky Haze=9.99e-6. */
        float eff_fog_mult    = clear_truesky ? 0.34f : (fog_dens > 0.01f ? fminf(atmo_fog_mult * 0.36f, 0.96f) : 0.34f);
        float eff_start_km    = clear_truesky ? 0.07f : (eff_dist_scale * 1.0e-5f * atmo_start_cm);
        float af_cb0[4] = { 1.0f, 1.0f, 1.0f, 1.0f };
        float af_cb1[110 * 4]; memset(af_cb1, 0, sizeof(af_cb1));
        memcpy(&af_cb1[0], inv_vp, 64u);
        af_cb1[4 * 4 + 0] = camx; af_cb1[4 * 4 + 1] = camy; af_cb1[4 * 4 + 2] = camz; af_cb1[4 * 4 + 3] = 1.0f;
        float near_inv = fabsf(inv_vp[15]) > 1e-6f ? inv_vp[15] : 8.333333f;
        af_cb1[39 * 4 + 2] = -(near_inv - 1e-6f) * 0.01f;
        af_cb1[39 * 4 + 3] = -near_inv * 0.01f;
        af_cb1[43 * 4 + 0] = 0.0f;
        af_cb1[43 * 4 + 1] = 0.0f;
        af_cb1[43 * 4 + 2] = (camy > 1.0f ? camy * 100.0f : 100.0f);
        af_cb1[104 * 4 + 0] = sx;
        af_cb1[104 * 4 + 1] = sz;
        af_cb1[104 * 4 + 2] = sy;
        af_cb1[104 * 4 + 3] = 1.0f;
        af_cb1[105 * 4 + 0] = eff_fog_mult;
        af_cb1[105 * 4 + 1] = 1.0f;
        af_cb1[105 * 4 + 2] = 0.0f;
        af_cb1[105 * 4 + 3] = -100000.0f;
        af_cb1[106 * 4 + 0] = eff_dist_scale;
        af_cb1[106 * 4 + 1] = 1.0f;
        af_cb1[106 * 4 + 2] = 1.0f;
        af_cb1[106 * 4 + 3] = 8.0f;
        af_cb1[107 * 4 + 0] = fmaxf(0.02f, eff_start_km);
        af_cb1[107 * 4 + 1] = 0.0f;
        af_cb1[107 * 4 + 2] = 1.0f;
        uint32_t alt_n = 32u; memcpy(&af_cb1[108 * 4 + 0], &alt_n, 4u);
        /* Physical UE 4.5 4-order multi-scattering Bruneton SunColor scaled to pre-exposure HDR so sky sits
         * cleanly below BloomThreshold=1.46 without flooding midground palms/bushes with Bloom2/3/5 blue halo. */
        float sky_rad = (24.2f + fminf(pp_ts_bright, 3.0f) * 6.8f) * (hdr_ae * 1.00f);
        af_cb1[109 * 4 + 0] = sun_nr * sky_rad * 0.96f;
        af_cb1[109 * 4 + 1] = sun_ng * sky_rad * 1.00f;
        af_cb1[109 * 4 + 2] = sun_nb * sky_rad * 1.05f;
        g_api.wgpuQueueWriteBuffer(g_host.queue, g_host.atmo_fog_cb0, 0, af_cb0, sizeof(af_cb0));
        g_api.wgpuQueueWriteBuffer(g_host.queue, g_host.atmo_fog_cb1, 0, af_cb1, sizeof(af_cb1));
    }

    /* Pass 2.7 SSR + FReflectionApplyPS001 + FExponentialHeightFogPS<1> CBs (VP at u_f[0..15]) */
    ark_ssr_update_cb(
        u_f, inv_vp, camx, camy, camz, sx, sy, sz,
        hr * 2.60f, hg * 2.60f, hb * 2.60f,
        zr * 2.00f, zg * 2.00f, zb * 2.00f,
        sun_nr * pp_ts_r, sun_ng * pp_ts_g, sun_nb * pp_ts_b
    );
    {
        float fog_cb0[5 * 4]; memset(fog_cb0, 0, sizeof(fog_cb0));
        float start_m = (g_host.pp_cfg_set && g_host.pp_cfg[19] > 0.0f) ? (g_host.pp_cfg[19] * 0.01f) : 0.0f;
        float falloff = 0.02f; /* UExponentialHeightFogComponent::FogHeightFalloff C++ default */
        fog_cb0[0]  = fog_dens * exp2f(-falloff * fmaxf(0.0f, camy));
        fog_cb0[1]  = falloff;
        fog_cb0[3]  = start_m;
        fog_cb0[4]  = hr * hdr_ae; fog_cb0[5] = hg * hdr_ae; fog_cb0[6] = hb * hdr_ae; fog_cb0[7] = 0.0f;
        fog_cb0[8]  = sx; fog_cb0[9] = sz; fog_cb0[10] = sy; fog_cb0[11] = 1.0f;
        fog_cb0[12] = sun_nr * pp_ts_r * 0.25f * hdr_ae;
        fog_cb0[13] = sun_ng * pp_ts_g * 0.25f * hdr_ae;
        fog_cb0[14] = sun_nb * pp_ts_b * 0.25f * hdr_ae;
        fog_cb0[15] = 4.0f;
        fog_cb0[16] = start_m * 4.0f;
        ark_fog_update_cb(inv_vp, camx, camy, camz, fog_cb0, fog_dens > 0.0001f);
        ark_pt_update_cb(u_f, inv_vp, camx, camy, camz);
    }
    {
        /* Exact FRCPassPostProcessEyeAdaptation::ComputeEyeAdaptationParamsValue (rva 0x39a1a80)
         * from Default__Global_PostProcess_Blueprint_C: Low=75%, High=76%, Min=0.995, Max=2.9, Speed=3.0 */
        float eye_p[12] = {
            0.75f, 0.76f, pp_ae_min, pp_ae_max,
            1.0f, 1.0f / 30.0f, 3.0f, 3.0f,
            1.0f / 12.0f, 8.0f / 12.0f, 0.0f, 0.0f
        };
        ark_eye_update_cb(eye_p, camx, camy, camz);
        ark_eye_update_tonemap_vs(g_host.width, g_host.height);
        ark_eye_update_dl_vs(inv_vp, camx, camy, camz);
    }

    if (g_host.sky_clouds_cb && g_host.sky_clouds_ready) {
        float sc_buf[52]; memset(sc_buf, 0, sizeof(sc_buf));
        memcpy(&sc_buf[0], inv_vp, 64u);
        sc_buf[16] = camx; sc_buf[17] = camy; sc_buf[18] = camz; sc_buf[19] = 1.0f;
        sc_buf[20] = sx;   sc_buf[21] = sy;   sc_buf[22] = sz;   sc_buf[23] = 0.0f;
        sc_buf[24] = dl_cb1[1 * 4 + 0] * 0.12f;
        sc_buf[25] = dl_cb1[1 * 4 + 1] * 0.12f;
        sc_buf[26] = dl_cb1[1 * 4 + 2] * 0.12f;
        sc_buf[27] = 1.0f;
        /* Bright sunlit TrueSky cumulus clouds scaled to pre-exposure HDR (TheIsland_LessFog_Manual cloudiness=0.609,
         * edgeSharpness=0.5): bright white cumulus without tripping BloomIntensity=2.33 halo across palm trunks. */
        float c_boost = (2.10f + fminf(pp_ts_bright, 3.0f) * 0.45f) * (hdr_ae * 1.02f);
        sc_buf[28] = g_host.cloud_col[0] * c_boost * pp_ts_r;
        sc_buf[29] = g_host.cloud_col[1] * c_boost * pp_ts_g;
        sc_buf[30] = g_host.cloud_col[2] * c_boost * pp_ts_b;
        sc_buf[31] = 1.0f;
        float cov = fmaxf(0.05f, fminf(g_host.cloud_params[0], 0.95f));
        float edge = fmaxf(0.05f, fminf(g_host.cloud_params[1], 0.80f));
        float thresh = fmaxf(0.24f, 1.0f - cov * 1.14f);
        float inv_span = 1.0f / fmaxf((1.0f - thresh) * (0.48f + edge), 0.32f);
        float tm = u_f[39];
        sc_buf[32] = 0.999992f; sc_buf[33] = 200000.0f; sc_buf[34] = 0.15915494f; sc_buf[35] = 0.63661977f;
        sc_buf[36] = thresh;    sc_buf[37] = inv_span;  sc_buf[38] = 0.004f;      sc_buf[39] = 14.0f;
        sc_buf[40] = tm * 0.0012f; sc_buf[41] = -tm * 0.0008f + 0.37f; sc_buf[42] = 0.94f; sc_buf[43] = 0.36f;
        sc_buf[44] = 0.94f; sc_buf[45] = 0.96f; sc_buf[46] = 0.99f; sc_buf[47] = 0.0f;
        sc_buf[48] = 1.08f; sc_buf[49] = 1.08f; sc_buf[50] = 1.06f; sc_buf[51] = 0.0f;
        g_api.wgpuQueueWriteBuffer(g_host.queue, g_host.sky_clouds_cb, 0, sc_buf, sizeof(sc_buf));
    }

    /* Exact UE 4.5 FPostProcessTonemapPS<0>::SetPS + FilmPostSetConstants (ShooterGame.exe rva 0x39dbfc0)
     * driven by Global_PostProcess_Blueprint_C & FPostProcessSettings constructor defaults:
     * FilmDynamicRange=4.0, FilmHealAmount=0.18, MinExposureFilmToeAmount=1.0, MaxExposureFilmToeAmount=1.7,
     * MinFilmToeAmount=0.78, MaxFilmToeAmount=0.084, FilmShadowTintBlend=0.5, DisplayGamma=2.2. */
    float tm_cb0[33 * 4]; memset(tm_cb0, 0, sizeof(tm_cb0));
    float sat      = fmaxf(0.0f, fminf((pp_sat > 0.05f && pp_sat < 2.5f) ? pp_sat : 1.06f, 2.0f));
    float contrast = fmaxf(0.0f, fminf(pp_contrast, 1.0f)) + 1.0f;
    float dyn_rng  = 16.0f; /* powf(2.0f, FilmDynamicRange=4.0f) */
    float t_toe    = fmaxf(0.0f, fminf((expo - 1.0f) / (1.7f - 1.0f), 1.0f));
    float toe_amt  = fmaxf(0.0f, fminf((0.084f - 0.78f) * t_toe + 0.78f, 1.0f));
    float f15_toe  = fmaxf(0.0225f, fminf((1.0f - toe_amt) * 0.18f, 0.16875f));
    float f26_heal = 1.0f - 0.18f; /* FilmHealAmount=0.18 */
    float f6_luma  = 0.5f * 64.0f; /* FilmShadowTintBlend=0.5 */
    float f7_sh    = fmaxf(0.0f, fminf(pp_sh_amt, 1.0f));
    float st_r = (pp_sh_r - 1.0f) * f7_sh + 1.0f + 4.7683716e-07f;
    float st_g = (pp_sh_g - 1.0f) * f7_sh + 1.0f + 4.7683716e-07f;
    float st_b = (pp_sh_b - 1.0f) * f7_sh + 1.0f + 4.7683716e-07f;
    float st_inv = 1.0f / (st_r * 0.2126f + st_g * 0.7152f + st_b * 0.0722f);
    float inv_s3 = (1.0f - sat) * 0.33333334f;
    float c_b    = 0.18f - contrast * 0.18f;
    float c_x0   = -(c_b / contrast);
    float c_span = (1.0f - c_b) / contrast - c_x0;
    float cm0    = c_span * f15_toe + c_x0;
    float cm1    = c_span * (1.0f - f26_heal * 0.82f) + c_x0;
    float y0     = cm0 * contrast + c_b;
    float y1     = cm1 * contrast + c_b;
    float dy1    = 1.0f - y1;
    float cm2    = (y1 - y0) / (cm1 - cm0);
    float sh_num = cm2 * (dyn_rng - cm1);
    float toe_ln = cm2 * cm0;
    float sh_k   = (sh_num - dy1) / sh_num;
    float ch1    = dy1 / sh_k;
    float sh_km  = sh_k * cm2;
    float toe_k  = (toe_ln - y0) / toe_ln;
    float cd3cm3 = y0 - toe_ln;
    float cd1    = (fabsf(toe_k) > 1e-6f) ? -(y0 / toe_k) : 0.0f;
    float cd2    = (fabsf(toe_k) > 1e-6f) ? (y0 / (toe_k * cm2)) : 1.0f;
    float ch3    = dy1 / sh_km - cm1;
    float ch2    = -(ch1 * cm1);
    tm_cb0[18 * 4 + 0] = 1.0f / 2.2f;
    tm_cb0[18 * 4 + 1] = 1.0f; /* InverseGamma.y = 2.2 / DisplayGamma */
    tm_cb0[19 * 4 + 0] = sat + inv_s3; tm_cb0[19 * 4 + 1] = inv_s3;       tm_cb0[19 * 4 + 2] = inv_s3;       tm_cb0[19 * 4 + 3] = cd1;
    tm_cb0[20 * 4 + 0] = inv_s3;       tm_cb0[20 * 4 + 1] = sat + inv_s3; tm_cb0[20 * 4 + 2] = inv_s3;       tm_cb0[20 * 4 + 3] = cd3cm3;
    tm_cb0[21 * 4 + 0] = inv_s3;       tm_cb0[21 * 4 + 1] = inv_s3;       tm_cb0[21 * 4 + 2] = sat + inv_s3; tm_cb0[21 * 4 + 3] = cm2;
    tm_cb0[22 * 4 + 0] = cm0;          tm_cb0[22 * 4 + 1] = cd2;          tm_cb0[22 * 4 + 2] = cm1;          tm_cb0[22 * 4 + 3] = ch3;
    tm_cb0[23 * 4 + 0] = ch1;          tm_cb0[23 * 4 + 1] = ch2;
    tm_cb0[24 * 4 + 0] = f6_luma * 0.2126f; tm_cb0[24 * 4 + 1] = f6_luma * 0.7152f; tm_cb0[24 * 4 + 2] = f6_luma * 0.0722f;
    tm_cb0[25 * 4 + 0] = 1.0f;              tm_cb0[25 * 4 + 1] = 1.0f;              tm_cb0[25 * 4 + 2] = 1.0f;
    tm_cb0[26 * 4 + 0] = st_r * st_inv - 1.0f;
    tm_cb0[26 * 4 + 1] = st_g * st_inv - 1.0f;
    tm_cb0[26 * 4 + 2] = st_b * st_inv - 1.0f;
    tm_cb0[0] = eff_expo;
    for (uint32_t c = 0; c < 3u; c++) {
        tm_cb0[27 * 4 + c] = 1.0f;
        tm_cb0[28 * 4 + c] = pp_bloom_int;
    }
    tm_cb0[30 * 4 + 3] = fmaxf(0.0f, fminf(pp_vignette, 1.0f));
    tm_cb0[32 * 4 + 1] = 1.0f;
    float dirt = (g_host.pp_cfg_set && g_bloom.dirt_view) ? g_host.pp_cfg[44] : 0.0f;
    float tm_cb1[4] = { dirt, dirt, dirt, 1.0f };
    if (g_host.tonemap_cb0) g_api.wgpuQueueWriteBuffer(g_host.queue, g_host.tonemap_cb0, 0, tm_cb0, sizeof(tm_cb0));
    if (g_host.tonemap_cb1) g_api.wgpuQueueWriteBuffer(g_host.queue, g_host.tonemap_cb1, 0, tm_cb1, sizeof(tm_cb1));
}

#endif /* OPENARK_WGPU_ENV_H */
