//! RenderDoc opens a port on every network interface in any program it records (`RenderDoc::Initialise`), which makes
//! Windows show a firewall prompt on the player's screen, and it has no switch for that. This makes a copy of the DLL
//! that cannot open one: its `bind` and `listen` imports point at `shutdown`, which fails for their arguments, and
//! RenderDoc carries on without the port when either fails.
use crate::recording::Error;

/// Winsock import ordinals (fixed since Winsock 1.1).
const BIND: u64 = 2;
const LISTEN: u64 = 13;
const SHUTDOWN: u64 = 22;
const BY_ORDINAL: u64 = 1 << 63;

fn at<const N: usize>(b: &[u8], i: usize) -> Result<[u8; N], Error> {
    Ok(b.get(i..i + N).ok_or("truncated DLL")?.try_into()?)
}
fn u32_at(b: &[u8], i: usize) -> Result<usize, Error> {
    Ok(u32::from_le_bytes(at(b, i)?) as usize)
}
fn text_at(b: &[u8], i: usize) -> String {
    b.get(i..).unwrap_or(&[]).iter().take_while(|c| **c != 0).map(|c| *c as char).collect()
}

/// File offsets of every Winsock import that can open a port, in the lookup table and the address table.
fn port_openers(dll: &[u8]) -> Result<Vec<usize>, Error> {
    let pe = u32_at(dll, 0x3c)?;
    let sections = u16::from_le_bytes(at(dll, pe + 6)?) as usize;
    let optional = pe + 24;
    if u16::from_le_bytes(at(dll, optional)?) != 0x20b {
        return Err("not a 64-bit DLL".into());
    }
    let table = optional + u16::from_le_bytes(at(dll, pe + 20)?) as usize;
    let offset = |rva: usize| -> Result<usize, Error> {
        for s in 0..sections {
            let h = table + s * 40;
            let (size, start, raw) = (u32_at(dll, h + 16)?, u32_at(dll, h + 12)?, u32_at(dll, h + 20)?);
            if (start..start + size).contains(&rva) {
                return Ok(rva - start + raw);
            }
        }
        Err("address outside every section".into())
    };
    let is_winsock = |name: &str| ["ws2_32.dll", "wsock32.dll", "mswsock.dll"].contains(&name.to_lowercase().as_str());
    // A delay-loaded or run-time looked-up Winsock would slip past the import table.
    if u32_at(dll, optional + 112 + 13 * 8)? != 0 {
        let mut d = offset(u32_at(dll, optional + 112 + 13 * 8)?)?;
        while u32_at(dll, d + 4)? != 0 {
            let name = text_at(dll, offset(u32_at(dll, d + 4)?)?);
            if is_winsock(&name) {
                return Err(format!("{name} is delay-loaded; cannot prove it opens no port").into());
            }
            d += 32;
        }
    }
    let mut found = vec![];
    let mut d = offset(u32_at(dll, optional + 112 + 8)?)?;
    while u32_at(dll, d + 12)? != 0 {
        if is_winsock(&text_at(dll, offset(u32_at(dll, d + 12)?)?)) {
            for list in [u32_at(dll, d)?, u32_at(dll, d + 16)?].into_iter().filter(|r| *r != 0) {
                let mut e = offset(list)?;
                loop {
                    let v = u64::from_le_bytes(at(dll, e)?);
                    if v == 0 {
                        break;
                    }
                    let opens = if v & BY_ORDINAL != 0 {
                        [BIND, LISTEN].contains(&(v & 0xffff))
                    } else {
                        ["bind", "listen"].contains(&text_at(dll, offset(v as usize)? + 2).as_str())
                    };
                    if opens {
                        found.push(e);
                    }
                    e += 8;
                }
            }
        }
        d += 20;
    }
    Ok(found)
}

/// RenderDoc leaves modules alone whose name contains one of a few words. The word for a long-gone overlay becomes
/// 'd3d11', so it does not hook the project's own d3d11.dll loader: hooked, the two call each other until the stack ends.
const IGNORED_WORD: &[u8] = b"\0fraps\0";
const OUR_LOADER: &[u8] = b"\0d3d11\0";

fn positions(dll: &[u8], what: &[u8]) -> Vec<usize> {
    dll.windows(what.len()).enumerate().filter(|(_, w)| *w == what).map(|(i, _)| i).collect()
}

/// The DLL with every way to open a port removed, and with our loader left unhooked.
pub fn silence(dll: &[u8]) -> Result<Vec<u8>, Error> {
    let found = port_openers(dll)?;
    if found.is_empty() {
        return Err("no bind/listen imports found: already quiet, or not RenderDoc".into());
    }
    let mut out = dll.to_vec();
    for e in found {
        out[e..e + 8].copy_from_slice(&(BY_ORDINAL | SHUTDOWN).to_le_bytes());
    }
    let [word] = positions(dll, IGNORED_WORD)[..] else { return Err("this RenderDoc version is not the one this was written for".into()) };
    out[word..word + OUR_LOADER.len()].copy_from_slice(OUR_LOADER);
    check(&out)?;
    Ok(out)
}

/// Fails unless the DLL has no way to open a port. Call this before loading RenderDoc into any program.
pub fn check(dll: &[u8]) -> Result<(), Error> {
    match port_openers(dll)?.len() {
        0 => Ok(()),
        n => Err(format!("this RenderDoc copy can open a network port ({n} imports) and would raise a firewall prompt: run `quiet-recorder` first").into()),
    }
}

/// Agents may only record their own copies of the game and these tools' test programs, never the player's game.
pub fn may_record(exe: &str) -> bool {
    let e = exe.to_lowercase().replace('/', "\\");
    e.contains("\\openark-accept\\rig-") || e.ends_with("\\record-sample.exe")
}

#[cfg(test)]
mod tests {
    /// A minimal 64-bit DLL image importing `ordinals` from `library`.
    fn dll(library: &str, ordinals: &[u64]) -> Vec<u8> {
        let mut b = vec![0u8; 0x600];
        let mut put = |at: usize, v: &[u8]| b[at..at + v.len()].copy_from_slice(v);
        put(0x3c, &0x40u32.to_le_bytes());
        put(0x46, &1u16.to_le_bytes()); // one section
        put(0x54, &240u16.to_le_bytes()); // optional header size
        put(0x58, &0x20bu16.to_le_bytes());
        put(0x58 + 120, &0x1000u32.to_le_bytes()); // import table
        let s = 0x58 + 240;
        put(s + 12, &0x1000u32.to_le_bytes()); // section address
        put(s + 16, &0x400u32.to_le_bytes()); // section size
        put(s + 20, &0x200u32.to_le_bytes()); // section offset
        put(0x200, &0x1100u32.to_le_bytes());
        put(0x20c, &0x1080u32.to_le_bytes());
        put(0x210, &0x1200u32.to_le_bytes());
        put(0x280, library.as_bytes());
        for (i, o) in ordinals.iter().enumerate() {
            let e = (super::BY_ORDINAL | o).to_le_bytes();
            put(0x300 + i * 8, &e);
            put(0x400 + i * 8, &e);
        }
        put(0x500, super::IGNORED_WORD);
        b
    }

    #[test]
    fn a_recorder_that_can_open_a_port_is_refused_until_silenced() {
        let loud = dll("WS2_32.dll", &[23, super::BIND, super::LISTEN]);
        assert!(super::check(&loud).is_err());
        assert!(super::check(&super::silence(&loud).unwrap()).is_ok());
        assert!(super::check(&dll("KERNEL32.dll", &[super::BIND])).is_ok());
    }

    #[test]
    fn only_agent_copies_may_be_recorded() {
        let game = |d: &str| super::may_record(&format!(r"{d}\ShooterGame\Binaries\Win64\ShooterGame.exe"));
        assert!(game(r"C:\Users\x\AppData\Local\OpenARK-accept\rig-1\ARK (Stream)"));
        assert!(!game(r"C:\Program Files (x86)\Steam\steamapps\common\ARK (Stream)"));
        assert!(!game(r"C:\Program Files (x86)\Steam\steamapps\common\ARK"));
    }
}
