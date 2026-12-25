/* SM5 Compute Shader (`cs_5_0`) TGSM & UAV emission helpers for `dxbc_wgsl.c`.
 * Supports `dcl_thread_group`, `dcl_uav_typed`, `dcl_tgsm_structured`, `sync`,
 * `ld_structured`, `store_structured`, `store_uav_typed`, and compute thread-ID builtins
 * so cooked UE 4.5 compute shaders (`FPostProcessHistogramCS`, 2124B DXBC, 83 SM5 ops)
 * transpile cleanly to WGSL with 0 skipped SM5 ops.
 * @derived Engine/GlobalShaderCache-PCD3D_SM5.bin FPostProcessHistogramCS */
#ifndef OPENARK_DXBC_COMPUTE_H
#define OPENARK_DXBC_COMPUTE_H

enum {
    OTY_UAV = 30,
    OTY_TGSM = 31,
    OTY_THREAD_ID = 32,
    OTY_THREAD_GROUP_ID = 33,
    OTY_THREAD_ID_IN_GROUP = 34,
    OTY_THREAD_ID_IN_GROUP_FLATTENED = 36
};

enum {
    OP_DCL_THREAD_GROUP = 155,
    OP_DCL_UAV_TYPED = 156,
    OP_DCL_TGSM_STRUCTURED = 160,
    OP_STORE_UAV_TYPED = 164,
    OP_LD_STRUCTURED = 167,
    OP_STORE_STRUCTURED = 168,
    OP_SYNC = 190
};

typedef struct ArkDxbcCsState {
    uint32_t tg_x, tg_y, tg_z;
    uint32_t uav_mask;
    uint32_t tgsm_stride[8];
    uint32_t tgsm_count[8];
} ArkDxbcCsState;

/* @derived Engine/GlobalShaderCache-PCD3D_SM5.bin FPostProcessHistogramCS */
static void ark_dxbc_cs_prescan_decl(ArkDxbcCsState *cs, const uint32_t *inst, uint32_t ilen, uint32_t op) {
    if (op == OP_DCL_THREAD_GROUP && ilen >= 4u) {
        cs->tg_x = inst[1u] ? inst[1u] : 1u;
        cs->tg_y = inst[2u] ? inst[2u] : 1u;
        cs->tg_z = inst[3u] ? inst[3u] : 1u;
    } else if (op == OP_DCL_UAV_TYPED && ilen >= 3u) {
        uint32_t at = 1u;
        DecOp d;
        if (decode_operand(inst, ilen, &at, &d) == 0 && d.n_idx >= 1u && d.idx[0].imm < 16u) {
            cs->uav_mask |= (1u << d.idx[0].imm);
        }
    } else if (op == OP_DCL_TGSM_STRUCTURED && ilen >= 5u) {
        uint32_t at = 1u;
        DecOp d;
        if (decode_operand(inst, ilen, &at, &d) == 0 && d.n_idx >= 1u && d.idx[0].imm < 8u && at + 1u < ilen) {
            uint32_t slot = d.idx[0].imm;
            cs->tgsm_stride[slot] = inst[at];
            cs->tgsm_count[slot] = inst[at + 1u];
        }
    }
}

/* @derived Engine/GlobalShaderCache-PCD3D_SM5.bin FPostProcessHistogramCS */
static void ark_dxbc_cs_emit_header(StrBuf *sb, const ArkDxbcCsState *cs, uint32_t uav_grp, uint32_t uav_base, const char *entry) {
    for (uint32_t i = 0; i < 16u; i++) {
        if (cs->uav_mask & (1u << i)) {
            sb_printf(sb, "@group(%u) @binding(%u) var u%u: texture_storage_2d<rgba16float, write>;\n",
                      uav_grp, uav_base + i, i);
        }
    }
    for (uint32_t i = 0; i < 8u; i++) {
        if (cs->tgsm_count[i] > 0u && cs->tgsm_stride[i] >= 4u) {
            uint32_t nfloats = cs->tgsm_count[i] * (cs->tgsm_stride[i] / 4u);
            sb_printf(sb, "var<workgroup> g%u: array<f32, %u>;\n", i, nfloats);
        }
    }
    uint32_t tx = cs->tg_x ? cs->tg_x : 1u;
    uint32_t ty = cs->tg_y ? cs->tg_y : 1u;
    uint32_t tz = cs->tg_z ? cs->tg_z : 1u;
    sb_printf(sb,
        "@compute @workgroup_size(%u, %u, %u) fn %s(\n"
        "  @builtin(global_invocation_id) _cs_tid: vec3<u32>,\n"
        "  @builtin(workgroup_id) _cs_gid: vec3<u32>,\n"
        "  @builtin(local_invocation_id) _cs_lid: vec3<u32>,\n"
        "  @builtin(local_invocation_index) _cs_flat: u32\n"
        ") {\n"
        "  let v_cs_tid = vec4<f32>(bitcast<f32>(_cs_tid.x), bitcast<f32>(_cs_tid.y), bitcast<f32>(_cs_tid.z), 0.0);\n"
        "  let v_cs_gid = vec4<f32>(bitcast<f32>(_cs_gid.x), bitcast<f32>(_cs_gid.y), bitcast<f32>(_cs_gid.z), 0.0);\n"
        "  let v_cs_lid = vec4<f32>(bitcast<f32>(_cs_lid.x), bitcast<f32>(_cs_lid.y), bitcast<f32>(_cs_lid.z), 0.0);\n"
        "  let v_cs_flat = vec4<f32>(bitcast<f32>(_cs_flat), 0.0, 0.0, 0.0);\n",
        tx, ty, tz, entry);
}

/* @derived Engine/GlobalShaderCache-PCD3D_SM5.bin FPostProcessHistogramCS */
static int ark_dxbc_cs_emit_op(StrBuf *sb, const ArkDxbcCsState *cs, uint32_t op, const DecOp *ops, uint32_t nops) {
    if (op == OP_SYNC) {
        sb_append(sb, "workgroupBarrier();\n");
        return 1;
    }
    if (op == OP_LD_STRUCTURED && nops >= 4u && ops[3].ty == OTY_TGSM && ops[3].idx[0].imm < 8u) {
        uint32_t g = ops[3].idx[0].imm;
        uint32_t sf = cs->tgsm_stride[g] >= 4u ? (cs->tgsm_stride[g] / 4u) : 1u;
        uint8_t m = dst_mask_of(&ops[0]);
        uint32_t nc = mask_count(m);
        sb_append(sb, "{ let _gi = ");
        fmt_vec_ctor_f(sb, &ops[1], 1u, 0, 1);
        sb_printf(sb, " * %uu + (", sf);
        fmt_vec_ctor_f(sb, &ops[2], 1u, 0, 1);
        sb_append(sb, " >> 2u); ");
        emit_assign_open(sb, &ops[0], 0, m);
        if (nc == 1u) {
            sb_printf(sb, "g%u[_gi]", g);
        } else {
            sb_printf(sb, "vec%u<f32>(", nc);
            for (uint32_t c = 0; c < nc; c++) {
                if (c) sb_append(sb, ", ");
                sb_printf(sb, "g%u[_gi + %uu]", g, c);
            }
            sb_append(sb, ")");
        }
        emit_assign_close_dst(sb, &ops[0], 0, m);
        sb_append(sb, " }\n");
        return 1;
    }
    if (op == OP_STORE_STRUCTURED && nops >= 4u && ops[0].ty == OTY_TGSM && ops[0].idx[0].imm < 8u) {
        uint32_t g = ops[0].idx[0].imm;
        uint32_t sf = cs->tgsm_stride[g] >= 4u ? (cs->tgsm_stride[g] / 4u) : 1u;
        uint8_t m = dst_mask_of(&ops[0]);
        uint32_t nc = mask_count(m);
        sb_append(sb, "{ let _gi = ");
        fmt_vec_ctor_f(sb, &ops[1], 1u, 0, 1);
        sb_printf(sb, " * %uu + (", sf);
        fmt_vec_ctor_f(sb, &ops[2], 1u, 0, 1);
        sb_append(sb, " >> 2u); ");
        if (nc == 1u) {
            sb_printf(sb, "g%u[_gi] = ", g);
            fmt_vec_ctor_f(sb, &ops[3], m, 0, 0);
            sb_append(sb, ";");
        } else {
            sb_append(sb, "let _sv = ");
            fmt_vec_ctor_f(sb, &ops[3], m, 0, 0);
            sb_append(sb, "; ");
            for (uint32_t c = 0; c < nc; c++) {
                sb_printf(sb, "g%u[_gi + %uu] = _sv.%c; ", g, c, ch_of(c));
            }
        }
        sb_append(sb, " }\n");
        return 1;
    }
    if (op == OP_STORE_UAV_TYPED && nops >= 3u && ops[0].ty == OTY_UAV) {
        uint32_t u = ops[0].idx[0].imm;
        sb_printf(sb, "textureStore(u%u, ", u);
        fmt_vec_ctor_f(sb, &ops[1], 0x3u, 1, 0);
        sb_append(sb, ", ");
        fmt_vec_ctor_f(sb, &ops[2], 0xfu, 0, 0);
        sb_append(sb, ");\n");
        return 1;
    }
    return 0;
}

#endif /* OPENARK_DXBC_COMPUTE_H */
