//! `-arkheadless`: the client plays the whole game (simulation, animation, scene
//! building, every draw the renderer issues) but hands every GPU call to Unreal's own
//! null renderer, `FNullDynamicRHI`, which the exe links and `RHIInit` only picks for
//! console servers. Nothing touches the GPU, so client changes can be measured while
//! the GPU is busy with other work. With `-arkbench` each recording then reports CPU
//! per frame on the game and render threads and the draws issued, which is what sets
//! the frame rate on the CPU side; the GPU side needs a real run.
//!
//! The client's own `-nullrhi` is not read by `RHIInit` (only by the automation test
//! list), hence the patch.
use crate::rhi;
use crate::rhi_table::Swapped;
use core::ffi::c_void;

pub fn requested() -> bool {
    crate::in_shootergame() && crate::has_switch("-arkheadless")
}

pub fn install() {
    let Some(s) = crate::symbols() else { return };
    let base = crate::exe_base();
    let (Some(rhi_init), Some(cs), Some(init_null), Some(dyn_vt), Some(ctx_vt)) = (
        s.rva("?RHIInit@@YAX_N@Z"),
        s.rva("?GIsConsoleServer@@3_NA"),
        s.rva("?InitNullRHI@@YAXXZ"),
        s.rva("??_7FNullDynamicRHI@@6BFDynamicRHI@@@"),
        s.rva("??_7FNullDynamicRHI@@6BIRHICommandContext@@@"),
    ) else {
        crate::log("headless: symbols missing");
        return;
    };
    let code = unsafe { std::slice::from_raw_parts((base + rhi_init as usize) as *const u8, 0x60) };
    let Some(je) = crate::rhi_init::find_null_branch(code, rhi_init, cs, init_null) else {
        crate::log("headless: RHIInit is not the expected console-server branch; running normally");
        return;
    };
    // Wrap the null renderer's tables in place before anything creates it, so the
    // same per-method counters as a real run (draws, calls per frame) keep working.
    let wrap = |rva: u32, len: usize| -> Option<Swapped> {
        let at = (base + rva as usize) as *mut usize;
        let original: &'static [usize] = Box::leak(unsafe { std::slice::from_raw_parts(at, len) }.to_vec().into_boxed_slice());
        writable(at as *mut u8, len * 8)?;
        Some(Swapped { original, table: unsafe { std::slice::from_raw_parts_mut(at, len) } })
    };
    // The D3D11 FDynamicRHI table, which the wrappers were generated from, ends in
    // D3D11-only methods; the null one stops at the interface, where its other table starts.
    let dyn_len = (((ctx_vt - dyn_vt) / 8) as usize).min(rhi::dynamic_rhi::SLOTS);
    let (Some(d), Some(c)) = (wrap(dyn_vt, dyn_len), wrap(ctx_vt, rhi::command_context::SLOTS)) else {
        crate::log("headless: null RHI tables not writable");
        return;
    };
    let je = (base + je as usize) as *mut u8;
    if writable(je, 2).is_none() {
        crate::log("headless: RHIInit not writable");
        return;
    }
    unsafe { je.cast::<[u8; 2]>().write([0x90, 0x90]) };
    crate::hooks::install(d, c);
    crate::log("headless: RHIInit now creates the null renderer; GPU untouched");
}

fn writable(at: *mut u8, len: usize) -> Option<()> {
    use windows_sys::Win32::System::Memory::{PAGE_EXECUTE_READWRITE, VirtualProtect};
    let mut old = 0;
    (unsafe { VirtualProtect(at as *const c_void, len, PAGE_EXECUTE_READWRITE, &mut old) } != 0).then_some(())
}
