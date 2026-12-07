//! `enginecheck <ARK dir> [max] [files or folders...]`: has the game's own code read our converted shaders.
//!
//! Maps ShooterGame.exe into this process as a library (nothing of the game runs: an
//! exe loaded this way gets no entry-point call), then for each shader code array in
//! the global shader cache converts it with `dxbc::unreal::convert` and feeds the
//! result to the exe's `TMemoryReader` + `operator<<(FArchive&, FVulkanShaderHeader&)` +
//! `TArray<uint32>` reader, the same calls `FVulkanShader::Setup` makes. Passes when the
//! engine reads every byte, flags no error, and gets back the counts and SPIR-V we wrote.
use pdb::FallibleIterator;
use std::collections::HashMap;

#[repr(C)]
struct Array<T> {
    data: *const T,
    num: i32,
    max: i32,
}

fn publics(pdb_path: &std::path::Path, want: &[&str]) -> HashMap<String, u32> {
    let mut pdb = pdb::PDB::open(std::fs::File::open(pdb_path).expect("pdb")).expect("pdb");
    let map = pdb.address_map().unwrap();
    let syms = pdb.global_symbols().unwrap();
    let mut it = syms.iter();
    let mut out = HashMap::new();
    while let Some(s) = it.next().unwrap() {
        if let Ok(pdb::SymbolData::Public(p)) = s.parse() {
            let n = p.name.to_string();
            if want.contains(&n.as_ref()) {
                out.insert(n.into_owned(), p.offset.to_rva(&map).map(|r| r.0).unwrap_or(0));
            }
        }
    }
    out
}

// The engine allocates through the global `GMalloc`, which its startup code would create;
// nothing of that runs here, so the test supplies one backed by the C runtime heap.
unsafe extern "C" {
    fn _aligned_malloc(size: usize, align: usize) -> *mut u8;
    fn _aligned_realloc(p: *mut u8, size: usize, align: usize) -> *mut u8;
    fn _aligned_free(p: *mut u8);
}
fn align(a: u32) -> usize {
    (a as usize).max(16).next_power_of_two()
}
unsafe extern "system" fn m_stub(_: *mut u8) -> usize {
    0
}
unsafe extern "system" fn m_quantize(_: *mut u8, size: usize, _: u32) -> usize {
    size
}
unsafe extern "system" fn m_malloc(_: *mut u8, size: usize, a: u32) -> *mut u8 {
    unsafe { _aligned_malloc(size.max(1), align(a)) }
}
unsafe extern "system" fn m_realloc(_: *mut u8, p: *mut u8, size: usize, a: u32) -> *mut u8 {
    if size == 0 {
        unsafe { _aligned_free(p) };
        return std::ptr::null_mut();
    }
    unsafe { if p.is_null() { _aligned_malloc(size, align(a)) } else { _aligned_realloc(p, size, align(a)) } }
}
unsafe extern "system" fn m_free(_: *mut u8, p: *mut u8) {
    if !p.is_null() {
        unsafe { _aligned_free(p) }
    }
}
unsafe extern "system" fn m_true(_: *mut u8) -> bool {
    true
}
/// FMalloc's 19 virtual slots (`pdbscan class FMalloc`): 2 QuantizeSize, 3 Malloc,
/// 4 Realloc, 5 Free, 12 IsInternallyThreadSafe; the rest answer 0.
fn install_malloc(gmalloc: usize) {
    let mut t = vec![m_stub as unsafe extern "system" fn(*mut u8) -> usize as usize; 19];
    t[2] = m_quantize as unsafe extern "system" fn(*mut u8, usize, u32) -> usize as usize;
    t[3] = m_malloc as unsafe extern "system" fn(*mut u8, usize, u32) -> *mut u8 as usize;
    t[4] = m_realloc as unsafe extern "system" fn(*mut u8, *mut u8, usize, u32) -> *mut u8 as usize;
    t[5] = m_free as unsafe extern "system" fn(*mut u8, *mut u8) as usize;
    t[12] = m_true as unsafe extern "system" fn(*mut u8) -> bool as usize;
    let vt: &'static [usize] = Box::leak(t.into_boxed_slice());
    let obj: &'static mut [usize; 2] = Box::leak(Box::new([vt.as_ptr() as usize, 0]));
    unsafe { *(gmalloc as *mut usize) = obj.as_mut_ptr() as usize };
}

const READER_CTOR: &str = "??0?$TMemoryReader@V?$TSizedDefaultAllocator@$0CA@@@@@QEAA@AEBV?$TArray@EV?$TSizedDefaultAllocator@$0CA@@@@@_N@Z";
const READ_HEADER: &str = "??6@YAAEAVFArchive@@AEAV0@AEAUFVulkanShaderHeader@@@Z";
const GMALLOC: &str = "?GMalloc@@3PEAVFMalloc@@EA";
const READ_U32S: &str = "??$Serialize@IV?$TSizedDefaultAllocator@$0CA@@@@TArrayPrivateFriend@@SAAEAVFArchive@@AEAV1@AEAV?$TArray@IV?$TSizedDefaultAllocator@$0CA@@@@@@Z";

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let game = std::path::PathBuf::from(&a[1]);
    let max: usize = a.get(2).and_then(|m| m.parse().ok()).unwrap_or(usize::MAX);
    let bin = game.join("ShooterGame").join("Binaries").join("Win64");
    let syms = publics(&bin.join("ShooterGame.pdb"), &[READER_CTOR, READ_HEADER, READ_U32S, GMALLOC]);
    assert_eq!(syms.len(), 4, "symbols: {syms:?}");

    use windows_sys::Win32::System::LibraryLoader::{LOAD_WITH_ALTERED_SEARCH_PATH, LoadLibraryExW};
    let exe: Vec<u16> = bin.join("ShooterGame.exe").to_string_lossy().encode_utf16().chain([0]).collect();
    let base = unsafe { LoadLibraryExW(exe.as_ptr(), std::ptr::null_mut(), LOAD_WITH_ALTERED_SEARCH_PATH) } as usize;
    assert!(base != 0, "map ShooterGame.exe: {}", std::io::Error::last_os_error());
    let at = |n: &str| base + syms[n] as usize;
    install_malloc(at(GMALLOC));
    let ctor: unsafe extern "system" fn(*mut u8, *const Array<u8>, bool) -> *mut u8 = unsafe { std::mem::transmute(at(READER_CTOR)) };
    let read_header: unsafe extern "system" fn(*mut u8, *mut u8) -> *mut u8 = unsafe { std::mem::transmute(at(READ_HEADER)) };
    let read_u32s: unsafe extern "system" fn(*mut u8, *mut Array<u32>) -> *mut u8 = unsafe { std::mem::transmute(at(READ_U32S)) };

    // Shaders from the given files and folders, or the global shader cache.
    let sources: Vec<std::path::PathBuf> = if a.len() > 3 { a[3..].iter().map(Into::into).collect() } else { vec![game.join(r"Engine\GlobalShaderCache-PCD3D_SM5.bin")] };
    let (mut n, mut ok, mut inst_n, mut inst_ok) = (0, 0, 0, 0);
    let mut seen = std::collections::HashSet::new();
    let check_one = |conv: &dxbc::unreal::Converted| -> bool {
        let bytes = Array { data: conv.code.as_ptr(), num: conv.code.len() as i32, max: conv.code.len() as i32 };
        // TMemoryReader is 128 bytes; FVulkanShaderHeader 208. Both zeroed first, as the
        // engine's constructors leave them, so empty arrays read as empty.
        let mut reader = vec![0u8; 256];
        let mut header = vec![0u8; 256];
        let mut spirv = Array::<u32> { data: std::ptr::null(), num: 0, max: 0 };
        unsafe {
            ctor(reader.as_mut_ptr(), &bytes, true);
            read_header(reader.as_mut_ptr(), header.as_mut_ptr());
            read_u32s(reader.as_mut_ptr(), &mut spirv);
        }
        let offset = u64::from_le_bytes(reader[0x70..0x78].try_into().unwrap()) as usize;
        let error = reader[0x3e] != 0;
        let num = |o: usize| i32::from_le_bytes(header[o + 8..o + 12].try_into().unwrap());
        let words = unsafe { std::slice::from_raw_parts(spirv.data, spirv.num.max(0) as usize) };
        let good = !error
            && offset == conv.code.len()
            && header[0x84] == 1
            && num(0xa0) == num(0x0)
            && num(0xb0) == num(0x10)
            && words == &conv.translated.words[..];
        if !good {
            println!(
                "mismatch: error={error} read {offset} of {} bytes, real UBs {}, UBs {} / {} infos, globals {} / {} infos, spirv {} words (ours {})",
                conv.code.len(),
                header[0x84],
                num(0x0),
                num(0xa0),
                num(0x10),
                num(0xb0),
                spirv.num,
                conv.translated.words.len()
            );
        }
        good
    };
    let all = dxbc::files(&sources).into_iter().filter_map(|f| std::fs::read(f).ok());
    for d in all {
    for code in dxbc::unreal::code_arrays(&d) {
        if n >= max || !seen.insert(dxbc::hash(code)) {
            continue;
        }
        n += 1;
        let conv = match dxbc::unreal::convert(code, "enginecheck") {
            Ok(c) => c,
            Err(e) => {
                println!("convert failed: {e}");
                continue;
            }
        };
        if check_one(&conv) {
            ok += 1;
        }
        if conv.translated.stage == 1 {
            if let Ok(iconv) = dxbc::unreal::convert_instanced(code, "enginecheck_inst") {
                if iconv.remap.instanced_prim_d3d != dxbc::unreal::NONE {
                    inst_n += 1;
                    if check_one(&iconv) {
                        inst_ok += 1;
                    }
                }
            }
        }
    }
    }
    println!("{ok} of {n} converted shaders read back by the game's own code ({inst_ok} of {inst_n} instanced VS)");
    assert_eq!(ok, n);
    assert_eq!(inst_ok, inst_n);
}
