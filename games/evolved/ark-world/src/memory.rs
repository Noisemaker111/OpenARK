//! World memory footprint breakdown and cross-platform process RSS measurement,
//! directly comparable against `floor-report-TheIsland.txt` (stock 1,645 MB UObjects -> 119 MB floor).

use crate::store::StoreMemory;

/// Reference numbers from `floor-report-TheIsland.txt` (stock TheIsland dedicated server).
pub const STOCK_THEISLAND_OBJECTS_MB: f64 = 1645.0;
pub const FLOOR_THEISLAND_OBJECTS_MB: f64 = 119.0;

/// Exact structural memory breakdown of a [`crate::World`] instance in bytes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MemoryBreakdown {
    pub store: StoreMemory,
    pub names_bytes: usize,
    pub scheduler_bytes: usize,
    pub timers_bytes: usize,
    pub envelope_bytes: usize,
    pub packages_bytes: usize,
}

impl MemoryBreakdown {
    /// Total heap memory attributed to the world state (excluding raw save envelope if desired).
    pub fn world_state_bytes(&self) -> usize {
        self.store.total() + self.names_bytes + self.scheduler_bytes + self.timers_bytes + self.packages_bytes
    }

    /// Total heap memory including preserved `.ark` save envelope (hibernation/embedded blobs).
    pub fn total_bytes(&self) -> usize {
        self.world_state_bytes() + self.envelope_bytes
    }

    pub fn total_mib(&self) -> f64 {
        self.total_bytes() as f64 / (1024.0 * 1024.0)
    }

    pub fn world_state_mib(&self) -> f64 {
        self.world_state_bytes() as f64 / (1024.0 * 1024.0)
    }
}

/// Real OS process memory snapshot (resident working set & private committed bytes where available).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProcessMemory {
    pub rss_bytes: u64,
    pub private_bytes: Option<u64>,
}

impl ProcessMemory {
    pub fn rss_mib(&self) -> f64 {
        self.rss_bytes as f64 / (1024.0 * 1024.0)
    }
}

/// Queries the current process's OS resident set size (RSS) with zero external dependencies.
#[cfg(windows)]
pub fn process_memory() -> Option<ProcessMemory> {
    #[repr(C)]
    #[allow(non_snake_case)]
    struct ProcessMemoryCountersEx {
        cb: u32,
        PageFaultCount: u32,
        PeakWorkingSetSize: usize,
        WorkingSetSize: usize,
        QuotaPeakPagedPoolUsage: usize,
        QuotaPagedPoolUsage: usize,
        QuotaPeakNonPagedPoolUsage: usize,
        QuotaNonPagedPoolUsage: usize,
        PagefileUsage: usize,
        PeakPagefileUsage: usize,
        PrivateUsage: usize,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> isize;
        fn K32GetProcessMemoryInfo(process: isize, ppsmemCounters: *mut ProcessMemoryCountersEx, cb: u32) -> i32;
    }

    let mut counters = ProcessMemoryCountersEx {
        cb: std::mem::size_of::<ProcessMemoryCountersEx>() as u32,
        PageFaultCount: 0,
        PeakWorkingSetSize: 0,
        WorkingSetSize: 0,
        QuotaPeakPagedPoolUsage: 0,
        QuotaPagedPoolUsage: 0,
        QuotaPeakNonPagedPoolUsage: 0,
        QuotaNonPagedPoolUsage: 0,
        PagefileUsage: 0,
        PeakPagefileUsage: 0,
        PrivateUsage: 0,
    };
    // SAFETY: `counters` is properly initialized with its exact byte size `cb` for the current process.
    let ok = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, counters.cb) };
    (ok != 0).then_some(ProcessMemory {
        rss_bytes: counters.WorkingSetSize as u64,
        private_bytes: Some(counters.PrivateUsage as u64),
    })
}

/// Queries the current process's OS resident set size (RSS) from `/proc/self/statm` on Linux.
#[cfg(target_os = "linux")]
pub fn process_memory() -> Option<ProcessMemory> {
    let text = std::fs::read_to_string("/proc/self/statm").ok()?;
    let mut parts = text.split_whitespace();
    let _total_pages: u64 = parts.next()?.parse().ok()?;
    let rss_pages: u64 = parts.next()?.parse().ok()?;
    let page_size = 4096u64;
    Some(ProcessMemory {
        rss_bytes: rss_pages * page_size,
        private_bytes: None,
    })
}

#[cfg(not(any(windows, target_os = "linux")))]
pub fn process_memory() -> Option<ProcessMemory> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn process_memory_reports_nonzero_rss() {
        let pm = process_memory().expect("OS RSS available on Windows and Linux");
        assert!(pm.rss_bytes > 0);
    }
}
