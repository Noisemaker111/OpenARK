/* Automated GPU Shader-Input & Constant-Buffer Parity Trace (`wgpu_trace.h`).
 * Zero overhead when `OPENARK_DUMP_GPU_INPUTS` is unset. When set to a `.json` output path,
 * writes frame 0's exact render-target formats, active DXBC shader pass flags, and constant-buffer
 * inputs (`MI_NewIsland` cb4, `MM_CheapDistantWater` cb3, `TDeferredLightPS`, `TDynamicSkyLightDiffusePS`,
 * `TAtmosphericFogPS`, `FPostProcessEyeAdaptationPS`, `FPostProcessTonemapPS0`, 3-Cascade CSM)
 * so `tools/parity-capture.ts` can verify engine-level 1:1 shader-input parity deterministically
 * with zero human eyes and zero 3D pixel-SSIM.
 * @derived FDeferredShadingSceneRenderer::Render (ShooterGame.pdb) */
#ifndef OPENARK_WGPU_TRACE_H
#define OPENARK_WGPU_TRACE_H

static int g_gpu_trace_written = 0;

/* Writes one JSON snapshot of exact frame-0 GPU shader inputs & RT formats to `OPENARK_DUMP_GPU_INPUTS`.
 * @derived FDeferredShadingSceneRenderer::Render (ShooterGame.pdb) */
static void ark_gpu_trace_dump_if_enabled(
    const float *dl_cb1,
    const float *sky_cb0,
    const float *sky_cb1,
    const float *af_cb1,
    const float *eye_p,
    const float *tm_cb0,
    float camx, float camy, float camz,
    float pp_sat, float pp_contrast, float pp_bloom_int, float pp_bloom_thr,
    float pp_ae_min, float pp_ae_max, float pp_dir_mult, float pp_ibl_mult,
    float pp_atmo_vis, float pp_ts_haze, float pp_vignette, float dirt, float eff_expo
) {
    if (g_gpu_trace_written) return;
    const char *path = getenv("OPENARK_DUMP_GPU_INPUTS");
    if (!path || !path[0]) return;
    g_gpu_trace_written = 1;
    FILE *fp = fopen(path, "wb");
    if (!fp) return;

    fprintf(fp, "{\n");
    fprintf(fp, "  \"schema\": \"openark-gpu-inputs-v1\",\n");
    fprintf(fp, "  \"resolution\": [%u, %u],\n", (unsigned)g_host.width, (unsigned)g_host.height);
    fprintf(fp, "  \"camera_pos\": [%.6f, %.6f, %.6f],\n", camx, camy, camz);
    fprintf(fp, "  \"render_targets\": {\n");
    fprintf(fp, "    \"scene_color\": \"RGBA16Float\",\n");
    fprintf(fp, "    \"gbuf_a_normal\": \"RGBA8Unorm\",\n");
    fprintf(fp, "    \"gbuf_b_spec_metal_ao\": \"RGBA8Unorm\",\n");
    fprintf(fp, "    \"gbuf_c_basecolor\": \"RGBA8Unorm\",\n");
    fprintf(fp, "    \"gbuf_d_roughness\": \"RGBA8Unorm\",\n");
    fprintf(fp, "    \"gbuf_e_precomp_shadow\": \"RGBA8Unorm\",\n");
    fprintf(fp, "    \"scene_depth\": \"Depth24Plus\",\n");
    fprintf(fp, "    \"shadow_depth\": \"Depth32Float\",\n");
    fprintf(fp, "    \"shadow_r32\": \"R32Float\",\n");
    fprintf(fp, "    \"shadow_map_size\": %u,\n", (unsigned)SHADOW_MAP_SIZE);
    fprintf(fp, "    \"shadow_cascades\": %u,\n", (unsigned)SHADOW_CASCADES);
    fprintf(fp, "    \"output_color\": \"BGRA8Unorm\"\n");
    fprintf(fp, "  },\n");
    fprintf(fp, "  \"passes_ready\": {\n");
    fprintf(fp, "    \"mi_new_island\": %s,\n", (g_land_dx.pipeline ? "true" : "false"));
    fprintf(fp, "    \"mm_cheap_distant_water\": %s,\n", (g_ocean_dx.pipeline ? "true" : "false"));
    fprintf(fp, "    \"m_sky_panning_clouds2\": %s,\n", (g_sky_dx.pipeline ? "true" : "false"));
    fprintf(fp, "    \"world_ism_opq\": %s,\n", (g_world_dx.opq_pipeline ? "true" : "false"));
    fprintf(fp, "    \"world_ism_msk\": %s,\n", (g_world_dx.msk_pipeline ? "true" : "false"));
    fprintf(fp, "    \"world_fx_particle\": %s,\n", (g_world_dx.fx_beam_pipeline ? "true" : "false"));
    fprintf(fp, "    \"shadow_ism_dxbc\": %s,\n", (g_shadow_dx.ism_pipeline ? "true" : "false"));
    fprintf(fp, "    \"shadow_land_dxbc\": %s,\n", (g_shadow_dx.land_pipeline ? "true" : "false"));
    fprintf(fp, "    \"shadow_msk_dxbc\": %s,\n", (g_shadow_dx.msk_pipeline ? "true" : "false"));
    fprintf(fp, "    \"shadow_proj_pcf16\": %s,\n", (g_host.shadow_proj_pipeline ? "true" : "false"));
    fprintf(fp, "    \"deferred_light\": %s,\n", (g_host.def_light_pipeline ? "true" : "false"));
    fprintf(fp, "    \"point_light\": %s,\n", (g_pt.pipeline ? "true" : "false"));
    fprintf(fp, "    \"skylight\": %s,\n", (g_host.skylight_pipeline ? "true" : "false"));
    fprintf(fp, "    \"ssao\": %s,\n", (g_host.ssao_pipeline ? "true" : "false"));
    fprintf(fp, "    \"atmo_fog\": %s,\n", (g_host.atmo_fog_pipeline ? "true" : "false"));
    fprintf(fp, "    \"ssr\": %s,\n", (g_ssr.ssr_pipeline ? "true" : "false"));
    fprintf(fp, "    \"reflection_apply\": %s,\n", (g_ssr.ibl_pipeline ? "true" : "false"));
    fprintf(fp, "    \"exp_height_fog\": %s,\n", (g_fog.pipeline ? "true" : "false"));
    fprintf(fp, "    \"bloom\": %s,\n", (g_host.bloom_setup_pipeline ? "true" : "false"));
    fprintf(fp, "    \"lensflare\": %s,\n", (g_lf.base_pipe && g_lf.flare_pipe ? "true" : "false"));
    fprintf(fp, "    \"eye_adapt\": %s,\n", (g_eye.eye_pipe ? "true" : "false"));
    fprintf(fp, "    \"tonemap\": %s,\n", (g_host.tonemap_pipeline ? "true" : "false"));
    fprintf(fp, "    \"fxaa\": %s\n", (g_host.fxaa_pipeline ? "true" : "false"));
    fprintf(fp, "  },\n");
    fprintf(fp, "  \"mi_new_island_cb4\": {\n");
    fprintf(fp, "    \"loaded\": %s,\n", g_land_dx.cb4_loaded ? "true" : "false");
    fprintf(fp, "    \"diff_mult\": %.6f,\n", g_land_dx.cb4_base[19u * 4u]);
    fprintf(fp, "    \"spec_def\": %.6f,\n", g_land_dx.cb4_base[23u * 4u + 50u]);
    fprintf(fp, "    \"wet_rgh\": %.6f,\n", g_land_dx.cb4_base[23u * 4u + 76u]);
    fprintf(fp, "    \"far_sand\": %.6f\n", g_land_dx.cb4_base[23u * 4u + 2u]);
    fprintf(fp, "  },\n");
    fprintf(fp, "  \"mm_cheap_distant_water_cb3\": {\n");
    fprintf(fp, "    \"loaded\": %s,\n", g_ocean_dx.cb3_loaded ? "true" : "false");
    fprintf(fp, "    \"var_b\": [%.6f, %.6f, %.6f],\n", g_ocean_dx.cb3_cooked[8], g_ocean_dx.cb3_cooked[9], g_ocean_dx.cb3_cooked[10]);
    fprintf(fp, "    \"macro\": [%.6f, %.6f, %.6f],\n", g_ocean_dx.cb3_cooked[12], g_ocean_dx.cb3_cooked[13], g_ocean_dx.cb3_cooked[14]);
    fprintf(fp, "    \"tile_a\": %.6f,\n", g_ocean_dx.cb3_cooked[17]);
    fprintf(fp, "    \"spec\": %.6f,\n", g_ocean_dx.cb3_cooked[23]);
    fprintf(fp, "    \"rough\": %.6f\n", g_ocean_dx.cb3_cooked[24]);
    fprintf(fp, "  },\n");
    fprintf(fp, "  \"deferred_light\": {\n");
    fprintf(fp, "    \"sun_radiance_rgb\": [%.6f, %.6f, %.6f],\n", dl_cb1[4], dl_cb1[5], dl_cb1[6]);
    fprintf(fp, "    \"sun_dir\": [%.6f, %.6f, %.6f],\n", dl_cb1[8], dl_cb1[9], dl_cb1[10]);
    fprintf(fp, "    \"dir_mult\": %.6f,\n", pp_dir_mult);
    fprintf(fp, "    \"shadow_enabled\": %s\n", (g_host.shadow_proj_pipeline && g_host.shadow_proj_bg[0]) ? "true" : "false");
    fprintf(fp, "  },\n");
    fprintf(fp, "  \"skylight\": {\n");
    fprintf(fp, "    \"capture_ibl_intensity\": %.6f,\n", sky_cb0[7]);
    fprintf(fp, "    \"pp_ibl_mult\": %.6f,\n", pp_ibl_mult);
    fprintf(fp, "    \"sh_r\": [%.6f, %.6f, %.6f, %.6f],\n", sky_cb1[115*4+0], sky_cb1[115*4+1], sky_cb1[115*4+2], sky_cb1[115*4+3]);
    fprintf(fp, "    \"sh_g\": [%.6f, %.6f, %.6f, %.6f],\n", sky_cb1[116*4+0], sky_cb1[116*4+1], sky_cb1[116*4+2], sky_cb1[116*4+3]);
    fprintf(fp, "    \"sh_b\": [%.6f, %.6f, %.6f, %.6f]\n",  sky_cb1[117*4+0], sky_cb1[117*4+1], sky_cb1[117*4+2], sky_cb1[117*4+3]);
    fprintf(fp, "  },\n");
    fprintf(fp, "  \"atmospheric_fog\": {\n");
    fprintf(fp, "    \"b_visible\": %.6f,\n", pp_atmo_vis);
    fprintf(fp, "    \"ts_haze\": %.6f,\n", pp_ts_haze);
    fprintf(fp, "    \"eff_fog_mult\": %.6f,\n", af_cb1 ? af_cb1[105*4+0] : 0.0f);
    fprintf(fp, "    \"eff_dist_scale\": %.6f,\n", af_cb1 ? af_cb1[106*4+0] : 0.0f);
    fprintf(fp, "    \"eff_start_km\": %.6f,\n", af_cb1 ? af_cb1[107*4+0] : 0.0f);
    fprintf(fp, "    \"sky_rad_rgb\": [%.6f, %.6f, %.6f]\n",
        af_cb1 ? af_cb1[109*4+0] : 0.0f,
        af_cb1 ? af_cb1[109*4+1] : 0.0f,
        af_cb1 ? af_cb1[109*4+2] : 0.0f);
    fprintf(fp, "  },\n");
    fprintf(fp, "  \"eye_adaptation\": {\n");
    fprintf(fp, "    \"low_pct\": %.6f,\n", eye_p[0]);
    fprintf(fp, "    \"high_pct\": %.6f,\n", eye_p[1]);
    fprintf(fp, "    \"ae_min\": %.6f,\n", pp_ae_min);
    fprintf(fp, "    \"ae_max\": %.6f,\n", pp_ae_max);
    fprintf(fp, "    \"speed_up\": %.6f,\n", eye_p[6]);
    fprintf(fp, "    \"speed_down\": %.6f\n", eye_p[7]);
    fprintf(fp, "  },\n");
    fprintf(fp, "  \"tonemap\": {\n");
    fprintf(fp, "    \"sat\": %.6f,\n", pp_sat);
    fprintf(fp, "    \"contrast\": %.6f,\n", pp_contrast);
    fprintf(fp, "    \"bloom_int\": %.6f,\n", pp_bloom_int);
    fprintf(fp, "    \"bloom_thr\": %.6f,\n", pp_bloom_thr);
    fprintf(fp, "    \"vignette\": %.6f,\n", pp_vignette);
    fprintf(fp, "    \"dirt\": %.6f,\n", dirt);
    fprintf(fp, "    \"eff_expo\": %.6f,\n", eff_expo);
    fprintf(fp, "    \"lut_strip_loaded\": %s,\n", g_eye.lut_has_strip ? "true" : "false");
    fprintf(fp, "    \"film_cm0_cd2_cm1_ch3\": [%.6f, %.6f, %.6f, %.6f],\n",
        tm_cb0[22*4+0], tm_cb0[22*4+1], tm_cb0[22*4+2], tm_cb0[22*4+3]);
    fprintf(fp, "    \"film_ch1_ch2\": [%.6f, %.6f]\n", tm_cb0[23*4+0], tm_cb0[23*4+1]);
    fprintf(fp, "  }\n");
    fprintf(fp, "}\n");
    fclose(fp);
}

#endif /* OPENARK_WGPU_TRACE_H */
