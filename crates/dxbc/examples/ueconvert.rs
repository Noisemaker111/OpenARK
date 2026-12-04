//! `ueconvert <file>...`: finds each Unreal D3D11 shader code array in cooked files
//! (global shader cache, .uasset shader maps), converts it to Unreal Vulkan shader code
//! and checks the result: the header reads back, every binding the engine will patch has
//! its decoration where the header says, and every register the parameter calls can
//! name has a slot. Prints counts and the first example of each failure.
use dxbc::unreal;
use std::collections::BTreeMap;

fn main() {
    let files: Vec<String> = std::env::args().skip(1).collect();
    let (mut found, mut ok, mut resources, mut packed) = (0usize, 0usize, 0usize, 0usize);
    let mut fails: BTreeMap<String, (usize, String)> = BTreeMap::new();
    let mut seen = std::collections::HashSet::new();
    for f in &files {
        let d = std::fs::read(f).expect("read");
        let mut at = 0;
        while let Some(p) = d[at..].windows(4).position(|w| w == b"DXBC").map(|p| p + at) {
            at = p + 4;
            // The code array starts somewhere before its DXBC: its i32 length, then the
            // resource table. Accept the start whose length ends right after the
            // container plus the one-byte globals flag.
            let Some(len) = dxbc::container_len(&d[p..]) else { continue };
            let start = (p.saturating_sub(8192)..=p.saturating_sub(20)).rev().find(|&q| {
                // The length is an i32, or (in the global shader cache) an i64.
                [4usize, 8].iter().any(|&k| {
                    q >= k && {
                        let n = u32::from_le_bytes(d[q - k..q - k + 4].try_into().unwrap()) as usize;
                        q + n == p + len + 1 && unreal::parse_d3d11(&d[q..q + n]).is_some()
                    }
                })
            });
            let Some(q) = start else { continue };
            let code = &d[q..p + len + 1];
            if !seen.insert(dxbc::hash(code)) {
                continue;
            }
            found += 1;
            let r = std::panic::catch_unwind(|| unreal::convert(code, "test")).unwrap_or_else(|_| Err("panic".into()));
            match r.and_then(|c| check(code, &c).map(|n| (c, n))) {
                Ok((c, n)) => {
                    ok += 1;
                    resources += n;
                    packed += (unreal::parse_d3d11(code).unwrap().needs_globals) as usize;
                    let _ = c;
                }
                Err(e) => {
                    let e2: String = e.chars().take(80).collect();
                    let x = fails.entry(e2).or_insert((0, format!("{:016x}", dxbc::hash(&d[p..p + len]))));
                    x.0 += 1;
                }
            }
        }
    }
    println!("{found} shader code arrays, {ok} converted and checked ({resources} uniform-buffer resources, {packed} with $Globals)");
    for (e, (n, h)) in fails {
        println!("  {n:6} {e} (e.g. {h})");
    }
}

/// Reads the header back the way `operator<<(FArchive&, FVulkanShaderHeader&)` does
/// and checks what the engine will rely on. Returns the number of resource entries.
fn check(d3d: &[u8], c: &unreal::Converted) -> Result<usize, String> {
    let b = &c.code;
    let mut at = 0usize;
    let u8_ = |at: &mut usize| -> Result<u8, String> {
        let v = *b.get(*at).ok_or("short")?;
        *at += 1;
        Ok(v)
    };
    let u16_ = |at: &mut usize| -> Result<u16, String> {
        let v = u16::from_le_bytes(b.get(*at..*at + 2).ok_or("short")?.try_into().unwrap());
        *at += 2;
        Ok(v)
    };
    let u32_ = |at: &mut usize| -> Result<u32, String> {
        let v = u32::from_le_bytes(b.get(*at..*at + 4).ok_or("short")?.try_into().unwrap());
        *at += 4;
        Ok(v)
    };
    let string = |at: &mut usize| -> Result<(), String> {
        let n = u32::from_le_bytes(b.get(*at..*at + 4).ok_or("short")?.try_into().unwrap()) as usize;
        *at += 4 + n;
        Ok(())
    };
    let n_ub = u32_(&mut at)?;
    let mut resources = 0;
    let mut ub_has_data = Vec::new();
    for _ in 0..n_ub {
        u32_(&mut at)?;
        u16_(&mut at)?;
        ub_has_data.push(u8_(&mut at)? == 0);
        let n = u32_(&mut at)?;
        for _ in 0..n {
            u16_(&mut at)?;
            u16_(&mut at)?;
            u16_(&mut at)?;
            u8_(&mut at)?;
            string(&mut at)?;
            resources += 1;
        }
        string(&mut at)?;
    }
    let n_g = u32_(&mut at)?;
    for _ in 0..n_g {
        u16_(&mut at)?;
        u16_(&mut at)?;
        let ti = u16_(&mut at)?;
        if ti as u32 >= n_g {
            return Err("type index out of range".into());
        }
        u8_(&mut at)?;
        string(&mut at)?;
    }
    let n_t = u32_(&mut at)?;
    at += n_t as usize;
    let n_pg = u32_(&mut at)?;
    for _ in 0..n_pg {
        u16_(&mut at)?;
        u8_(&mut at)?;
        u8_(&mut at)?;
        string(&mut at)?;
    }
    let n_pu = u32_(&mut at)?;
    let mut patch: Vec<(u32, u32)> = Vec::new();
    for _ in 0..n_pu {
        u32_(&mut at)?;
        u16_(&mut at)?;
        u8_(&mut at)?;
        let s = u32_(&mut at)?;
        let bi = u32_(&mut at)?;
        patch.push((s, bi));
    }
    for _ in 0..3 {
        if u32_(&mut at)? != 0 {
            return Err("unexpected input attachments or emulated buffers".into());
        }
    }
    u32_(&mut at)?;
    if u32_(&mut at)? != 1 {
        return Err("bHasRealUBs".into());
    }
    at += 20;
    if u32_(&mut at)? != n_ub {
        return Err("uniform buffer spirv infos".into());
    }
    for has in &ub_has_data {
        let (s, bi) = (u32_(&mut at)?, u32_(&mut at)?);
        if *has {
            patch.push((s, bi));
        } else if s != u32::MAX {
            return Err("resource-only buffer with offsets".into());
        }
    }
    if u32_(&mut at)? != n_g {
        return Err("global spirv infos".into());
    }
    for _ in 0..n_g {
        patch.push((u32_(&mut at)?, u32_(&mut at)?));
    }
    string(&mut at)?;
    let n_w = u32_(&mut at)? as usize;
    if b.len() != at + n_w * 4 {
        return Err(format!("length: {} after header, {} words", b.len() - at, n_w));
    }
    let words = &c.translated.words;
    // The engine overwrites these words with its own set and binding numbers; each must
    // be the literal of a DescriptorSet / Binding decoration.
    let offsets: std::collections::HashSet<(u32, u32)> = dxbc::unreal::decoration_offsets(words).into_values().collect();
    for p in &patch {
        if !offsets.contains(p) {
            return Err(format!("patch offsets {p:?} are not a decoration pair"));
        }
    }
    let code = unreal::parse_d3d11(d3d).unwrap();
    for bnd in &c.translated.bindings {
        if bnd.kind == dxbc::spirv::BindingKind::UniformBuffer && !(bnd.slot == 0 && code.needs_globals) && c.remap.uniform_buffer[bnd.slot as usize] == unreal::NONE {
            return Err("uniform buffer without a slot".into());
        }
    }
    Ok(resources)
}
