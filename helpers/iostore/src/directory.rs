//! `.utoc` DirectoryIndex parsing (mount point + virtual file tree).
//! Bounds-checked adaptation of the ASA original: every index/string
//! access is validated and cyclic links fail closed instead of panicking.

use std::collections::HashMap;

use crate::utoc::{DirectoryFile, Error};

fn read_fstring(buf: &[u8], off: &mut usize) -> Result<String, Error> {
    let len_bytes = buf.get(*off..*off + 4).ok_or(Error::Truncated("DirectoryIndex"))?;
    let len = i32::from_le_bytes(len_bytes.try_into().unwrap());
    *off += 4;
    if len == 0 {
        return Ok(String::new());
    }
    if len > 0 {
        let byte_len = len as usize;
        let s = buf
            .get(*off..*off + byte_len)
            .ok_or(Error::Truncated("DirectoryIndex"))?;
        let out = String::from_utf8_lossy(s).trim_end_matches('\0').to_string();
        *off += byte_len;
        Ok(out)
    } else {
        let chars = len
            .checked_neg()
            .ok_or(Error::InvalidHeader("invalid FString length"))? as usize;
        let byte_len = chars.checked_mul(2).ok_or(Error::Truncated("DirectoryIndex"))?;
        let s = buf
            .get(*off..*off + byte_len)
            .ok_or(Error::Truncated("DirectoryIndex"))?;
        let u16s: Vec<u16> = s.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        *off += byte_len;
        Ok(String::from_utf16_lossy(&u16s).trim_end_matches('\0').to_string())
    }
}

#[derive(Clone, Copy)]
struct DirNode {
    name: u32,
    first_child: u32,
    next_sibling: u32,
    first_file: u32,
}

#[derive(Clone, Copy)]
struct FileNode {
    name: u32,
    next_file: u32,
    user_data: u32,
}

pub(crate) fn parse_directory_index(buf: &[u8]) -> Result<(String, Vec<DirectoryFile>), Error> {
    if buf.is_empty() {
        return Ok((String::new(), Vec::new()));
    }
    let mut off = 0usize;
    let mount_point = read_fstring(buf, &mut off)?;
    let rd32 = |buf: &[u8], off: &mut usize| -> Result<u32, Error> {
        let s = buf.get(*off..*off + 4).ok_or(Error::Truncated("DirectoryIndex"))?;
        *off += 4;
        Ok(u32::from_le_bytes(s.try_into().unwrap()))
    };
    let dir_count = rd32(buf, &mut off)? as usize;
    let mut dirs = Vec::with_capacity(dir_count);
    for _ in 0..dir_count {
        let s = buf.get(off..off + 16).ok_or(Error::Truncated("DirectoryIndex"))?;
        dirs.push(DirNode {
            name: u32::from_le_bytes(s[0..4].try_into().unwrap()),
            first_child: u32::from_le_bytes(s[4..8].try_into().unwrap()),
            next_sibling: u32::from_le_bytes(s[8..12].try_into().unwrap()),
            first_file: u32::from_le_bytes(s[12..16].try_into().unwrap()),
        });
        off += 16;
    }
    let file_count = rd32(buf, &mut off)? as usize;
    let mut files = Vec::with_capacity(file_count);
    for _ in 0..file_count {
        let s = buf.get(off..off + 12).ok_or(Error::Truncated("DirectoryIndex"))?;
        files.push(FileNode {
            name: u32::from_le_bytes(s[0..4].try_into().unwrap()),
            next_file: u32::from_le_bytes(s[4..8].try_into().unwrap()),
            user_data: u32::from_le_bytes(s[8..12].try_into().unwrap()),
        });
        off += 12;
    }
    let str_count = rd32(buf, &mut off)? as usize;
    let mut strings = Vec::with_capacity(str_count);
    for _ in 0..str_count {
        strings.push(read_fstring(buf, &mut off)?);
    }

    fn walk(
        dir_idx: usize,
        prefix: &str,
        dirs: &[DirNode],
        files: &[FileNode],
        strings: &[String],
        out: &mut Vec<DirectoryFile>,
        budget: &mut usize,
        depth: usize,
    ) -> Result<(), Error> {
        if depth > 128 || *budget == 0 {
            return Err(Error::InvalidHeader("directory index too deep or cyclic"));
        }
        *budget -= 1;
        let d = *dirs
            .get(dir_idx)
            .ok_or(Error::InvalidHeader("directory index out of range"))?;
        let mut cur = prefix.to_string();
        if d.name != u32::MAX {
            let name = strings
                .get(d.name as usize)
                .ok_or(Error::InvalidHeader("directory string index out of range"))?;
            cur.push_str(name);
            cur.push('/');
        }
        let mut fi = d.first_file;
        while fi != u32::MAX {
            if *budget == 0 {
                return Err(Error::InvalidHeader("directory index too deep or cyclic"));
            }
            *budget -= 1;
            let fe = *files
                .get(fi as usize)
                .ok_or(Error::InvalidHeader("directory file index out of range"))?;
            let name = strings
                .get(fe.name as usize)
                .ok_or(Error::InvalidHeader("directory string index out of range"))?;
            out.push(DirectoryFile {
                path: format!("{cur}{name}"),
                toc_entry_index: fe.user_data,
            });
            fi = fe.next_file;
        }
        let mut ci = d.first_child;
        while ci != u32::MAX {
            walk(ci as usize, &cur, dirs, files, strings, out, budget, depth + 1)?;
            ci = dirs[ci as usize].next_sibling;
        }
        Ok(())
    }
    let mut out = Vec::with_capacity(file_count);
    if !dirs.is_empty() {
        let mut budget = dirs.len() + files.len() + 1;
        walk(0, "", &dirs, &files, &strings, &mut out, &mut budget, 0)?;
    }
    Ok((mount_point, out))
}

fn write_fstring(out: &mut Vec<u8>, s: &str) {
    if s.is_empty() {
        out.extend_from_slice(&0i32.to_le_bytes());
        return;
    }
    let bytes = s.as_bytes();
    let len = (bytes.len() + 1) as i32;
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(bytes);
    out.push(0);
}

/// Serialize a valid UE5 IoStore DirectoryIndex tree from a flat list of `(path, toc_entry_index)`.
/// Exact port of the `asa-iostore` writer (interned strings, prepend-linked
/// dir/file nodes); round-trips through [`parse_directory_index`].
pub fn encode_directory_index(mount_point: &str, files: &[DirectoryFile]) -> Vec<u8> {
    if files.is_empty() && mount_point.is_empty() {
        return Vec::new();
    }
    let mut strings: Vec<String> = Vec::new();
    let mut str_map: HashMap<String, u32> = HashMap::new();
    let mut intern = |s: &str| -> u32 {
        if let Some(&id) = str_map.get(s) {
            return id;
        }
        let id = strings.len() as u32;
        strings.push(s.to_string());
        str_map.insert(s.to_string(), id);
        id
    };

    let mut dirs = vec![DirNode {
        name: u32::MAX,
        first_child: u32::MAX,
        next_sibling: u32::MAX,
        first_file: u32::MAX,
    }];
    let mut child_lookup: HashMap<(usize, u32), usize> = HashMap::new();
    let mut file_nodes: Vec<FileNode> = Vec::with_capacity(files.len());

    for f in files {
        let parts: Vec<&str> = f.path.split('/').filter(|p| !p.is_empty()).collect();
        if parts.is_empty() {
            continue;
        }
        let mut cur_dir = 0usize;
        for &seg in &parts[..parts.len() - 1] {
            let name_id = intern(seg);
            if let Some(&next) = child_lookup.get(&(cur_dir, name_id)) {
                cur_dir = next;
            } else {
                let new_idx = dirs.len();
                let prev_first = dirs[cur_dir].first_child;
                dirs.push(DirNode {
                    name: name_id,
                    first_child: u32::MAX,
                    next_sibling: prev_first,
                    first_file: u32::MAX,
                });
                dirs[cur_dir].first_child = new_idx as u32;
                child_lookup.insert((cur_dir, name_id), new_idx);
                cur_dir = new_idx;
            }
        }
        let fname_id = intern(parts[parts.len() - 1]);
        let f_idx = file_nodes.len() as u32;
        let prev_file = dirs[cur_dir].first_file;
        file_nodes.push(FileNode {
            name: fname_id,
            next_file: prev_file,
            user_data: f.toc_entry_index,
        });
        dirs[cur_dir].first_file = f_idx;
    }

    let mut out = Vec::new();
    write_fstring(&mut out, mount_point);
    out.extend_from_slice(&(dirs.len() as u32).to_le_bytes());
    for d in &dirs {
        out.extend_from_slice(&d.name.to_le_bytes());
        out.extend_from_slice(&d.first_child.to_le_bytes());
        out.extend_from_slice(&d.next_sibling.to_le_bytes());
        out.extend_from_slice(&d.first_file.to_le_bytes());
    }
    out.extend_from_slice(&(file_nodes.len() as u32).to_le_bytes());
    for fe in &file_nodes {
        out.extend_from_slice(&fe.name.to_le_bytes());
        out.extend_from_slice(&fe.next_file.to_le_bytes());
        out.extend_from_slice(&fe.user_data.to_le_bytes());
    }
    out.extend_from_slice(&(strings.len() as u32).to_le_bytes());
    for s in &strings {
        write_fstring(&mut out, s);
    }
    out
}
