//! Naming crash frames on the dev PC: every module a frame lands in (ShooterGame.exe and the
//! payload's `run-v<ver>-g<n>-<pid>.dll` copies) is matched to the PDB whose GUID equals the
//! CodeView record in the minidump, then `pdbscan <pdb> sym <rva...>` names its frames.
//!
//! The GUID match is exact: a rebuilt payload or a patched exe never borrows a stale PDB's names.
//! Real dumps (Dec 7-10) record `D:\ASE\Projects\...\ShooterGame.pdb` for the exe and a bare
//! `ark_payload.pdb` for the payload, so PDBs are looked up by file name in the known folders.
//! A crashstack without its dump has no GUIDs; then only the exe is named, from a PDB whose
//! sibling ShooterGame.exe has the crashed exe's size.

use super::{Crash, ModulePdb, EXE_NAME};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Name the frames when this PC can (dev PC); a note says what could not be named.
pub fn symbolize_here(crash: &mut Crash, win64: &Path, budget: Duration) -> Option<String> {
    let Some(pdbscan) = find_pdbscan() else {
        return Some("frames are module+RVA (no pdbscan.exe on this PC)".into());
    };
    let s = Symbolizer::discover(pdbscan, win64, crash);
    let mut notes = s.missing.clone();
    if let Err(e) = s.symbolize(crash, budget) {
        notes.push(e);
    }
    (!notes.is_empty()).then(|| notes.join("; "))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Symbolizer {
    pub pdbscan: PathBuf,
    /// (module file name, matching PDB) for every module with unnamed frames.
    pub pdbs: Vec<(String, PathBuf)>,
    /// One note per module whose PDB is not on this PC.
    pub missing: Vec<String>,
}

impl Symbolizer {
    pub fn discover(pdbscan: PathBuf, win64: &Path, crash: &Crash) -> Symbolizer {
        let mut s = Symbolizer { pdbscan, pdbs: Vec::new(), missing: Vec::new() };
        let mut modules: Vec<&str> = Vec::new();
        for f in crash.frames.iter().filter(|f| f.rva.is_some() && f.symbol.is_none()) {
            if !modules.contains(&f.module.as_str()) {
                modules.push(&f.module);
            }
        }
        let idents = crash.fault.as_ref().map(|f| f.modules.as_slice()).unwrap_or_default();
        for module in modules {
            match idents.iter().find(|m| m.module.eq_ignore_ascii_case(module)) {
                Some(id) => match pdb_dirs(win64, &s.pdbscan).iter().map(|d| d.join(&id.pdb_name)).find(|p| pdb_guid(p).as_deref() == Some(&id.guid)) {
                    Some(pdb) => s.pdbs.push((module.to_string(), pdb)),
                    // System and driver DLLs never have PDBs here; only say so for ours and the game's.
                    None if ours(&id.pdb_name) => s.missing.push(format!("no {} with GUID {} for {module}", id.pdb_name, id.guid)),
                    None => {}
                },
                None if module.eq_ignore_ascii_case(EXE_NAME) => match exe_pdb_by_size(win64) {
                    Some(pdb) => s.pdbs.push((module.to_string(), pdb)),
                    None => s.missing.push(format!("no ShooterGame.pdb matching {}", win64.join(EXE_NAME).display())),
                },
                None => {}
            }
        }
        s
    }

    /// One `pdbscan sym` per module, all within `budget`. Returns how many frames got a name.
    pub fn symbolize(&self, crash: &mut Crash, budget: Duration) -> Result<usize, String> {
        let deadline = Instant::now() + budget;
        let mut named = 0;
        for (module, pdb) in &self.pdbs {
            let rvas: Vec<u64> = crash.frames.iter().filter(|f| &f.module == module && f.symbol.is_none()).filter_map(|f| f.rva).collect();
            if rvas.is_empty() {
                continue;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            let mut cmd = std::process::Command::new(&self.pdbscan);
            cmd.arg(pdb).arg("sym").args(rvas.iter().map(|r| format!("{r:#x}")));
            let names = parse_sym_output(&run_bounded(cmd, left)?);
            for f in crash.frames.iter_mut().filter(|f| &f.module == module) {
                if let Some((_, n)) = f.rva.and_then(|r| names.iter().find(|(rva, _)| *rva == r)) {
                    f.symbol = Some(n.clone());
                    named += 1;
                }
            }
        }
        crash.symbolized |= named > 0;
        Ok(named)
    }
}

fn ours(pdb_name: &str) -> bool {
    let lower = pdb_name.to_ascii_lowercase();
    lower.starts_with("shootergame") || lower.starts_with("ark_payload")
}

/// Folders that may hold a crashed module's PDB, most specific first.
fn pdb_dirs(win64: &Path, pdbscan: &Path) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = ["OPENARK_PDB_DIR", "OPENARK_PAYLOAD_DIR"].iter().filter_map(std::env::var_os).map(PathBuf::from).collect();
    dirs.extend([win64.to_path_buf(), win64.join("ark-payload")]);
    if let Some(home) = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")) {
        dirs.push(PathBuf::from(home).join(".openark/ase-dev/ARK/ShooterGame/Binaries/Win64"));
    }
    // pdbscan.exe sits in <target>/<profile>; the payload PDB is built into the same target.
    if let Some(target) = pdbscan.parent().and_then(Path::parent) {
        for p in ["release", "fast", "debug"] {
            dirs.push(target.join(p));
            dirs.push(target.join(p).join("deps"));
        }
    }
    dirs
}

/// `OPENARK_PDB`, `<win64>/ShooterGame.pdb` or the Tiny dev copy whose sibling exe has the crashed exe's size.
fn exe_pdb_by_size(win64: &Path) -> Option<PathBuf> {
    let exe_len = std::fs::metadata(win64.join(EXE_NAME)).ok()?.len();
    let mut pdbs: Vec<PathBuf> = std::env::var_os("OPENARK_PDB").map(PathBuf::from).into_iter().collect();
    pdbs.push(win64.join("ShooterGame.pdb"));
    if let Some(home) = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")) {
        pdbs.push(PathBuf::from(home).join(".openark/ase-dev/ARK/ShooterGame/Binaries/Win64/ShooterGame.pdb"));
    }
    pdbs.into_iter().find(|p| p.is_file() && std::fs::metadata(p.with_extension("exe")).is_ok_and(|m| m.len() == exe_len))
}

/// GUID of a PDB (MSF 7.0, PDB info stream 1: version, signature, age, GUID), formatted like
/// [`super::guid_string`]. Reads the superblock, the stream directory and one block.
pub fn pdb_guid(path: &Path) -> Option<String> {
    const MAGIC: &[u8] = b"Microsoft C/C++ MSF 7.00\r\n\x1aDS\0\0\0";
    let mut f = std::fs::File::open(path).ok()?;
    let mut read_at = |off: u64, len: usize| -> Option<Vec<u8>> {
        let mut v = vec![0u8; len];
        f.seek(SeekFrom::Start(off)).ok()?;
        f.read_exact(&mut v).ok()?;
        Some(v)
    };
    let sb = read_at(0, 56)?;
    if &sb[..32] != MAGIC {
        return None;
    }
    let u32_at = |b: &[u8], o: usize| -> Option<u32> { Some(u32::from_le_bytes(b.get(o..o + 4)?.try_into().ok()?)) };
    let (bs, dir_bytes, map_block) = (u32_at(&sb, 32)? as u64, u32_at(&sb, 44)? as u64, u32_at(&sb, 52)? as u64);
    if bs == 0 || dir_bytes > 64 << 20 {
        return None;
    }
    let dir_blocks = dir_bytes.div_ceil(bs) as usize;
    let map = read_at(map_block * bs, dir_blocks * 4)?;
    let mut dir = Vec::with_capacity(dir_blocks * bs as usize);
    for i in 0..dir_blocks {
        dir.extend(read_at(u32_at(&map, i * 4)? as u64 * bs, bs as usize)?);
    }
    let streams = u32_at(&dir, 0)? as usize;
    let size0 = u32_at(&dir, 4)?;
    let blocks0 = if size0 == u32::MAX { 0 } else { (size0 as u64).div_ceil(bs) as usize };
    let first_block_of_1 = u32_at(&dir, 4 + 4 * streams + 4 * blocks0)? as u64;
    let info = read_at(first_block_of_1 * bs, 28)?;
    Some(super::guid_string(info[12..28].try_into().ok()?))
}

fn find_pdbscan() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("OPENARK_PDBSCAN").map(PathBuf::from).filter(|p| p.is_file()) {
        return Some(p);
    }
    let exe = std::env::current_exe().ok()?;
    if let Some(p) = exe.parent().map(|d| d.join("pdbscan.exe")).filter(|p| p.is_file()) {
        return Some(p);
    }
    let target = exe.ancestors().find(|a| a.file_name().is_some_and(|n| n == "target"))?;
    ["release", "fast", "debug"].iter().map(|p| target.join(p).join("pdbscan.exe")).find(|p| p.is_file())
}

/// `pdbscan sym` output: `<rva hex>\t<name>` per line (`?` when unknown).
pub fn parse_sym_output(text: &str) -> Vec<(u64, String)> {
    text.lines()
        .filter_map(|l| {
            let (rva, name) = l.trim().split_once('\t')?;
            let rva = u64::from_str_radix(rva.trim().trim_start_matches("0x"), 16).ok()?;
            let name = name.trim();
            (!name.is_empty() && name != "?").then(|| (rva, name.to_string()))
        })
        .collect()
}

fn run_bounded(mut cmd: std::process::Command, budget: Duration) -> Result<String, String> {
    use std::process::Stdio;
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let mut child = cmd
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .stdin(Stdio::null())
        .spawn()
        .map_err(|e| format!("pdbscan did not start: {e}"))?;
    let mut stdout = child.stdout.take().ok_or("pdbscan has no stdout")?;
    let reader = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = stdout.read_to_string(&mut s);
        s
    });
    let deadline = Instant::now() + budget;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("pdbscan took over {} s (first run builds its index)", budget.as_secs()));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(e) => return Err(format!("pdbscan: {e}")),
        }
    }
    reader.join().map_err(|_| "pdbscan reader failed".to_string())
}

/// Identity of a module for [`super::Fault::modules`].
pub fn module_pdb(module: &str, guid: [u8; 16], pdb_path: &str) -> ModulePdb {
    let pdb_name = pdb_path.rsplit(['\\', '/']).next().unwrap_or(pdb_path).to_string();
    ModulePdb { module: module.to_string(), guid: super::guid_string(guid), pdb_name }
}
