//! DXBC container header validation, little-endian u32 reading, and chunk lookup/iteration.

pub(crate) fn u32_at(b: &[u8], o: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(o..o + 4)?.try_into().ok()?))
}

/// Length of a DXBC container starting at `b`, if its header is sane.
pub fn container_len(b: &[u8]) -> Option<usize> {
    if b.get(0..4)? != b"DXBC" || u32_at(b, 20)? != 1 {
        return None;
    }
    let total = u32_at(b, 24)? as usize;
    (total >= 32 && total <= b.len()).then_some(total)
}

/// Returns every `(fourcc, body)` chunk in a DXBC container (capped at 64 chunks).
pub fn chunks(b: &[u8]) -> Option<Vec<([u8; 4], &[u8])>> {
    let n = (u32_at(b, 28)? as usize).min(64);
    (0..n)
        .map(|i| {
            let off = u32_at(b, 32 + i * 4)? as usize;
            let fourcc: [u8; 4] = b.get(off..off + 4)?.try_into().ok()?;
            let size = u32_at(b, off + 4)? as usize;
            Some((fourcc, b.get(off + 8..off + 8 + size)?))
        })
        .collect()
}

/// Finds a chunk by fourcc and returns its body.
pub fn chunk<'a>(b: &'a [u8], fourcc: &[u8; 4]) -> Option<&'a [u8]> {
    let n = (u32_at(b, 28)? as usize).min(64);
    for i in 0..n {
        let off = u32_at(b, 32 + i * 4)? as usize;
        if b.get(off..off + 4)? == fourcc {
            let size = u32_at(b, off + 4)? as usize;
            return b.get(off + 8..off + 8 + size);
        }
    }
    None
}
