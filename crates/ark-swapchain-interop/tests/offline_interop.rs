//! Comprehensive offline CPU-only test suite for `ark-swapchain-interop`.
//! Zero GPU / VRAM usage — safe to run anytime in parallel with Phase 2D.

use std::mem::{align_of, offset_of, size_of};
use std::ptr;

use ash::vk;

use ark_swapchain_interop::cabi::{
    ark_interop_abi_version, ark_interop_ack_skip_cleanup, ark_interop_begin_present,
    ark_interop_begin_resize, ark_interop_complete_present, ark_interop_complete_resize,
    ark_interop_create, ark_interop_destroy, ark_interop_get_mode, ark_interop_get_slate_handoff,
    ark_interop_get_stats, ark_interop_report_device_removed, ark_interop_set_mode,
    ark_interop_set_slate_handoff, ark_interop_try_arm_skip_cleanup, ark_interop_verify_luid,
    ArkInteropConfigC, ArkInteropHandle, ArkInteropStatsC, ArkPresentDecisionC,
    ARK_INTEROP_ERR_ABI_MISMATCH, ARK_INTEROP_ERR_DEVICE_REMOVED, ARK_INTEROP_ERR_INVALID_ARG,
    ARK_INTEROP_ERR_LUID_MISMATCH, ARK_INTEROP_ERR_NULL_PTR, ARK_INTEROP_ERR_STALE_EPOCH,
    ARK_INTEROP_OK, ARK_PRESENT_OUTCOME_DEVICE_REMOVED, ARK_PRESENT_OUTCOME_HOST_RENDER_ERROR,
    ARK_PRESENT_OUTCOME_IMPORT_FAILED, ARK_PRESENT_OUTCOME_OK,
};
use ark_swapchain_interop::d3d11_export::{
    D3d11ShareAccess, D3d11SlateSurfaceDesc, ExportedD3d11Surface, KeyedMutexProtocol,
    KeyedMutexTracker,
};
use ark_swapchain_interop::d3d12_export::{
    generate_slate_test_pattern_rgba8, D3d12ExportSet, D3d12SlateSurfaceDesc,
};
use ark_swapchain_interop::present_hook::{
    CutoverMode, FallbackReason, PresentDecision, PresentHookController, PresentOutcome,
};
use ark_swapchain_interop::vk_import::{
    pick_external_memory_type_index, select_physical_device_by_luid, VkAdapterCandidate,
    VkImportEpochTracker, VkImportedImageMeta, VK_EXT_EXTERNAL_MEMORY_WIN32,
    VK_EXT_EXTERNAL_SEMAPHORE_WIN32,
};
use ark_swapchain_interop::{
    dxgi_format, live_win32_handle_count, AdapterLuid, InteropError, InteropFormat,
    OwnedWin32Handle, SharedHandleKind, SlateCompositeHandoff, ENGINE_FLAVOR_ASA_UE58,
    ENGINE_FLAVOR_ASE_UE45, INTEROP_ABI_VERSION,
};

const RTX_3070_MOCK_LUID: AdapterLuid = AdapterLuid::from_parts(0x0001_2A4F, 0);
const IGPU_MOCK_LUID: AdapterLuid = AdapterLuid::from_parts(0x0000_9911, 0);

#[test]
fn luid_strict_matching_and_fail_closed_selection() {
    assert!(AdapterLuid::ZERO.is_zero());
    assert!(!AdapterLuid::ZERO.matches_strict(AdapterLuid::ZERO));
    assert!(RTX_3070_MOCK_LUID.matches_strict(RTX_3070_MOCK_LUID));
    assert!(!RTX_3070_MOCK_LUID.matches_strict(IGPU_MOCK_LUID));

    assert_eq!(
        D3d12ExportSet::verify_luid(AdapterLuid::ZERO, RTX_3070_MOCK_LUID),
        Err(InteropError::ZeroLuid)
    );
    assert_eq!(
        D3d12ExportSet::verify_luid(RTX_3070_MOCK_LUID, IGPU_MOCK_LUID),
        Err(InteropError::LuidMismatch {
            expected: RTX_3070_MOCK_LUID,
            actual: IGPU_MOCK_LUID,
        })
    );
    assert!(D3d12ExportSet::verify_luid(RTX_3070_MOCK_LUID, RTX_3070_MOCK_LUID).is_ok());

    let candidates = vec![
        VkAdapterCandidate {
            index: 0,
            device_name: "Integrated GPU".into(),
            luid_valid: true,
            luid: IGPU_MOCK_LUID,
            has_external_memory_win32: true,
            has_external_semaphore_win32: true,
            has_timeline_semaphore: true,
        },
        VkAdapterCandidate {
            index: 1,
            device_name: "NVIDIA GeForce RTX 3070".into(),
            luid_valid: true,
            luid: RTX_3070_MOCK_LUID,
            has_external_memory_win32: true,
            has_external_semaphore_win32: true,
            has_timeline_semaphore: true,
        },
    ];

    let picked = select_physical_device_by_luid(&candidates, RTX_3070_MOCK_LUID).unwrap();
    assert_eq!(picked.index, 1);
    assert_eq!(picked.device_name, "NVIDIA GeForce RTX 3070");

    // Unknown LUID fails closed with LuidMismatch.
    let unknown = AdapterLuid::from_parts(0xDEAD_BEEF, 1);
    assert!(matches!(
        select_physical_device_by_luid(&candidates, unknown),
        Err(InteropError::LuidMismatch { expected, .. }) if expected == unknown
    ));

    // Missing required Win32 extensions fail closed even if LUID matches.
    let mut no_ext_mem = candidates.clone();
    no_ext_mem[1].has_external_memory_win32 = false;
    assert_eq!(
        select_physical_device_by_luid(&no_ext_mem, RTX_3070_MOCK_LUID),
        Err(InteropError::MissingVulkanExtension(
            VK_EXT_EXTERNAL_MEMORY_WIN32
        ))
    );

    let mut no_ext_sem = candidates;
    no_ext_sem[1].has_external_semaphore_win32 = false;
    assert_eq!(
        select_physical_device_by_luid(&no_ext_sem, RTX_3070_MOCK_LUID),
        Err(InteropError::MissingVulkanExtension(
            VK_EXT_EXTERNAL_SEMAPHORE_WIN32
        ))
    );
}

#[test]
fn resize_epoch_invalidation_across_2_3_4_backbuffers() {
    let ctrl = PresentHookController::new(1920, 1080, 2, InteropFormat::R8G8B8A8Unorm).unwrap();
    ctrl.verify_adapter_luid(RTX_3070_MOCK_LUID, RTX_3070_MOCK_LUID)
        .unwrap();
    ctrl.set_slate_ready(true);
    assert_eq!(
        ctrl.set_hot_toggle(CutoverMode::FullCutoverWithSlate)
            .unwrap(),
        CutoverMode::FullCutoverWithSlate
    );

    // Epoch 1: 2 backbuffers (indices 0, 1 valid; index 2 fails closed).
    assert!(matches!(
        ctrl.begin_present(1),
        PresentDecision::RunFullCutoverWithSlate {
            epoch: 1,
            backbuffer_index: 1,
            ..
        }
    ));

    let mut tracker = VkImportEpochTracker::new();
    tracker.invalidate_for_resize(1);
    for slot in 0..2 {
        tracker
            .register_slot(VkImportedImageMeta {
                width: 1920,
                height: 1080,
                format: InteropFormat::R8G8B8A8Unorm,
                handle_kind: SharedHandleKind::D3d12Resource,
                resize_epoch: 1,
                slot_index: slot,
            })
            .unwrap();
    }
    assert_eq!(tracker.active_slot_count(), 2);

    // Resize 2 -> 3 backbuffers at 2560x1440.
    let tok2 = ctrl
        .begin_resize_buffers(2560, 1440, 3, InteropFormat::R10G10B10A2Unorm)
        .unwrap();
    assert_eq!(tok2.epoch, 2);
    // Present while resize is in progress MUST pass through to stock UE!
    assert_eq!(
        ctrl.begin_present(0),
        PresentDecision::PassThroughStockUe {
            reason: FallbackReason::ResizeInProgress,
            epoch: 2,
        }
    );
    assert!(!ctrl.should_skip_ue_3d());

    // Old epoch 1 slots are invalidated cleanly.
    assert_eq!(tracker.invalidate_for_resize(tok2.epoch), 2);
    assert!(matches!(
        tracker.get_slot(1, 0),
        Err(InteropError::ResizeEpochStale {
            expected: 2,
            actual: 1
        })
    ));

    let geom = ctrl.complete_resize_buffers(tok2, true, true).unwrap();
    assert_eq!(geom.width, 2560);
    assert_eq!(geom.height, 1440);
    assert_eq!(geom.buffer_count, 3);
    assert_eq!(geom.epoch, 2);

    // Slate not re-imported yet -> soft pass-through to StockUe until Slate ready.
    assert_eq!(
        ctrl.begin_present(2),
        PresentDecision::PassThroughStockUe {
            reason: FallbackReason::SlateNotReady,
            epoch: 2,
        }
    );

    ctrl.set_slate_ready(true);
    assert!(matches!(
        ctrl.begin_present(2),
        PresentDecision::RunFullCutoverWithSlate {
            epoch: 2,
            backbuffer_index: 2,
            ..
        }
    ));

    // Duplicate/replayed token completion fails closed with ResizeEpochStale.
    assert_eq!(
        ctrl.complete_resize_buffers(tok2, true, true),
        Err(InteropError::ResizeEpochStale {
            expected: 2,
            actual: 2
        })
    );

    // Resize 3 -> 2 backbuffers; passing old tok2 after epoch 3 started MUST fail.
    let tok3 = ctrl
        .begin_resize_buffers(1280, 720, 2, InteropFormat::R8G8B8A8Unorm)
        .unwrap();
    assert_eq!(tok3.epoch, 3);
    assert_eq!(
        ctrl.complete_resize_buffers(tok2, true, true),
        Err(InteropError::ResizeEpochStale {
            expected: 3,
            actual: 2
        })
    );
    let geom3 = ctrl.complete_resize_buffers(tok3, true, true).unwrap();
    assert_eq!(geom3.buffer_count, 2);
    ctrl.set_slate_ready(true);

    // Slot 2 is now out of range for 2-buffer swapchain -> fail-closed to StockUe.
    assert_eq!(
        ctrl.begin_present(2),
        PresentDecision::PassThroughStockUe {
            reason: FallbackReason::BackbufferOutOfRange,
            epoch: 3,
        }
    );
    assert_eq!(ctrl.active_mode(), CutoverMode::StockUe);
}

#[test]
fn hot_toggle_transitions_skip_cleanup_and_automatic_fail_closed() {
    let ctrl = PresentHookController::new(1920, 1080, 3, InteropFormat::R8G8B8A8Unorm).unwrap();

    // Cannot enter ShadowPreview or FullCutover before LUID verification.
    assert!(ctrl.set_hot_toggle(CutoverMode::ShadowPreview).is_err());
    assert_eq!(ctrl.active_mode(), CutoverMode::StockUe);

    // Verify LUID -> transition StockUe -> ShadowPreview -> FullCutoverWithSlate.
    ctrl.verify_adapter_luid(RTX_3070_MOCK_LUID, RTX_3070_MOCK_LUID)
        .unwrap();
    assert_eq!(
        ctrl.set_hot_toggle(CutoverMode::ShadowPreview).unwrap(),
        CutoverMode::ShadowPreview
    );
    assert_eq!(
        ctrl.begin_present(0),
        PresentDecision::RunShadowPreview {
            epoch: 1,
            backbuffer_index: 0,
        }
    );
    assert!(!ctrl.should_skip_ue_3d());

    ctrl.set_slate_ready(true);
    assert_eq!(
        ctrl.set_hot_toggle(CutoverMode::FullCutoverWithSlate)
            .unwrap(),
        CutoverMode::FullCutoverWithSlate
    );
    assert!(ctrl.should_skip_ue_3d());
    assert!(ctrl.arm_skip_renderer_cleanup());

    assert_eq!(
        ctrl.begin_present(1),
        PresentDecision::RunFullCutoverWithSlate {
            epoch: 1,
            backbuffer_index: 1,
            skip_renderer_cleanup_armed: true,
        }
    );
    ctrl.ack_skip_renderer_cleanup();
    ctrl.complete_present(PresentOutcome::Ok);
    assert_eq!(ctrl.stats().skip_cleanup_acks, 1);

    // Import failure triggers automatic fail-closed fallback to StockUe.
    ctrl.complete_present(PresentOutcome::ImportFailed);
    assert_eq!(ctrl.active_mode(), CutoverMode::StockUe);
    assert!(!ctrl.should_skip_ue_3d());
    assert_eq!(
        ctrl.stats().last_fallback_reason,
        FallbackReason::ImportFailed as u32
    );

    // Re-enable FullCutover, then trigger DeviceRemoved -> latched until explicit reset recovery.
    ctrl.set_hot_toggle(CutoverMode::FullCutoverWithSlate)
        .unwrap();
    ctrl.complete_present(PresentOutcome::DeviceRemoved);
    assert_eq!(ctrl.active_mode(), CutoverMode::StockUe);
    assert!(ctrl.stats().device_removed);
    assert_eq!(
        ctrl.set_hot_toggle(CutoverMode::FullCutoverWithSlate),
        Err(InteropError::DeviceRemoved)
    );

    // Explicit device reset recovery with valid LUID allows re-arming.
    ctrl.recover_after_device_reset(RTX_3070_MOCK_LUID, RTX_3070_MOCK_LUID)
        .unwrap();
    ctrl.set_slate_ready(true);
    assert_eq!(
        ctrl.set_hot_toggle(CutoverMode::FullCutoverWithSlate)
            .unwrap(),
        CutoverMode::FullCutoverWithSlate
    );
}

#[test]
fn raii_handle_teardown_zero_leaks_across_five_resize_cycles() {
    let baseline = live_win32_handle_count();

    // Null / INVALID_HANDLE_VALUE rejected cleanly without incrementing leak counter.
    assert_eq!(
        OwnedWin32Handle::new_mock(0, SharedHandleKind::D3d12Resource).unwrap_err(),
        InteropError::NullHandle
    );
    assert_eq!(
        OwnedWin32Handle::new_mock(-1, SharedHandleKind::D3d12Resource).unwrap_err(),
        InteropError::NullHandle
    );
    assert_eq!(live_win32_handle_count(), baseline);

    let sizes = [
        (1920, 1080, 2),
        (2560, 1440, 3),
        (1280, 720, 2),
        (3840, 2160, 3),
        (1920, 1080, 4),
    ];

    for (idx, &(w, h, bufs)) in sizes.iter().enumerate() {
        let epoch = (idx + 1) as u64;
        let export = D3d12ExportSet::new_mock(
            RTX_3070_MOCK_LUID,
            epoch,
            w,
            h,
            bufs,
            InteropFormat::R8G8B8A8Unorm,
            0x1000 + (idx as isize) * 0x100,
        )
        .unwrap();

        // 1 Slate + `bufs` backbuffers + 1 timeline fence.
        assert_eq!(
            live_win32_handle_count(),
            baseline + 2 + bufs as isize,
            "live handles should match cycle {epoch}"
        );

        let handoff = export.slate.as_slate_handoff();
        handoff.validate().unwrap();
        assert_eq!(handoff.width, w);
        assert_eq!(handoff.height, h);
        assert_eq!(handoff.dxgi_format, dxgi_format::R8G8B8A8_UNORM);
        assert!(export.backbuffer_for_epoch(epoch, bufs - 1).is_ok());
        assert!(matches!(
            export.backbuffer_for_epoch(epoch + 1, 0),
            Err(InteropError::ResizeEpochStale { .. })
        ));

        drop(export);
        assert_eq!(
            live_win32_handle_count(),
            baseline,
            "0 handles may remain after cycle {epoch} drop"
        );
    }

    // D3D11 ASE mock surface RAII check as well.
    let d3d11_desc = D3d11SlateSurfaceDesc::slate_rgba8_read_only(1920, 1080, true).unwrap();
    {
        let surf =
            ExportedD3d11Surface::new_mock(&d3d11_desc, RTX_3070_MOCK_LUID, 1, 0x5500).unwrap();
        assert_eq!(live_win32_handle_count(), baseline + 1);
        assert_eq!(surf.access, D3d11ShareAccess::ReadOnly);
        let handoff = surf.as_slate_handoff();
        handoff.validate().unwrap();
        assert_ne!(
            handoff.flags & SlateCompositeHandoff::FLAG_D3D11_KEYED_MUTEX,
            0
        );
    }
    assert_eq!(live_win32_handle_count(), baseline);
}

#[test]
fn d3d11_keyed_mutex_ping_pong_and_format_helpers() {
    let mut km = KeyedMutexTracker::new(KeyedMutexProtocol::default());
    assert_eq!(km.current_key(), 0);
    // Vulkan cannot acquire before D3D11 releases key 1.
    assert!(matches!(
        km.acquire_vulkan(),
        Err(InteropError::KeyedMutexTimeout { key: 1, .. })
    ));

    // Proper frame handoff: D3D11(0->1) -> Vulkan(1->0) -> D3D11(0->1).
    km.acquire_d3d11().unwrap();
    assert!(km.acquire_d3d11().is_err());
    km.release_d3d11().unwrap();
    assert_eq!(km.current_key(), 1);
    km.acquire_vulkan().unwrap();
    km.release_vulkan().unwrap();
    assert_eq!(km.current_key(), 0);

    // Format conversions & D3D12 256-byte row-pitch alignment.
    for (dxgi, vk_fmt, bpp) in [
        (dxgi_format::R8G8B8A8_UNORM, vk::Format::R8G8B8A8_UNORM, 4),
        (dxgi_format::B8G8R8A8_UNORM, vk::Format::B8G8R8A8_UNORM, 4),
        (
            dxgi_format::R10G10B10A2_UNORM,
            vk::Format::A2B10G10R10_UNORM_PACK32,
            4,
        ),
        (
            dxgi_format::R16G16B16A16_FLOAT,
            vk::Format::R16G16B16A16_SFLOAT,
            8,
        ),
    ] {
        let f = InteropFormat::from_dxgi(dxgi).unwrap();
        assert_eq!(f.as_vk(), vk_fmt);
        assert_eq!(f.bytes_per_pixel(), bpp);
    }
    assert!(InteropFormat::from_dxgi(dxgi_format::UNKNOWN).is_none());

    let slate_desc = D3d12SlateSurfaceDesc::alpha_cleared_rgba8(300, 200).unwrap();
    assert_eq!(slate_desc.aligned_row_pitch(), 1280); // 300*4 = 1200 -> 256B aligned = 1280

    let pat = generate_slate_test_pattern_rgba8(64, 64, 7);
    assert_eq!(pat.len(), 64 * 64 * 4);
    // Top-left transparent area (0,0) = [0,0,0,0]
    assert_eq!(&pat[0..4], &[0, 0, 0, 0]);
    // Gold badge at (8,8)
    let badge_idx = (8 * 64 + 8) * 4;
    assert_eq!(&pat[badge_idx..badge_idx + 4], &[245, 200, 72, 255]);
    // White crosshair at center (32,32)
    let center_idx = (32 * 64 + 32) * 4;
    assert_eq!(&pat[center_idx..center_idx + 4], &[255, 255, 255, 255]);
}

#[test]
fn vulkan_external_memory_type_picker_prefers_device_local() {
    let mut mem_props = vk::PhysicalDeviceMemoryProperties::default();
    mem_props.memory_type_count = 3;
    mem_props.memory_types[0].property_flags = vk::MemoryPropertyFlags::HOST_VISIBLE;
    mem_props.memory_types[1].property_flags = vk::MemoryPropertyFlags::DEVICE_LOCAL;
    mem_props.memory_types[2].property_flags =
        vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT;

    // Both type 0 and type 1 compatible -> prefers DEVICE_LOCAL (index 1).
    let picked = pick_external_memory_type_index(
        &mem_props,
        0b011,
        0b011,
        vk::MemoryPropertyFlags::empty(),
    )
    .unwrap();
    assert_eq!(picked, 1);

    // Disjoint masks -> NoMatchingMemoryType.
    assert_eq!(
        pick_external_memory_type_index(&mem_props, 0b001, 0b010, vk::MemoryPropertyFlags::empty()),
        Err(InteropError::NoMatchingMemoryType)
    );
}

#[test]
fn cabi_layout_validation_and_full_lifecycle() {
    // Exact binary layout compatibility with `ark_vk_renderer::scene_abi::SlateCompositeDesc` (56 bytes).
    assert_eq!(size_of::<SlateCompositeHandoff>(), 56);
    assert_eq!(align_of::<SlateCompositeHandoff>(), 8);
    assert_eq!(offset_of!(SlateCompositeHandoff, shared_handle_raw), 0);
    assert_eq!(offset_of!(SlateCompositeHandoff, width), 8);
    assert_eq!(offset_of!(SlateCompositeHandoff, height), 12);
    assert_eq!(offset_of!(SlateCompositeHandoff, dxgi_format), 16);
    assert_eq!(offset_of!(SlateCompositeHandoff, blend_mode), 20);
    assert_eq!(offset_of!(SlateCompositeHandoff, scissor_rect), 24);
    assert_eq!(offset_of!(SlateCompositeHandoff, ui_opacity), 40);
    assert_eq!(offset_of!(SlateCompositeHandoff, hdr_paper_white_nits), 44);
    assert_eq!(offset_of!(SlateCompositeHandoff, flags), 48);
    assert_eq!(offset_of!(SlateCompositeHandoff, reserved), 52);

    assert_eq!(ark_interop_abi_version(), INTEROP_ABI_VERSION);

    unsafe {
        // Null pointers & ABI mismatches fail closed cleanly.
        assert_eq!(
            ark_interop_create(ptr::null(), ptr::null_mut()),
            ARK_INTEROP_ERR_NULL_PTR
        );
        assert_eq!(ark_interop_destroy(ptr::null_mut()), ARK_INTEROP_OK);
        assert_eq!(ark_interop_get_mode(ptr::null()), 0);

        let mut handle: *mut ArkInteropHandle = ptr::null_mut();
        let mut bad_cfg = ArkInteropConfigC::new(
            ENGINE_FLAVOR_ASA_UE58,
            1920,
            1080,
            3,
            dxgi_format::R8G8B8A8_UNORM,
        );
        bad_cfg.magic = 0x1234_5678;
        assert_eq!(
            ark_interop_create(&bad_cfg, &mut handle),
            ARK_INTEROP_ERR_ABI_MISMATCH
        );
        assert!(handle.is_null());

        bad_cfg.magic = ark_swapchain_interop::INTEROP_ABI_MAGIC;
        bad_cfg.abi_version = 999;
        assert_eq!(
            ark_interop_create(&bad_cfg, &mut handle),
            ARK_INTEROP_ERR_ABI_MISMATCH
        );

        bad_cfg.abi_version = INTEROP_ABI_VERSION;
        bad_cfg.engine_flavor = 77;
        assert_eq!(
            ark_interop_create(&bad_cfg, &mut handle),
            ARK_INTEROP_ERR_INVALID_ARG
        );

        // LUID mismatch during create fails closed.
        let mut mismatch_cfg = ArkInteropConfigC::new(
            ENGINE_FLAVOR_ASA_UE58,
            1920,
            1080,
            3,
            dxgi_format::R8G8B8A8_UNORM,
        );
        mismatch_cfg.d3d_adapter_luid = RTX_3070_MOCK_LUID.to_u64();
        mismatch_cfg.vk_adapter_luid = IGPU_MOCK_LUID.to_u64();
        assert_eq!(
            ark_interop_create(&mismatch_cfg, &mut handle),
            ARK_INTEROP_ERR_LUID_MISMATCH
        );

        // Valid ASA DX12 lifecycle.
        let mut ok_cfg = ArkInteropConfigC::new(
            ENGINE_FLAVOR_ASA_UE58,
            1920,
            1080,
            3,
            dxgi_format::R8G8B8A8_UNORM,
        );
        ok_cfg.d3d_adapter_luid = RTX_3070_MOCK_LUID.to_u64();
        ok_cfg.vk_adapter_luid = RTX_3070_MOCK_LUID.to_u64();
        assert_eq!(ark_interop_create(&ok_cfg, &mut handle), ARK_INTEROP_OK);
        assert!(!handle.is_null());

        // Set Slate handoff + enable FullCutoverWithSlate.
        let slate = SlateCompositeHandoff::full_screen(
            1920,
            1080,
            InteropFormat::R8G8B8A8Unorm,
            0x2200,
            SlateCompositeHandoff::FLAG_D3D12_RESOURCE,
        );
        assert_eq!(ark_interop_set_slate_handoff(handle, &slate), ARK_INTEROP_OK);
        let mut read_slate = SlateCompositeHandoff::default();
        assert_eq!(
            ark_interop_get_slate_handoff(handle, &mut read_slate),
            ARK_INTEROP_OK
        );
        assert_eq!(read_slate, slate);

        assert_eq!(
            ark_interop_set_mode(handle, CutoverMode::FullCutoverWithSlate as u32),
            ARK_INTEROP_OK
        );
        assert_eq!(
            ark_interop_get_mode(handle),
            CutoverMode::FullCutoverWithSlate as u32
        );
        assert_eq!(ark_interop_try_arm_skip_cleanup(handle), 1);

        let mut dec = ArkPresentDecisionC::default();
        assert_eq!(ark_interop_begin_present(handle, 2, &mut dec), ARK_INTEROP_OK);
        assert_eq!(dec.action, CutoverMode::FullCutoverWithSlate as u32);
        assert_eq!(dec.backbuffer_index, 2);
        assert_eq!(dec.skip_renderer_cleanup_armed, 1);
        assert_eq!(ark_interop_ack_skip_cleanup(handle), ARK_INTEROP_OK);
        assert_eq!(
            ark_interop_complete_present(handle, ARK_PRESENT_OUTCOME_OK),
            ARK_INTEROP_OK
        );

        // ResizeBuffers 3 -> 2 buffers via C-ABI.
        let mut new_epoch = 0u64;
        assert_eq!(
            ark_interop_begin_resize(
                handle,
                1280,
                720,
                2,
                dxgi_format::R8G8B8A8_UNORM,
                &mut new_epoch
            ),
            ARK_INTEROP_OK
        );
        assert_eq!(new_epoch, 2);
        // Slate handoff cleared during resize -> stale epoch error on read.
        assert_eq!(
            ark_interop_get_slate_handoff(handle, &mut read_slate),
            ARK_INTEROP_ERR_STALE_EPOCH
        );
        // Wrong epoch rejected.
        assert_eq!(
            ark_interop_complete_resize(handle, 99, 1, 1),
            ARK_INTEROP_ERR_STALE_EPOCH
        );
        assert_eq!(
            ark_interop_complete_resize(handle, new_epoch, 1, 1),
            ARK_INTEROP_OK
        );

        // Host render error & import failure both fall back cleanly to StockUe.
        assert_eq!(
            ark_interop_complete_present(handle, ARK_PRESENT_OUTCOME_IMPORT_FAILED),
            ARK_INTEROP_OK
        );
        assert_eq!(ark_interop_get_mode(handle), CutoverMode::StockUe as u32);

        assert_eq!(
            ark_interop_set_mode(handle, CutoverMode::ShadowPreview as u32),
            ARK_INTEROP_OK
        );
        assert_eq!(
            ark_interop_complete_present(handle, ARK_PRESENT_OUTCOME_HOST_RENDER_ERROR),
            ARK_INTEROP_OK
        );
        assert_eq!(ark_interop_get_mode(handle), CutoverMode::StockUe as u32);

        // DeviceRemoved latches permanently until reset.
        assert_eq!(ark_interop_report_device_removed(handle), ARK_INTEROP_OK);
        assert_eq!(
            ark_interop_set_mode(handle, CutoverMode::ShadowPreview as u32),
            ARK_INTEROP_ERR_DEVICE_REMOVED
        );
        assert_eq!(
            ark_interop_complete_present(handle, ARK_PRESENT_OUTCOME_DEVICE_REMOVED),
            ARK_INTEROP_OK
        );

        let mut stats = ArkInteropStatsC::default();
        assert_eq!(ark_interop_get_stats(handle, &mut stats), ARK_INTEROP_OK);
        assert_eq!(stats.abi_version, INTEROP_ABI_VERSION);
        assert_eq!(stats.engine_flavor, ENGINE_FLAVOR_ASA_UE58);
        assert_eq!(stats.width, 1280);
        assert_eq!(stats.height, 720);
        assert_eq!(stats.buffer_count, 2);
        assert_eq!(stats.cutover_frames, 1);
        assert_eq!(stats.skip_cleanup_acks, 1);
        assert_ne!(stats.flags & ArkInteropStatsC::FLAG_DEVICE_REMOVED, 0);

        assert_eq!(ark_interop_destroy(handle), ARK_INTEROP_OK);

        // ASE D3D11 flavor create + verify_luid check.
        let mut ase_handle: *mut ArkInteropHandle = ptr::null_mut();
        let ase_cfg = ArkInteropConfigC::new(
            ENGINE_FLAVOR_ASE_UE45,
            1920,
            1080,
            2,
            dxgi_format::B8G8R8A8_UNORM,
        );
        assert_eq!(ark_interop_create(&ase_cfg, &mut ase_handle), ARK_INTEROP_OK);
        assert_eq!(
            ark_interop_verify_luid(
                ase_handle,
                RTX_3070_MOCK_LUID.to_u64(),
                RTX_3070_MOCK_LUID.to_u64()
            ),
            ARK_INTEROP_OK
        );
        assert_eq!(
            ark_interop_set_mode(ase_handle, CutoverMode::ShadowPreview as u32),
            ARK_INTEROP_OK
        );
        assert_eq!(ark_interop_destroy(ase_handle), ARK_INTEROP_OK);
    }
}

#[test]
fn validation_edge_cases_and_resize_failure_fail_closed() {
    // Invalid dims & buffer counts fail cleanly.
    assert!(PresentHookController::new(0, 1080, 3, InteropFormat::R8G8B8A8Unorm).is_err());
    assert!(PresentHookController::new(1920, 20_000, 3, InteropFormat::R8G8B8A8Unorm).is_err());
    assert!(PresentHookController::new(1920, 1080, 1, InteropFormat::R8G8B8A8Unorm).is_err());
    assert!(PresentHookController::new(1920, 1080, 5, InteropFormat::R8G8B8A8Unorm).is_err());

    // Equal D3D11 keyed-mutex keys rejected.
    let mut bad_km = D3d11SlateSurfaceDesc::slate_rgba8_read_only(640, 480, true).unwrap();
    bad_km.mutex_protocol.d3d11_acquire_key = 1;
    bad_km.mutex_protocol.vulkan_acquire_key = 1;
    assert!(bad_km.validate().is_err());

    // SlateCompositeHandoff edge validation.
    let mut bad_handoff = SlateCompositeHandoff::full_screen(
        1920,
        1080,
        InteropFormat::R8G8B8A8Unorm,
        0x1234,
        SlateCompositeHandoff::FLAG_D3D12_RESOURCE,
    );
    bad_handoff.ui_opacity = f32::NAN;
    assert!(bad_handoff.validate().is_err());
    bad_handoff.ui_opacity = 1.5;
    assert!(bad_handoff.validate().is_err());
    bad_handoff.ui_opacity = 1.0;
    bad_handoff.shared_handle_raw = 0;
    assert_eq!(bad_handoff.validate(), Err(InteropError::NullHandle));

    // Resize failure & post-resize LUID mismatch fail closed to StockUe.
    let ctrl = PresentHookController::new(1920, 1080, 3, InteropFormat::R8G8B8A8Unorm).unwrap();
    ctrl.verify_adapter_luid(RTX_3070_MOCK_LUID, RTX_3070_MOCK_LUID)
        .unwrap();
    ctrl.set_slate_ready(true);
    ctrl.set_hot_toggle(CutoverMode::FullCutoverWithSlate)
        .unwrap();

    let tok = ctrl
        .begin_resize_buffers(1280, 720, 2, InteropFormat::R8G8B8A8Unorm)
        .unwrap();
    assert!(ctrl.complete_resize_buffers(tok, false, true).is_err());
    assert_eq!(ctrl.active_mode(), CutoverMode::StockUe);
    assert_eq!(
        ctrl.stats().last_fallback_reason,
        FallbackReason::ResizeFailed as u32
    );

    ctrl.set_hot_toggle(CutoverMode::ShadowPreview).unwrap();
    let tok2 = ctrl
        .begin_resize_buffers(1920, 1080, 3, InteropFormat::R8G8B8A8Unorm)
        .unwrap();
    assert!(matches!(
        ctrl.complete_resize_buffers(tok2, true, false),
        Err(InteropError::LuidMismatch { .. })
    ));
    assert_eq!(ctrl.active_mode(), CutoverMode::StockUe);
    assert!(!ctrl.stats().luid_verified);
}

#[test]
fn concurrent_lock_free_present_resize_and_hot_toggle_stress() {
    use std::sync::Arc;
    use std::thread;

    let ctrl = Arc::new(
        PresentHookController::new(1920, 1080, 3, InteropFormat::R8G8B8A8Unorm).unwrap(),
    );
    ctrl.verify_adapter_luid(RTX_3070_MOCK_LUID, RTX_3070_MOCK_LUID)
        .unwrap();
    ctrl.set_slate_ready(true);
    ctrl.set_hot_toggle(CutoverMode::FullCutoverWithSlate)
        .unwrap();

    let c1 = Arc::clone(&ctrl);
    let present_thread = thread::spawn(move || {
        for i in 0..2_000u32 {
            let dec = c1.begin_present(i % 2);
            match dec {
                PresentDecision::PassThroughStockUe { epoch, .. }
                | PresentDecision::RunShadowPreview { epoch, .. }
                | PresentDecision::RunFullCutoverWithSlate { epoch, .. } => {
                    assert!(epoch >= 1);
                }
            }
            c1.complete_present(PresentOutcome::Ok);
        }
    });

    let c2 = Arc::clone(&ctrl);
    let toggle_thread = thread::spawn(move || {
        for i in 0..1_000u32 {
            let mode = match i % 3 {
                0 => CutoverMode::StockUe,
                1 => CutoverMode::ShadowPreview,
                _ => CutoverMode::FullCutoverWithSlate,
            };
            let _ = c2.set_hot_toggle(mode);
            if c2.arm_skip_renderer_cleanup() {
                c2.ack_skip_renderer_cleanup();
            }
        }
    });

    let c3 = Arc::clone(&ctrl);
    let resize_thread = thread::spawn(move || {
        for i in 0..100u32 {
            let (w, h, bufs) = if i % 2 == 0 {
                (2560, 1440, 3)
            } else {
                (1920, 1080, 2)
            };
            if let Ok(tok) =
                c3.begin_resize_buffers(w, h, bufs, InteropFormat::R8G8B8A8Unorm)
            {
                let _ = c3.complete_resize_buffers(tok, true, true);
                c3.set_slate_ready(true);
            }
        }
    });

    present_thread.join().unwrap();
    toggle_thread.join().unwrap();
    resize_thread.join().unwrap();

    let stats = ctrl.stats();
    assert_eq!(stats.total_presents, 2_000);
    assert_eq!(stats.resize_epoch, 101);
    assert!(!stats.resize_in_progress);
}

