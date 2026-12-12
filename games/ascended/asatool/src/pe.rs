// pe.rs — Zero-dependency PE64 parser (sections, imports, delay-imports, exports, debug/PDB, .pdata runtime functions).
use std::collections::BTreeMap;

#[derive(Debug, Clone)]
pub struct Section {
    pub name: String,
    pub virtual_size: u32,
    pub virtual_addr: u32,
    pub raw_size: u32,
    pub raw_ptr: u32,
    pub characteristics: u32,
}

#[derive(Debug, Clone)]
pub struct DebugPdb {
    pub guid: String,
    pub age: u32,
    pub path: String,
}

#[derive(Debug, Clone)]
pub struct RuntimeFn {
    pub begin_rva: u32,
    pub end_rva: u32,
}

#[derive(Debug, Clone)]
pub struct Pe64<'a> {
    pub data: &'a [u8],
    pub image_base: u64,
    pub size_of_image: u32,
    pub timestamp: u32,
    pub entry_point_rva: u32,
    pub sections: Vec<Section>,
    pub data_dirs: [(u32, u32); 16],
}

pub fn r_u16(b: &[u8], o: usize) -> Option<u16> {
    b.get(o..o + 2).map(|s| u16::from_le_bytes([s[0], s[1]]))
}
pub fn r_u32(b: &[u8], o: usize) -> Option<u32> {
    b.get(o..o + 4).map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}
pub fn r_i32(b: &[u8], o: usize) -> Option<i32> {
    b.get(o..o + 4).map(|s| i32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}
pub fn r_u64(b: &[u8], o: usize) -> Option<u64> {
    b.get(o..o + 8)
        .map(|s| u64::from_le_bytes([s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]]))
}

pub fn read_cstr(b: &[u8], off: usize) -> String {
    if off >= b.len() {
        return String::new();
    }
    let end = b[off..]
        .iter()
        .position(|&c| c == 0)
        .map(|p| off + p)
        .unwrap_or((off + 512).min(b.len()));
    String::from_utf8_lossy(&b[off..end]).into_owned()
}

impl<'a> Pe64<'a> {
    pub fn parse(data: &'a [u8]) -> Result<Self, String> {
        if data.len() < 0x100 || &data[0..2] != b"MZ" {
            return Err("not a PE file (missing MZ)".into());
        }
        let pe_off = r_u32(data, 0x3C).ok_or("bad e_lfanew")? as usize;
        if data.get(pe_off..pe_off + 4) != Some(b"PE\0\0") {
            return Err("missing PE signature".into());
        }
        let coff = pe_off + 4;
        let machine = r_u16(data, coff).ok_or("bad machine")?;
        if machine != 0x8664 {
            return Err(format!("not x86-64 PE (machine=0x{machine:04x})"));
        }
        let num_sections = r_u16(data, coff + 2).ok_or("bad num_sections")? as usize;
        let timestamp = r_u32(data, coff + 4).ok_or("bad timestamp")?;
        let opt_size = r_u16(data, coff + 16).ok_or("bad opt_size")? as usize;
        let opt = coff + 20;
        let magic = r_u16(data, opt).ok_or("bad opt magic")?;
        if magic != 0x20B {
            return Err(format!("not PE32+ (magic=0x{magic:04x})"));
        }
        let entry_point_rva = r_u32(data, opt + 16).ok_or("bad entry")?;
        let image_base = r_u64(data, opt + 24).ok_or("bad image_base")?;
        let size_of_image = r_u32(data, opt + 56).ok_or("bad size_of_image")?;
        let num_rvas = r_u32(data, opt + 108).ok_or("bad num_rvas")? as usize;

        let mut data_dirs = [(0u32, 0u32); 16];
        for i in 0..num_rvas.min(16) {
            let o = opt + 112 + i * 8;
            data_dirs[i] = (r_u32(data, o).unwrap_or(0), r_u32(data, o + 4).unwrap_or(0));
        }

        let sec_off = opt + opt_size;
        let mut sections = Vec::with_capacity(num_sections);
        for i in 0..num_sections {
            let o = sec_off + i * 40;
            if o + 40 > data.len() {
                break;
            }
            let raw_name = &data[o..o + 8];
            let end = raw_name.iter().position(|&c| c == 0).unwrap_or(8);
            let name = String::from_utf8_lossy(&raw_name[..end]).into_owned();
            sections.push(Section {
                name,
                virtual_size: r_u32(data, o + 8).unwrap_or(0),
                virtual_addr: r_u32(data, o + 12).unwrap_or(0),
                raw_size: r_u32(data, o + 16).unwrap_or(0),
                raw_ptr: r_u32(data, o + 20).unwrap_or(0),
                characteristics: r_u32(data, o + 36).unwrap_or(0),
            });
        }

        Ok(Self {
            data,
            image_base,
            size_of_image,
            timestamp,
            entry_point_rva,
            sections,
            data_dirs,
        })
    }

    pub fn rva_to_off(&self, rva: u32) -> Option<usize> {
        for s in &self.sections {
            let span = s.raw_size.max(s.virtual_size);
            if rva >= s.virtual_addr && rva < s.virtual_addr.saturating_add(span) {
                let delta = rva - s.virtual_addr;
                if delta < s.raw_size {
                    let off = s.raw_ptr as usize + delta as usize;
                    if off < self.data.len() {
                        return Some(off);
                    }
                }
            }
        }
        None
    }

    pub fn off_to_rva(&self, off: usize) -> Option<u32> {
        let off32 = off as u32;
        for s in &self.sections {
            if off32 >= s.raw_ptr && off32 < s.raw_ptr.saturating_add(s.raw_size) {
                return Some(s.virtual_addr + (off32 - s.raw_ptr));
            }
        }
        None
    }

    pub fn section(&self, name: &str) -> Option<&Section> {
        self.sections.iter().find(|s| s.name == name)
    }

    pub fn imports(&self) -> BTreeMap<String, Vec<String>> {
        let mut out: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let (dir_rva, _dir_sz) = self.data_dirs[1];
        if dir_rva == 0 {
            return out;
        }
        let mut desc_rva = dir_rva;
        loop {
            let Some(off) = self.rva_to_off(desc_rva) else { break };
            let oft = r_u32(self.data, off).unwrap_or(0);
            let name_rva = r_u32(self.data, off + 12).unwrap_or(0);
            let ft = r_u32(self.data, off + 16).unwrap_or(0);
            if oft == 0 && name_rva == 0 && ft == 0 {
                break;
            }
            let dll = self
                .rva_to_off(name_rva)
                .map(|o| read_cstr(self.data, o))
                .unwrap_or_default();
            let thunk_rva = if oft != 0 { oft } else { ft };
            let mut fns = Vec::new();
            let mut idx = 0u32;
            while let Some(toff) = self.rva_to_off(thunk_rva + idx * 8) {
                let val = r_u64(self.data, toff).unwrap_or(0);
                if val == 0 {
                    break;
                }
                if (val & (1u64 << 63)) != 0 {
                    fns.push(format!("#{}", val & 0xFFFF));
                } else if let Some(noff) = self.rva_to_off((val as u32) + 2) {
                    fns.push(read_cstr(self.data, noff));
                }
                idx += 1;
            }
            out.entry(dll).or_default().extend(fns);
            desc_rva += 20;
        }
        out
    }

    pub fn delay_imports(&self) -> BTreeMap<String, Vec<String>> {
        let mut out: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let (dir_rva, _dir_sz) = self.data_dirs[13];
        if dir_rva == 0 {
            return out;
        }
        let mut desc_rva = dir_rva;
        loop {
            let Some(off) = self.rva_to_off(desc_rva) else { break };
            let attrs = r_u32(self.data, off).unwrap_or(0);
            let name_rva = r_u32(self.data, off + 4).unwrap_or(0);
            let int_rva = r_u32(self.data, off + 16).unwrap_or(0);
            if name_rva == 0 {
                break;
            }
            let is_rva = (attrs & 1) != 0;
            let to_rva = |v: u32| -> u32 {
                if is_rva {
                    v
                } else {
                    v.wrapping_sub(self.image_base as u32)
                }
            };
            let dll = self
                .rva_to_off(to_rva(name_rva))
                .map(|o| read_cstr(self.data, o))
                .unwrap_or_default();
            let mut fns = Vec::new();
            if int_rva != 0 {
                let base_rva = to_rva(int_rva);
                let mut idx = 0u32;
                while let Some(toff) = self.rva_to_off(base_rva + idx * 8) {
                    let val = r_u64(self.data, toff).unwrap_or(0);
                    if val == 0 {
                        break;
                    }
                    if (val & (1u64 << 63)) != 0 {
                        fns.push(format!("#{}", val & 0xFFFF));
                    } else {
                        let fn_rva = if is_rva {
                            val as u32
                        } else {
                            (val.wrapping_sub(self.image_base)) as u32
                        };
                        if let Some(noff) = self.rva_to_off(fn_rva + 2) {
                            fns.push(read_cstr(self.data, noff));
                        }
                    }
                    idx += 1;
                }
            }
            out.entry(dll).or_default().extend(fns);
            desc_rva += 32;
        }
        out
    }

    pub fn exports(&self) -> (usize, Vec<String>) {
        let (dir_rva, dir_sz) = self.data_dirs[0];
        if dir_rva == 0 || dir_sz == 0 {
            return (0, Vec::new());
        }
        let Some(off) = self.rva_to_off(dir_rva) else {
            return (0, Vec::new());
        };
        let num_names = r_u32(self.data, off + 24).unwrap_or(0) as usize;
        let names_rva = r_u32(self.data, off + 32).unwrap_or(0);
        let mut names = Vec::with_capacity(num_names.min(64));
        if let Some(noff) = self.rva_to_off(names_rva) {
            for i in 0..num_names.min(64) {
                let nrva = r_u32(self.data, noff + i * 4).unwrap_or(0);
                if let Some(so) = self.rva_to_off(nrva) {
                    names.push(read_cstr(self.data, so));
                }
            }
        }
        (num_names, names)
    }

    pub fn debug_pdbs(&self) -> Vec<DebugPdb> {
        let mut out = Vec::new();
        let (dir_rva, dir_sz) = self.data_dirs[6];
        if dir_rva == 0 || dir_sz == 0 {
            return out;
        }
        let count = (dir_sz as usize) / 28;
        let Some(off) = self.rva_to_off(dir_rva) else {
            return out;
        };
        for i in 0..count {
            let e = off + i * 28;
            let ty = r_u32(self.data, e + 12).unwrap_or(0);
            let sz = r_u32(self.data, e + 16).unwrap_or(0) as usize;
            let ptr = r_u32(self.data, e + 24).unwrap_or(0) as usize;
            if ty == 2 && ptr + sz <= self.data.len() && sz >= 24 && &self.data[ptr..ptr + 4] == b"RSDS" {
                let g = &self.data[ptr + 4..ptr + 20];
                let d1 = u32::from_le_bytes([g[0], g[1], g[2], g[3]]);
                let d2 = u16::from_le_bytes([g[4], g[5]]);
                let d3 = u16::from_le_bytes([g[6], g[7]]);
                let guid = format!(
                    "{:08X}{:04X}{:04X}{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}",
                    d1, d2, d3, g[8], g[9], g[10], g[11], g[12], g[13], g[14], g[15]
                );
                let age = r_u32(self.data, ptr + 20).unwrap_or(0);
                let path = read_cstr(self.data, ptr + 24);
                out.push(DebugPdb { guid, age, path });
            }
        }
        out
    }

    pub fn runtime_functions(&self) -> Vec<RuntimeFn> {
        let (dir_rva, dir_sz) = self.data_dirs[3];
        if dir_rva == 0 || dir_sz == 0 {
            return Vec::new();
        }
        let Some(off) = self.rva_to_off(dir_rva) else {
            return Vec::new();
        };
        let count = (dir_sz as usize) / 12;
        let mut out = Vec::with_capacity(count);
        for i in 0..count {
            let e = off + i * 12;
            let begin_rva = r_u32(self.data, e).unwrap_or(0);
            let end_rva = r_u32(self.data, e + 4).unwrap_or(0);
            if begin_rva != 0 && end_rva > begin_rva {
                out.push(RuntimeFn { begin_rva, end_rva });
            }
        }
        out.sort_unstable_by_key(|f| f.begin_rva);
        out
    }
}

pub fn find_containing_fn(fns: &[RuntimeFn], rva: u32) -> Option<RuntimeFn> {
    let idx = fns.partition_point(|f| f.begin_rva <= rva);
    if idx == 0 {
        return None;
    }
    let f = &fns[idx - 1];
    if rva < f.end_rva {
        Some(f.clone())
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_non_pe_bytes() {
        assert!(Pe64::parse(b"not a pe file").is_err());
    }

    #[test]
    fn finds_containing_runtime_fn() {
        let fns = vec![
            RuntimeFn {
                begin_rva: 0x1000,
                end_rva: 0x1080,
            },
            RuntimeFn {
                begin_rva: 0x1100,
                end_rva: 0x1200,
            },
        ];
        assert_eq!(find_containing_fn(&fns, 0x0FFF).map(|f| f.begin_rva), None);
        assert_eq!(find_containing_fn(&fns, 0x1000).map(|f| f.begin_rva), Some(0x1000));
        assert_eq!(find_containing_fn(&fns, 0x107F).map(|f| f.begin_rva), Some(0x1000));
        assert_eq!(find_containing_fn(&fns, 0x1080).map(|f| f.begin_rva), None);
        assert_eq!(find_containing_fn(&fns, 0x1150).map(|f| f.begin_rva), Some(0x1100));
    }
}
