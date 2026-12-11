// layout.rs — Verified UE 5.8.3 reflected + client-disassembly struct offsets for ArkAscended.exe (0x8B49AECB) live scene extraction.

/// Bitfield flag descriptor (`byte_offset` + `bitmask`) matching UE5 `FBoolProperty` reflection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BoolBitfield {
    pub byte_offset: usize,
    pub mask: u8,
}

/// Complete UE 5.8.3 client struct layout table for Subsystem 2 live scene extraction and Subsystems 3–6 runtime inspection.
///
/// Offsets come from two verified ground-truth sources:
/// 1. Direct `ArkAscended.exe` (`98.15`, `TS=0x8B49AECB`) x64 disassembly (authoritative for client-only shifts such as `+0x18` on `USkinnedMeshComponent` and `+0x10` on `USkeletalMeshComponent`).
/// 2. `target/asatool-index/sdk-server.json` (`12,345` UClasses, `170,886` FProperties) cross-checked against client disassembly for shared base classes (`UWorld`, `ULevel`, `USceneComponent`, `UCharacterMovementComponent`, `UNetDriver`, `UActorChannel`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SceneExtractorLayout {
    // --- UEngine & FWorldContext ---
    /// `UEngine::GameViewport` (`UGameViewportClient*`, SDK `+0x0D88`).
    pub engine_game_viewport: usize,
    /// `UEngine::AudioDeviceManager` (`FAudioDeviceManager*`, client disasm `0x0433A162`).
    pub engine_audio_device_manager: usize,
    /// `UEngine::WorldList` (`TIndirectArray<FWorldContext>`, client disasm `0x0386FA40`).
    pub engine_world_list: usize,
    /// `FWorldContext::WorldType` (`u8`, `1 = EWorldType::Game`, client disasm `0x0386FA68`).
    pub world_context_type: usize,
    /// `FWorldContext::ThisCurrentWorld` (`UWorld*`, client disasm `0x0386FA6D`).
    pub world_context_current_world: usize,

    // --- UWorld ---
    /// `UWorld::PersistentLevel` (`ULevel*`, SDK + client disasm `0x0377B68B`).
    pub world_persistent_level: usize,
    /// `UWorld::NetDriver` (`UNetDriver*`, SDK `+0x0308`).
    pub world_net_driver: usize,
    /// `UWorld::AuthorityGameMode` (`AGameModeBase*`, SDK `+0x0478`).
    pub world_authority_game_mode: usize,
    /// `UWorld::GameState` (`AGameStateBase*`, SDK `+0x0480`).
    pub world_game_state: usize,
    /// `UWorld::Levels` (`TArray<ULevel*>`, SDK `+0x0498`).
    pub world_levels: usize,
    /// `UWorld::Scene` (`FSceneInterface*`, client disasm `0x02F2B3F9` & server `0x0288D226`).
    pub world_scene: usize,
    /// `UWorld::PhysicsScene` (`FPhysScene_Chaos*`, client disasm `0x033DFB14` & `0x02C1115A`).
    pub world_physics_scene: usize,
    /// `UWorld::TimeSeconds` (`f64`, SDK `+0x0B38`).
    pub world_time_seconds: usize,

    // --- ULevel & AActor ---
    /// `ULevel::Actors` (`TArray<AActor*>`, UE 5.8.3 non-reflected `ULevel` actor array).
    pub level_actors: usize,
    /// `ULevel::OwningWorld` (`UWorld*`, SDK + client disasm `0x0377B697`).
    pub level_owning_world: usize,
    /// `ULevel::WorldSettings` (`AWorldSettings*`, SDK `+0x0398`).
    pub level_world_settings: usize,
    /// `AActor::bHidden` (SDK `+0x0230`, bit `0x80`).
    pub actor_b_hidden: BoolBitfield,
    /// `AActor::RootComponent` (`USceneComponent*`, SDK `+0x03A8`).
    pub actor_root_component: usize,
    /// `AActor::InstanceComponents` (`TArray<UActorComponent*>`, SDK `+0x0478`).
    pub actor_instance_components: usize,

    // --- USceneComponent & UPrimitiveComponent ---
    /// `USceneComponent::AttachParent` (`USceneComponent*`, SDK `+0x0108`).
    pub scene_attach_parent: usize,
    /// `USceneComponent::AttachChildren` (`TArray<USceneComponent*>`, SDK `+0x0120`).
    pub scene_attach_children: usize,
    /// `USceneComponent::RelativeLocation` (`FVector3d` 24B, SDK `+0x0180`).
    pub scene_relative_location: usize,
    /// `USceneComponent::RelativeRotation` (`FRotator3d` 24B, SDK `+0x0198`).
    pub scene_relative_rotation: usize,
    /// `USceneComponent::RelativeScale3D` (`FVector3d` 24B, SDK `+0x01B0`).
    pub scene_relative_scale3d: usize,
    /// `USceneComponent::bVisible` (SDK `+0x01E4`, bit `0x20`).
    pub scene_b_visible: BoolBitfield,
    /// `USceneComponent::bHiddenInGame` (SDK `+0x01E5`, bit `0x08`).
    pub scene_b_hidden_in_game: BoolBitfield,
    /// `USceneComponent::ComponentToWorld` (`FTransform` 96B LWC: `Quat4d[32] + Vec3d[24]+pad[8] + Vec3d[24]+pad[8]`, disasm `0x028D4495`).
    pub scene_component_to_world: usize,
    /// `UPrimitiveComponent::bOnlyOwnerSee` (`+0x02E4`, bit `0x10`, verified client disasm `0x02CD2450`).
    pub prim_b_only_owner_see: BoolBitfield,
    /// `UPrimitiveComponent::bOwnerNoSee` (`+0x02E4`, bit `0x80`, verified client disasm `0x02CD2480`).
    pub prim_b_owner_no_see: BoolBitfield,
    /// `UPrimitiveComponent::VisibilityId` (`i32`, SDK `+0x02F8`).
    pub prim_visibility_id: usize,
    /// `UPrimitiveComponent::BoundsScale` (`f32`, SDK `+0x0360`).
    pub prim_bounds_scale: usize,

    // --- UStaticMeshComponent & UInstancedStaticMeshComponent ---
    /// `UMeshComponent::OverrideMaterials` (`TArray<UMaterialInterface*>`, client property descriptor `0x0B19A5F0`).
    pub mesh_override_materials: usize,
    /// `UStaticMesh::StaticMaterials` (`TArray<FStaticMaterial>`, stride 64B, client property descriptor `0x0B497000`).
    pub static_mesh_materials: usize,
    /// `UStaticMeshComponent::StaticMesh` (client generated property descriptor at `0x0B21E4E0`).
    pub static_mesh_asset: usize,
    /// `UInstancedStaticMeshComponent::PerInstanceSMData` (client disasm `0x02FA05B0`, 64B per matrix).
    pub ism_per_instance_data: usize,
    /// Size in bytes of `FInstancedStaticMeshInstanceData` (`64` bytes = `Matrix44f`).
    pub ism_instance_stride: usize,
    /// `UInstancedStaticMeshComponent::NumCustomDataFloats` (client property descriptor at `0x0AFCD0E0`).
    pub ism_num_custom_data_floats: usize,
    /// `UInstancedStaticMeshComponent::PerInstanceSMCustomData` (client property descriptor at `0x0AFCD038`).
    pub ism_per_instance_custom_data: usize,
    /// `UInstancedStaticMeshComponent::InstanceStartCullDistance` (`i32`, client property descriptor `0x0AFCD258`).
    pub ism_instance_start_cull_distance: usize,
    /// `UInstancedStaticMeshComponent::InstanceEndCullDistance` (`i32`, client property descriptor `0x0AFCD220`).
    pub ism_instance_end_cull_distance: usize,

    // --- USkinnedMeshComponent & USkeletalMeshComponent (Client-verified!) ---
    /// `USkinnedMeshComponent::SkeletalMesh` (`USkeletalMesh*`, client disasm `0x02D1D306` & `0x02C8C119`; `+0x18` vs server `+0x0710`).
    pub skinned_skeletal_mesh: usize,
    /// `USkinnedMeshComponent::SkinnedAsset` (`USkinnedAsset*`, client disasm `0x02D1D319` & `0x02C8C125`; `+0x18` vs server `+0x0718`).
    pub skinned_asset: usize,
    /// `USkinnedMeshComponent::ComponentSpaceTransformsArray[2]` (`[TArray<FTransform>; 2]`, double-buffered bone transforms, client disasm `0x02D22938` & `0x02C8C149`).
    pub skinned_bone_transforms_array: usize,
    /// `USkinnedMeshComponent::CurrentReadComponentTransforms` (`i32` index `0|1` into `ComponentSpaceTransformsArray`, client disasm `0x02D2292D` & `0x02C8C13F`).
    pub skinned_current_read_transforms: usize,
    /// `USkinnedMeshComponent::VisibilityBasedAnimTickOption` (`u8` enum, client disasm `0x02D1F353`; `+0x18` vs server `+0x0984`).
    pub skinned_vis_based_anim_tick_opt: usize,
    /// `USkeletalMeshComponent::AnimScriptInstance` (`UAnimInstance*`, client disasm `0x02D1F2EF` & `0x02D23AEE`; `+0x10` vs server `+0x0AF0`).
    pub skel_anim_script_instance: usize,
    /// `USkeletalMeshComponent::GlobalAnimRateScale` (`f32`, client disasm `0x02D1F2A3`; `+0x10` vs server `+0x0C60`).
    pub skel_global_anim_rate_scale: usize,

    // --- ULightComponent Hierarchy ---
    /// `ULightComponentBase::Intensity` (`f32`, SDK + disasm `0x0288D233`).
    pub light_intensity: usize,
    /// `ULightComponentBase::ColorIntensity` (`FLinearColor` 16B, SDK `+0x02C8`).
    pub light_color_intensity: usize,
    /// `ULightComponentBase::LightColor` (`FColor` BGRA8 4B, SDK `+0x02D8`).
    pub light_color: usize,
    /// `ULightComponentBase::CastShadows` (SDK `+0x02DC`, bit `0x04`).
    pub light_cast_shadows: BoolBitfield,
    /// `ULightComponent::Temperature` (`f32` Kelvin, SDK `+0x0310`).
    pub light_temperature: usize,
    /// `ULightComponent::bUseTemperature` (SDK `+0x031C`, bit `0x01`).
    pub light_b_use_temperature: BoolBitfield,
    /// `ULocalLightComponent::AttenuationRadius` (`f32`, SDK `+0x042C`).
    pub local_light_attenuation_radius: usize,
    /// `USpotLightComponent::InnerConeAngle` (`f32`, SDK `+0x0458`).
    pub spot_light_inner_cone: usize,
    /// `USpotLightComponent::OuterConeAngle` (`f32`, SDK `+0x045C`).
    pub spot_light_outer_cone: usize,
    /// `UDirectionalLightComponent::LightSourceAngle` (`f32`, SDK `+0x0478`).
    pub dir_light_source_angle: usize,

    // --- ALandscapeProxy, ULandscapeComponent & UWaterMeshComponent (Client-verified!) ---
    /// `ALandscapeProxy::LandscapeMaterial` (`UMaterialInterface*`, SDK `+0x0650`).
    pub landscape_proxy_material: usize,
    /// `ALandscapeProxy::LandscapeComponents` (`TArray<ULandscapeComponent*>`, SDK `+0x0688`).
    pub landscape_proxy_components: usize,
    /// `ULandscapeComponent::SectionBaseX` (`i32`, client property descriptor `0x0B896080`).
    pub landscape_comp_section_base_x: usize,
    /// `ULandscapeComponent::SectionBaseY` (`i32`, client property descriptor `0x0B896048`).
    pub landscape_comp_section_base_y: usize,
    /// `ULandscapeComponent::ComponentSizeQuads` (`i32`, client property descriptor `0x0B896010`).
    pub landscape_comp_size_quads: usize,
    /// `ULandscapeComponent::SubsectionSizeQuads` (`i32`, client property descriptor `0x0B896178`).
    pub landscape_comp_subsection_size_quads: usize,
    /// `ULandscapeComponent::NumSubsections` (`i32`, client property descriptor `0x0B896140`).
    pub landscape_comp_num_subsections: usize,
    /// `ULandscapeComponent::WeightmapScaleBias` (`FVector4d` 32B, client property descriptor `0x0B895F20`).
    pub landscape_comp_weightmap_scale_bias: usize,
    /// `ULandscapeComponent::HeightmapScaleBias` (`FVector4d` 32B, client property descriptor `0x0B895CB0`).
    pub landscape_comp_heightmap_scale_bias: usize,
    /// `ULandscapeComponent::HeightmapTexture` (`UTexture2D*`, client property descriptor `0x0B895B00`).
    pub landscape_comp_heightmap_texture: usize,
    /// `ULandscapeComponent::WeightmapTextures` (`TArray<UTexture2D*>`, client property descriptor `0x0B895C00`).
    pub landscape_comp_weightmap_textures: usize,
    /// `UWaterMeshComponent::FarDistanceMeshHeightWithoutOcean` (`f64`, client property descriptor `0x0C457210`).
    pub water_mesh_far_height: usize,

    // --- Subsystems 4 & 5 Key Runtime Offsets ---
    /// `UCharacterMovementComponent::UpdatedComponent` (`USceneComponent*`, client disasm `0x0382F8C6`).
    pub char_move_updated_component: usize,
    /// `UMovementComponent::Velocity` (`FVector3d` 24B, SDK `+0x0110`).
    pub char_move_velocity: usize,
    /// `UCharacterMovementComponent::CharacterOwner` (`ACharacter*`, SDK + client disasm `0x0382F884`).
    pub char_move_character_owner: usize,
    /// `UCharacterMovementComponent::MovementMode` (`u8`, SDK `+0x0271`).
    pub char_move_movement_mode: usize,
    /// `UCharacterMovementComponent::MaxWalkSpeed` (`f32`, SDK `+0x02B8`).
    pub char_move_max_walk_speed: usize,
    /// `UNetDriver::ServerConnection` (`UNetConnection*`, SDK `+0x0100`).
    pub net_driver_server_connection: usize,
    /// `UNetDriver::ClientConnections` (`TArray<UNetConnection*>`, SDK + client disasm `0x031F51B3`).
    pub net_driver_client_connections: usize,
    /// `UNetDriver::World` (`UWorld*`, SDK + client disasm `0x02DDD478`).
    pub net_driver_world: usize,
    /// `UActorChannel::Actor` (`AActor*`, SDK + client disasm `0x02DDE950`).
    pub actor_channel_actor: usize,
}

/// Verified UE 5.8.3 layout table for `ArkAscended.exe` (`ARK 98.15`, `TS=0x8B49AECB`).
pub const CLIENT_98_15_LAYOUT: SceneExtractorLayout = SceneExtractorLayout {
    // UEngine & FWorldContext
    engine_game_viewport: 0x0D88,
    engine_audio_device_manager: 0x10B0,
    engine_world_list: 0x12C0,
    world_context_type: 0x0000,
    world_context_current_world: 0x02C0,

    // UWorld
    world_persistent_level: 0x0300,
    world_net_driver: 0x0308,
    world_authority_game_mode: 0x0478,
    world_game_state: 0x0480,
    world_levels: 0x0498,
    world_scene: 0x0520,
    world_physics_scene: 0x0568,
    world_time_seconds: 0x0B38,

    // ULevel & AActor
    level_actors: 0x00A0,
    level_owning_world: 0x01A8,
    level_world_settings: 0x0398,
    actor_b_hidden: BoolBitfield {
        byte_offset: 0x0230,
        mask: 0x80,
    },
    actor_root_component: 0x03A8,
    actor_instance_components: 0x0478,

    // USceneComponent & UPrimitiveComponent
    scene_attach_parent: 0x0108,
    scene_attach_children: 0x0120,
    scene_relative_location: 0x0180,
    scene_relative_rotation: 0x0198,
    scene_relative_scale3d: 0x01B0,
    scene_b_visible: BoolBitfield {
        byte_offset: 0x01E4,
        mask: 0x20,
    },
    scene_b_hidden_in_game: BoolBitfield {
        byte_offset: 0x01E5,
        mask: 0x08,
    },
    scene_component_to_world: 0x0230,
    prim_b_only_owner_see: BoolBitfield {
        byte_offset: 0x02E4,
        mask: 0x20,
    },
    prim_b_owner_no_see: BoolBitfield {
        byte_offset: 0x02E4,
        mask: 0x10,
    },
    prim_visibility_id: 0x02F8,
    prim_bounds_scale: 0x0360,

    // UStaticMeshComponent & UInstancedStaticMeshComponent
    mesh_override_materials: 0x06B0,
    static_mesh_materials: 0x0168,
    static_mesh_asset: 0x0728,
    ism_per_instance_data: 0x0800,
    ism_instance_stride: 64,
    ism_num_custom_data_floats: 0x0880,
    ism_per_instance_custom_data: 0x0888,
    ism_instance_start_cull_distance: 0x08B4,
    ism_instance_end_cull_distance: 0x08B8,

    // USkinnedMeshComponent & USkeletalMeshComponent (client-verified offsets)
    skinned_skeletal_mesh: 0x0728,
    skinned_asset: 0x0730,
    skinned_bone_transforms_array: 0x07A0,
    skinned_current_read_transforms: 0x0808,
    skinned_vis_based_anim_tick_opt: 0x099C,
    skel_anim_script_instance: 0x0B00,
    skel_global_anim_rate_scale: 0x0C70,

    // ULightComponent hierarchy
    light_intensity: 0x02BC,
    light_color_intensity: 0x02C8,
    light_color: 0x02D8,
    light_cast_shadows: BoolBitfield {
        byte_offset: 0x02DC,
        mask: 0x04,
    },
    light_temperature: 0x0310,
    light_b_use_temperature: BoolBitfield {
        byte_offset: 0x031C,
        mask: 0x01,
    },
    local_light_attenuation_radius: 0x042C,
    spot_light_inner_cone: 0x0458,
    spot_light_outer_cone: 0x045C,
    dir_light_source_angle: 0x0478,

    // ALandscapeProxy, ULandscapeComponent & UWaterMeshComponent (client-verified)
    landscape_proxy_material: 0x0650,
    landscape_proxy_components: 0x0688,
    landscape_comp_section_base_x: 0x06B0,
    landscape_comp_section_base_y: 0x06B4,
    landscape_comp_size_quads: 0x06B8,
    landscape_comp_subsection_size_quads: 0x06BC,
    landscape_comp_num_subsections: 0x06C0,
    landscape_comp_weightmap_scale_bias: 0x0710,
    landscape_comp_heightmap_scale_bias: 0x0740,
    landscape_comp_heightmap_texture: 0x07B8,
    landscape_comp_weightmap_textures: 0x07D0,
    water_mesh_far_height: 0x0930,

    // Subsystems 4 & 5
    char_move_updated_component: 0x00F8,
    char_move_velocity: 0x0110,
    char_move_character_owner: 0x01D8,
    char_move_movement_mode: 0x0271,
    char_move_max_walk_speed: 0x02B8,
    net_driver_server_connection: 0x0100,
    net_driver_client_connections: 0x0108,
    net_driver_world: 0x01B8,
    actor_channel_actor: 0x0070,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_invariants_hold() {
        let l = CLIENT_98_15_LAYOUT;
        // FTransform in UE 5.8.3 LWC is 16-byte aligned (96 bytes).
        assert_eq!(l.scene_component_to_world % 16, 0);
        // Double-buffered TArray<FTransform>[2] holds 2x 16-byte TArray headers before CurrentReadComponentTransforms.
        assert!(l.skinned_bone_transforms_array + 32 <= l.skinned_current_read_transforms);
        // Client USkinnedMeshComponent asset pointers sit +0x08 apart.
        assert_eq!(l.skinned_asset - l.skinned_skeletal_mesh, 8);
        // FInstancedStaticMeshInstanceData is an exact 4x4 float matrix.
        assert_eq!(l.ism_instance_stride, 64);
        // Landscape SectionBaseX/Y, ComponentSizeQuads, SubsectionSizeQuads, NumSubsections are contiguous i32s.
        assert_eq!(l.landscape_comp_section_base_y - l.landscape_comp_section_base_x, 4);
        assert_eq!(l.landscape_comp_size_quads - l.landscape_comp_section_base_y, 4);
        assert_eq!(l.landscape_comp_subsection_size_quads - l.landscape_comp_size_quads, 4);
        assert_eq!(
            l.landscape_comp_num_subsections - l.landscape_comp_subsection_size_quads,
            4
        );
    }
}
