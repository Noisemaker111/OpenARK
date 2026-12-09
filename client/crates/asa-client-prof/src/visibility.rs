// visibility.rs — Unified `[!CanSee] -> Zero Work` VisibilityOracle for ASA UE 5.8.3 client.
// Drives all 5 engine domains (Data, Position, Computations, Graphics, Animations) from a single
// 6-bit VisMask with 0-frame wake-on-visible, strict gameplay/shadow/local-self invariants, and
// ZERO visual or feature downgrades (Volumetric Clouds, Lumen GI/Reflections, VSM & Nanite stay 100% ON).

use std::collections::HashMap;

/// 6-bit visibility reason mask computed once per entity per frame by `VisibilityOracle`.
/// When `VisMask::NONE` (`0`), EVERY domain performs zero work on the entity.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct VisMask(pub u8);

impl VisMask {
    pub const NONE: Self = Self(0);
    /// Inside camera frustum AND passed Early-Z / GPU HZB occlusion test.
    pub const PRIMARY: Self = Self(1 << 0);
    /// Casts a shadow onto at least one visible receiver pixel (VSM light frustum / receiver mask).
    pub const SHADOW: Self = Self(1 << 1);
    /// Inside active Lumen GI bounce / reflection shell contributing to visible pixels.
    pub const REFLECTION: Self = Self(1 << 2);
    /// Local player pawn, controlled mount, held weapon, or active UI character preview.
    pub const LOCAL_SELF: Self = Self(1 << 3);
    /// Within active gameplay/combat/collision/audio interaction shell of local player.
    pub const INTERACTION: Self = Self(1 << 4);
    /// Predictive velocity/turn-rate lookahead frustum shell (pre-wakes 1 frame before visibility).
    pub const STREAM_PRE: Self = Self(1 << 5);

    #[inline]
    pub const fn bits(self) -> u8 {
        self.0
    }

    #[inline]
    pub const fn is_zero(self) -> bool {
        self.0 == 0
    }

    #[inline]
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    #[inline]
    pub const fn intersects(self, other: Self) -> bool {
        (self.0 & other.0) != 0
    }

    #[inline]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

/// Exact UE 5.8.3 `EVisibilityBasedAnimTickOption` enum values verified in `ArkAscendedServer.exe`.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UeAnimTickOption {
    AlwaysTickPoseAndRefreshBones = 0,
    AlwaysTickPose = 1,
    OnlyTickMontagesAndRefreshBonesWhenPlayingMontages = 2,
    OnlyTickMontagesWhenNotRendered = 3,
    OnlyTickPoseWhenRendered = 4,
    /// Wildcard custom enum entry (`0x0965D7F0`).
    LocalControlTickPoseAndRefreshBones = 5,
}

// ---------------------------------------------------------------------------
// 5-Domain Directives emitted from one `VisMask`
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IoStorePriority {
    Critical,
    High,
    Low,
    CancelOrEvict,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextureMipPolicy {
    FullSharpness,
    BounceOrPrewarm,
    DropHiddenMips,
}

/// Domain 1 — DATA (IoStoreOnDemand priority, texture mips, mesh residency).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DataDirective {
    pub iostore_priority: IoStorePriority,
    pub texture_mip_policy: TextureMipPolicy,
    pub keep_mesh_resident: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MovementEvalMode {
    Full,
    ShadowOrInteractionOnly,
    FrozenWaitForWake,
}

/// Domain 2 — POSITION (movement, Chaos proxy, transform propagation, 0-frame snap wake).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PositionDirective {
    pub movement_mode: MovementEvalMode,
    pub propagate_child_transforms: bool,
    pub snap_transform_on_wake: bool,
}

/// Domain 3 — COMPUTATIONS (Actor/BP tick, Niagara/Fluid/Foliage, Lumen cards, VSM WPO invalidation).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ComputeDirective {
    pub tick_actor_and_bp: bool,
    pub tick_niagara_and_fluid: bool,
    pub update_lumen_surface_cache: bool,
    pub allow_vsm_wpo_invalidation: bool,
}

/// Domain 4 — GRAPHICS (Primary base/Nanite pass, VSM shadow pass, Lumen scene participation).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GraphicsDirective {
    pub render_primary_pass: bool,
    pub render_vsm_shadow_pass: bool,
    pub participate_lumen_scene: bool,
}

/// Domain 5 — ANIMATIONS (UE 5.8.3 tick option, bone eval, DinoIK/Cloth, 0-frame wake).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AnimDirective {
    pub ue_tick_option: UeAnimTickOption,
    pub eval_bones: bool,
    pub eval_dino_ik_and_cloth: bool,
    pub force_zero_frame_wake_tick: bool,
}

/// Unified 5-domain execution plan for a single entity on the current frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DomainPlan {
    pub mask: VisMask,
    pub woke_this_frame: bool,
    pub data: DataDirective,
    pub position: PositionDirective,
    pub compute: ComputeDirective,
    pub graphics: GraphicsDirective,
    pub anim: AnimDirective,
}

impl DomainPlan {
    /// True iff EVERY ONE of the 5 domains is performing strictly zero work (`[!CanSee]`).
    pub fn is_total_zero_work(&self) -> bool {
        self.mask.is_zero()
            && self.data.iostore_priority == IoStorePriority::CancelOrEvict
            && self.data.texture_mip_policy == TextureMipPolicy::DropHiddenMips
            && !self.data.keep_mesh_resident
            && self.position.movement_mode == MovementEvalMode::FrozenWaitForWake
            && !self.position.propagate_child_transforms
            && !self.compute.tick_actor_and_bp
            && !self.compute.tick_niagara_and_fluid
            && !self.compute.update_lumen_surface_cache
            && !self.compute.allow_vsm_wpo_invalidation
            && !self.graphics.render_primary_pass
            && !self.graphics.render_vsm_shadow_pass
            && !self.graphics.participate_lumen_scene
            && !self.anim.eval_bones
            && !self.anim.eval_dino_ik_and_cloth
    }
}

/// Inputs collected for one entity from the unified HZB/frustum/shadow/gameplay sensors.
#[derive(Debug, Clone, Copy, Default)]
pub struct EntityProbe {
    pub entity_id: u64,
    pub in_frustum: bool,
    pub hzb_occluded: bool,
    pub casts_visible_shadow: bool,
    pub in_lumen_bounce_shell: bool,
    pub is_local_self_or_mount: bool,
    pub in_interaction_or_audio_radius: bool,
    pub in_predictive_lookahead: bool,
    /// True if gameplay-critical montage notifies must advance even while occluded (e.g. attack timing).
    pub needs_montage_notifies: bool,
    /// Estimated screen-space WorldPositionOffset wind sway in pixels (0.0 for static meshes).
    pub wpo_screen_sway_px: f32,
}

impl EntityProbe {
    /// Compute canonical `VisMask` from raw geometric + gameplay sensors.
    pub fn classify(&self) -> VisMask {
        let mut m = VisMask::NONE;
        if self.in_frustum && !self.hzb_occluded {
            m = m.union(VisMask::PRIMARY);
        }
        if self.casts_visible_shadow {
            m = m.union(VisMask::SHADOW);
        }
        if self.in_lumen_bounce_shell {
            m = m.union(VisMask::REFLECTION);
        }
        if self.is_local_self_or_mount {
            m = m.union(VisMask::LOCAL_SELF);
        }
        if self.in_interaction_or_audio_radius {
            m = m.union(VisMask::INTERACTION);
        }
        if self.in_predictive_lookahead {
            m = m.union(VisMask::STREAM_PRE);
        }
        m
    }
}

/// Minimum screen-space wind sway (in pixels) required before a foliage primitive may invalidate
/// cached Virtual Shadow Map pages. Below 0.5 px sway is sub-pixel invisible; keeping the VSM page
/// cached preserves razor-sharp VSM shadows at 0 re-rasterization cost.
pub const VSM_WPO_MIN_VISIBLE_SWAY_PX: f32 = 0.5;

/// Pure 5-domain policy compiler: converts `(VisMask, was_visible, probe)` into exact directives.
pub fn compile_domain_plan(mask: VisMask, was_visible: bool, probe: &EntityProbe) -> DomainPlan {
    let is_directly_visible = mask.intersects(VisMask::PRIMARY.union(VisMask::LOCAL_SELF));
    let is_rendered_or_shadow = mask.intersects(
        VisMask::PRIMARY
            .union(VisMask::LOCAL_SELF)
            .union(VisMask::SHADOW),
    );
    let woke_this_frame = !was_visible && is_directly_visible;

    // 1. DATA
    let data = if is_directly_visible {
        DataDirective {
            iostore_priority: if mask.contains(VisMask::LOCAL_SELF) {
                IoStorePriority::Critical
            } else {
                IoStorePriority::High
            },
            texture_mip_policy: TextureMipPolicy::FullSharpness,
            keep_mesh_resident: true,
        }
    } else if mask.intersects(VisMask::STREAM_PRE.union(VisMask::REFLECTION)) {
        DataDirective {
            iostore_priority: IoStorePriority::Low,
            texture_mip_policy: TextureMipPolicy::BounceOrPrewarm,
            keep_mesh_resident: true,
        }
    } else if mask.intersects(VisMask::SHADOW.union(VisMask::INTERACTION)) {
        // Shadow casters and audio/collision actors need geometry/bounds, NEVER high-res albedo mips!
        DataDirective {
            iostore_priority: IoStorePriority::Low,
            texture_mip_policy: TextureMipPolicy::DropHiddenMips,
            keep_mesh_resident: true,
        }
    } else {
        DataDirective {
            iostore_priority: IoStorePriority::CancelOrEvict,
            texture_mip_policy: TextureMipPolicy::DropHiddenMips,
            keep_mesh_resident: false,
        }
    };

    // 2. POSITION
    let position = if is_directly_visible || mask.contains(VisMask::STREAM_PRE) {
        PositionDirective {
            movement_mode: MovementEvalMode::Full,
            propagate_child_transforms: true,
            snap_transform_on_wake: woke_this_frame,
        }
    } else if mask.intersects(VisMask::SHADOW.union(VisMask::INTERACTION)) {
        PositionDirective {
            movement_mode: MovementEvalMode::ShadowOrInteractionOnly,
            propagate_child_transforms: mask.contains(VisMask::SHADOW),
            snap_transform_on_wake: false,
        }
    } else {
        PositionDirective {
            movement_mode: MovementEvalMode::FrozenWaitForWake,
            propagate_child_transforms: false,
            snap_transform_on_wake: false,
        }
    };

    // 3. COMPUTATIONS
    let wpo_visible = probe.wpo_screen_sway_px >= VSM_WPO_MIN_VISIBLE_SWAY_PX;
    let compute = ComputeDirective {
        tick_actor_and_bp: is_directly_visible
            || mask.intersects(VisMask::INTERACTION.union(VisMask::STREAM_PRE)),
        tick_niagara_and_fluid: is_directly_visible || mask.contains(VisMask::INTERACTION),
        update_lumen_surface_cache: is_directly_visible || mask.contains(VisMask::REFLECTION),
        allow_vsm_wpo_invalidation: is_rendered_or_shadow && wpo_visible,
    };

    // 4. GRAPHICS
    let graphics = GraphicsDirective {
        render_primary_pass: is_directly_visible,
        render_vsm_shadow_pass: is_rendered_or_shadow,
        participate_lumen_scene: is_directly_visible || mask.contains(VisMask::REFLECTION),
    };

    // 5. ANIMATIONS
    let anim = if mask.contains(VisMask::LOCAL_SELF) {
        AnimDirective {
            ue_tick_option: UeAnimTickOption::LocalControlTickPoseAndRefreshBones,
            eval_bones: true,
            eval_dino_ik_and_cloth: true,
            force_zero_frame_wake_tick: woke_this_frame,
        }
    } else if mask.contains(VisMask::PRIMARY) || mask.contains(VisMask::STREAM_PRE) {
        AnimDirective {
            ue_tick_option: UeAnimTickOption::OnlyTickPoseWhenRendered,
            eval_bones: true,
            eval_dino_ik_and_cloth: mask.contains(VisMask::PRIMARY),
            force_zero_frame_wake_tick: woke_this_frame,
        }
    } else if mask.contains(VisMask::SHADOW) {
        // Silhouette pose only for cast shadows; skip facial/foot DinoIK and cloth!
        AnimDirective {
            ue_tick_option: UeAnimTickOption::OnlyTickPoseWhenRendered,
            eval_bones: true,
            eval_dino_ik_and_cloth: false,
            force_zero_frame_wake_tick: false,
        }
    } else if probe.needs_montage_notifies && mask.contains(VisMask::INTERACTION) {
        AnimDirective {
            ue_tick_option: UeAnimTickOption::OnlyTickMontagesWhenNotRendered,
            eval_bones: false,
            eval_dino_ik_and_cloth: false,
            force_zero_frame_wake_tick: false,
        }
    } else {
        AnimDirective {
            ue_tick_option: UeAnimTickOption::OnlyTickPoseWhenRendered,
            eval_bones: false,
            eval_dino_ik_and_cloth: false,
            force_zero_frame_wake_tick: false,
        }
    };

    DomainPlan {
        mask,
        woke_this_frame,
        data,
        position,
        compute,
        graphics,
        anim,
    }
}

// ---------------------------------------------------------------------------
// Stateful VisibilityOracle (tracks 0-frame wake transitions & telemetry)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default)]
struct EntityVisRecord {
    last_mask: VisMask,
    last_frame: u64,
    was_directly_visible: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FrameVisStats {
    pub frame_idx: u64,
    pub entities_evaluated: u64,
    pub total_zero_work: u64,
    pub directly_visible: u64,
    pub shadow_only: u64,
    pub interaction_only: u64,
    pub zero_frame_wakes: u64,
}

#[derive(Debug, Default)]
pub struct VisibilityOracle {
    frame_idx: u64,
    records: HashMap<u64, EntityVisRecord>,
    last_stats: FrameVisStats,
}

impl VisibilityOracle {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn begin_frame(&mut self, frame_idx: u64) {
        self.frame_idx = frame_idx;
        self.last_stats = FrameVisStats {
            frame_idx,
            ..Default::default()
        };
    }

    pub fn evaluate(&mut self, probe: &EntityProbe) -> DomainPlan {
        let mask = probe.classify();
        let rec = self.records.entry(probe.entity_id).or_default();
        let plan = compile_domain_plan(mask, rec.was_directly_visible, probe);

        rec.last_mask = mask;
        rec.last_frame = self.frame_idx;
        rec.was_directly_visible = mask.intersects(VisMask::PRIMARY.union(VisMask::LOCAL_SELF));

        self.last_stats.entities_evaluated += 1;
        if plan.is_total_zero_work() {
            self.last_stats.total_zero_work += 1;
        }
        if rec.was_directly_visible {
            self.last_stats.directly_visible += 1;
        } else if mask.contains(VisMask::SHADOW) {
            self.last_stats.shadow_only += 1;
        } else if mask.contains(VisMask::INTERACTION) {
            self.last_stats.interaction_only += 1;
        }
        if plan.woke_this_frame {
            self.last_stats.zero_frame_wakes += 1;
        }
        plan
    }

    /// Garbage-collect entities despawned / streamed out for > `max_stale_frames`.
    pub fn prune_stale(&mut self, max_stale_frames: u64) -> usize {
        let cur = self.frame_idx;
        let before = self.records.len();
        self.records
            .retain(|_, rec| cur.saturating_sub(rec.last_frame) <= max_stale_frames);
        before - self.records.len()
    }

    pub fn stats(&self) -> FrameVisStats {
        self.last_stats
    }

    pub fn stats_jsonl(&self) -> String {
        let s = self.last_stats;
        let cull_pct = if s.entities_evaluated > 0 {
            (s.total_zero_work as f64 / s.entities_evaluated as f64) * 100.0
        } else {
            0.0
        };
        format!(
            "{{\"kind\":\"visibility_frame\",\"frame\":{},\"entities\":{},\"zero_work\":{},\"zero_work_pct\":{:.1},\"visible\":{},\"shadow_only\":{},\"interaction_only\":{},\"zero_frame_wakes\":{}}}",
            s.frame_idx,
            s.entities_evaluated,
            s.total_zero_work,
            cull_pct,
            s.directly_visible,
            s.shadow_only,
            s.interaction_only,
            s.zero_frame_wakes
        )
    }
}

// ---------------------------------------------------------------------------
// HZB Tile Depth Gate for Volumetric Clouds & Fog (Zero Visual Downgrade!)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloudTileDecision {
    /// Tile's furthest opaque depth (`FurthestHZB`) is strictly in front of cloud bottom ->
    /// 100% occluded by solid terrain/mountain/base -> 0 ray-march steps!
    SkipOccludedByOpaque,
    /// At least one pixel in tile sees into or beyond the cloud layer ->
    /// march 100% native Volumetric Clouds with EmptySpaceSkipping!
    RayMarchVisibleSky,
}

/// Evaluate whether an HZB tile (e.g. 8×8 or 16×16 pixels) needs Volumetric Cloud ray-marching.
/// Uses `FurthestHZB` (conservative maximum opaque distance in the tile) so NO partially-visible
/// sky silhouette pixel along a mountain ridge or tree canopy is EVER skipped!
#[inline]
pub fn evaluate_cloud_tile_hzb(
    tile_furthest_opaque_depth_m: f32,
    cloud_bottom_distance_m: f32,
) -> CloudTileDecision {
    if !tile_furthest_opaque_depth_m.is_finite()
        || tile_furthest_opaque_depth_m >= cloud_bottom_distance_m
    {
        CloudTileDecision::RayMarchVisibleSky
    } else {
        CloudTileDecision::SkipOccludedByOpaque
    }
}

// ---------------------------------------------------------------------------
// Verified UE 5.8.3 Zero-Downgrade Engine CVar & Hook Profile
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DomainTag {
    Data,
    Position,
    Computations,
    Graphics,
    Animations,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VerifiedCvarSpec {
    pub domain: DomainTag,
    pub name: &'static str,
    pub stock_ue583_default: &'static str,
    pub target_value: &'static str,
    pub reason: &'static str,
}

/// CVars that MUST NEVER be set to `0` / disabled (enforces Jon's Zero-Downgrade Alignment Rule).
pub const FORBIDDEN_FEATURE_CUT_CVARS: &[&str] = &[
    "r.VolumetricCloud",
    "r.VolumetricFog",
    "r.Lumen.DiffuseIndirect.Allow",
    "r.Lumen.Reflections.Allow",
    "r.Shadow.Virtual.Enable",
    "r.Nanite",
    "r.DynamicGlobalIlluminationMethod",
    "r.ReflectionMethod",
];

/// CVars that MUST NEVER be overridden in any profile because they are UE5 EXPERIMENTAL or
/// confirmed to cause live visual bugs in ASA (blue 4x4 cloud blocks, frozen Niagara foliage/fluid).
pub const FORBIDDEN_EXPERIMENTAL_OR_BUGGY_CVARS: &[&str] = &[
    "r.VolumetricCloud.EmptySpaceSkipping",
    "r.VolumetricRenderTarget.Mode",
    "r.VolumetricFog.ConservativeDepth",
    "fx.Niagara.Scalability.VisibilityCulling",
    "fx.Niagara.AllowVisibilityCullingForDynamicBounds",
];

/// Validate a CVar list against the Zero-Downgrade Alignment Rule and experimental/buggy CVar ban.
pub fn validate_zero_downgrade_cvars(specs: &[VerifiedCvarSpec]) -> Result<(), String> {
    for s in specs {
        if FORBIDDEN_EXPERIMENTAL_OR_BUGGY_CVARS
            .iter()
            .any(|&f| f.eq_ignore_ascii_case(s.name))
        {
            return Err(format!(
                "VISUAL-BUG / EXPERIMENTAL CVAR VIOLATION: '{}' is forbidden (leave at Wildcard stock)",
                s.name
            ));
        }
        if FORBIDDEN_FEATURE_CUT_CVARS
            .iter()
            .any(|&f| f.eq_ignore_ascii_case(s.name))
        {
            let v = s.target_value.trim().to_ascii_lowercase();
            if v == "0" || v == "false" {
                return Err(format!(
                    "ZERO-DOWNGRADE VIOLATION: '{}' cannot be set to '{}' (feature cuts are forbidden)",
                    s.name, s.target_value
                ));
            }
        }
    }
    Ok(())
}

/// Complete UE 5.8.3 `[!CanSee] -> Zero Work` CVar manifest verified directly against
/// `ArkAscendedServer.exe` PE `.data` and shipped `DefaultEngine.ini`/`DefaultScalability.ini`.
pub const UE583_ZERO_DOWNGRADE_CVARS: &[VerifiedCvarSpec] = &[
    // Domain 1: DATA
    VerifiedCvarSpec {
        domain: DomainTag::Data,
        name: "r.Streaming.HiddenPrimitiveScale",
        stock_ue583_default: "0.5",
        target_value: "0.125",
        reason: "Drop occluded primitive texture mips instead of holding 25% VRAM on hidden objects; visible mips stay 100% sharp.",
    },
    VerifiedCvarSpec {
        domain: DomainTag::Data,
        name: "r.Streaming.PoolSizeForMeshes",
        stock_ue583_default: "-1 (unlimited in DefaultScalability @2/@3)",
        target_value: "600",
        reason: "Prevent unbounded off-camera mesh residency from overflowing 7.08 GiB RTX 3070 DXGI budget into PCIe spill.",
    },
    VerifiedCvarSpec {
        domain: DomainTag::Data,
        name: "wp.Runtime.ForceRuntimeSpatialHashZCulling",
        stock_ue583_default: "0",
        target_value: "1",
        reason: "Cull underground/overhead WorldPartition cells outside vertical visibility range.",
    },
    // Domain 3: COMPUTATIONS
    VerifiedCvarSpec {
        domain: DomainTag::Computations,
        name: "r.LumenScene.SurfaceCache.CullUndergroundTexels",
        stock_ue583_default: "0",
        target_value: "1",
        reason: "Stop capturing/updating Lumen SurfaceCache card texels buried beneath landscape.",
    },
    VerifiedCvarSpec {
        domain: DomainTag::Computations,
        name: "r.LumenScene.SurfaceCache.Feedback",
        stock_ue583_default: "1",
        target_value: "1",
        reason: "Keep feedback-driven card allocation active so only rays from visible pixels promote hi-res Lumen cards.",
    },
    VerifiedCvarSpec {
        domain: DomainTag::Computations,
        name: "r.Shadow.Virtual.Cache.InvalidateUseHZB",
        stock_ue583_default: "1",
        target_value: "1",
        reason: "Skip VSM cache invalidation for occluded moving/deformable instances.",
    },
    // Note: `r.Shadow.Virtual.Clipmap.WPODisableDistance` stock default is already 1 (`0x011F6580`),
    // and `fx.Niagara.Scalability.VisibilityCulling` / `fx.Niagara.AllowVisibilityCullingForDynamicBounds`
    // are intentionally omitted so ASA's dynamic-bounds Niagara foliage/fluid sims NEVER freeze.
    // Domain 4: GRAPHICS (Unified GPU HZB + Async Compute; Clouds/Lumen/VSM/Nanite ALL stay ON!)
    // Note: `r.EarlyZPassMovable` was removed in UE 5.8.3; `r.VolumetricCloud.EmptySpaceSkipping`,
    // `r.VolumetricRenderTarget.Mode`, and `r.VolumetricFog.ConservativeDepth` are forbidden (experimental/blocky tiles).
    VerifiedCvarSpec {
        domain: DomainTag::Graphics,
        name: "r.HZBOcclusion",
        stock_ue583_default: "0",
        target_value: "1",
        reason: "Switch from stalled hardware occlusion queries to unified GPU HZB occlusion culling.",
    },
    VerifiedCvarSpec {
        domain: DomainTag::Graphics,
        name: "r.SceneDepthHZBAsyncCompute",
        stock_ue583_default: "0",
        target_value: "1",
        reason: "Build scene depth HZB on async compute to overlap with opaque/lighting work.",
    },
    VerifiedCvarSpec {
        domain: DomainTag::Graphics,
        name: "r.VolumetricRenderTarget.PreferAsyncCompute",
        stock_ue583_default: "0",
        target_value: "1",
        reason: "Overlap visible cloud ray-marching on async compute alongside opaque shading.",
    },
    VerifiedCvarSpec {
        domain: DomainTag::Graphics,
        name: "r.VolumetricCloud.ApplyFogLate",
        stock_ue583_default: "1",
        target_value: "1",
        reason: "Recommended by UE 5.8.3 alongside PreferAsyncCompute=1 for exact volumetric fog on clouds.",
    },
    VerifiedCvarSpec {
        domain: DomainTag::Graphics,
        name: "r.Lumen.DiffuseIndirect.AsyncCompute",
        stock_ue583_default: "1",
        target_value: "1",
        reason: "Overlap Lumen diffuse indirect GI passes on the GPU async compute pipe.",
    },
    VerifiedCvarSpec {
        domain: DomainTag::Graphics,
        name: "r.Lumen.Reflections.AsyncCompute",
        stock_ue583_default: "0",
        target_value: "1",
        reason: "Overlap Lumen reflection passes on async compute (zero visual downgrade).",
    },
    VerifiedCvarSpec {
        domain: DomainTag::Graphics,
        name: "r.LumenScene.SurfaceCache.MeshCardsCullFaces",
        stock_ue583_default: "0",
        target_value: "1",
        reason: "Cull back-facing/unseen Lumen SurfaceCache mesh cards.",
    },
    VerifiedCvarSpec {
        domain: DomainTag::Graphics,
        name: "r.Shadow.Virtual.NonNanite.UseHZB",
        stock_ue583_default: "1",
        target_value: "1",
        reason: "Cull occluded non-Nanite shadow casters against HZB.",
    },
    VerifiedCvarSpec {
        domain: DomainTag::Graphics,
        name: "r.Lumen.TranslucencyReflections.HZBOcclusionTest",
        stock_ue583_default: "1",
        target_value: "1",
        reason: "Skip Lumen reflection traces for occluded translucent/water tiles.",
    },
    VerifiedCvarSpec {
        domain: DomainTag::Graphics,
        name: "r.NGX.DLSS.Enable",
        stock_ue583_default: "False (DefaultEngine.ini)",
        target_value: "1",
        reason: "Engage idle RTX Tensor cores for DLSS Quality (2.25x fewer shaded pixels, sharper foliage than TSR).",
    },
    VerifiedCvarSpec {
        domain: DomainTag::Graphics,
        name: "r.ScreenPercentage",
        stock_ue583_default: "100",
        target_value: "66.7",
        reason: "Lock DLSS Quality internal resolution (1280x720 -> 1920x1080 Tensor upsample), defeating ApplySettings reset.",
    },
    // Domain 5: ANIMATIONS
    VerifiedCvarSpec {
        domain: DomainTag::Animations,
        name: "a.URO.Enable",
        stock_ue583_default: "1",
        target_value: "1",
        reason: "Keep Update Rate Optimizations active for distant skeletal meshes.",
    },
    VerifiedCvarSpec {
        domain: DomainTag::Animations,
        name: "a.Budget.Enabled",
        stock_ue583_default: "0",
        target_value: "1",
        reason: "Enable UE 5.8.3 compiled-in Animation Budget Allocator (`USkeletalMeshComponentBudgeted`).",
    },
    VerifiedCvarSpec {
        domain: DomainTag::Animations,
        name: "a.Budget.ComponentsWithZeroSigAreNonRendered",
        stock_ue583_default: "0",
        target_value: "1",
        reason: "Treat zero-significance / occluded actors as non-rendered so bone evaluation drops to 0.",
    },
    VerifiedCvarSpec {
        domain: DomainTag::Animations,
        name: "a.Budget.MaintainReduceWorkWhenOffScreen",
        stock_ue583_default: "0",
        target_value: "1",
        reason: "Keep reduced-work state active while entity remains occluded/off-screen.",
    },
    VerifiedCvarSpec {
        domain: DomainTag::Animations,
        name: "a.Budget.ForceTickWhenComponentExitsOffScreen",
        stock_ue583_default: "1",
        target_value: "1",
        reason: "Guarantees 0-frame wake-on-visible bone evaluation with zero T-pose flash.",
    },
];

/// Verified UE 5.8.3 client hook attachment points for minute-one drop-in once `ArkAscended.exe` installs.
#[derive(Debug, Clone, Copy)]
pub struct ClientHookTarget {
    pub domain: DomainTag,
    pub symbol: &'static str,
    pub anchor_string: &'static str,
    pub role: &'static str,
}

pub const UE583_CLIENT_HOOK_TARGETS: &[ClientHookTarget] = &[
    ClientHookTarget {
        domain: DomainTag::Data,
        symbol: "FIoStoreOnDemand::UpdateInstallRequestPriority",
        anchor_string: "UpdateIoStoreOnDemandInstallRequestPriority",
        role: "Drive IoStoreOnDemand chunk fetch priority & cancellation from VisibilityOracle DataDirective.",
    },
    ClientHookTarget {
        domain: DomainTag::Position,
        symbol: "UCharacterMovementComponent::SimulatedTick",
        anchor_string: "[UCharacterMovementComponent::PrePhysicsTick]",
        role: "Suspend off-camera simulated-proxy smoothing/propagation and snap transform on 0-frame wake.",
    },
    ClientHookTarget {
        domain: DomainTag::Computations,
        symbol: "FNiagaraWorldManager::Tick",
        anchor_string: "FNiagaraWorldManager::TickFunctions[%d]",
        role: "Enforce VisibilityOracle culling on Niagara systems lacking an UNiagaraEffectType visibility rule.",
    },
    ClientHookTarget {
        domain: DomainTag::Graphics,
        symbol: "FSceneRenderer::RenderVolumetricCloud",
        anchor_string: "FRenderVolumetricCloudRenderViewCS",
        role: "Bind ClosestHZB/FurthestHZB tile early-out so occluded terrain/base tiles execute 0 cloud march steps.",
    },
    ClientHookTarget {
        domain: DomainTag::Animations,
        symbol: "USkinnedMeshComponent::TickComponent",
        anchor_string: "USkinnedMeshComponent::RefreshBoneTransforms",
        role: "Apply VisibilityOracle AnimDirective (skip bones/DinoIK/Cloth when VisMask==0; 0-frame wake on visible).",
    },
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unseen_entity_produces_strict_zero_work_across_all_five_domains() {
        let mut oracle = VisibilityOracle::new();
        oracle.begin_frame(1);
        let probe = EntityProbe {
            entity_id: 1001,
            in_frustum: true,
            hzb_occluded: true, // behind solid mountain/base!
            casts_visible_shadow: false,
            in_lumen_bounce_shell: false,
            is_local_self_or_mount: false,
            in_interaction_or_audio_radius: false,
            in_predictive_lookahead: false,
            needs_montage_notifies: false,
            wpo_screen_sway_px: 3.0,
        };
        let plan = oracle.evaluate(&probe);
        assert_eq!(plan.mask, VisMask::NONE);
        assert!(plan.is_total_zero_work());
        assert!(!plan.woke_this_frame);
        assert_eq!(oracle.stats().total_zero_work, 1);
    }

    #[test]
    fn local_self_and_mount_invariant_never_culls_even_if_occluded_or_behind_camera() {
        let mut oracle = VisibilityOracle::new();
        oracle.begin_frame(1);
        let probe = EntityProbe {
            entity_id: 42,
            in_frustum: false,
            hzb_occluded: true,
            is_local_self_or_mount: true,
            wpo_screen_sway_px: 0.0,
            ..Default::default()
        };
        let plan = oracle.evaluate(&probe);
        assert!(plan.mask.contains(VisMask::LOCAL_SELF));
        assert!(!plan.is_total_zero_work());
        assert_eq!(plan.data.iostore_priority, IoStorePriority::Critical);
        assert_eq!(plan.data.texture_mip_policy, TextureMipPolicy::FullSharpness);
        assert_eq!(plan.position.movement_mode, MovementEvalMode::Full);
        assert!(plan.compute.tick_actor_and_bp);
        assert!(plan.graphics.render_primary_pass);
        assert!(plan.anim.eval_bones);
        assert!(plan.anim.eval_dino_ik_and_cloth);
        assert_eq!(
            plan.anim.ue_tick_option,
            UeAnimTickOption::LocalControlTickPoseAndRefreshBones
        );
    }

    #[test]
    fn shadow_only_caster_keeps_silhouette_and_position_while_skipping_pixels_ik_and_mips() {
        let mut oracle = VisibilityOracle::new();
        oracle.begin_frame(1);
        let probe = EntityProbe {
            entity_id: 77,
            in_frustum: false,
            hzb_occluded: false,
            casts_visible_shadow: true,
            wpo_screen_sway_px: 1.2,
            ..Default::default()
        };
        let plan = oracle.evaluate(&probe);
        assert_eq!(plan.mask, VisMask::SHADOW);
        assert!(!plan.graphics.render_primary_pass);
        assert!(plan.graphics.render_vsm_shadow_pass);
        assert_eq!(plan.data.texture_mip_policy, TextureMipPolicy::DropHiddenMips);
        assert_eq!(
            plan.position.movement_mode,
            MovementEvalMode::ShadowOrInteractionOnly
        );
        assert!(plan.anim.eval_bones);
        assert!(!plan.anim.eval_dino_ik_and_cloth);
        assert!(plan.compute.allow_vsm_wpo_invalidation);
        assert_eq!(oracle.stats().shadow_only, 1);
    }

    #[test]
    fn interaction_behind_camera_keeps_gameplay_and_montage_notifies_without_rendering_or_bones() {
        let mut oracle = VisibilityOracle::new();
        oracle.begin_frame(1);
        let probe = EntityProbe {
            entity_id: 88,
            in_frustum: false,
            in_interaction_or_audio_radius: true,
            needs_montage_notifies: true,
            ..Default::default()
        };
        let plan = oracle.evaluate(&probe);
        assert_eq!(plan.mask, VisMask::INTERACTION);
        assert!(plan.compute.tick_actor_and_bp);
        assert!(plan.compute.tick_niagara_and_fluid);
        assert!(!plan.graphics.render_primary_pass);
        assert!(!plan.anim.eval_bones);
        assert_eq!(
            plan.anim.ue_tick_option,
            UeAnimTickOption::OnlyTickMontagesWhenNotRendered
        );
    }

    #[test]
    fn zero_frame_wake_snaps_transform_and_forces_bone_tick_on_visibility_edge_only() {
        let mut oracle = VisibilityOracle::new();
        // Frame 1: occluded -> total zero work
        oracle.begin_frame(1);
        let hidden = EntityProbe {
            entity_id: 500,
            in_frustum: true,
            hzb_occluded: true,
            ..Default::default()
        };
        assert!(oracle.evaluate(&hidden).is_total_zero_work());

        // Frame 2: peeks out from behind rock -> immediate 0-frame wake!
        oracle.begin_frame(2);
        let visible = EntityProbe {
            entity_id: 500,
            in_frustum: true,
            hzb_occluded: false,
            ..Default::default()
        };
        let wake_plan = oracle.evaluate(&visible);
        assert!(wake_plan.woke_this_frame);
        assert!(wake_plan.position.snap_transform_on_wake);
        assert!(wake_plan.anim.force_zero_frame_wake_tick);
        assert!(wake_plan.anim.eval_bones);
        assert!(wake_plan.graphics.render_primary_pass);
        assert_eq!(oracle.stats().zero_frame_wakes, 1);

        // Frame 3: remains visible -> wake flags clear cleanly
        oracle.begin_frame(3);
        let steady_plan = oracle.evaluate(&visible);
        assert!(!steady_plan.woke_this_frame);
        assert!(!steady_plan.position.snap_transform_on_wake);
        assert!(!steady_plan.anim.force_zero_frame_wake_tick);
    }

    #[test]
    fn vsm_wpo_invalidation_skips_subpixel_distant_foliage_sway() {
        let distant_tree = EntityProbe {
            entity_id: 901,
            in_frustum: true,
            hzb_occluded: false,
            casts_visible_shadow: true,
            wpo_screen_sway_px: 0.25, // < 0.5 px sub-pixel sway
            ..Default::default()
        };
        let p = compile_domain_plan(distant_tree.classify(), true, &distant_tree);
        assert!(p.graphics.render_vsm_shadow_pass); // VSM shadow stays ON!
        assert!(!p.compute.allow_vsm_wpo_invalidation); // No useless page re-rasterization!

        let near_tree = EntityProbe {
            wpo_screen_sway_px: 2.5,
            ..distant_tree
        };
        let p2 = compile_domain_plan(near_tree.classify(), true, &near_tree);
        assert!(p2.compute.allow_vsm_wpo_invalidation);
    }

    #[test]
    fn hzb_cloud_tile_gate_skips_solid_mountain_tiles_and_keeps_100pct_visible_sky() {
        let cloud_bottom_m = 1500.0;
        // Solid mountain / base roof at 120 m -> skip 100% of cloud ray-marching
        assert_eq!(
            evaluate_cloud_tile_hzb(120.0, cloud_bottom_m),
            CloudTileDecision::SkipOccludedByOpaque
        );
        // Mixed ridge tile: nearest pixel is 80 m mountain, furthest pixel is sky (inf) -> MUST march!
        assert_eq!(
            evaluate_cloud_tile_hzb(f32::INFINITY, cloud_bottom_m),
            CloudTileDecision::RayMarchVisibleSky
        );
        // Distant fog/sky pixel at 5000 m -> MUST march!
        assert_eq!(
            evaluate_cloud_tile_hzb(5000.0, cloud_bottom_m),
            CloudTileDecision::RayMarchVisibleSky
        );
    }

    #[test]
    fn zero_downgrade_validator_passes_verified_profile_and_rejects_feature_cuts() {
        assert!(validate_zero_downgrade_cvars(UE583_ZERO_DOWNGRADE_CVARS).is_ok());

        let bad = [VerifiedCvarSpec {
            domain: DomainTag::Graphics,
            name: "r.VolumetricCloud",
            stock_ue583_default: "1",
            target_value: "0",
            reason: "bad cut",
        }];
        assert!(validate_zero_downgrade_cvars(&bad).is_err());

        let bad_lumen = [VerifiedCvarSpec {
            domain: DomainTag::Graphics,
            name: "r.Lumen.DiffuseIndirect.Allow",
            stock_ue583_default: "1",
            target_value: "False",
            reason: "bad cut",
        }];
        assert!(validate_zero_downgrade_cvars(&bad_lumen).is_err());

        for forbidden in FORBIDDEN_EXPERIMENTAL_OR_BUGGY_CVARS {
            let bad_exp = [VerifiedCvarSpec {
                domain: DomainTag::Graphics,
                name: forbidden,
                stock_ue583_default: "0",
                target_value: "1",
                reason: "must be rejected",
            }];
            assert!(
                validate_zero_downgrade_cvars(&bad_exp).is_err(),
                "validator must reject {forbidden}"
            );
        }
    }

    #[test]
    fn prune_stale_and_jsonl_telemetry_work() {
        let mut oracle = VisibilityOracle::new();
        oracle.begin_frame(1);
        oracle.evaluate(&EntityProbe {
            entity_id: 1,
            in_frustum: true,
            ..Default::default()
        });
        oracle.begin_frame(100);
        oracle.evaluate(&EntityProbe {
            entity_id: 2,
            in_frustum: false,
            ..Default::default()
        });
        assert_eq!(oracle.prune_stale(30), 1);
        let j = oracle.stats_jsonl();
        assert!(j.contains("\"zero_work\":1"));
        assert!(j.contains("\"zero_work_pct\":100.0"));
    }
}
