//! The function-level differential test: on a testmap, arkfix runs a server function and a Rust
//! port of it on the same real inputs and compares what they return and what they leave in the
//! object they ran on (`arkfix` difftest.rs, driven by `openark difftest`). The port runs in a
//! forked copy of the server, so a wrong, crashing or hanging port never touches the game: the
//! server keeps the stock function's result and state.
//!
//! [`DIFFTEST_REQ`] holds `key value` lines ([`Request`]); arkfix answers with [`DIFFTEST_TXT`]: a
//! `#` header line, then one line per compared call:
//! - `call <n> same <ret> fork_us=<µs> port_us=<µs> stock_us=<µs>`
//! - `call <n> diff ret=<stock>/<port>|ret=<same> this=<off>:<stock hex>/<port hex>,... fork_us=...`
//! - `call <n> crash <signal>` / `call <n> hang` / `call <n> lost <why>` (the port never answered)
//!
//! `<ret>` is the result as hex bytes in the width [`Ret`] names; `this` ranges are byte offsets
//! into the object `rdi` points at (the map names the fields).

/// Request in the testmap's state dir; picked up within 2 s.
pub const DIFFTEST_REQ: &str = "difftest.req";
/// The results, written atomically when the run ends.
pub const DIFFTEST_TXT: &str = "difftest.txt";
/// Captured real calls (`record 1`), written atomically when a record run ends.
pub const DIFFTEST_REC_BIN: &str = "difftest-rec.bin";
/// Binary header for [`DIFFTEST_REC_BIN`].
pub const REC_MAGIC: &[u8; 8] = b"OADIFF01";
/// The line arkfix logs when the run ends (or is refused).
pub const DIFFTEST_DONE: &str = "arkfix: difftest: ";
/// Differing ranges one call reports at most.
pub const MAX_RANGES: usize = 24;
/// Bytes of one range shown at most.
pub const MAX_RANGE_BYTES: usize = 32;

/// Which result registers matter, by the function's return type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ret {
    Void,
    /// `bool`, `uint8`: al.
    U8,
    /// `int32`, enums: eax.
    U32,
    /// `int64`, pointers: rax.
    U64,
    /// Two words (a 16-byte struct of integers): rax, rdx.
    U128,
    /// `float`: xmm0's low 4 bytes.
    F32,
    /// `double`: xmm0's low 8 bytes.
    F64,
    /// `FVector` by value: xmm0's low 8 bytes (X, Y) and xmm1's low 4 (Z).
    Vec3,
}

impl Ret {
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "void" => Self::Void,
            "u8" | "bool" => Self::U8,
            "u32" | "i32" => Self::U32,
            "u64" | "i64" | "ptr" => Self::U64,
            "u128" => Self::U128,
            "f32" => Self::F32,
            "f64" => Self::F64,
            "vec3" => Self::Vec3,
            _ => return None,
        })
    }

    pub fn to_tag(self) -> u8 {
        match self {
            Self::Void => 0,
            Self::U8 => 1,
            Self::U32 => 2,
            Self::U64 => 3,
            Self::U128 => 4,
            Self::F32 => 5,
            Self::F64 => 6,
            Self::Vec3 => 7,
        }
    }

    pub fn from_tag(tag: u8) -> Option<Self> {
        Some(match tag {
            0 => Self::Void,
            1 => Self::U8,
            2 => Self::U32,
            3 => Self::U64,
            4 => Self::U128,
            5 => Self::F32,
            6 => Self::F64,
            7 => Self::Vec3,
            _ => return None,
        })
    }

    /// The bytes of the result that count, from `rax`, `rdx`, `xmm0`, `xmm1` (low 8 bytes each).
    pub fn bytes(self, rax: u64, rdx: u64, xmm0: u64, xmm1: u64) -> Vec<u8> {
        match self {
            Self::Void => Vec::new(),
            Self::U8 => vec![rax as u8],
            Self::U32 => (rax as u32).to_le_bytes().to_vec(),
            Self::U64 => rax.to_le_bytes().to_vec(),
            Self::U128 => [rax.to_le_bytes(), rdx.to_le_bytes()].concat(),
            Self::F32 => (xmm0 as u32).to_le_bytes().to_vec(),
            Self::F64 => xmm0.to_le_bytes().to_vec(),
            Self::Vec3 => [&xmm0.to_le_bytes()[..], &(xmm1 as u32).to_le_bytes()[..]].concat(),
        }
    }
}

/// A difftest request.
#[derive(Clone, Debug, PartialEq)]
pub struct Request {
    /// The function's Linux address.
    pub addr: usize,
    /// Its first whole instructions (at least 5 bytes, none rip-relative), checked before hooking.
    pub prologue: Vec<u8>,
    /// The port: a Linux shared library on the host and the exported function in it.
    pub port: String,
    pub symbol: String,
    /// Bytes of `*rdi` compared after the call (the Linux size of `this`'s class); 0: none.
    pub this: usize,
    pub ret: Ret,
    /// Calls compared before the run ends.
    pub calls: u32,
    /// Compare every Nth call (1: all).
    pub every: u32,
    /// The run ends after this long even with fewer calls.
    pub secs: u32,
    /// A port taking longer than this is killed and counted as hung.
    pub timeout_ms: u32,
    /// When true, capture real calls into [`DIFFTEST_REC_BIN`] instead of loading/forking a port.
    pub record: bool,
}

fn hex_bytes(s: &str) -> Option<Vec<u8>> {
    s.split_whitespace().map(|b| u8::from_str_radix(b, 16).ok()).collect()
}

fn num(s: &str) -> Option<usize> {
    match s.strip_prefix("0x") {
        Some(h) => usize::from_str_radix(h, 16).ok(),
        None => s.parse().ok(),
    }
}

impl Request {
    pub fn parse(body: &str) -> Result<Self, String> {
        let mut r = Request { addr: 0, prologue: Vec::new(), port: String::new(), symbol: String::new(), this: 0, ret: Ret::Void, calls: 20, every: 1, secs: 300, timeout_ms: 2000, record: false };
        for line in body.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
            let (k, v) = line.split_once(' ').map(|(k, v)| (k, v.trim())).unwrap_or((line, ""));
            let bad = || format!("bad {k}: {v:?}");
            match k {
                "addr" => r.addr = num(v).ok_or_else(bad)?,
                "prologue" => r.prologue = hex_bytes(v).ok_or_else(bad)?,
                "port" => r.port = v.to_string(),
                "symbol" => r.symbol = v.to_string(),
                "this" => r.this = num(v).ok_or_else(bad)?,
                "ret" => r.ret = Ret::parse(v).ok_or_else(bad)?,
                "calls" => r.calls = num(v).ok_or_else(bad)? as u32,
                "every" => r.every = (num(v).ok_or_else(bad)? as u32).max(1),
                "secs" => r.secs = num(v).ok_or_else(bad)? as u32,
                "timeout_ms" => r.timeout_ms = num(v).ok_or_else(bad)? as u32,
                "record" => r.record = matches!(v, "1" | "true" | "yes"),
                _ => return Err(format!("unknown key {k:?}")),
            }
        }
        if r.addr == 0 || r.prologue.len() < 5 || r.port.is_empty() || (!r.record && r.symbol.is_empty()) {
            return Err("needs addr, a prologue of at least 5 bytes, port and (unless recording) symbol".into());
        }
        Ok(r)
    }

    pub fn render(&self) -> String {
        let p: Vec<String> = self.prologue.iter().map(|b| format!("{b:02x}")).collect();
        let ret = format!("{:?}", self.ret).to_lowercase();
        let mut out = format!(
            "addr {:#x}\nprologue {}\nport {}\nthis {:#x}\nret {}\ncalls {}\nevery {}\nsecs {}\ntimeout_ms {}\n",
            self.addr,
            p.join(" "),
            self.port,
            self.this,
            ret,
            self.calls,
            self.every,
            self.secs,
            self.timeout_ms
        );
        if !self.symbol.is_empty() {
            out.push_str(&format!("symbol {}\n", self.symbol));
        }
        if self.record {
            out.push_str("record 1\n");
        }
        out
    }
}

/// Header of a [`DIFFTEST_REC_BIN`] call recording.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordingHeader {
    pub addr: u64,
    pub this_len: u32,
    pub ret: Ret,
}

/// One captured call: inputs (System V argument registers, stack words, `*this` before) and stock
/// outputs (return registers, `*this` after, stock elapsed microseconds).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordedCall {
    /// `[rdi, rsi, rdx, rcx, r8, r9]`.
    pub regs: [u64; 6],
    /// `xmm0..xmm7` (low 16 bytes each).
    pub xmm: [[u64; 2]; 8],
    /// First 8 stack-passed argument words.
    pub stack: [u64; 8],
    pub ret_rax: u64,
    pub ret_rdx: u64,
    pub ret_xmm0: u64,
    pub ret_xmm1: u64,
    pub stock_us: u64,
    /// Snapshot of `*rdi` before the call (empty if `rdi == 0` or `this_len == 0`).
    pub this_before: Vec<u8>,
    /// Snapshot of `*rdi` after the stock call (same length as `this_before`).
    pub this_after: Vec<u8>,
}

/// Encodes a header and captured calls into [`DIFFTEST_REC_BIN`] bytes.
pub fn encode_recording(header: &RecordingHeader, calls: &[RecordedCall]) -> Vec<u8> {
    let mut out = Vec::with_capacity(28 + calls.len() * (288 + header.this_len as usize * 2));
    out.extend_from_slice(REC_MAGIC);
    out.extend_from_slice(&header.addr.to_le_bytes());
    out.extend_from_slice(&header.this_len.to_le_bytes());
    out.extend_from_slice(&[header.ret.to_tag(), 0, 0, 0]);
    out.extend_from_slice(&(calls.len() as u32).to_le_bytes());
    for c in calls {
        for r in c.regs {
            out.extend_from_slice(&r.to_le_bytes());
        }
        for pair in c.xmm {
            out.extend_from_slice(&pair[0].to_le_bytes());
            out.extend_from_slice(&pair[1].to_le_bytes());
        }
        for s in c.stack {
            out.extend_from_slice(&s.to_le_bytes());
        }
        for w in [c.ret_rax, c.ret_rdx, c.ret_xmm0, c.ret_xmm1, c.stock_us] {
            out.extend_from_slice(&w.to_le_bytes());
        }
        let n = c.this_before.len().min(c.this_after.len()) as u32;
        out.extend_from_slice(&n.to_le_bytes());
        out.extend_from_slice(&c.this_before[..n as usize]);
        out.extend_from_slice(&c.this_after[..n as usize]);
    }
    out
}

/// Decodes [`DIFFTEST_REC_BIN`] bytes back into `(header, calls)`.
pub fn decode_recording(bytes: &[u8]) -> Result<(RecordingHeader, Vec<RecordedCall>), String> {
    if bytes.len() < 28 || &bytes[..8] != REC_MAGIC {
        return Err("not an OADIFF01 recording".into());
    }
    let mut at = 8usize;
    let take = |at: &mut usize, n: usize| -> Result<&[u8], String> {
        if *at + n > bytes.len() {
            return Err(format!("truncated recording at byte {}", *at));
        }
        let s = &bytes[*at..*at + n];
        *at += n;
        Ok(s)
    };
    let u32_le = |at: &mut usize| -> Result<u32, String> { Ok(u32::from_le_bytes(take(at, 4)?.try_into().unwrap())) };
    let u64_le = |at: &mut usize| -> Result<u64, String> { Ok(u64::from_le_bytes(take(at, 8)?.try_into().unwrap())) };

    let addr = u64_le(&mut at)?;
    let this_len = u32_le(&mut at)?;
    let ret_bytes = take(&mut at, 4)?;
    let ret = Ret::from_tag(ret_bytes[0]).ok_or_else(|| format!("unknown ret tag {}", ret_bytes[0]))?;
    let count = u32_le(&mut at)? as usize;
    let mut calls = Vec::with_capacity(count.min(4096));
    for _ in 0..count {
        let mut regs = [0u64; 6];
        for r in &mut regs {
            *r = u64_le(&mut at)?;
        }
        let mut xmm = [[0u64; 2]; 8];
        for pair in &mut xmm {
            pair[0] = u64_le(&mut at)?;
            pair[1] = u64_le(&mut at)?;
        }
        let mut stack = [0u64; 8];
        for s in &mut stack {
            *s = u64_le(&mut at)?;
        }
        let ret_rax = u64_le(&mut at)?;
        let ret_rdx = u64_le(&mut at)?;
        let ret_xmm0 = u64_le(&mut at)?;
        let ret_xmm1 = u64_le(&mut at)?;
        let stock_us = u64_le(&mut at)?;
        let this_n = u32_le(&mut at)? as usize;
        let this_before = take(&mut at, this_n)?.to_vec();
        let this_after = take(&mut at, this_n)?.to_vec();
        calls.push(RecordedCall { regs, xmm, stack, ret_rax, ret_rdx, ret_xmm0, ret_xmm1, stock_us, this_before, this_after });
    }
    Ok((RecordingHeader { addr, this_len, ret }, calls))
}

/// Byte ranges `(offset, len)` where `a` and `b` differ, at most `max`; ranges closer than 8 bytes merge.
pub fn diff_ranges(a: &[u8], b: &[u8], max: usize) -> Vec<(usize, usize)> {
    let mut out: Vec<(usize, usize)> = Vec::new();
    for i in (0..a.len().min(b.len())).filter(|&i| a[i] != b[i]) {
        let full = out.len() == max;
        match out.last_mut() {
            Some((o, l)) if i < *o + *l + 8 => *l = i + 1 - *o,
            _ if full => break,
            _ => out.push((i, 1)),
        }
    }
    out
}

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// The `this=` part of a diff line.
pub fn this_diff(stock: &[u8], port: &[u8]) -> String {
    let parts: Vec<String> = diff_ranges(stock, port, MAX_RANGES)
        .into_iter()
        .map(|(o, l)| {
            let l = l.min(MAX_RANGE_BYTES);
            format!("{o:#x}:{}/{}", hex(&stock[o..o + l]), hex(&port[o..o + l]))
        })
        .collect();
    parts.join(",")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_round_trips_and_diffs_name_ranges() {
        let r = Request { addr: 0xa5ce10, prologue: vec![0x55, 0x48, 0x89, 0xe5, 0x53], port: "/x/p.so".into(), symbol: "port_f".into(), this: 0x1088, ret: Ret::F32, calls: 5, every: 2, secs: 60, timeout_ms: 500, record: false };
        assert_eq!(Request::parse(&r.render()).unwrap(), r);
        let rec = Request { record: true, symbol: String::new(), port: "rec-1".into(), ..r.clone() };
        assert_eq!(Request::parse(&rec.render()).unwrap(), rec);
        assert!(Request::parse("addr 0x10\nprologue 55\nport a\nsymbol b").is_err());
        assert_eq!(Ret::F32.bytes(0, 0, 0x1234_3f80_0000, 0), vec![0, 0, 0x80, 0x3f]);
        assert_eq!(Ret::Vec3.bytes(0, 0, 1, 2).len(), 12);
        let a = [0u8; 64];
        let mut b = a;
        b[3] = 1;
        b[6] = 1;
        b[40] = 9;
        assert_eq!(diff_ranges(&a, &b, 8), vec![(3, 4), (40, 1)]);
        assert_eq!(diff_ranges(&a, &b, 1), vec![(3, 4)]);
        assert_eq!(this_diff(&a, &b), "0x3:00000000/01000001,0x28:00/09");
    }

    #[test]
    fn recording_round_trips_and_rejects_bad_input() {
        let header = RecordingHeader { addr: 0xedd620, this_len: 16, ret: Ret::F64 };
        let calls = vec![
            RecordedCall {
                regs: [0x1000, 1, 2, 3, 4, 5],
                xmm: [[0x4000_0000_0000_0000, 0]; 8],
                stack: [10, 20, 30, 40, 50, 60, 70, 80],
                ret_rax: 0,
                ret_rdx: 0,
                ret_xmm0: 0x3ff0_0000_0000_0000,
                ret_xmm1: 0,
                stock_us: 2,
                this_before: vec![1; 16],
                this_after: vec![2; 16],
            },
            RecordedCall {
                regs: [0, 0, 0, 0, 0, 0],
                xmm: [[0; 2]; 8],
                stack: [0; 8],
                ret_rax: 0,
                ret_rdx: 0,
                ret_xmm0: 0,
                ret_xmm1: 0,
                stock_us: 1,
                this_before: Vec::new(),
                this_after: Vec::new(),
            },
        ];
        let raw = encode_recording(&header, &calls);
        assert_eq!(decode_recording(&raw).unwrap(), (header, calls));
        assert!(decode_recording(b"bad").is_err());
        assert!(decode_recording(&raw[..raw.len() - 5]).is_err());
    }
}
