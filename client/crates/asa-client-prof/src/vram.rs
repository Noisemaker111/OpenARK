// vram.rs — Live DXGI IDXGIAdapter3::QueryVideoMemoryInfo monitor (local VRAM resident vs budget & NonLocal PCIe spill).

use std::sync::atomic::{AtomicU64, Ordering};

/// Lock-free published VRAM telemetry sample shared from the 1 Hz background worker to the GameThread
/// VRAM budget hysteresis controller (zero COM/DXGI overhead on GameThread).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VramSample {
    pub local_usage_mb: f64,
    pub local_budget_mb: f64,
    pub nonlocal_usage_mb: f64,
    pub seq: u64,
}

impl VramSample {
    #[inline]
    pub fn pressure_ratio(&self) -> f64 {
        if self.local_budget_mb > 0.0 && self.local_usage_mb.is_finite() && self.local_budget_mb.is_finite() {
            (self.local_usage_mb / self.local_budget_mb).clamp(0.0, 4.0)
        } else {
            0.0
        }
    }
}

static LATEST_LOCAL_USAGE_BITS: AtomicU64 = AtomicU64::new(0);
static LATEST_LOCAL_BUDGET_BITS: AtomicU64 = AtomicU64::new(0);
static LATEST_NONLOCAL_USAGE_BITS: AtomicU64 = AtomicU64::new(0);
static LATEST_VRAM_SEQ: AtomicU64 = AtomicU64::new(0);

/// Publish raw VRAM usage/budget values (MB) into the lock-free latest-sample slot.
pub fn publish_vram_values(local_usage_mb: f64, local_budget_mb: f64, nonlocal_usage_mb: f64) {
    if !local_usage_mb.is_finite() || !local_budget_mb.is_finite() || local_budget_mb <= 0.0 {
        return;
    }
    LATEST_LOCAL_USAGE_BITS.store(local_usage_mb.max(0.0).to_bits(), Ordering::Relaxed);
    LATEST_LOCAL_BUDGET_BITS.store(local_budget_mb.to_bits(), Ordering::Relaxed);
    LATEST_NONLOCAL_USAGE_BITS.store(nonlocal_usage_mb.max(0.0).to_bits(), Ordering::Relaxed);
    LATEST_VRAM_SEQ.fetch_add(1, Ordering::Release);
}

/// Publish a live `VramSnapshot` into the lock-free latest-sample slot.
pub fn publish_vram_sample(snap: &VramSnapshot) {
    publish_vram_values(snap.local_usage_mb, snap.local_budget_mb, snap.nonlocal_usage_mb);
}

/// Read the latest published DXGI VRAM sample (lock-free, ~2 ns, GameThread-safe).
pub fn latest_vram_sample() -> Option<VramSample> {
    let seq = LATEST_VRAM_SEQ.load(Ordering::Acquire);
    if seq == 0 {
        return None;
    }
    let local_usage_mb = f64::from_bits(LATEST_LOCAL_USAGE_BITS.load(Ordering::Relaxed));
    let local_budget_mb = f64::from_bits(LATEST_LOCAL_BUDGET_BITS.load(Ordering::Relaxed));
    let nonlocal_usage_mb = f64::from_bits(LATEST_NONLOCAL_USAGE_BITS.load(Ordering::Relaxed));
    if !local_usage_mb.is_finite() || !local_budget_mb.is_finite() || local_budget_mb <= 0.0 {
        return None;
    }
    Some(VramSample {
        local_usage_mb,
        local_budget_mb,
        nonlocal_usage_mb,
        seq,
    })
}

/// Clear the published latest VRAM sample (used on payload detach & unit tests).
pub fn reset_latest_vram_sample() {
    LATEST_VRAM_SEQ.store(0, Ordering::Release);
    LATEST_LOCAL_USAGE_BITS.store(0, Ordering::Relaxed);
    LATEST_LOCAL_BUDGET_BITS.store(0, Ordering::Relaxed);
    LATEST_NONLOCAL_USAGE_BITS.store(0, Ordering::Relaxed);
}

#[derive(Debug, Clone, PartialEq)]
pub struct VramSnapshot {
    pub adapter_name: String,
    pub dedicated_video_mb: f64,
    pub local_budget_mb: f64,
    pub local_usage_mb: f64,
    pub local_available_for_reservation_mb: f64,
    pub nonlocal_budget_mb: f64,
    pub nonlocal_usage_mb: f64,
}

impl VramSnapshot {
    /// Positive value means process local usage exceeds DXGI local budget (active eviction/thrash risk).
    pub fn over_budget_mb(&self) -> f64 {
        (self.local_usage_mb - self.local_budget_mb).max(0.0)
    }

    /// True if GPU is paging into system RAM across PCIe (NonLocal > 64 MB or local > 95% budget).
    pub fn is_spilling_pcie(&self) -> bool {
        self.nonlocal_usage_mb > 64.0
            || (self.local_budget_mb > 0.0 && self.local_usage_mb > self.local_budget_mb * 0.95)
    }
}

#[cfg(windows)]
mod win_dxgi {
    use super::VramSnapshot;
    use std::ffi::c_void;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Guid {
        data1: u32,
        data2: u16,
        data3: u16,
        data4: [u8; 8],
    }

    // IID_IDXGIFactory1: {770aae78-f26f-4dba-a829-253c83d1b387}
    const IID_IDXGIFACTORY1: Guid = Guid {
        data1: 0x770a_ae78,
        data2: 0xf26f,
        data3: 0x4dba,
        data4: [0xa8, 0x29, 0x25, 0x3c, 0x83, 0xd1, 0xb3, 0x87],
    };

    // IID_IDXGIAdapter3: {645967A4-1392-4310-A798-8053CE3E93FD}
    const IID_IDXGIADAPTER3: Guid = Guid {
        data1: 0x6459_67a4,
        data2: 0x1392,
        data3: 0x4310,
        data4: [0xa7, 0x98, 0x80, 0x53, 0xce, 0x3e, 0x93, 0xfd],
    };

    const DXGI_MEMORY_SEGMENT_GROUP_LOCAL: u32 = 0;
    const DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL: u32 = 1;

    #[repr(C)]
    struct DxgiAdapterDesc1 {
        description: [u16; 128],
        vendor_id: u32,
        device_id: u32,
        sub_sys_id: u32,
        revision: u32,
        dedicated_video_memory: usize,
        dedicated_system_memory: usize,
        shared_system_memory: usize,
        adapter_luid: [u32; 2],
        flags: u32,
    }

    #[repr(C)]
    #[derive(Default)]
    struct DxgiQueryVideoMemoryInfo {
        budget: u64,
        current_usage: u64,
        available_for_reservation: u64,
        current_reservation: u64,
    }

    #[link(name = "dxgi")]
    unsafe extern "system" {
        fn CreateDXGIFactory1(riid: *const Guid, factory: *mut *mut c_void) -> i32;
    }

    unsafe fn com_release(ptr: *mut c_void) {
        if ptr.is_null() {
            return;
        }
        unsafe {
            let vtbl = *(ptr as *const *const *const c_void);
            let release: unsafe extern "system" fn(*mut c_void) -> u32 =
                std::mem::transmute(*vtbl.add(2));
            release(ptr);
        }
    }

    pub fn query_primary_vram() -> Result<VramSnapshot, String> {
        unsafe {
            let mut factory: *mut c_void = std::ptr::null_mut();
            let hr = CreateDXGIFactory1(&IID_IDXGIFACTORY1, &mut factory);
            if hr < 0 || factory.is_null() {
                return Err(format!("CreateDXGIFactory1 failed: 0x{hr:08x}"));
            }

            // IDXGIFactory1::EnumAdapters1 is vtable slot 12
            // (IUnknown:0..2, IDXGIObject:3..6, IDXGIFactory:7..11, IDXGIFactory1:12=EnumAdapters1)
            let f_vtbl = *(factory as *const *const *const c_void);
            let enum_adapters1: unsafe extern "system" fn(
                *mut c_void,
                u32,
                *mut *mut c_void,
            ) -> i32 = std::mem::transmute(*f_vtbl.add(12));

            let mut best: Option<VramSnapshot> = None;
            let mut best_vram = 0usize;

            for idx in 0..8u32 {
                let mut adapter1: *mut c_void = std::ptr::null_mut();
                let hr_e = enum_adapters1(factory, idx, &mut adapter1);
                if hr_e < 0 || adapter1.is_null() {
                    break;
                }
                // IDXGIAdapter1::GetDesc1 is vtable slot 10
                // (IUnknown:0..2, IDXGIObject:3..6, IDXGIAdapter:7=EnumOutputs,8=GetDesc,9=CheckInterfaceSupport, IDXGIAdapter1:10=GetDesc1)
                let a1_vtbl = *(adapter1 as *const *const *const c_void);
                let get_desc1: unsafe extern "system" fn(
                    *mut c_void,
                    *mut DxgiAdapterDesc1,
                ) -> i32 = std::mem::transmute(*a1_vtbl.add(10));
                let mut desc: DxgiAdapterDesc1 = std::mem::zeroed();
                if get_desc1(adapter1, &mut desc) >= 0 {
                    // Skip software WARP adapter (flag 2) if hardware GPU exists.
                    let is_software = (desc.flags & 2) != 0;
                    if !is_software && desc.dedicated_video_memory >= best_vram {
                        let qi: unsafe extern "system" fn(
                            *mut c_void,
                            *const Guid,
                            *mut *mut c_void,
                        ) -> i32 = std::mem::transmute(*a1_vtbl.add(0));
                        let mut adapter3: *mut c_void = std::ptr::null_mut();
                        if qi(adapter1, &IID_IDXGIADAPTER3, &mut adapter3) >= 0
                            && !adapter3.is_null()
                        {
                            // IDXGIAdapter3::QueryVideoMemoryInfo is vtable slot 14
                            // (IDXGIAdapter1:10, IDXGIAdapter2:11=GetDesc2, IDXGIAdapter3:12=RegisterHardwareContentProtectionTeardownStatusEvent,
                            //  13=UnregisterHardwareContentProtectionTeardownStatus, 14=QueryVideoMemoryInfo)
                            let a3_vtbl = *(adapter3 as *const *const *const c_void);
                            let query_info: unsafe extern "system" fn(
                                *mut c_void,
                                u32,
                                u32,
                                *mut DxgiQueryVideoMemoryInfo,
                            ) -> i32 = std::mem::transmute(*a3_vtbl.add(14));
                            let mut local = DxgiQueryVideoMemoryInfo::default();
                            let mut nonlocal = DxgiQueryVideoMemoryInfo::default();
                            let hr_l =
                                query_info(adapter3, 0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut local);
                            let hr_nl = query_info(
                                adapter3,
                                0,
                                DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL,
                                &mut nonlocal,
                            );
                            if hr_l >= 0 && hr_nl >= 0 {
                                let name_end = desc
                                    .description
                                    .iter()
                                    .position(|&c| c == 0)
                                    .unwrap_or(desc.description.len());
                                let adapter_name =
                                    String::from_utf16_lossy(&desc.description[..name_end]);
                                let to_mb = |b: u64| b as f64 / (1024.0 * 1024.0);
                                best_vram = desc.dedicated_video_memory;
                                best = Some(VramSnapshot {
                                    adapter_name,
                                    dedicated_video_mb: to_mb(desc.dedicated_video_memory as u64),
                                    local_budget_mb: to_mb(local.budget),
                                    local_usage_mb: to_mb(local.current_usage),
                                    local_available_for_reservation_mb: to_mb(
                                        local.available_for_reservation,
                                    ),
                                    nonlocal_budget_mb: to_mb(nonlocal.budget),
                                    nonlocal_usage_mb: to_mb(nonlocal.current_usage),
                                });
                            }
                            com_release(adapter3);
                        }
                    }
                }
                com_release(adapter1);
            }
            com_release(factory);
            best.ok_or_else(|| "no hardware DXGI adapter found".into())
        }
    }
}

pub fn query_vram_snapshot() -> Result<VramSnapshot, String> {
    #[cfg(windows)]
    {
        win_dxgi::query_primary_vram()
    }
    #[cfg(not(windows))]
    {
        Err("DXGI only available on Windows".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spill_detection_thresholds() {
        let ok = VramSnapshot {
            adapter_name: "RTX 3070".into(),
            dedicated_video_mb: 8192.0,
            local_budget_mb: 7300.0,
            local_usage_mb: 4800.0,
            local_available_for_reservation_mb: 3650.0,
            nonlocal_budget_mb: 32000.0,
            nonlocal_usage_mb: 12.0,
        };
        assert!(!ok.is_spilling_pcie());
        assert_eq!(ok.over_budget_mb(), 0.0);

        let spilling = VramSnapshot {
            local_usage_mb: 7600.0,
            nonlocal_usage_mb: 920.0,
            ..ok
        };
        assert!(spilling.is_spilling_pcie());
        assert!((spilling.over_budget_mb() - 300.0).abs() < 0.01);
    }

    #[test]
    fn latest_vram_sample_roundtrips_lock_free() {
        reset_latest_vram_sample();
        assert!(latest_vram_sample().is_none());
        publish_vram_values(5878.5, 6955.0, 302.0);
        let s = latest_vram_sample().expect("published sample");
        assert!((s.local_usage_mb - 5878.5).abs() < 1e-6);
        assert!((s.local_budget_mb - 6955.0).abs() < 1e-6);
        assert!((s.nonlocal_usage_mb - 302.0).abs() < 1e-6);
        assert!((s.pressure_ratio() - (5878.5 / 6955.0)).abs() < 1e-6);
        assert!(s.seq >= 1);
        reset_latest_vram_sample();
        assert!(latest_vram_sample().is_none());
    }

    #[test]
    #[cfg(windows)]
    fn live_dxgi_query_video_memory_info_on_rtx3070() {
        let snap = query_vram_snapshot().expect("live DXGI QueryVideoMemoryInfo");
        println!("LIVE DXGI VRAM SNAPSHOT: {snap:#?}");
        assert!(!snap.adapter_name.is_empty());
        assert!(snap.dedicated_video_mb > 1000.0);
        assert!(snap.local_budget_mb > 1000.0);
    }
}
