//! Crash detection and event-following on real fixtures: the Dec 13 14:55 Tiny crashstack
//! (UTF-16LE, absolute addresses) and the wrong-port join diag tail (query port 27015 sent
//! as the game port; UE's ConnectionTimeout fired 65 s later). The minidump is synthetic
//! (header + ModuleList + Exception streams laid out like the real 14:54 dump).

use super::super::crash::*;
use super::super::*;
use std::time::{Duration, SystemTime};

const CRASHSTACK: &[u8] = include_bytes!("../fixtures/12.13-14.55.03.crashstack");
const JOIN_TAIL: &str = include_str!("../fixtures/wrong-port-join.jsonl");
/// ShooterGame.exe base in the 14:54 dump (and the fixture's `boot` exe_base).
const BASE: u64 = 0x7ff7_0ac8_0000;
const PAYLOAD_BASE: u64 = 0x7ffe_3f9b_0000;

/// MINIDUMP_HEADER, a 2-entry directory, ModuleListStream (4) and ExceptionStream (6).
fn minidump(modules: &[(u64, u32, &str)], exception: Option<(u32, u64)>) -> Vec<u8> {
    let mut b = vec![0u8; 32];
    b[0..4].copy_from_slice(b"MDMP");
    b[8..12].copy_from_slice(&2u32.to_le_bytes());
    b[12..16].copy_from_slice(&32u32.to_le_bytes());
    let dir = b.len();
    b.resize(dir + 24, 0);
    // Module list.
    let list = b.len();
    b.extend_from_slice(&(modules.len() as u32).to_le_bytes());
    let recs = b.len();
    b.resize(recs + 108 * modules.len(), 0);
    for (i, (base, size, name)) in modules.iter().enumerate() {
        let name_rva = b.len() as u32;
        let units: Vec<u16> = name.encode_utf16().collect();
        b.extend_from_slice(&((units.len() * 2) as u32).to_le_bytes());
        units.iter().for_each(|u| b.extend_from_slice(&u.to_le_bytes()));
        let o = recs + 108 * i;
        b[o..o + 8].copy_from_slice(&base.to_le_bytes());
        b[o + 8..o + 12].copy_from_slice(&size.to_le_bytes());
        b[o + 20..o + 24].copy_from_slice(&name_rva.to_le_bytes());
    }
    let put_dir = |b: &mut Vec<u8>, slot: usize, kind: u32, size: usize, rva: usize| {
        let e = dir + 12 * slot;
        b[e..e + 4].copy_from_slice(&kind.to_le_bytes());
        b[e + 4..e + 8].copy_from_slice(&(size as u32).to_le_bytes());
        b[e + 8..e + 12].copy_from_slice(&(rva as u32).to_le_bytes());
    };
    put_dir(&mut b, 0, 4, recs - list + 108 * modules.len(), list);
    if let Some((code, addr)) = exception {
        let ex = b.len();
        b.resize(ex + 168, 0);
        b[ex..ex + 4].copy_from_slice(&25796u32.to_le_bytes());
        b[ex + 8..ex + 12].copy_from_slice(&code.to_le_bytes());
        b[ex + 24..ex + 32].copy_from_slice(&addr.to_le_bytes());
        put_dir(&mut b, 1, 6, 168, ex);
    }
    b
}

fn real_dump() -> Vec<u8> {
    minidump(
        &[
            (BASE, 0x4fa_2000, r"c:\program files (x86)\Steam\steamapps\common\ARK (Stream)\ShooterGame\Binaries\Win64\ShooterGame.exe"),
            (0x7ffe_c897_0000, 0x26_c000, r"C:\Windows\System32\ntdll.dll"),
            (PAYLOAD_BASE, 0x67_2000, r"c:\x\Win64\ark-payload\run-v1014-g3-27672.dll"),
        ],
        Some((0xC000_0005, 0x7ff7_0cf2_45f8)),
    )
}

/// `<root>/ShooterGame/Binaries/Win64` + `<root>/ShooterGame/Saved/Logs`.
fn install(root: &Path) -> (PathBuf, PathBuf) {
    let win64 = root.join("ShooterGame").join("Binaries").join("Win64");
    let logs = root.join("ShooterGame").join("Saved").join("Logs");
    std::fs::create_dir_all(&win64).unwrap();
    std::fs::create_dir_all(&logs).unwrap();
    (win64, logs)
}

#[test]
fn crashstack_fixture_parses_utf16_frames() {
    let frames = parse_crashstack(CRASHSTACK);
    assert_eq!(frames.len(), 27, "{frames:?}");
    assert_eq!(frames[0], ("ShooterGame.exe".into(), "UnknownFunction".into(), 0x7ff7_0cf2_45f8));
    assert_eq!(frames[24].0, "KERNEL32.DLL");
    // The 00:34 crashstack had only `UnknownModule (0x0)`: nothing to report.
    let empty: Vec<u8> = "VERSION: 361.8 \r\nUnknownModule!UnknownFunction (0x0000000000000000) + 0 bytes [UnknownFile:0]\r\n"
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect();
    assert!(parse_crashstack(&empty).is_empty());
}

#[test]
fn minidump_gives_bases_and_the_exception() {
    let md = parse_minidump(&real_dump()).unwrap();
    assert_eq!(md.exception, Some((0xC000_0005, 0x7ff7_0cf2_45f8)));
    assert_eq!(md.modules[0].name, "ShooterGame.exe");
    assert_eq!(md.module_of(PAYLOAD_BASE + 0x1234).unwrap().name, "run-v1014-g3-27672.dll");
    // Half-written dumps are not reports yet.
    assert!(parse_minidump(&real_dump()[..40]).is_none());
    assert!(parse_minidump(b"not a dump").is_none());
}

#[test]
fn report_rebases_frames_and_folds_recursion() {
    let dump = real_dump();
    let c = build_report(Some((Path::new("a.crashstack"), CRASHSTACK)), Some((Path::new("d.dmp"), &dump)), None);
    assert_eq!(c.exception.as_deref(), Some("access violation (0xC0000005)"));
    assert_eq!(c.exe_base, Some(BASE));
    assert_eq!((c.frames[0].module.as_str(), c.frames[0].rva), ("ShooterGame.exe", Some(0x22a_45f8)));
    let rec = c.frames.iter().find(|f| f.rva == Some(0x23c_9e05)).expect("recursion frame");
    assert_eq!(rec.repeat, 9, "9 identical SlatePrepass frames fold into one");
    assert!(c.frames.len() <= MAX_FRAMES);
    assert_eq!(c.headline(), "access violation (0xC0000005) in ShooterGame.exe+0x22a45f8");

    // Crashstack alone: the diag `boot` exe_base rebases it.
    let c = build_report(Some((Path::new("a.crashstack"), CRASHSTACK)), None, Some(BASE));
    assert_eq!(c.frames[0].rva, Some(0x22a_45f8));
    assert_eq!(c.exception, None);
    // Dump alone (the first ~45 s): the faulting address is the one frame.
    let c = build_report(None, Some((Path::new("d.dmp"), &dump)), None);
    assert_eq!(c.frames.len(), 1);
    assert_eq!(c.frames[0].rva, Some(0x22a_45f8));
}

const GUID: [u8; 16] = [0x78, 0x56, 0x34, 0x12, 0x34, 0x12, 0x78, 0x56, 0x9a, 0xbc, 1, 2, 3, 4, 5, 6];

/// Module `i` gets a CodeView record; the exception gets access info and an x64 CONTEXT.
fn with_cv_and_context(mut b: Vec<u8>, i: usize, pdb: &str, access: (u64, u64), regs: &[(usize, u64)]) -> Vec<u8> {
    let rd = |b: &[u8], o: usize| u32::from_le_bytes(b[o..o + 4].try_into().unwrap()) as usize;
    let put = |b: &mut Vec<u8>, o: usize, v: &[u8]| b[o..o + v.len()].copy_from_slice(v);
    let cv = b.len();
    b.extend_from_slice(b"RSDS");
    b.extend_from_slice(&GUID);
    b.extend_from_slice(&1u32.to_le_bytes());
    b.extend_from_slice(pdb.as_bytes());
    b.push(0);
    let (o, cv_len) = (rd(&b, 32 + 8) + 4 + 108 * i, (b.len() - cv) as u32);
    put(&mut b, o + 76, &cv_len.to_le_bytes());
    put(&mut b, o + 80, &(cv as u32).to_le_bytes());
    let ex = rd(&b, 32 + 12 + 8);
    put(&mut b, ex + 32, &2u32.to_le_bytes());
    put(&mut b, ex + 40, &access.0.to_le_bytes());
    put(&mut b, ex + 48, &access.1.to_le_bytes());
    let ctx = b.len();
    b.resize(ctx + 0x4d0, 0);
    for (off, v) in regs {
        put(&mut b, ctx + off, &v.to_le_bytes());
    }
    put(&mut b, ex + 160, &0x4d0u32.to_le_bytes());
    put(&mut b, ex + 164, &(ctx as u32).to_le_bytes());
    b
}

#[test]
fn payload_fault_gives_registers_access_and_its_pdb_guid() {
    // Shaped like the real Dec 10 Dump713122896.dmp: AV reading 0x100000000 inside the payload copy.
    let rip = PAYLOAD_BASE + 0xa860;
    let dump = minidump(
        &[(BASE, 0x4fa_2000, "ShooterGame.exe"), (PAYLOAD_BASE, 0x67_2000, r"c:\x\Win64\ark-payload\run-v1014-g3-27672.dll")],
        Some((0xC000_0005, rip)),
    );
    let dump = with_cv_and_context(dump, 1, "ark_payload.pdb", (0, 0x1_0000_0000), &[(0xF8, rip), (0x98, 0xd2_316c_dd30), (0x78, 0x57)]);
    let c = build_report(None, Some((Path::new("d.dmp"), &dump)), None);
    assert_eq!((c.frames[0].module.as_str(), c.frames[0].rva), ("run-v1014-g3-27672.dll", Some(0xa860)));
    let fault = c.fault.as_ref().unwrap();
    assert_eq!(fault.access, Some(("read".to_string(), 0x1_0000_0000)));
    assert_eq!(fault.registers[0], ("rip".to_string(), rip));
    assert_eq!(fault.registers.len(), 17);
    let guid = "12345678-1234-5678-9ABC-010203040506";
    assert_eq!(fault.modules, vec![ModulePdb { module: "run-v1014-g3-27672.dll".into(), guid: guid.into(), pdb_name: "ark_payload.pdb".into() }]);
    let lines = c.report_lines();
    assert!(lines.contains(&"  fault: read of 0x100000000 at run-v1014-g3-27672.dll+0xa860".to_string()), "{lines:?}");
    assert!(lines.iter().any(|l| l.starts_with("  regs: rip=00007ffe3f9ba860 rsp=000000d2316cdd30")), "{lines:?}");

    // A PDB is matched by the GUID in its info stream (MSF stream 1), never by name alone.
    let dir = tempfile::tempdir().unwrap();
    let pdb = dir.path().join("ark_payload.pdb");
    std::fs::write(&pdb, tiny_msf(GUID)).unwrap();
    assert_eq!(pdb_guid(&pdb).as_deref(), Some(guid));
    std::fs::write(&pdb, tiny_msf([0; 16])).unwrap();
    assert_ne!(pdb_guid(&pdb).as_deref(), Some(guid));
    assert_eq!(pdb_guid(&dir.path().join("missing.pdb")), None);
}

/// Smallest MSF 7.0 file: superblock, block map, directory (2 streams), PDB info stream.
fn tiny_msf(guid: [u8; 16]) -> Vec<u8> {
    let bs = 512usize;
    let mut b = vec![0u8; bs * 4];
    b[..32].copy_from_slice(b"Microsoft C/C++ MSF 7.00\r\n\x1aDS\0\0\0");
    let mut put = |o: usize, v: u32| b[o..o + 4].copy_from_slice(&v.to_le_bytes());
    put(32, bs as u32); // block size
    put(40, 4); // blocks
    put(44, 16); // directory bytes: count, 2 sizes, 1 block index
    put(52, 1); // block map at block 1
    put(bs, 2); // directory lives in block 2
    put(2 * bs, 2); // streams
    put(2 * bs + 4, 0); // stream 0 size
    put(2 * bs + 8, 28); // stream 1 size
    put(2 * bs + 12, 3); // stream 1 in block 3
    put(3 * bs, 20000404); // version
    put(3 * bs + 8, 1); // age
    b[3 * bs + 12..3 * bs + 28].copy_from_slice(&guid);
    b
}

#[test]
fn symbol_output_names_exe_frames() {
    let names = parse_sym_output("0x22a45f8\tFMallocBinned::FreeInternal+0x108\n0x99999999\t?\nnoise\n");
    assert_eq!(names, vec![(0x22a_45f8, "FMallocBinned::FreeInternal+0x108".to_string())]);
    let mut c = build_report(Some((Path::new("a"), CRASHSTACK)), None, Some(BASE));
    c.frames[0].symbol = Some(names[0].1.clone());
    assert_eq!(c.frames[0].label(), "FMallocBinned::FreeInternal+0x108 (ShooterGame.exe)");
}

#[test]
fn watch_turns_crashed_on_new_crash_files_only() {
    let dir = tempfile::tempdir().unwrap();
    let (win64, logs) = install(dir.path());
    std::fs::write(logs.join("Dump-1.dmp"), real_dump()).unwrap();
    let mut w = Watch::new(WatchConfig { win64: win64.clone(), steamapps_dirs: vec![] }, Some(7), Some("tiny"), None);
    // Files from before this run never count.
    w.set_since(SystemTime::now() + Duration::from_secs(60));
    let s = w.poll(Poll { running: true, exit_code: None }, Instant::now());
    assert_ne!(s.stage, Stage::Crashed, "{s:?}");

    w.set_since(SystemTime::UNIX_EPOCH);
    let s = w.poll(Poll { running: true, exit_code: None }, Instant::now());
    assert_eq!(s.stage, Stage::Crashed, "{s:?}");
    assert!(s.line.starts_with("ARK crashed: access violation"), "{}", s.line);
    assert!(s.display_line().contains("game crash"), "{}", s.display_line());
    assert_eq!(s.crash.as_ref().unwrap().frames.len(), 1);

    // The crashstack lands later; the report picks up its frames, still Crashed after exit.
    std::fs::write(logs.join("12.13-14.55.03.crashstack"), CRASHSTACK).unwrap();
    let s = w.poll(Poll { running: false, exit_code: Some(3) }, Instant::now());
    assert_eq!(s.stage, Stage::Crashed);
    assert!(s.crash.as_ref().unwrap().frames.len() > 5, "{s:?}");
}

#[test]
fn resumed_join_tail_reports_the_connection_timeout() {
    let dir = tempfile::tempdir().unwrap();
    let (win64, _logs) = install(dir.path());
    std::fs::write(win64.join(DIAG_LOG), JOIN_TAIL).unwrap();
    let cfg = WatchConfig { win64: win64.clone(), steamapps_dirs: vec![] };
    let w = Watch::resume(&cfg, Some(7), true).unwrap();
    assert_eq!(w.exe_base(), Some(BASE), "boot/payload_boot carry exe_base");
    let s = snapshot_from_files(&cfg, Some(7), true);
    assert_eq!(s.stage, Stage::Error, "{s:?}");
    assert!(s.line.starts_with("Join failed: ConnectionTimeout"), "{}", s.line);
    assert!(s.next_step.as_deref().unwrap().contains("server is online"), "{s:?}");

    // Following from now: the old failure is history; new events drive the stages.
    let mut w = Watch::new(cfg, Some(7), None, Some("play.example.net:27015".into()));
    w.mark_running();
    let t = Instant::now();
    let s = w.poll(Poll { running: true, exit_code: None }, t);
    assert_eq!(s.stage, Stage::PayloadLoaded, "{s:?}");
    w.mark_joining();
    let lines: Vec<&str> = JOIN_TAIL.lines().collect();
    w.feed_lines(&lines[4..8], t);
    let s = w.poll(Poll { running: true, exit_code: None }, t);
    assert_eq!(s.stage, Stage::Joining, "mods ready -> joining: {s:?}");
    assert_eq!((s.mods_ready, s.mods_total), (Some(4), Some(4)));
    w.feed_lines(&lines[8..], t);
    let s = w.poll(Poll { running: true, exit_code: None }, t);
    assert_eq!(s.stage, Stage::Error, "{s:?}");
}

#[test]
fn latest_crash_pairs_only_nearby_files() {
    let dir = tempfile::tempdir().unwrap();
    let (_win64, logs) = install(dir.path());
    assert!(read_latest(&logs, None).is_none());
    std::fs::write(logs.join("12.13-14.55.03.crashstack"), CRASHSTACK).unwrap();
    std::fs::write(logs.join("Dump-552827408.dmp"), real_dump()).unwrap();
    let (c, _) = read_latest(&logs, None).unwrap();
    assert!(c.dump.is_some() && c.crashstack.is_some());
    assert_eq!(c.frames[0].rva, Some(0x22a_45f8));
    assert!(is_crash_file("Dump-1.DMP") && is_crash_file("x.crashstack") && !is_crash_file("ShooterGame.log"));
    assert_eq!(logs_dir(&dir.path().join("ShooterGame").join("Binaries").join("Win64")), Some(logs));
}
