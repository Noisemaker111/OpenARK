//! `quiet-recorder make <renderdoc.dll> <copy>` writes a copy that cannot open a network port.
//! `quiet-recorder probe <dll>` loads a copy and prints how many ports this process listens on and how often it
//! tried to open one. Every attempt is blocked, so no firewall prompt can appear.
use frame_replay::{no_ports, quiet, recording::Error};
use windows::Win32::NetworkManagement::IpHelper::{GetExtendedTcpTable, MIB_TCPTABLE_OWNER_PID, TCP_TABLE_OWNER_PID_LISTENER};
use windows::Win32::System::LibraryLoader::LoadLibraryW;
use windows::core::HSTRING;

fn listeners() -> Vec<u16> {
    let mut size = 0u32;
    unsafe { GetExtendedTcpTable(None, &mut size, false, 2, TCP_TABLE_OWNER_PID_LISTENER, 0) };
    let mut buf = vec![0u32; size as usize / 4 + 1024];
    size = buf.len() as u32 * 4;
    let r = unsafe { GetExtendedTcpTable(Some(buf.as_mut_ptr() as _), &mut size, false, 2, TCP_TABLE_OWNER_PID_LISTENER, 0) };
    assert_eq!(r, 0, "could not read the port table");
    let t = buf.as_ptr() as *const MIB_TCPTABLE_OWNER_PID;
    let rows = unsafe { std::slice::from_raw_parts((*t).table.as_ptr(), (*t).dwNumEntries as usize) };
    rows.iter().filter(|r| r.dwOwningPid == std::process::id()).map(|r| u16::from_be(r.dwLocalPort as u16)).collect()
}

fn main() -> Result<(), Error> {
    let a: Vec<String> = std::env::args().skip(1).collect();
    match a.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["make", from, to] => {
            std::fs::write(to, quiet::silence(&std::fs::read(from)?)?)?;
            println!("wrote {to}: it cannot open a port");
        }
        ["probe", dll] => {
            quiet::check(&std::fs::read(dll)?)?;
            no_ports::lock()?;
            unsafe { LoadLibraryW(&HSTRING::from(dll))? };
            std::thread::sleep(std::time::Duration::from_secs(2)); // watch-run: ok (time for the library to try its port)
            println!("loaded; attempts to open a port: {}; ports open: {:?}", no_ports::tries(), listeners());
        }
        _ => return Err("usage: quiet-recorder make <renderdoc.dll> <copy> | probe <dll>".into()),
    }
    Ok(())
}
