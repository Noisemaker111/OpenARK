//! Proof that `spawn_detached` outlives its caller: a child process puts itself in a
//! kill-on-close Job (what agent shells do), starts a dummy game (ping.exe) detached plus a
//! normal control child, then exits. The job dies with it: the control must be gone and the
//! detached dummy must still be running. Run once with breakaway allowed and once forbidden
//! (forces the explorer.exe-parent fallback).

use super::*;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation, SetInformationJobObject,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_BREAKAWAY_OK, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

const CHILD_ENV: &str = "OPENARK_DETACH_CHILD";

fn dummy_game() -> (PathBuf, Vec<String>) {
    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
    let exe = PathBuf::from(root).join("System32").join("PING.EXE");
    (exe, ["-n", "120", "127.0.0.1"].map(String::from).to_vec())
}

/// Does nothing in a normal run; is the "caller" when started by the test below.
#[test]
fn detach_child_helper() {
    let Ok(mode) = std::env::var(CHILD_ENV) else { return };
    unsafe {
        let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        assert!(!job.is_null());
        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
            | if mode == "breakaway" { JOB_OBJECT_LIMIT_BREAKAWAY_OK } else { 0 };
        assert_ne!(
            SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                &info as *const _ as *const _,
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            ),
            0
        );
        assert_ne!(AssignProcessToJobObject(job, GetCurrentProcess()), 0);
    }
    let (exe, args) = dummy_game();
    let control = Command::new(&exe)
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap()
        .id();
    let cwd = std::env::temp_dir();
    let s = spawn_detached(&exe, &args, &cwd).unwrap();
    println!("OPENARK_PIDS {control} {} {:?}", s.pid, s.via);
    // Exit now: the job handle closes and Windows kills everything still in the job.
    std::process::exit(0);
}

#[test]
fn launched_game_survives_the_caller_and_its_job() {
    if std::env::var(CHILD_ENV).is_ok() {
        return;
    }
    for mode in ["breakaway", "no-breakaway"] {
        let out = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "api::process::tests::detach_child_helper", "--nocapture", "--test-threads=1"])
            .env(CHILD_ENV, mode)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        let line = text
            .lines()
            .find_map(|l| l.split_once("OPENARK_PIDS ").map(|(_, rest)| rest))
            .unwrap_or_else(|| panic!("{mode}: child printed no pids: {text} {}", String::from_utf8_lossy(&out.stderr)));
        let parts: Vec<&str> = line.split_whitespace().collect();
        let (control, detached): (u32, u32) = (parts[0].parse().unwrap(), parts[1].parse().unwrap());
        let control_gone = wait_exit(control, 10_000);
        println!("{mode}: control pid {control} gone={control_gone}, detached pid {detached} via {}", parts[2]);
        let alive = is_alive(detached);
        terminate(detached);
        if !control_gone {
            terminate(control);
        }
        assert!(control_gone, "{mode}: control child should die with the caller's job");
        assert!(alive, "{mode}: detached dummy died with the caller (via {})", parts[2]);
        if mode == "no-breakaway" {
            assert_eq!(parts[2], "ExplorerParent", "breakaway forbidden must use the explorer fallback");
        }
    }
}

#[test]
fn quoting_round_trips_spaces_and_quotes() {
    assert_eq!(win::quote("-NoBattlEye"), "-NoBattlEye");
    assert_eq!(win::quote(r"C:\Program Files\x.exe"), r#""C:\Program Files\x.exe""#);
    assert_eq!(win::quote(r#"a"b"#), r#""a\"b""#);
    assert_eq!(win::quote(r"dir with space\"), r#""dir with space\\""#);
    assert_eq!(win::quote(""), r#""""#);
}
