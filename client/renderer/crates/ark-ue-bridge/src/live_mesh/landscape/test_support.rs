//! Shared synthetic-memory helpers for the landscape tests.

use crate::globals;
use crate::live_mesh::material_vt::{
    MIP_BULK_DATA, MIP_BULK_SIZE_5B, MIP_SIZE_X, MIP_SIZE_Y, PLATFORM_DATA_MIPS, PLATFORM_DATA_PIXEL_FORMAT,
    TEX2D_PLATFORM_DATA,
};

pub(crate) fn write_bytes(buf: &mut [u8], base: u64, addr: u64, val: &[u8]) {
    let off = (addr - base) as usize;
    buf[off..off + val.len()].copy_from_slice(val);
}

pub(crate) fn write_tarray(buf: &mut [u8], base: u64, addr: u64, data: u64, num: u32) {
    write_bytes(buf, base, addr, &data.to_le_bytes());
    write_bytes(buf, base, addr + 8, &num.to_le_bytes());
    write_bytes(buf, base, addr + 12, &num.to_le_bytes());
}

pub(crate) fn write_fname_pool_entry(
    buf: &mut [u8],
    base: u64,
    exe_base: u64,
    block_ptr: u64,
    byte_offset: u64,
    name: &str,
) -> u32 {
    // Store block 0 pointer in GNamePool + 0x10.
    write_bytes(
        buf,
        base,
        exe_base + u64::from(globals::GNAME_POOL_RVA) + 0x10,
        &block_ptr.to_le_bytes(),
    );
    let hdr = ((name.len() as u16) << 6) | 0; // ANSI, non-wide
    write_bytes(buf, base, block_ptr + byte_offset, &hdr.to_le_bytes());
    write_bytes(buf, base, block_ptr + byte_offset + 2, name.as_bytes());
    (byte_offset / 2) as u32
}

pub(crate) fn write_rgba8_texture(
    buf: &mut [u8],
    base: u64,
    tex_addr: u64,
    platform_addr: u64,
    mip_ptrs_addr: u64,
    mip_addr: u64,
    pixels_addr: u64,
    width: u16,
    height: u16,
    pixels_rgba: &[u8],
) {
    write_bytes(buf, base, tex_addr + TEX2D_PLATFORM_DATA, &platform_addr.to_le_bytes());
    // PF_R8G8B8A8 = 37 (fallback ID in resolve_pixel_format when exe_base == 0 or table zeroed).
    write_bytes(buf, base, platform_addr + PLATFORM_DATA_PIXEL_FORMAT, &[37u8, 0, 0, 0]);
    write_tarray(buf, base, platform_addr + PLATFORM_DATA_MIPS, mip_ptrs_addr, 1);
    write_bytes(buf, base, mip_ptrs_addr, &mip_addr.to_le_bytes());
    write_bytes(buf, base, mip_addr + MIP_BULK_DATA, &pixels_addr.to_le_bytes());
    let len_le = (pixels_rgba.len() as u64).to_le_bytes();
    write_bytes(buf, base, mip_addr + MIP_BULK_SIZE_5B, &len_le[..5]);
    write_bytes(buf, base, mip_addr + MIP_SIZE_X, &width.to_le_bytes());
    write_bytes(buf, base, mip_addr + MIP_SIZE_Y, &height.to_le_bytes());
    write_bytes(buf, base, pixels_addr, pixels_rgba);
}
