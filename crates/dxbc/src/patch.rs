//! Rewrites a shader so that it stops after instruction `k` and writes temp register
//! `rN` to its first output (o0.xyzw). Running the cut shader through D3D11 and through
//! our translation shows the first instruction where the two disagree: the tool for
//! finding a translation bug inside a long shader. The container checksum is
//! recomputed, since D3D11 refuses bytecode whose checksum does not match.

/// `mov o0.xyzw, rN.xyzw` then `ret`, inserted after instruction `after` (numbered as
/// `Program::instructions` and the `dump` example count them).
pub fn cut(container: &[u8], after: usize, reg: u32) -> Option<Vec<u8>> {
    let chunks = chunks(container)?;
    let mut out_chunks = vec![];
    for (fourcc, body) in chunks {
        if &fourcc != b"SHEX" && &fourcc != b"SHDR" {
            out_chunks.push((fourcc, body.to_vec()));
            continue;
        }
        let words: Vec<u32> = body.chunks_exact(4).map(|c| u32::from_le_bytes(c.try_into().unwrap())).collect();
        let len = (*words.get(1)? as usize).min(words.len());
        let mut at = 2;
        let mut k = 0;
        while at < len && k <= after {
            let t = words[at];
            let op = t & 0x7ff;
            let n = if op == 0x35 { *words.get(at + 1)? as usize } else { ((t >> 24) & 0x7f) as usize };
            if n == 0 {
                return None;
            }
            at += n;
            k += 1;
        }
        if k <= after {
            return None;
        }
        const MOV: u32 = 0x36 | (5 << 24);
        const O0_XYZW: u32 = 2 | (0xf << 4) | (2 << 12) | (1 << 20);
        const R_XYZW: u32 = 2 | (1 << 2) | (0xe4 << 4) | (1 << 20);
        const RET: u32 = 0x3e | (1 << 24);
        let mut w = words[..at].to_vec();
        w.extend([MOV, O0_XYZW, 0, R_XYZW, reg, RET]);
        w.extend_from_slice(&words[at..len]);
        w[1] = w.len() as u32;
        out_chunks.push((fourcc, w.iter().flat_map(|x| x.to_le_bytes()).collect()));
    }
    Some(build(&out_chunks))
}

fn u32_at(b: &[u8], o: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(o..o + 4)?.try_into().ok()?))
}

fn chunks(b: &[u8]) -> Option<Vec<([u8; 4], &[u8])>> {
    let n = u32_at(b, 28)? as usize;
    (0..n)
        .map(|i| {
            let off = u32_at(b, 32 + i * 4)? as usize;
            let fourcc: [u8; 4] = b.get(off..off + 4)?.try_into().ok()?;
            let size = u32_at(b, off + 4)? as usize;
            Some((fourcc, b.get(off + 8..off + 8 + size)?))
        })
        .collect()
}

/// Lays chunks out the way the compiler does and signs the container.
pub fn build(chunks: &[([u8; 4], Vec<u8>)]) -> Vec<u8> {
    let header = 32 + 4 * chunks.len();
    let mut out = vec![0u8; header];
    out[0..4].copy_from_slice(b"DXBC");
    out[20..24].copy_from_slice(&1u32.to_le_bytes());
    out[28..32].copy_from_slice(&(chunks.len() as u32).to_le_bytes());
    for (i, (fourcc, body)) in chunks.iter().enumerate() {
        let off = out.len() as u32;
        out[32 + i * 4..36 + i * 4].copy_from_slice(&off.to_le_bytes());
        out.extend_from_slice(fourcc);
        out.extend_from_slice(&(body.len() as u32).to_le_bytes());
        out.extend_from_slice(body);
    }
    let total = out.len() as u32;
    out[24..28].copy_from_slice(&total.to_le_bytes());
    let sum = checksum(&out);
    for (i, w) in sum.iter().enumerate() {
        out[4 + i * 4..8 + i * 4].copy_from_slice(&w.to_le_bytes());
    }
    out
}

/// The DXBC checksum: MD5's compression function over everything after the checksum
/// field, with its own final-block layout (bit count first, `(bits >> 2) | 1` last).
pub fn checksum(container: &[u8]) -> [u32; 4] {
    let data = &container[20..];
    let bits = (data.len() as u32).wrapping_mul(8);
    let mut s = [0x67452301u32, 0xefcdab89, 0x98badcfe, 0x10325476];
    let full = data.len() / 64 * 64;
    for block in data[..full].chunks_exact(64) {
        md5_block(&mut s, block.try_into().unwrap());
    }
    let rest = &data[full..];
    let mut block = [0u8; 64];
    if rest.len() >= 56 {
        block[..rest.len()].copy_from_slice(rest);
        block[rest.len()] = 0x80;
        md5_block(&mut s, &block);
        block = [0u8; 64];
        block[0..4].copy_from_slice(&bits.to_le_bytes());
        block[60..64].copy_from_slice(&((bits >> 2) | 1).to_le_bytes());
        md5_block(&mut s, &block);
    } else {
        block[0..4].copy_from_slice(&bits.to_le_bytes());
        block[4..4 + rest.len()].copy_from_slice(rest);
        block[4 + rest.len()] = 0x80;
        block[60..64].copy_from_slice(&((bits >> 2) | 1).to_le_bytes());
        md5_block(&mut s, &block);
    }
    s
}

fn md5_block(s: &mut [u32; 4], block: &[u8; 64]) {
    const R: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4,
        11, 16, 23, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    let m: Vec<u32> = block.chunks_exact(4).map(|c| u32::from_le_bytes(c.try_into().unwrap())).collect();
    let [mut a, mut b, mut c, mut d] = *s;
    for i in 0..64 {
        let (f, g) = match i / 16 {
            0 => ((b & c) | (!b & d), i),
            1 => ((d & b) | (!d & c), (5 * i + 1) % 16),
            2 => (b ^ c ^ d, (3 * i + 5) % 16),
            _ => (c ^ (b | !d), (7 * i) % 16),
        };
        let k = ((i as f64 + 1.0).sin().abs() * 4294967296.0) as u32;
        let t = d;
        d = c;
        c = b;
        b = b.wrapping_add(a.wrapping_add(f).wrapping_add(k).wrapping_add(m[g]).rotate_left(R[i]));
        a = t;
    }
    s[0] = s[0].wrapping_add(a);
    s[1] = s[1].wrapping_add(b);
    s[2] = s[2].wrapping_add(c);
    s[3] = s[3].wrapping_add(d);
}

#[cfg(test)]
mod tests {
    /// The game's own shaders carry checksums the compiler made; ours must agree.
    #[test]
    fn checksum_matches_the_compiler() {
        let path = std::env::var("ARK_DIR").unwrap_or_else(|_| r"C:\Program Files (x86)\Steam\steamapps\common\ARK".into());
        let Ok(b) = std::fs::read(format!(r"{path}\Engine\GlobalShaderCache-PCD3D_SM5.bin")) else { return };
        let mut at = 0;
        let mut checked = 0;
        while let Some(i) = b[at..].windows(4).position(|w| w == b"DXBC") {
            let s = at + i;
            at = s + 4;
            let Some(len) = crate::container_len(&b[s..]) else { continue };
            let c = &b[s..s + len];
            let want: Vec<u32> = c[4..20].chunks_exact(4).map(|x| u32::from_le_bytes(x.try_into().unwrap())).collect();
            assert_eq!(super::checksum(c).to_vec(), want);
            checked += 1;
            at = s + len;
        }
        assert!(checked > 100);
    }
}
