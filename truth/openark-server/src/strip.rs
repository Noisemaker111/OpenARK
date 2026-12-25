//! The same pack without the people in it: every listed name and address becomes one of the same length, so nothing else moves.
//! The list stays with the recordings on the recorder's PC. A packet is a stream of bits, so a name can start at any bit.
use std::path::Path;

struct Name {
    was: Vec<u8>,
    now: Vec<u8>,
}

/// The same shape in other letters. An address becomes one kept for documentation.
fn other(name: &str) -> String {
    if name.split('.').count() == 4 && name.chars().all(|c| c.is_ascii_digit() || c == '.') {
        let mut at = String::from("198.51.100.1");
        while at.len() < name.len() { at.insert(at.len() - 1, '1'); }
        return at.chars().skip(at.len() - name.len()).collect();
    }
    let mut h = name.bytes().fold(0xcbf29ce484222325u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x100000001b3));
    let mut pick = |from: u8, n: u64| {
        h = h.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        char::from(from + ((h >> 33) % n) as u8)
    };
    name.chars().map(|c| match c {
        'a'..='z' => pick(b'a', 26),
        'A'..='Z' => pick(b'A', 26),
        '0'..='9' => pick(b'0', 10),
        c => c,
    }).collect()
}

/// A short name is only looked for as a whole string (its length before it and its end after it): three letters turn up by chance.
fn names(list: &str) -> Vec<Name> {
    let mut all = Vec::new();
    for name in list.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
        let (was, now) = (name.to_string(), other(name));
        let wide = |s: &str| s.encode_utf16().flat_map(u16::to_le_bytes).collect::<Vec<u8>>();
        if name.len() >= 5 {
            all.push(Name { was: was.clone().into_bytes(), now: now.clone().into_bytes() });
            all.push(Name { was: wide(&was), now: wide(&now) });
        } else {
            let whole = |s: &str| [&(s.len() as i32 + 1).to_le_bytes()[..], s.as_bytes(), &[0]].concat();
            let whole_wide = |s: &str| [&(-(s.len() as i32) - 1).to_le_bytes()[..], &wide(s), &[0, 0]].concat();
            all.push(Name { was: whole(&was), now: whole(&now) });
            all.push(Name { was: whole_wide(&was), now: whole_wide(&now) });
        }
    }
    all
}

/// `bytes` moved up by `by` bits, and which bits of the result are its own.
fn shifted(bytes: &[u8], by: usize) -> (Vec<u8>, Vec<u8>) {
    let up = |src: &dyn Fn(usize) -> u8| -> Vec<u8> {
        (0..bytes.len() + usize::from(by > 0)).map(|i| {
            let here = if i < bytes.len() { u16::from(src(i)) << by } else { 0 };
            let below = if i > 0 { u16::from(src(i - 1)) << by >> 8 } else { 0 };
            (here | below) as u8
        }).collect()
    };
    (up(&|i| bytes[i]), up(&|_| 0xff))
}

struct Pattern {
    was: Vec<u8>,
    now: Vec<u8>,
    mask: Vec<u8>,
}

fn patterns(names: &[Name], any_bit: bool) -> Vec<Pattern> {
    names.iter().flat_map(|n| (0..if any_bit { 8 } else { 1 }).map(|by| {
        let ((was, mask), (now, _)) = (shifted(&n.was, by), shifted(&n.now, by));
        Pattern { was, now, mask }
    })).collect()
}

/// Replaces each one found and says how many there were.
fn replace(data: &mut [u8], patterns: &[Pattern]) -> usize {
    let mut found = 0;
    for p in patterns {
        // The second byte is always whole, so it is the one to look for.
        let key = p.was[1];
        let mut i = 0;
        while i + p.was.len() <= data.len() {
            if data[i + 1] == key && p.was.iter().zip(&p.mask).zip(&data[i..]).all(|((w, m), d)| d & m == *w) {
                for ((d, n), m) in data[i..].iter_mut().zip(&p.now).zip(&p.mask) {
                    *d = *d & !m | n;
                }
                found += 1;
            }
            i += 1;
        }
    }
    found
}

fn packets(text: &str, patterns: &[Pattern]) -> Result<(String, usize), String> {
    let (mut out, mut found, mut peers) = (String::with_capacity(text.len()), 0, Vec::<String>::new());
    for line in text.lines() {
        let field = |key: &str| -> Option<std::ops::Range<usize>> {
            let at = line.find(key)? + key.len();
            Some(at..at + line[at..].find('"')?)
        };
        let (peer, hex) = (field("\"peer\":\"").ok_or("a packet without a peer")?, field("\"hex\":\"").ok_or("a packet without bytes")?);
        if peer.start > hex.start { return Err("a packet written in another order".into()); }
        let who = &line[peer.clone()];
        let n = peers.iter().position(|p| p == who).unwrap_or_else(|| { peers.push(who.into()); peers.len() - 1 });
        let mut bytes = (0..hex.len() / 2).map(|i| u8::from_str_radix(&line[hex.start + i * 2..hex.start + i * 2 + 2], 16)).collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())?;
        found += replace(&mut bytes, patterns);
        out.push_str(&line[..peer.start]);
        out.push_str(&format!("198.51.100.{}:7777", n + 1));
        out.push_str(&line[peer.end..hex.start]);
        for b in bytes { out.push_str(&format!("{b:02x}")); }
        out.push_str(&line[hex.end..]);
        out.push('\n');
    }
    Ok((out, found))
}

pub fn strip(pack: &Path, list: &Path, out: &Path) -> Result<(), String> {
    let names = names(&std::fs::read_to_string(list).map_err(|e| format!("{}: {e}", list.display()))?);
    let (any, whole) = (patterns(&names, true), patterns(&names, false));
    let mut todo = vec![pack.to_path_buf()];
    let mut files = Vec::new();
    while let Some(dir) = todo.pop() {
        for f in std::fs::read_dir(&dir).map_err(|e| format!("{}: {e}", dir.display()))? {
            let p = f.map_err(|e| e.to_string())?.path();
            if p.is_dir() { todo.push(p) } else { files.push(p) }
        }
    }
    let one = |from: &Path| -> Result<usize, String> {
        let bad = |e: std::io::Error| format!("{}: {e}", from.display());
        let to = out.join(from.strip_prefix(pack).map_err(|e| e.to_string())?);
        std::fs::create_dir_all(to.parent().ok_or("no folder")?).map_err(bad)?;
        let mut data = std::fs::read(from).map_err(bad)?;
        let (found, left) = if from.extension().is_some_and(|e| e == "jsonl") {
            let (text, found) = packets(std::str::from_utf8(&data).map_err(|e| e.to_string())?, &any)?;
            data = text.into_bytes();
            (found, packets(std::str::from_utf8(&data).map_err(|e| e.to_string())?, &any)?.1)
        } else {
            let found = replace(&mut data, &whole);
            (found, replace(&mut data.clone(), &whole))
        };
        if left != 0 { return Err(format!("{}: {left} names are still in it", from.display())); }
        std::fs::write(&to, data).map_err(bad)?;
        Ok(found)
    };
    let found: usize = std::thread::scope(|s| {
        let runs: Vec<_> = files.iter().map(|f| s.spawn(|| one(f))).collect();
        runs.into_iter().map(|r| r.join().map_err(|_| "stripping crashed".to_string())?).sum::<Result<usize, String>>()
    })?;
    println!("{found} names and addresses replaced in {} files", files.len());
    Ok(())
}
