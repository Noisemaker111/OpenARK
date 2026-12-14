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
        let mut r = Request { addr: 0, prologue: Vec::new(), port: String::new(), symbol: String::new(), this: 0, ret: Ret::Void, calls: 20, every: 1, secs: 300, timeout_ms: 2000 };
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
                _ => return Err(format!("unknown key {k:?}")),
            }
        }
        if r.addr == 0 || r.prologue.len() < 5 || r.port.is_empty() || r.symbol.is_empty() {
            return Err("needs addr, a prologue of at least 5 bytes, port and symbol".into());
        }
        Ok(r)
    }

    pub fn render(&self) -> String {
        let p: Vec<String> = self.prologue.iter().map(|b| format!("{b:02x}")).collect();
        let ret = format!("{:?}", self.ret).to_lowercase();
        format!(
            "addr {:#x}\nprologue {}\nport {}\nsymbol {}\nthis {:#x}\nret {}\ncalls {}\nevery {}\nsecs {}\ntimeout_ms {}\n",
            self.addr,
            p.join(" "),
            self.port,
            self.symbol,
            self.this,
            ret,
            self.calls,
            self.every,
            self.secs,
            self.timeout_ms
        )
    }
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
        let r = Request { addr: 0xa5ce10, prologue: vec![0x55, 0x48, 0x89, 0xe5, 0x53], port: "/x/p.so".into(), symbol: "port_f".into(), this: 0x1088, ret: Ret::F32, calls: 5, every: 2, secs: 60, timeout_ms: 500 };
        assert_eq!(Request::parse(&r.render()).unwrap(), r);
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
}
