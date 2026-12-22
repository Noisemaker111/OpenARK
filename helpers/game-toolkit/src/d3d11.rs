//! Swapping one Direct3D 11 compute shader for a rewrite of it, in place and reversibly.
//!
//! The engine keeps each shader's `ID3D11ComputeShader*` in one field. [`ComputeSwap::place`] puts ours there and
//! hides the engine's own inside it as private data, so whoever comes later (this payload, or the next one swapped into
//! the same running game) can always find the original and put it back.
//!
//! COM calls go through the interfaces' published vtable order, so this needs no Direct3D bindings.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Swapped {
    /// Already as wanted.
    Unchanged,
    Ours,
    Original,
}

#[cfg(windows)]
pub use windows::{ComputeSwap, com};

#[cfg(windows)]
mod windows {
    use core::ffi::c_void;
    use core::ptr::null_mut;
    use core::sync::atomic::{AtomicUsize, Ordering};

    use super::Swapped;
    use crate::call::transmute_addr;
    use crate::ptr::GamePtr;

    /// Tags a shader as ours; its private data is the shader it stands in for.
    const ORIGINAL: [u8; 16] = *b"OpenARK original";

    /// Vtable slots of `IUnknown`, `ID3D11DeviceChild` and `ID3D11Device`.
    mod slot {
        pub const ADD_REF: usize = 1;
        pub const RELEASE: usize = 2;
        pub const GET_DEVICE: usize = 3;
        pub const GET_PRIVATE_DATA: usize = 4;
        pub const SET_PRIVATE_DATA_INTERFACE: usize = 6;
        pub const CREATE_COMPUTE_SHADER: usize = 18;
    }

    type Create = unsafe extern "system" fn(usize, *const u8, usize, *mut c_void, *mut usize) -> i32;

    /// One shader of ours and, once made, the object for it.
    pub struct ComputeSwap {
        code: &'static [u8],
        made: AtomicUsize,
    }

    /// Method `slot` of a COM object, as the function type `F` (whose first argument is the object).
    ///
    /// # Safety
    /// `object` is a live COM object whose interface has that method with that signature.
    pub unsafe fn com<F: Copy>(object: usize, slot: usize) -> Option<F> {
        let table = GamePtr::<()>::new(object)?.read_at::<usize>(0)?;
        let f = GamePtr::<()>::new(table)?.read_at::<usize>(slot * size_of::<usize>())?;
        // SAFETY: the caller names the interface's own slot and its signature.
        Some(unsafe { transmute_addr(f) })
    }

    unsafe fn count(object: usize, slot: usize) {
        if let Some(f) = unsafe { com::<unsafe extern "system" fn(usize) -> u32>(object, slot) } {
            unsafe { f(object) };
        }
    }

    /// The shader ours stands in for, with a reference for the caller; `None` when `shader` is the engine's own.
    unsafe fn original_of(shader: usize) -> Option<usize> {
        type Get = unsafe extern "system" fn(usize, *const [u8; 16], *mut u32, *mut usize) -> i32;
        let (mut out, mut size) = (0usize, size_of::<usize>() as u32);
        let hr = unsafe { com::<Get>(shader, slot::GET_PRIVATE_DATA)?(shader, &ORIGINAL, &mut size, &mut out) };
        (hr >= 0 && out != 0).then_some(out)
    }

    impl ComputeSwap {
        pub const fn new(code: &'static [u8]) -> Self {
            Self { code, made: AtomicUsize::new(0) }
        }

        unsafe fn make(&self, original: usize) -> Result<usize, &'static str> {
            type GetDevice = unsafe extern "system" fn(usize, *mut usize);
            type SetInterface = unsafe extern "system" fn(usize, *const [u8; 16], usize) -> i32;
            let (mut device, mut ours) = (0, 0);
            unsafe {
                com::<GetDevice>(original, slot::GET_DEVICE).ok_or("not a shader")?(original, &mut device);
                let create = com::<Create>(device, slot::CREATE_COMPUTE_SHADER).ok_or("no device")?;
                let hr = create(device, self.code.as_ptr(), self.code.len(), null_mut(), &mut ours);
                count(device, slot::RELEASE);
                if hr < 0 || ours == 0 {
                    return Err("the graphics driver refused the shader");
                }
                let hold = com::<SetInterface>(ours, slot::SET_PRIVATE_DATA_INTERFACE).ok_or("not a shader")?;
                if hold(ours, &ORIGINAL, original) < 0 {
                    count(ours, slot::RELEASE);
                    return Err("the shader would not hold the original");
                }
            }
            self.made.store(ours, Ordering::Release);
            Ok(ours)
        }

        /// Makes the engine's field at `field` hold our shader (`ours`) or its own. A shader taken out of the field is
        /// never freed, because work already queued may still name it.
        ///
        /// # Safety
        /// `field` is a live `TRefCountPtr<ID3D11ComputeShader>` for the shader this one replaces, and only one thread
        /// at a time places shaders in it.
        pub unsafe fn place(&self, field: usize, ours: bool) -> Result<Swapped, &'static str> {
            let held = GamePtr::<()>::new(field).ok_or("no shader field")?;
            let now = held.read_at::<usize>(0).filter(|p| *p != 0).ok_or("no shader yet")?;
            let made = self.made.load(Ordering::Acquire);
            if ours && made != 0 && now == made {
                return Ok(Swapped::Unchanged);
            }
            // SAFETY: `now` is the live shader the engine holds.
            let original = unsafe { original_of(now) };
            let next = match (ours, original) {
                (false, None) => return Ok(Swapped::Unchanged),
                (false, Some(original)) => original,
                (true, original) => unsafe {
                    let made = if made != 0 { made } else { self.make(original.unwrap_or(now))? };
                    count(made, slot::ADD_REF);
                    made
                },
            };
            held.write_at(0, next);
            Ok(if ours { Swapped::Ours } else { Swapped::Original })
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[link(name = "d3d11")]
        unsafe extern "system" {
            fn D3D11CreateDevice(adapter: usize, kind: i32, software: usize, flags: u32, levels: usize, n: u32, sdk: u32, device: *mut usize, level: usize, context: usize) -> i32;
        }
        #[link(name = "d3dcompiler")]
        unsafe extern "system" {
            fn D3DCompile(src: *const u8, n: usize, name: usize, defines: usize, include: usize, entry: *const i8, target: *const i8, f1: u32, f2: u32, code: *mut usize, errors: usize) -> i32;
        }

        fn empty_shader() -> &'static [u8] {
            let (src, mut blob) = (b"[numthreads(1,1,1)] void main() {}", 0);
            unsafe {
                assert!(D3DCompile(src.as_ptr(), src.len(), 0, 0, 0, c"main".as_ptr(), c"cs_5_0".as_ptr(), 0, 0, &mut blob, 0) >= 0);
                let at = com::<unsafe extern "system" fn(usize) -> *const u8>(blob, 3).unwrap()(blob);
                let n = com::<unsafe extern "system" fn(usize) -> usize>(blob, 4).unwrap()(blob);
                std::slice::from_raw_parts(at, n)
            }
        }

        #[test]
        fn ours_goes_in_and_the_original_comes_back_even_after_a_payload_swap() {
            let code = empty_shader();
            let (mut device, mut field) = (0usize, 0usize);
            unsafe {
                assert!(D3D11CreateDevice(0, 5, 0, 0, 0, 0, 7, &mut device, 0, 0) >= 0, "the software device");
                let create = com::<Create>(device, slot::CREATE_COMPUTE_SHADER).unwrap();
                assert!(create(device, code.as_ptr(), code.len(), null_mut(), &mut field) >= 0);
            }
            let stock = field;
            let at = (&raw mut field).expose_provenance();
            let held = || GamePtr::<()>::new(at).unwrap().read_at::<usize>(0).unwrap();
            let (first, second) = (ComputeSwap::new(code), ComputeSwap::new(code));
            unsafe {
                assert_eq!(first.place(at, false), Ok(Swapped::Unchanged));
                assert_eq!(first.place(at, true), Ok(Swapped::Ours));
                assert_eq!(first.place(at, true), Ok(Swapped::Unchanged));
                assert_ne!(held(), stock);
                // The next payload has its own `ComputeSwap` and finds the last one's shader in the field.
                assert_eq!(second.place(at, true), Ok(Swapped::Ours));
                assert_eq!(second.place(at, false), Ok(Swapped::Original));
                assert_eq!(held(), stock);
                assert_eq!(second.place(at, true), Ok(Swapped::Ours));
                assert_eq!(second.place(at, false), Ok(Swapped::Original));
                assert_eq!(held(), stock);
            }
        }
    }
}
