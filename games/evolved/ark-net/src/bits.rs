//! UE 4.5 bit streams (`FBitReader`/`FBitWriter`): bit `i` is bit `i % 8` of byte `i / 8`, multi-byte
//! values go out byte by byte (little-endian), and `SerializeInt(v, max)` writes the low bits of
//! `v` one at a time while `value so far + mask < max`, so its width depends on the value when `max`
//! is not a power of two. Everything read here keeps what writing it back needs.
use std::fmt;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Error(pub String);

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;

/// Owned bits in UE order.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Bits {
    pub data: Vec<u8>,
    pub len: usize,
}

impl fmt::Debug for Bits {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Bits({} bits)", self.len)
    }
}

impl Bits {
    pub fn from_bytes(data: &[u8], len: usize) -> Self {
        let mut b = Self { data: data[..len.div_ceil(8)].to_vec(), len };
        b.clear_tail();
        b
    }

    pub fn get(&self, i: usize) -> bool {
        self.data[i >> 3] >> (i & 7) & 1 != 0
    }

    pub fn push(&mut self, bit: bool) {
        if self.len & 7 == 0 {
            self.data.push(0);
        }
        if bit {
            self.data[self.len >> 3] |= 1 << (self.len & 7);
        }
        self.len += 1;
    }

    pub fn append(&mut self, other: &Bits) {
        if self.len & 7 == 0 {
            self.data.extend_from_slice(&other.data);
            self.len += other.len;
            return;
        }
        for i in 0..other.len {
            self.push(other.get(i));
        }
    }

    /// Bits `from..to`.
    pub fn slice(&self, from: usize, to: usize) -> Bits {
        let mut out = Bits::default();
        for i in from..to {
            out.push(self.get(i));
        }
        out
    }

    fn clear_tail(&mut self) {
        if self.len & 7 != 0
            && let Some(last) = self.data.last_mut()
        {
            *last &= (1u8 << (self.len & 7)) - 1;
        }
    }
}

/// `FString` as it was on the wire: its length field and code units (with the trailing NUL), so a
/// string writes back with the same encoding and length even when it is not canonical.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UeString {
    /// Negative: UTF-16 units; positive: 8-bit chars; 0: empty.
    pub save_num: i32,
    pub units: Vec<u16>,
}

impl UeString {
    pub fn text(&self) -> String {
        let end = self.units.iter().position(|&u| u == 0).unwrap_or(self.units.len());
        String::from_utf16_lossy(&self.units[..end])
    }
}

/// Reads `len` bits of `data`.
#[derive(Clone)]
pub struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
    end: usize,
}

impl<'a> Reader<'a> {
    pub fn new(data: &'a [u8], len: usize) -> Self {
        Self { data, pos: 0, end: len.min(data.len() * 8) }
    }

    pub fn of(bits: &'a Bits) -> Self {
        Self::new(&bits.data, bits.len)
    }

    pub fn pos(&self) -> usize {
        self.pos
    }

    pub fn left(&self) -> usize {
        self.end - self.pos
    }

    pub fn at_end(&self) -> bool {
        self.pos >= self.end
    }

    fn need(&self, n: usize, what: &str) -> Result<()> {
        if n > self.left() {
            return Err(Error(format!("{what}: needs {n} bits at bit {}, {} left", self.pos, self.left())));
        }
        Ok(())
    }

    pub fn bit(&mut self) -> Result<bool> {
        self.need(1, "bit")?;
        let b = self.data[self.pos >> 3] >> (self.pos & 7) & 1 != 0;
        self.pos += 1;
        Ok(b)
    }

    pub fn bits(&mut self, n: usize) -> Result<Bits> {
        self.need(n, "bits")?;
        let mut out = Bits { data: Vec::with_capacity(n.div_ceil(8)), len: 0 };
        if self.pos & 7 == 0 {
            out.data.extend_from_slice(&self.data[self.pos >> 3..(self.pos + n).div_ceil(8)]);
            out.len = n;
            out.clear_tail();
            self.pos += n;
            return Ok(out);
        }
        for _ in 0..n {
            out.push(self.bit()?);
        }
        Ok(out)
    }

    /// The rest.
    pub fn rest(&mut self) -> Bits {
        let n = self.left();
        self.bits(n).unwrap_or_default()
    }

    /// `SerializeInt(v, max)`.
    pub fn int(&mut self, max: u32) -> Result<u32> {
        let mut v = 0u32;
        let mut mask = 1u32;
        while mask != 0 && v.wrapping_add(mask) < max {
            if self.bit()? {
                v |= mask;
            }
            mask <<= 1;
        }
        Ok(v)
    }

    pub fn byte(&mut self) -> Result<u8> {
        self.need(8, "byte")?;
        let mut v = 0u8;
        for i in 0..8 {
            v |= u8::from(self.bit()?) << i;
        }
        Ok(v)
    }

    pub fn bytes<const N: usize>(&mut self) -> Result<[u8; N]> {
        self.need(N * 8, "bytes")?;
        let mut out = [0u8; N];
        for b in &mut out {
            *b = self.byte()?;
        }
        Ok(out)
    }

    pub fn u16(&mut self) -> Result<u16> {
        Ok(u16::from_le_bytes(self.bytes()?))
    }

    pub fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.bytes()?))
    }

    pub fn i32(&mut self) -> Result<i32> {
        Ok(i32::from_le_bytes(self.bytes()?))
    }

    pub fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_le_bytes(self.bytes()?))
    }

    /// `SerializeIntPacked`: 7 bits per byte, low bit set while more follow. Returns the value and
    /// the number of bytes, which writing back needs when the encoding was not the shortest.
    pub fn packed(&mut self) -> Result<(u32, u8)> {
        let (mut v, mut n) = (0u32, 0u8);
        loop {
            let b = self.byte()?;
            v = v.wrapping_add(u32::from(b >> 1).wrapping_shl(7 * u32::from(n)));
            n += 1;
            if b & 1 == 0 || n == 5 {
                return Ok((v, n));
            }
        }
    }

    /// `FString` (`operator<<(FArchive&, FString&)`).
    pub fn string(&mut self) -> Result<UeString> {
        let save_num = self.i32()?;
        let n = save_num.unsigned_abs() as usize;
        let unit = if save_num < 0 { 16 } else { 8 };
        self.need(n * unit, "string")?;
        let units = (0..n).map(|_| if save_num < 0 { self.u16() } else { self.byte().map(u16::from) }).collect::<Result<Vec<u16>>>()?;
        Ok(UeString { save_num, units })
    }
}

/// Writes bits.
#[derive(Clone, Debug, Default)]
pub struct Writer {
    pub bits: Bits,
}

impl Writer {
    pub fn bit(&mut self, b: bool) {
        self.bits.push(b);
    }

    pub fn bits(&mut self, b: &Bits) {
        self.bits.append(b);
    }

    pub fn int(&mut self, v: u32, max: u32) {
        let mut out = 0u32;
        let mut mask = 1u32;
        while mask != 0 && out.wrapping_add(mask) < max {
            let set = v & mask != 0;
            self.bit(set);
            if set {
                out |= mask;
            }
            mask <<= 1;
        }
    }

    pub fn byte(&mut self, v: u8) {
        for i in 0..8 {
            self.bit(v >> i & 1 != 0);
        }
    }

    pub fn bytes(&mut self, b: &[u8]) {
        b.iter().for_each(|&x| self.byte(x));
    }

    pub fn u16(&mut self, v: u16) {
        self.bytes(&v.to_le_bytes());
    }

    pub fn u32(&mut self, v: u32) {
        self.bytes(&v.to_le_bytes());
    }

    pub fn i32(&mut self, v: i32) {
        self.bytes(&v.to_le_bytes());
    }

    pub fn u64(&mut self, v: u64) {
        self.bytes(&v.to_le_bytes());
    }

    /// `SerializeIntPacked` in `n` bytes (the reader's count).
    pub fn packed(&mut self, v: u32, n: u8) {
        let mut rest = v;
        for i in 0..n {
            let more = i + 1 < n;
            self.byte(((rest & 0x7f) as u8) << 1 | u8::from(more));
            rest >>= 7;
        }
    }

    pub fn string(&mut self, s: &UeString) {
        self.i32(s.save_num);
        for &u in &s.units {
            if s.save_num < 0 {
                self.u16(u);
            } else {
                self.byte(u as u8);
            }
        }
    }
}

/// The shortest `SerializeIntPacked` length for `v`.
pub fn packed_len(v: u32) -> u8 {
    let mut n = 1;
    let mut rest = v >> 7;
    while rest > 0 {
        n += 1;
        rest >>= 7;
    }
    n
}
