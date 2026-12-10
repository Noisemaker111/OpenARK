//! Live headless D3D12 -> Vulkan shared-handle Slate overlay & timeline fence round-trip test.
//!
//! Marked `#[ignore]` so normal `cargo test` stays 100% CPU-only/offline and never collides with
//! Phase 2D GPU runs. Execute on an idle RTX 3070 (`compute status --fast` < 20% GPU) via:
//!
//! ```powershell
//! $env:CARGO_TARGET_DIR = "crates/ark-swapchain-interop/target"
//! cargo test --manifest-path crates/ark-swapchain-interop/Cargo.toml --test gpu_d3d12_vk_roundtrip -- --ignored --nocapture
//! ```

#[cfg(windows)]
#[test]
#[ignore = "Requires idle DX12+Vulkan GPU (RTX 3070); run with --test gpu_d3d12_vk_roundtrip -- --ignored --nocapture"]
fn d3d12_to_vulkan_shared_handle_pixel_roundtrip_and_five_resize_cycles() {
    use ark_swapchain_interop::d3d12_export::win32::{
        create_shared_slate_overlay, create_shared_timeline_fence, D3d12HeadlessContext,
    };
    use ark_swapchain_interop::d3d12_export::{
        generate_slate_test_pattern_rgba8, D3d12SlateSurfaceDesc,
    };
    use ark_swapchain_interop::vk_import::{
        live_vk_image_count, live_vk_semaphore_count, VkImportedImageMeta, VkInteropDevice,
    };
    use ark_swapchain_interop::{
        live_win32_handle_count, AdapterLuid, InteropError, InteropFormat, SharedHandleKind,
    };

    let base_handles = live_win32_handle_count();
    let base_vk_imgs = live_vk_image_count();
    let base_vk_sems = live_vk_semaphore_count();

    let d3d12 = D3d12HeadlessContext::new_hardware(None)
        .expect("headless D3D12 hardware adapter initialization failed");
    println!(
        "[gpu-interop] D3D12 adapter: '{}' {}",
        d3d12.adapter_name, d3d12.adapter_luid
    );

    // 1. Verify strict fail-closed LUID rejection on bogus LUID.
    let bogus_luid = AdapterLuid::from_parts(0xDEAD_BEEF, 0x1337);
    assert!(matches!(
        VkInteropDevice::new_for_luid(bogus_luid),
        Err(InteropError::LuidMismatch { .. })
    ));

    // 2. Initialize Vulkan 1.2 device on the exact matching adapter LUID.
    let vk_dev = VkInteropDevice::new_for_luid(d3d12.adapter_luid)
        .expect("Vulkan LUID-matched device creation failed");
    assert_eq!(vk_dev.adapter_luid(), d3d12.adapter_luid);
    println!(
        "[gpu-interop] Vulkan adapter matched: '{}' {}",
        vk_dev.device_name(),
        vk_dev.adapter_luid()
    );

    // 3. Create shared D3D12 timeline fence & import into Vulkan via VK_KHR_external_semaphore_win32.
    let d3d_fence = create_shared_timeline_fence(&d3d12.device, 0, Some(d3d12.adapter_luid))
        .expect("D3D12 shared timeline fence creation failed");
    let mut vk_sem = unsafe {
        vk_dev
            .import_d3d12_fence(d3d_fence.export.handle.as_raw_isize(), true, 0)
            .expect("Vulkan D3D12_FENCE timeline semaphore import failed")
    };

    // 4. Execute 5 full resize cycles with exact pixel-for-pixel RGBA8 verification & 0 leaks.
    let resize_cycles: [(u32, u32, u8); 5] = [
        (256, 256, 11),
        (320, 180, 29),
        (512, 288, 47),
        (192, 192, 73),
        (384, 216, 97),
    ];

    let mut fence_val = 0u64;
    for (cycle_idx, &(width, height, seed)) in resize_cycles.iter().enumerate() {
        let epoch = (cycle_idx + 1) as u64;
        let expected_pixels = generate_slate_test_pattern_rgba8(width, height, seed);

        let desc = D3d12SlateSurfaceDesc::alpha_cleared_rgba8(width, height).unwrap();
        let d3d_tex = create_shared_slate_overlay(
            &d3d12.device,
            &desc,
            epoch,
            0,
            Some(d3d12.adapter_luid),
        )
        .expect("D3D12 shared Slate overlay creation failed");

        fence_val += 1;
        d3d12
            .upload_rgba8_and_signal(&d3d_tex, &expected_pixels, &d3d_fence, fence_val)
            .expect("D3D12 RGBA8 upload & timeline signal failed");

        let mut vk_img = unsafe {
            vk_dev
                .import_win32_image(
                    d3d_tex.export.handle.as_raw_isize(),
                    VkImportedImageMeta {
                        width,
                        height,
                        format: InteropFormat::R8G8B8A8Unorm,
                        handle_kind: SharedHandleKind::D3d12Resource,
                        resize_epoch: epoch,
                        slot_index: 0,
                    },
                )
                .expect("Vulkan D3D12_RESOURCE Win32 NT handle import failed")
        };

        // Cross-API GPU sync: wait in Vulkan for D3D12's timeline signal.
        vk_dev
            .wait_timeline_semaphore(&vk_sem, fence_val, 5_000_000_000)
            .expect("Vulkan timeline semaphore wait on D3D12 signal failed");

        // Copy imported image to host staging buffer & assert 100% bit-exact RGBA8 equality.
        let actual_pixels = vk_dev
            .readback_imported_image_rgba8(&vk_img)
            .expect("Vulkan readback of imported D3D12 image failed");
        assert_eq!(actual_pixels.len(), expected_pixels.len());

        let mismatch_pos = actual_pixels
            .iter()
            .zip(expected_pixels.iter())
            .position(|(a, b)| a != b);
        assert!(
            mismatch_pos.is_none(),
            "cycle {epoch} ({width}x{height}): pixel byte mismatch at offset {:?}",
            mismatch_pos
        );

        // Spot-check key Slate features: alpha=0 top-left, gold badge (8,8), white crosshair center.
        assert_eq!(&actual_pixels[0..4], &[0, 0, 0, 0]);
        let badge_off = ((8 * width + 8) * 4) as usize;
        assert_eq!(&actual_pixels[badge_off..badge_off + 4], &[245, 200, 72, 255]);
        let center_off = (((height / 2) * width + (width / 2)) * 4) as usize;
        assert_eq!(
            &actual_pixels[center_off..center_off + 4],
            &[255, 255, 255, 255]
        );

        // Bidirectional timeline fence check: signal from Vulkan and verify D3D12 sees it!
        fence_val += 1;
        vk_dev
            .signal_timeline_semaphore(&vk_sem, fence_val)
            .expect("Vulkan timeline semaphore signal failed");
        assert_eq!(
            d3d_fence.completed_value(),
            fence_val,
            "D3D12 fence did not observe Vulkan timeline signal"
        );

        // Clean resize teardown: drain Vulkan, destroy imported image, close D3D12 NT handle.
        vk_dev.wait_idle().expect("vkDeviceWaitIdle failed");
        vk_dev.destroy_imported_image(&mut vk_img);
        drop(d3d_tex);

        assert_eq!(
            live_vk_image_count(),
            base_vk_imgs,
            "Vulkan image leak detected after resize cycle {epoch}"
        );
        assert_eq!(
            live_win32_handle_count(),
            base_handles + 1, // only the persistent shared fence remains open
            "Win32 texture handle leak detected after resize cycle {epoch}"
        );
        println!(
            "[gpu-interop] cycle {epoch}/5 ({width}x{height}, {} px): 100% bit-exact RGBA8 + bidirectional fence OK, 0 leaks",
            width * height
        );
    }

    // Final teardown: destroy shared fence & verify absolute 0 leaks.
    vk_dev.wait_idle().expect("final vkDeviceWaitIdle failed");
    vk_dev.destroy_imported_semaphore(&mut vk_sem);
    drop(d3d_fence);
    drop(vk_dev);
    drop(d3d12);

    assert_eq!(live_win32_handle_count(), base_handles, "Win32 handle leak!");
    assert_eq!(live_vk_image_count(), base_vk_imgs, "Vulkan image leak!");
    assert_eq!(
        live_vk_semaphore_count(),
        base_vk_sems,
        "Vulkan semaphore leak!"
    );
    println!("[gpu-interop] PASS: 5/5 resize cycles exact RGBA8 match, 0 Win32 handle leaks, 0 Vulkan leaks");
}
