//! Bit-level ARK:SE UE4.5 FBitWriter/FBitReader wire serialization verified against ShooterGameServer.exe.
use std::fmt;

/// Errors returned while decoding bitstreams or ARK protocol primitives.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BitError {
    EmptyPacket,
    MissingTerminatorBit,
    UnexpectedEof { needed: usize, remaining: usize },
    InvalidStringLength(i32),
    InvalidUtf16,
    InvalidMax(u32),
}

impl fmt::Display for BitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyPacket => write!(f, "empty UDP packet"),
            Self::MissingTerminatorBit => write!(f, "packet trailing byte is 0x00 (missing UE4 terminator bit)"),
            Self::UnexpectedEof { needed, remaining } => {
                write!(f, "bitstream EOF: needed {needed} bits, only {remaining} remaining")
            }
            Self::InvalidStringLength(n) => write!(f, "invalid FString length {n}"),
            Self::InvalidUtf16 => write!(f, "invalid UTF-16 FString"),
            Self::InvalidMax(m) => write!(f, "invalid WriteIntWrapped/SerializeInt max {m}"),
        }
    }
}

impl std::error::Error for BitError {}

/// LSB-first UE4 `FBitWriter` matching ARK's `FBitWriter::WriteBit` and `WriteIntWrapped`.
#[derive(Clone, Debug, Default)]
pub struct BitWriter {
    buf: Vec<u8>,
    num_bits: usize,
}

impl BitWriter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_capacity_bits(bits: usize) -> Self {
        Self {
            buf: Vec::with_capacity((bits + 7) >> 3),
            num_bits: 0,
        }
    }

    pub fn num_bits(&self) -> usize {
        self.num_bits
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.buf
    }

    pub fn into_bytes(self) -> Vec<u8> {
        self.buf
    }

    /// Writes a single bit in LSB-first order (bit 0 = 0x01, bit 7 = 0x80).
    #[inline]
    pub fn write_bit(&mut self, bit: bool) {
        let byte_idx = self.num_bits >> 3;
        let bit_idx = self.num_bits & 7;
        if byte_idx >= self.buf.len() {
            self.buf.resize(byte_idx + 1, 0);
        }
        if bit {
            self.buf[byte_idx] |= 1u8 << bit_idx;
        }
        self.num_bits += 1;
    }

    /// Writes `count` bits from `src` (LSB-first).
    pub fn write_bits(&mut self, src: &[u8], count: usize) {
        for i in 0..count {
            let b = (src[i >> 3] >> (i & 7)) & 1;
            self.write_bit(b != 0);
        }
    }

    /// Writes `bytes` bit-packed (matching `FBitWriter::Serialize(void*, int64)`).
    pub fn write_bytes(&mut self, bytes: &[u8]) {
        if (self.num_bits & 7) == 0 {
            self.buf.extend_from_slice(bytes);
            self.num_bits += bytes.len() * 8;
        } else {
            self.write_bits(bytes, bytes.len() * 8);
        }
    }

    pub fn write_u8(&mut self, v: u8) {
        self.write_bytes(&[v]);
    }

    pub fn write_i32(&mut self, v: i32) {
        self.write_bytes(&v.to_le_bytes());
    }

    pub fn write_u32(&mut self, v: u32) {
        self.write_bytes(&v.to_le_bytes());
    }

    pub fn write_u64(&mut self, v: u64) {
        self.write_bytes(&v.to_le_bytes());
    }

    /// Exact match of ARK `FBitWriter::WriteIntWrapped(uint32 Value, uint32 ValueMax)`.
    ///
    /// Note that when `max` is not a power of two (such as ARK's `MAX_CHANNELS = 0x2800`),
    /// UE4 stops emitting bits as soon as `new_value + mask >= max`.
    pub fn write_int_wrapped(&mut self, value: u32, max: u32) {
        let mut new_value = 0u32;
        let mut mask = 1u32;
        while mask != 0 && new_value.wrapping_add(mask) < max {
            if (value & mask) != 0 {
                self.write_bit(true);
                new_value = new_value.wrapping_add(mask);
            } else {
                self.write_bit(false);
            }
            mask <<= 1;
        }
    }

    /// Writes a UE4 `FString` matching `DoStringArchive` (`i32` length including NUL).
    pub fn write_fstring(&mut self, s: &str) {
        if s.is_empty() {
            self.write_i32(0);
            return;
        }
        if s.bytes().all(|b| b <= 0x7F && b != 0) {
            let len = (s.len() + 1) as i32;
            self.write_i32(len);
            self.write_bytes(s.as_bytes());
            self.write_u8(0);
        } else {
            let units: Vec<u16> = s.encode_utf16().collect();
            let neg_len = -((units.len() + 1) as i32);
            self.write_i32(neg_len);
            for u in units {
                self.write_bytes(&u.to_le_bytes());
            }
            self.write_bytes(&0u16.to_le_bytes());
        }
    }

    /// Writes UE4 `FGuid` as four little-endian `u32` words (`A, B, C, D`).
    pub fn write_fguid(&mut self, guid: [u32; 4]) {
        for word in guid {
            self.write_u32(word);
        }
    }

    /// Writes ARK `FUniqueNetIdRepl` matching `operator<<(FArchive&, FUniqueNetIdRepl&)`:
    /// `i32 Size` followed (when `Size > 0`) by `FString` representation.
    pub fn write_unique_net_id(&mut self, id: &str) {
        if id.is_empty() {
            self.write_i32(0);
        } else {
            // `FUniqueNetIdSteam::GetSize()` returns 8 bytes (uint64); server checks `Size > 0`
            // then reads the string and calls `IOnlineIdentity::CreateUniquePlayerId(str)`.
            self.write_i32(8);
            self.write_fstring(id);
        }
    }

    /// Appends UE4's packet trailing `1` bit and pads with `0` bits to a byte boundary
    /// (`UNetConnection::FlushNet`).
    pub fn finish_packet(mut self) -> Vec<u8> {
        self.write_bit(true);
        while (self.num_bits & 7) != 0 {
            self.write_bit(false);
        }
        self.buf
    }
}

/// LSB-first UE4 `FBitReader` matching ARK's `FBitReader::SerializeBits` and `SerializeInt`.
#[derive(Clone, Debug)]
pub struct BitReader<'a> {
    buf: &'a [u8],
    num_bits: usize,
    pos: usize,
}

impl<'a> BitReader<'a> {
    pub fn new(buf: &'a [u8], num_bits: usize) -> Self {
        let clamped = num_bits.min(buf.len() * 8);
        Self {
            buf,
            num_bits: clamped,
            pos: 0,
        }
    }

    /// Constructs a `BitReader` from a raw UDP packet payload by stripping the trailing `0` pad
    /// bits and the final `1` terminator bit (`UNetConnection::ReceivedRawPacket`).
    pub fn from_raw_packet(raw: &'a [u8]) -> Result<Self, BitError> {
        if raw.is_empty() {
            return Err(BitError::EmptyPacket);
        }
        let last = raw[raw.len() - 1];
        if last == 0 {
            return Err(BitError::MissingTerminatorBit);
        }
        let mut bits = raw.len() * 8 - 1;
        let mut probe = last;
        while (probe & 0x80) == 0 {
            bits -= 1;
            probe <<= 1;
        }
        Ok(Self {
            buf: raw,
            num_bits: bits,
            pos: 0,
        })
    }

    pub fn num_bits(&self) -> usize {
        self.num_bits
    }

    pub fn pos(&self) -> usize {
        self.pos
    }

    pub fn bits_left(&self) -> usize {
        self.num_bits.saturating_sub(self.pos)
    }

    pub fn at_end(&self) -> bool {
        self.pos >= self.num_bits
    }

    #[inline]
    pub fn read_bit(&mut self) -> Result<bool, BitError> {
        if self.pos >= self.num_bits {
            return Err(BitError::UnexpectedEof {
                needed: 1,
                remaining: 0,
            });
        }
        let byte = self.buf[self.pos >> 3];
        let bit = (byte >> (self.pos & 7)) & 1;
        self.pos += 1;
        Ok(bit != 0)
    }

    pub fn read_bits(&mut self, count: usize) -> Result<Vec<u8>, BitError> {
        if self.bits_left() < count {
            return Err(BitError::UnexpectedEof {
                needed: count,
                remaining: self.bits_left(),
            });
        }
        let mut out = vec![0u8; (count + 7) >> 3];
        if (self.pos & 7) == 0 {
            let full_bytes = count >> 3;
            let start = self.pos >> 3;
            out[..full_bytes].copy_from_slice(&self.buf[start..start + full_bytes]);
            self.pos += full_bytes * 8;
            let rem = count & 7;
            for i in 0..rem {
                if self.read_bit()? {
                    out[full_bytes] |= 1u8 << i;
                }
            }
        } else {
            for i in 0..count {
                if self.read_bit()? {
                    out[i >> 3] |= 1u8 << (i & 7);
                }
            }
        }
        Ok(out)
    }

    pub fn read_bytes(&mut self, count: usize) -> Result<Vec<u8>, BitError> {
        self.read_bits(count * 8)
    }

    pub fn read_u8(&mut self) -> Result<u8, BitError> {
        let mut v = 0u8;
        if self.bits_left() < 8 {
            return Err(BitError::UnexpectedEof {
                needed: 8,
                remaining: self.bits_left(),
            });
        }
        if (self.pos & 7) == 0 {
            v = self.buf[self.pos >> 3];
            self.pos += 8;
        } else {
            for i in 0..8 {
                if self.read_bit()? {
                    v |= 1u8 << i;
                }
            }
        }
        Ok(v)
    }

    pub fn read_i32(&mut self) -> Result<i32, BitError> {
        let b = self.read_bytes(4)?;
        Ok(i32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    pub fn read_u32(&mut self) -> Result<u32, BitError> {
        let b = self.read_bytes(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    pub fn read_u64(&mut self) -> Result<u64, BitError> {
        let b = self.read_bytes(8)?;
        Ok(u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]))
    }

    /// Exact match of ARK `FBitReader::SerializeInt(uint32& Value, uint32 ValueMax)`.
    pub fn read_int_wrapped(&mut self, max: u32) -> Result<u32, BitError> {
        if max == 0 {
            return Err(BitError::InvalidMax(max));
        }
        let mut value = 0u32;
        let mut mask = 1u32;
        while mask != 0 && value.wrapping_add(mask) < max {
            if self.read_bit()? {
                value |= mask;
            }
            mask <<= 1;
        }
        Ok(value)
    }

    /// Reads a UE4 `FString` matching `DoStringArchive`.
    pub fn read_fstring(&mut self) -> Result<String, BitError> {
        let raw_len = self.read_i32()?;
        if raw_len == 0 {
            return Ok(String::new());
        }
        const MAX_CHARS: i32 = 65_536;
        if raw_len > 0 {
            if raw_len > MAX_CHARS {
                return Err(BitError::InvalidStringLength(raw_len));
            }
            let mut bytes = self.read_bytes(raw_len as usize)?;
            if bytes.last() == Some(&0) {
                bytes.pop();
            }
            Ok(String::from_utf8_lossy(&bytes).into_owned())
        } else {
            let count = raw_len.checked_neg().ok_or(BitError::InvalidStringLength(raw_len))?;
            if count > MAX_CHARS {
                return Err(BitError::InvalidStringLength(raw_len));
            }
            let bytes = self.read_bytes((count as usize) * 2)?;
            let mut units = Vec::with_capacity(count as usize);
            for chunk in bytes.chunks_exact(2) {
                units.push(u16::from_le_bytes([chunk[0], chunk[1]]));
            }
            if units.last() == Some(&0) {
                units.pop();
            }
            String::from_utf16(&units).map_err(|_| BitError::InvalidUtf16)
        }
    }

    pub fn read_fguid(&mut self) -> Result<[u32; 4], BitError> {
        Ok([
            self.read_u32()?,
            self.read_u32()?,
            self.read_u32()?,
            self.read_u32()?,
        ])
    }

    pub fn read_unique_net_id(&mut self) -> Result<String, BitError> {
        let size = self.read_i32()?;
        if size <= 0 {
            return Ok(String::new());
        }
        self.read_fstring()
    }
}
