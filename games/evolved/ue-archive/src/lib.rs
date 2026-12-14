//! Little-endian reading and writing of UE 4.5 archive primitives as ASE writes them: ints, floats,
//! `FString`s (kept in the exact form they were written: narrow or UTF-16, terminator included),
//! GUIDs and name references, and the tagged-property stream ([`tagged`]). `ark-save` (world saves)
//! and `ark-package` (cooked packages) both read and write through these, so their round trips are
//! byte for byte by construction.
pub mod tagged;

/// A UE4 `FString` exactly as serialized: length 0 for empty, `n` narrow bytes (NUL included), or
/// `-n` UTF-16 units (NUL included). Kept raw so a rewrite is byte-identical.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum ArkStr {
    Empty,
    Narrow(Vec<u8>),
    Wide(Vec<u16>),
}

impl ArkStr {
    /// The form UE4 would write for `v`: narrow when every char fits in a byte.
    pub fn from_str(v: &str) -> ArkStr {
        if v.is_empty() {
            ArkStr::Empty
        } else if v.chars().all(|c| (c as u32) < 0x80) {
            ArkStr::Narrow(v.bytes().chain([0]).collect())
        } else {
            ArkStr::Wide(v.encode_utf16().chain([0]).collect())
        }
    }

    /// True when this is the narrow string `s` (the common case for names).
    pub fn is_ascii(&self, s: &str) -> bool {
        matches!(self, ArkStr::Narrow(b) if b.len() == s.len() + 1 && b.starts_with(s.as_bytes()))
    }

    /// Equal to `s` ignoring ASCII case, in either form (how `FName`s compare).
    pub fn eq_ignore_ascii_case(&self, s: &str) -> bool {
        let s = s.as_bytes();
        match self {
            ArkStr::Empty => s.is_empty(),
            ArkStr::Narrow(b) => b.len() == s.len() + 1 && b[..s.len()].eq_ignore_ascii_case(s),
            ArkStr::Wide(u) => u.len() == s.len() + 1 && u.iter().zip(s).all(|(&c, &x)| u8::try_from(c).is_ok_and(|c| c.eq_ignore_ascii_case(&x))),
        }
    }

    pub fn to_string_lossy(&self) -> String {
        match self {
            ArkStr::Empty => String::new(),
            // Narrow FStrings hold Latin-1 bytes.
            ArkStr::Narrow(b) => b.iter().take_while(|&&c| c != 0).map(|&c| char::from(c)).collect(),
            ArkStr::Wide(u) => String::from_utf16_lossy(&u[..u.iter().position(|&c| c == 0).unwrap_or(u.len())]),
        }
    }
}

/// A reference into the name table (saves count from 1, packages from 0) and the FName instance
/// number (N > 0 means the suffix `_<N-1>`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct NameRef {
    pub index: i32,
    pub instance: i32,
}

pub struct Reader<'a> {
    b: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    pub fn new(b: &'a [u8]) -> Self {
        Reader { b, pos: 0 }
    }

    pub fn at(b: &'a [u8], pos: usize) -> Self {
        Reader { b, pos }
    }

    pub fn pos(&self) -> usize {
        self.pos
    }

    pub fn bytes(&mut self, n: usize) -> Result<&'a [u8], String> {
        let end = self.pos.checked_add(n).filter(|&e| e <= self.b.len()).ok_or_else(|| format!("{n} bytes at {} run past the end ({})", self.pos, self.b.len()))?;
        let s = &self.b[self.pos..end];
        self.pos = end;
        Ok(s)
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N], String> {
        Ok(self.bytes(N)?.try_into().expect("length checked"))
    }

    pub fn u8(&mut self) -> Result<u8, String> {
        Ok(self.bytes(1)?[0])
    }

    pub fn i16(&mut self) -> Result<i16, String> {
        Ok(i16::from_le_bytes(self.array()?))
    }

    pub fn i32(&mut self) -> Result<i32, String> {
        Ok(i32::from_le_bytes(self.array()?))
    }

    pub fn f32(&mut self) -> Result<f32, String> {
        Ok(f32::from_le_bytes(self.array()?))
    }

    pub fn u16(&mut self) -> Result<u16, String> {
        Ok(u16::from_le_bytes(self.array()?))
    }

    pub fn u32(&mut self) -> Result<u32, String> {
        Ok(u32::from_le_bytes(self.array()?))
    }

    pub fn i64(&mut self) -> Result<i64, String> {
        Ok(i64::from_le_bytes(self.array()?))
    }

    pub fn u64(&mut self) -> Result<u64, String> {
        Ok(u64::from_le_bytes(self.array()?))
    }

    pub fn guid(&mut self) -> Result<[u8; 16], String> {
        self.array()
    }

    /// Bytes left after the cursor.
    pub fn remaining(&self) -> usize {
        self.b.len() - self.pos
    }

    /// A non-negative element count that fits in what is left of the input.
    pub fn count(&mut self) -> Result<usize, String> {
        let at = self.pos;
        let n = self.i32()?;
        usize::try_from(n).ok().filter(|&n| n <= self.b.len() - self.pos).ok_or_else(|| format!("count {n} at {at}"))
    }

    pub fn string(&mut self) -> Result<ArkStr, String> {
        let at = self.pos;
        let n = self.i32()?;
        if n == 0 {
            return Ok(ArkStr::Empty);
        }
        if n > 0 {
            return Ok(ArkStr::Narrow(self.bytes(n as usize)?.to_vec()));
        }
        let units = n.checked_neg().and_then(|u| usize::try_from(u).ok()).ok_or_else(|| format!("string length {n} at {at}"))?;
        let raw = self.bytes(units.checked_mul(2).ok_or("string length")?)?;
        Ok(ArkStr::Wide(raw.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect()))
    }

    pub fn name(&mut self) -> Result<NameRef, String> {
        Ok(NameRef { index: self.i32()?, instance: self.i32()? })
    }
}

#[derive(Default)]
pub struct Writer {
    b: Vec<u8>,
}

impl Writer {
    pub fn len(&self) -> usize {
        self.b.len()
    }

    pub fn is_empty(&self) -> bool {
        self.b.is_empty()
    }

    pub fn as_slice(&self) -> &[u8] {
        &self.b
    }

    pub fn into_vec(self) -> Vec<u8> {
        self.b
    }

    pub fn bytes(&mut self, v: &[u8]) {
        self.b.extend_from_slice(v);
    }

    pub fn u8(&mut self, v: u8) {
        self.b.push(v);
    }

    pub fn i16(&mut self, v: i16) {
        self.bytes(&v.to_le_bytes());
    }

    pub fn i32(&mut self, v: i32) {
        self.bytes(&v.to_le_bytes());
    }

    pub fn f32(&mut self, v: f32) {
        self.bytes(&v.to_le_bytes());
    }

    pub fn u16(&mut self, v: u16) {
        self.bytes(&v.to_le_bytes());
    }

    pub fn u32(&mut self, v: u32) {
        self.bytes(&v.to_le_bytes());
    }

    pub fn i64(&mut self, v: i64) {
        self.bytes(&v.to_le_bytes());
    }

    pub fn u64(&mut self, v: u64) {
        self.bytes(&v.to_le_bytes());
    }

    pub fn count(&mut self, n: usize) {
        self.i32(i32::try_from(n).expect("count fits in i32"));
    }

    pub fn string(&mut self, s: &ArkStr) {
        match s {
            ArkStr::Empty => self.i32(0),
            ArkStr::Narrow(b) => {
                self.count(b.len());
                self.bytes(b);
            }
            ArkStr::Wide(u) => {
                self.i32(-i32::try_from(u.len()).expect("string fits in i32"));
                for c in u {
                    self.bytes(&c.to_le_bytes());
                }
            }
        }
    }

    pub fn name(&mut self, n: NameRef) {
        self.i32(n.index);
        self.i32(n.instance);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strings_round_trip_in_every_form() {
        for s in [ArkStr::Empty, ArkStr::from_str("Dodo"), ArkStr::from_str("Brontë ü"), ArkStr::Narrow(vec![0xe9, 0])] {
            let mut w = Writer::default();
            w.string(&s);
            let mut r = Reader::new(w.as_slice());
            assert_eq!(r.string().unwrap(), s);
            assert_eq!(r.pos(), w.len());
        }
        assert_eq!(ArkStr::Narrow(vec![0xe9, 0]).to_string_lossy(), "é");
        assert!(ArkStr::from_str("None").is_ascii("None"));
        assert!(!ArkStr::from_str("Nonee").is_ascii("None"));
    }

    #[test]
    fn reader_refuses_lengths_past_the_end() {
        let mut r = Reader::new(&[10, 0, 0, 0, b'a']);
        assert!(r.string().is_err());
        let mut r = Reader::new(&[0xff, 0xff, 0xff, 0x7f]);
        assert!(r.count().is_err());
    }
}
