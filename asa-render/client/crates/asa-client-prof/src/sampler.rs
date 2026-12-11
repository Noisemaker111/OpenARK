// sampler.rs — PDB-free x64 .pdata stack sampler (16-byte aligned CONTEXT + RtlVirtualUnwind -> module+RVA histogram).

use std::collections::HashMap;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RvaFrame {
    pub module_base: usize,
    pub rva: u32,
}

#[derive(Debug, Default)]
pub struct RvaHistogram {
    pub total_samples: u64,
    pub leaf_counts: HashMap<RvaFrame, u64>,
    pub inclusive_counts: HashMap<RvaFrame, u64>,
}

impl RvaHistogram {
    pub fn record_stack(&mut self, frames: &[RvaFrame]) {
        if frames.is_empty() {
            return;
        }
        self.total_samples += 1;
        *self.leaf_counts.entry(frames[0].clone()).or_insert(0) += 1;
        // Deduplicate recursion per sample for inclusive counts.
        let mut seen = Vec::with_capacity(frames.len());
        for f in frames {
            if !seen.contains(f) {
                seen.push(f.clone());
                *self.inclusive_counts.entry(f.clone()).or_insert(0) += 1;
            }
        }
    }

    pub fn top_inclusive(&self, n: usize) -> Vec<(RvaFrame, u64, f64)> {
        let mut v: Vec<_> = self.inclusive_counts.iter().collect();
        v.sort_by(|a, b| b.1.cmp(a.1));
        let denom = self.total_samples.max(1) as f64;
        v.into_iter()
            .take(n)
            .map(|(f, &c)| (f.clone(), c, (c as f64 / denom) * 100.0))
            .collect()
    }

    pub fn top_leaf(&self, n: usize) -> Vec<(RvaFrame, u64, f64)> {
        let mut v: Vec<_> = self.leaf_counts.iter().collect();
        v.sort_by(|a, b| b.1.cmp(a.1));
        let denom = self.total_samples.max(1) as f64;
        v.into_iter()
            .take(n)
            .map(|(f, &c)| (f.clone(), c, (c as f64 / denom) * 100.0))
            .collect()
    }
}

/// 16-byte aligned Win64 CONTEXT (required by `GetThreadContext` / `RtlCaptureContext` on x64).
#[repr(C, align(16))]
pub struct AlignedContext {
    pub raw: [u8; 1232],
}

impl Default for AlignedContext {
    fn default() -> Self {
        Self { raw: [0u8; 1232] }
    }
}

impl AlignedContext {
    pub fn rip(&self) -> u64 {
        u64::from_le_bytes(self.raw[0xf8..0x100].try_into().unwrap())
    }
    pub fn set_context_flags(&mut self, flags: u32) {
        self.raw[0x30..0x34].copy_from_slice(&flags.to_le_bytes());
    }
}

#[cfg(windows)]
mod win_unwind {
    use super::{AlignedContext, RvaFrame};
    use std::ffi::c_void;

    const UNW_FLAG_NHANDLER: u32 = 0;

    #[repr(C)]
    struct RuntimeFunction {
        begin_address: u32,
        end_address: u32,
        unwind_data: u32,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn RtlCaptureContext(ctx: *mut AlignedContext);
        fn RtlLookupFunctionEntry(
            control_pc: u64,
            image_base: *mut u64,
            history_table: *mut c_void,
        ) -> *const RuntimeFunction;
        fn RtlVirtualUnwind(
            handler_type: u32,
            image_base: u64,
            control_pc: u64,
            function_entry: *const RuntimeFunction,
            context_record: *mut AlignedContext,
            handler_data: *mut *mut c_void,
            establisher_frame: *mut u64,
            context_pointers: *mut c_void,
        ) -> *mut c_void;
    }

    /// Capture and unwind the calling thread's stack using Windows x64 `.pdata` tables (zero PDBs, zero heap allocs during unwind).
    pub fn capture_current_stack_rvas(out: &mut [RvaFrame]) -> usize {
        let mut ctx = AlignedContext::default();
        // Verify 16-byte alignment required by x64 ABI.
        debug_assert_eq!((&ctx as *const AlignedContext as usize) & 0xf, 0);
        unsafe {
            RtlCaptureContext(&mut ctx);
            let mut count = 0usize;
            while count < out.len() {
                let rip = ctx.rip();
                if rip == 0 {
                    break;
                }
                let mut image_base: u64 = 0;
                let func = RtlLookupFunctionEntry(rip, &mut image_base, std::ptr::null_mut());
                if func.is_null() || image_base == 0 {
                    break;
                }
                out[count] = RvaFrame {
                    module_base: image_base as usize,
                    rva: (rip - image_base) as u32,
                };
                count += 1;
                let mut handler_data: *mut c_void = std::ptr::null_mut();
                let mut establisher: u64 = 0;
                RtlVirtualUnwind(
                    UNW_FLAG_NHANDLER,
                    image_base,
                    rip,
                    func,
                    &mut ctx,
                    &mut handler_data,
                    &mut establisher,
                    std::ptr::null_mut(),
                );
            }
            count
        }
    }
}

/// Capture up to `max_frames` `.pdata`-unwound `(module_base, rva)` frames from the current thread.
pub fn sample_current_thread(max_frames: usize) -> Vec<RvaFrame> {
    #[cfg(windows)]
    {
        let mut buf = vec![
            RvaFrame {
                module_base: 0,
                rva: 0,
            };
            max_frames
        ];
        let n = win_unwind::capture_current_stack_rvas(&mut buf);
        buf.truncate(n);
        buf
    }
    #[cfg(not(windows))]
    {
        let _ = max_frames;
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn context_struct_is_16_byte_aligned() {
        assert_eq!(std::mem::align_of::<AlignedContext>(), 16);
        let ctx = AlignedContext::default();
        assert_eq!((&ctx as *const AlignedContext as usize) % 16, 0);
    }

    #[test]
    fn histogram_aggregates_leaf_and_inclusive_counts() {
        let mut h = RvaHistogram::default();
        let a = RvaFrame { module_base: 0x1000, rva: 0x10 };
        let b = RvaFrame { module_base: 0x1000, rva: 0x20 };
        h.record_stack(&[a.clone(), b.clone(), b.clone()]); // recursive b counts once inclusively
        h.record_stack(&[b.clone()]);
        assert_eq!(h.total_samples, 2);
        assert_eq!(h.leaf_counts[&a], 1);
        assert_eq!(h.inclusive_counts[&b], 2);
    }

    #[test]
    #[cfg(windows)]
    fn live_pdata_unwind_captures_valid_rvas() {
        let frames = sample_current_thread(16);
        assert!(!frames.is_empty(), "expected at least 1 .pdata stack frame");
        assert!(frames[0].module_base != 0 && frames[0].rva != 0);
    }
}
