//! UE 4.5 LSB-first bitstream reader and writer (`FBitWriter` / `FBitReader`), matching
//! `ShooterGameServer.pdb`:
//! - `FBitWriter::WriteIntWrapped` (`0x01f3b130`) / `FBitWriter::SerializeInt` (`0x01f3b000`)
//! - `FArchive::SerializeIntPacked` (`0x01f37ba0`)
//! - `UNetConnection::FlushNet` trailing sentinel bit (`0x025f46a9`)
//! - `FRotator_NetQuantize::NetSerialize` (`0x02d4e300`) & `FRepMovement::NetSerialize` (`0x02d4e810`)

use std::fmt;
use ue_archive::ArkStr;

/// Error returned while reading from a UE 4.5 bitstream.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BitError {
    UnexpectedEof { needed_bits: usize, remaining_bits: usize },
    InvalidPacketSentinel,
    Overflow(&'static str),
    InvalidUtf8,
    InvalidData(String),
}

impl fmt::Display for BitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BitError::UnexpectedEof { needed_bits, remaining_bits } => {
                write!(f, "bitstream EOF: needed {needed_bits} bits, only {remaining_bits} remain")
            }
            BitError::InvalidPacketSentinel => write!(f, "packet missing trailing 1-bit sentinel"),
            BitError::Overflow(what) => write!(f, "bitstream overflow in {what}"),
            BitError::InvalidUtf8 => write!(f, "invalid UTF-8 in bitstream"),
            BitError::InvalidData(msg) => write!(f, "invalid bitstream data: {msg}"),
        }
    }
}

impl std::error::Error for BitError {}

/// Hardcoded UE 4.5 engine FName table subset used for compact 1-bit hardcoded name refs.
pub const HARDCODED_NAMES: &[&str] = &[
    "None",
    "ByteProperty",
    "IntProperty",
    "BoolProperty",
    "FloatProperty",
    "ObjectProperty",
    "NameProperty",
    "DelegateProperty",
    "ClassProperty",
    "ArrayProperty",
    "StructProperty",
    "VectorProperty",
    "RotatorProperty",
    "StrProperty",
    "TextProperty",
    "InterfaceProperty",
    "MulticastDelegateProperty",
    "WeakObjectProperty",
    "LazyObjectProperty",
    "AssetObjectProperty",
    "UInt64Property",
    "UInt32Property",
    "UInt16Property",
    "Int64Property",
    "Int16Property",
    "Int8Property",
    "DoubleProperty",
];

/// A networked `FName` (text plus optional `_<n-1>` instance number).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct NetName {
    pub name: String,
    pub number: i32,
}

impl NetName {
    pub fn new(name: impl Into<String>) -> Self {
        Self { name: name.into(), number: 0 }
    }

    pub fn with_number(name: impl Into<String>, number: i32) -> Self {
        Self { name: name.into(), number }
    }

    pub fn is_none(&self) -> bool {
        self.number == 0 && (self.name.is_empty() || self.name.eq_ignore_ascii_case("None"))
    }
}

/// 3D vector matching UE4 `FVector`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Vec3 {
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

impl Vec3 {
    pub const ZERO: Self = Self { x: 0.0, y: 0.0, z: 0.0 };

    pub const fn new(x: f32, y: f32, z: f32) -> Self {
        Self { x, y, z }
    }

    pub fn dist_sq(self, other: Self) -> f32 {
        let dx = self.x - other.x;
        let dy = self.y - other.y;
        let dz = self.z - other.z;
        dx * dx + dy * dy + dz * dz
    }
}

/// Euler angles in degrees matching UE4 `FRotator`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rotator {
    pub pitch: f32,
    pub yaw: f32,
    pub roll: f32,
}

impl Rotator {
    pub const ZERO: Self = Self { pitch: 0.0, yaw: 0.0, roll: 0.0 };

    pub const fn new(pitch: f32, yaw: f32, roll: f32) -> Self {
        Self { pitch, yaw, roll }
    }
}

/// Replicated movement state matching UE 4.5 `FRepMovement`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RepMovement {
    pub linear_velocity: Vec3,
    pub angular_velocity: Vec3,
    pub location: Vec3,
    pub rotation: Rotator,
    pub simulated_physic_sleep: bool,
    pub rep_physics: bool,
}

/// LSB-first UE 4.5 bitstream writer (`FBitWriter`).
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
        Self { buf: Vec::with_capacity(bits.div_ceil(8)), num_bits: 0 }
    }

    pub fn num_bits(&self) -> usize {
        self.num_bits
    }

    pub fn num_bytes(&self) -> usize {
        self.num_bits.div_ceil(8)
    }

    pub fn is_empty(&self) -> bool {
        self.num_bits == 0
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.buf
    }

    pub fn into_bytes(self) -> Vec<u8> {
        self.buf
    }

    pub fn reset(&mut self) {
        self.buf.clear();
        self.num_bits = 0;
    }

    /// Writes one bit in LSB-first order.
    #[inline]
    pub fn write_bit(&mut self, bit: bool) {
        let byte_idx = self.num_bits >> 3;
        let bit_idx = self.num_bits & 7;
        if byte_idx >= self.buf.len() {
            self.buf.push(0);
        }
        if bit {
            self.buf[byte_idx] |= 1u8 << bit_idx;
        }
        self.num_bits += 1;
    }

    /// Writes the lowest `count` bits of `src` (LSB-first).
    pub fn write_bits_u64(&mut self, src: u64, count: usize) {
        debug_assert!(count <= 64);
        for i in 0..count {
            self.write_bit(((src >> i) & 1) != 0);
        }
    }

    /// Appends `bit_count` bits from `src` (LSB-first per byte).
    pub fn write_bits(&mut self, src: &[u8], bit_count: usize) {
        if bit_count == 0 {
            return;
        }
        if (self.num_bits & 7) == 0 && (bit_count & 7) == 0 {
            self.buf.extend_from_slice(&src[..bit_count / 8]);
            self.num_bits += bit_count;
            return;
        }
        let full_bytes = bit_count >> 3;
        for &b in &src[..full_bytes] {
            self.write_u8(b);
        }
        let rem = bit_count & 7;
        if rem > 0 {
            let last = src[full_bytes];
            for i in 0..rem {
                self.write_bit(((last >> i) & 1) != 0);
            }
        }
    }

    /// Writes `bytes` unaligned into the bitstream.
    pub fn write_bytes(&mut self, bytes: &[u8]) {
        if (self.num_bits & 7) == 0 {
            self.buf.extend_from_slice(bytes);
            self.num_bits += bytes.len() * 8;
        } else {
            for &b in bytes {
                self.write_u8(b);
            }
        }
    }

    #[inline]
    pub fn write_u8(&mut self, v: u8) {
        let bit_idx = self.num_bits & 7;
        if bit_idx == 0 {
            self.buf.push(v);
        } else {
            let byte_idx = self.num_bits >> 3;
            if byte_idx >= self.buf.len() {
                self.buf.push(0);
            }
            self.buf[byte_idx] |= v << bit_idx;
            self.buf.push(v >> (8 - bit_idx));
        }
        self.num_bits += 8;
    }

    pub fn write_i8(&mut self, v: i8) {
        self.write_u8(v as u8);
    }

    pub fn write_u16(&mut self, v: u16) {
        self.write_bytes(&v.to_le_bytes());
    }

    pub fn write_i16(&mut self, v: i16) {
        self.write_bytes(&v.to_le_bytes());
    }

    pub fn write_u32(&mut self, v: u32) {
        self.write_bytes(&v.to_le_bytes());
    }

    pub fn write_i32(&mut self, v: i32) {
        self.write_bytes(&v.to_le_bytes());
    }

    pub fn write_u64(&mut self, v: u64) {
        self.write_bytes(&v.to_le_bytes());
    }

    pub fn write_i64(&mut self, v: i64) {
        self.write_bytes(&v.to_le_bytes());
    }

    pub fn write_f32(&mut self, v: f32) {
        self.write_bytes(&v.to_le_bytes());
    }

    pub fn write_f64(&mut self, v: f64) {
        self.write_bytes(&v.to_le_bytes());
    }

    pub fn write_guid(&mut self, guid: &[u8; 16]) {
        self.write_bytes(guid);
    }

    /// Exact UE 4.5 `FBitWriter::WriteIntWrapped(Value, ValueMax)` (`0x01f3b130`).
    /// Writes adaptive bits for `0..max` without clamping `value`.
    pub fn write_int_wrapped(&mut self, value: u32, max: u32) {
        if max <= 1 {
            return;
        }
        let mut mask: u32 = 1;
        let mut new_value: u32 = 0;
        while new_value.saturating_add(mask) < max && mask != 0 {
            if (value & mask) != 0 {
                self.write_bit(true);
                new_value = new_value.wrapping_add(mask);
            } else {
                self.write_bit(false);
            }
            mask = mask.wrapping_shl(1);
        }
    }

    /// Exact UE 4.5 `FBitWriter::SerializeInt(Value, ValueMax)` (`0x01f3b000`).
    /// Clamps `value` to `max - 1` before writing.
    pub fn write_int(&mut self, value: u32, max: u32) {
        if max <= 1 {
            return;
        }
        let clamped = if value >= max { max - 1 } else { value };
        self.write_int_wrapped(clamped, max);
    }

    /// Exact UE 4.5 `FArchive::SerializeIntPacked(uint32&)` (`0x01f37ba0`).
    /// 7-bit chunks shifted left by 1; bit 0 is `1` while more bytes follow.
    pub fn write_packed_u32(&mut self, mut value: u32) {
        loop {
            let mut byte = ((value & 0x7f) as u8) << 1;
            value >>= 7;
            if value != 0 {
                byte |= 1;
            }
            self.write_u8(byte);
            if value == 0 {
                break;
            }
        }
    }

    /// Writes an `FString` in UE 4.5 archive form (compatible with `ue_archive::ArkStr`).
    pub fn write_ark_str(&mut self, s: &ArkStr) {
        match s {
            ArkStr::Empty => self.write_i32(0),
            ArkStr::Narrow(bytes) => {
                self.write_i32(bytes.len() as i32);
                self.write_bytes(bytes);
            }
            ArkStr::Wide(units) => {
                self.write_i32(-(units.len() as i32));
                for &u in units {
                    self.write_u16(u);
                }
            }
        }
    }

    /// Convenience helper to write a Rust `&str` as a UE 4.5 `FString`.
    pub fn write_fstring(&mut self, s: &str) {
        self.write_ark_str(&ArkStr::new(s));
    }

    /// Writes a UE 4.5 networked `FName` (`bHardcoded` bit + index or string + instance number).
    pub fn write_fname(&mut self, name: &NetName) {
        if name.number == 0 {
            if let Some(idx) = HARDCODED_NAMES.iter().position(|n| n.eq_ignore_ascii_case(&name.name)) {
                self.write_bit(true);
                self.write_packed_u32(idx as u32);
                return;
            }
        }
        self.write_bit(false);
        self.write_fstring(&name.name);
        self.write_i32(name.number);
    }

    /// Writes a raw 3-float `FVector`.
    pub fn write_vector(&mut self, v: Vec3) {
        self.write_f32(v.x);
        self.write_f32(v.y);
        self.write_f32(v.z);
    }

    /// UE 4.5 `WritePackedVector<SCALE, MAX_BITS>` (`0x02d4f050`).
    /// Used by `FVector_NetQuantize` (`<1, 20>`), `FVector_NetQuantize10` (`<10, 24>`),
    /// `FVector_NetQuantize100` (`<100, 30>`).
    pub fn write_packed_vector<const SCALE: u32, const MAX_BITS: u32>(&mut self, v: Vec3) {
        let scale = SCALE as f32;
        let sx = (v.x * scale).round();
        let sy = (v.y * scale).round();
        let sz = (v.z * scale).round();
        let max_f = sx.abs().max(sy.abs()).max(sz.abs());
        let fits_i32 = max_f < (i32::MAX as f32) && sx.is_finite() && sy.is_finite() && sz.is_finite();
        let (ix, iy, iz) = if fits_i32 { (sx as i32, sy as i32, sz as i32) } else { (0, 0, 0) };
        let max_abs = ix.unsigned_abs().max(iy.unsigned_abs()).max(iz.unsigned_abs());
        let bits = if !fits_i32 {
            MAX_BITS
        } else if max_abs == 0 {
            1
        } else {
            (32 - max_abs.leading_zeros()) + 1
        };
        if bits >= MAX_BITS {
            // Unpacked raw fallback.
            self.write_int(MAX_BITS, MAX_BITS + 1);
            self.write_vector(v);
        } else {
            self.write_int(bits, MAX_BITS + 1);
            let bias = 1i64 << (bits - 1);
            self.write_bits_u64((i64::from(ix) + bias) as u64, bits as usize);
            self.write_bits_u64((i64::from(iy) + bias) as u64, bits as usize);
            self.write_bits_u64((i64::from(iz) + bias) as u64, bits as usize);
        }
    }

    /// `FVector_NetQuantizeNormal`: each component in `[-1, 1]` quantized to 16-bit signed fixed point.
    pub fn write_vector_quantize_normal(&mut self, v: Vec3) {
        for c in [v.x, v.y, v.z] {
            let clamped = c.clamp(-1.0, 1.0);
            let q = (clamped * 32767.0).round() as i16;
            self.write_i16(q);
        }
    }

    /// `FRotator::SerializeCompressed`: 1 bit per axis + 8-bit angle if non-zero.
    pub fn write_rotator_compressed(&mut self, r: Rotator) {
        let p = compress_axis_to_byte(r.pitch);
        let y = compress_axis_to_byte(r.yaw);
        let ro = compress_axis_to_byte(r.roll);
        self.write_bit(p != 0);
        if p != 0 {
            self.write_u8(p);
        }
        self.write_bit(y != 0);
        if y != 0 {
            self.write_u8(y);
        }
        self.write_bit(ro != 0);
        if ro != 0 {
            self.write_u8(ro);
        }
    }

    /// `FRotator::SerializeCompressedShort`: 1 bit per axis + 16-bit angle if non-zero.
    pub fn write_rotator_compressed_short(&mut self, r: Rotator) {
        let p = compress_axis_to_short(r.pitch);
        let y = compress_axis_to_short(r.yaw);
        let ro = compress_axis_to_short(r.roll);
        self.write_bit(p != 0);
        if p != 0 {
            self.write_u16(p);
        }
        self.write_bit(y != 0);
        if y != 0 {
            self.write_u16(y);
        }
        self.write_bit(ro != 0);
        if ro != 0 {
            self.write_u16(ro);
        }
    }

    /// ARK `FRotator_NetQuantize::NetSerialize` (`0x02d4e300`):
    /// normalizes each axis to `[-180, 180]` and encodes as a signed 8-bit integer.
    pub fn write_rotator_net_quantize(&mut self, r: Rotator) {
        for axis in [r.pitch, r.yaw, r.roll] {
            let norm = normalize_axis(axis);
            let q = ((norm / 180.0) * 127.0).clamp(-127.0, 127.0) as i8;
            self.write_i8(q);
        }
    }

    /// UE 4.5 `FRepMovement::NetSerialize`.
    pub fn write_rep_movement(&mut self, m: &RepMovement) {
        self.write_bit(m.simulated_physic_sleep);
        self.write_bit(m.rep_physics);
        self.write_packed_vector::<1, 20>(m.location);
        self.write_rotator_compressed_short(m.rotation);
        self.write_packed_vector::<1, 20>(m.linear_velocity);
        if m.rep_physics {
            self.write_packed_vector::<1, 20>(m.angular_velocity);
        }
    }

    /// Appends the UE 4.5 packet end-marker (`1` bit followed by 0-7 zero bits, matching
    /// `UNetConnection::FlushNet` `0x025f46a9`) and returns the finalized UDP payload bytes.
    pub fn finish_packet(mut self) -> Vec<u8> {
        self.write_bit(true);
        while (self.num_bits & 7) != 0 {
            self.write_bit(false);
        }
        self.buf
    }
}

/// LSB-first UE 4.5 bitstream reader (`FBitReader`).
#[derive(Clone, Debug)]
pub struct BitReader<'a> {
    buf: &'a [u8],
    num_bits: usize,
    pos: usize,
}

impl<'a> BitReader<'a> {
    /// Creates a reader over `buf` with an explicit bit length.
    pub fn new(buf: &'a [u8], num_bits: usize) -> Result<Self, BitError> {
        if num_bits > buf.len().saturating_mul(8) {
            return Err(BitError::UnexpectedEof {
                needed_bits: num_bits,
                remaining_bits: buf.len().saturating_mul(8),
            });
        }
        Ok(Self { buf, num_bits, pos: 0 })
    }

    /// Creates a reader for a complete UDP packet terminated by UE 4.5's trailing `1` sentinel bit.
    pub fn from_packet(bytes: &'a [u8]) -> Result<Self, BitError> {
        let Some(&last) = bytes.last() else {
            return Err(BitError::InvalidPacketSentinel);
        };
        if last == 0 {
            return Err(BitError::InvalidPacketSentinel);
        }
        let highest_bit = (7 - last.leading_zeros()) as usize;
        let num_bits = (bytes.len() - 1) * 8 + highest_bit;
        Ok(Self { buf: bytes, num_bits, pos: 0 })
    }

    pub fn pos(&self) -> usize {
        self.pos
    }

    pub fn num_bits(&self) -> usize {
        self.num_bits
    }

    pub fn bits_left(&self) -> usize {
        self.num_bits.saturating_sub(self.pos)
    }

    pub fn at_end(&self) -> bool {
        self.pos >= self.num_bits
    }

    fn ensure(&self, needed_bits: usize) -> Result<(), BitError> {
        let rem = self.bits_left();
        if needed_bits > rem {
            return Err(BitError::UnexpectedEof { needed_bits, remaining_bits: rem });
        }
        Ok(())
    }

    #[inline]
    pub fn read_bit(&mut self) -> Result<bool, BitError> {
        self.ensure(1)?;
        let byte = self.buf[self.pos >> 3];
        let bit = ((byte >> (self.pos & 7)) & 1) != 0;
        self.pos += 1;
        Ok(bit)
    }

    pub fn read_bits_u64(&mut self, count: usize) -> Result<u64, BitError> {
        if count > 64 {
            return Err(BitError::Overflow("read_bits_u64"));
        }
        self.ensure(count)?;
        let mut out = 0u64;
        for i in 0..count {
            if self.read_bit()? {
                out |= 1u64 << i;
            }
        }
        Ok(out)
    }

    /// Reads `bit_count` bits into a fresh byte buffer (LSB-first).
    pub fn read_bits(&mut self, bit_count: usize) -> Result<Vec<u8>, BitError> {
        self.ensure(bit_count)?;
        let mut out = vec![0u8; bit_count.div_ceil(8)];
        if (self.pos & 7) == 0 && (bit_count & 7) == 0 {
            let start = self.pos >> 3;
            let n = bit_count >> 3;
            out.copy_from_slice(&self.buf[start..start + n]);
            self.pos += bit_count;
            return Ok(out);
        }
        let full_bytes = bit_count >> 3;
        for slot in &mut out[..full_bytes] {
            *slot = self.read_u8()?;
        }
        let rem = bit_count & 7;
        if rem > 0 {
            let mut b = 0u8;
            for i in 0..rem {
                if self.read_bit()? {
                    b |= 1u8 << i;
                }
            }
            out[full_bytes] = b;
        }
        Ok(out)
    }

    pub fn read_bytes(&mut self, count: usize) -> Result<Vec<u8>, BitError> {
        self.ensure(count.saturating_mul(8))?;
        let mut out = vec![0u8; count];
        if (self.pos & 7) == 0 {
            let start = self.pos >> 3;
            out.copy_from_slice(&self.buf[start..start + count]);
            self.pos += count * 8;
        } else {
            for slot in &mut out {
                *slot = self.read_u8()?;
            }
        }
        Ok(out)
    }

    #[inline]
    pub fn read_u8(&mut self) -> Result<u8, BitError> {
        self.ensure(8)?;
        let bit_idx = self.pos & 7;
        let byte_idx = self.pos >> 3;
        let val = if bit_idx == 0 {
            self.buf[byte_idx]
        } else {
            (self.buf[byte_idx] >> bit_idx) | (self.buf[byte_idx + 1] << (8 - bit_idx))
        };
        self.pos += 8;
        Ok(val)
    }

    pub fn read_i8(&mut self) -> Result<i8, BitError> {
        Ok(self.read_u8()? as i8)
    }

    fn read_array<const N: usize>(&mut self) -> Result<[u8; N], BitError> {
        self.ensure(N * 8)?;
        let mut out = [0u8; N];
        for slot in &mut out {
            *slot = self.read_u8()?;
        }
        Ok(out)
    }

    pub fn read_u16(&mut self) -> Result<u16, BitError> {
        Ok(u16::from_le_bytes(self.read_array()?))
    }

    pub fn read_i16(&mut self) -> Result<i16, BitError> {
        Ok(i16::from_le_bytes(self.read_array()?))
    }

    pub fn read_u32(&mut self) -> Result<u32, BitError> {
        Ok(u32::from_le_bytes(self.read_array()?))
    }

    pub fn read_i32(&mut self) -> Result<i32, BitError> {
        Ok(i32::from_le_bytes(self.read_array()?))
    }

    pub fn read_u64(&mut self) -> Result<u64, BitError> {
        Ok(u64::from_le_bytes(self.read_array()?))
    }

    pub fn read_i64(&mut self) -> Result<i64, BitError> {
        Ok(i64::from_le_bytes(self.read_array()?))
    }

    pub fn read_f32(&mut self) -> Result<f32, BitError> {
        Ok(f32::from_le_bytes(self.read_array()?))
    }

    pub fn read_f64(&mut self) -> Result<f64, BitError> {
        Ok(f64::from_le_bytes(self.read_array()?))
    }

    pub fn read_guid(&mut self) -> Result<[u8; 16], BitError> {
        self.read_array()
    }

    /// Exact UE 4.5 `FBitReader::ReadInt(Max)` matching `FBitWriter::WriteIntWrapped`.
    pub fn read_int(&mut self, max: u32) -> Result<u32, BitError> {
        if max <= 1 {
            return Ok(0);
        }
        let mut mask: u32 = 1;
        let mut value: u32 = 0;
        while value.saturating_add(mask) < max && mask != 0 {
            if self.read_bit()? {
                value = value.wrapping_add(mask);
            }
            mask = mask.wrapping_shl(1);
        }
        Ok(value)
    }

    /// Exact UE 4.5 `FArchive::SerializeIntPacked(uint32&)` reader (`0x01f37ba0`).
    pub fn read_packed_u32(&mut self) -> Result<u32, BitError> {
        let mut value: u32 = 0;
        let mut shift: u32 = 0;
        loop {
            if shift >= 35 {
                return Err(BitError::Overflow("packed u32"));
            }
            let byte = self.read_u8()?;
            let more = (byte & 1) != 0;
            let chunk = u32::from(byte >> 1);
            value = value.wrapping_add(chunk.wrapping_shl(shift));
            if !more {
                return Ok(value);
            }
            shift += 7;
        }
    }

    /// Reads an `FString` in UE 4.5 archive form.
    pub fn read_ark_str(&mut self) -> Result<ArkStr, BitError> {
        const MAX_NET_STRING_CHARS: usize = 65_536;
        let len = self.read_i32()?;
        if len == 0 {
            return Ok(ArkStr::Empty);
        }
        if len > 0 {
            let n = len as usize;
            if n > MAX_NET_STRING_CHARS {
                return Err(BitError::Overflow("narrow FString length"));
            }
            let bytes = self.read_bytes(n)?;
            return Ok(ArkStr::Narrow(bytes));
        }
        let units = len
            .checked_neg()
            .and_then(|v| usize::try_from(v).ok())
            .filter(|&u| u <= MAX_NET_STRING_CHARS)
            .ok_or(BitError::Overflow("wide FString length"))?;
        let mut out = Vec::with_capacity(units);
        for _ in 0..units {
            out.push(self.read_u16()?);
        }
        Ok(ArkStr::Wide(out))
    }

    /// Convenience helper to read a UE 4.5 `FString` as a Rust `String`.
    pub fn read_fstring(&mut self) -> Result<String, BitError> {
        Ok(self.read_ark_str()?.to_string_lossy())
    }

    /// Reads a UE 4.5 networked `FName`.
    pub fn read_fname(&mut self) -> Result<NetName, BitError> {
        let hardcoded = self.read_bit()?;
        if hardcoded {
            let idx = self.read_packed_u32()? as usize;
            let text = HARDCODED_NAMES
                .get(idx)
                .ok_or_else(|| BitError::InvalidData(format!("unknown hardcoded FName index {idx}")))?;
            Ok(NetName::new(*text))
        } else {
            let name = self.read_fstring()?;
            let number = self.read_i32()?;
            Ok(NetName { name, number })
        }
    }

    pub fn read_vector(&mut self) -> Result<Vec3, BitError> {
        Ok(Vec3 { x: self.read_f32()?, y: self.read_f32()?, z: self.read_f32()? })
    }

    /// UE 4.5 `ReadPackedVector<SCALE, MAX_BITS>` (`0x02d4f2e0`).
    pub fn read_packed_vector<const SCALE: u32, const MAX_BITS: u32>(&mut self) -> Result<Vec3, BitError> {
        let bits = self.read_int(MAX_BITS + 1)?;
        if bits >= MAX_BITS {
            return self.read_vector();
        }
        if bits == 0 {
            return Ok(Vec3::ZERO);
        }
        let bias = 1i64 << (bits - 1);
        let rx = (self.read_bits_u64(bits as usize)? as i64) - bias;
        let ry = (self.read_bits_u64(bits as usize)? as i64) - bias;
        let rz = (self.read_bits_u64(bits as usize)? as i64) - bias;
        let inv = 1.0 / (SCALE as f32);
        Ok(Vec3 { x: (rx as f32) * inv, y: (ry as f32) * inv, z: (rz as f32) * inv })
    }

    pub fn read_vector_quantize_normal(&mut self) -> Result<Vec3, BitError> {
        let x = f32::from(self.read_i16()?) / 32767.0;
        let y = f32::from(self.read_i16()?) / 32767.0;
        let z = f32::from(self.read_i16()?) / 32767.0;
        Ok(Vec3 { x, y, z })
    }

    pub fn read_rotator_compressed(&mut self) -> Result<Rotator, BitError> {
        let pitch = if self.read_bit()? { decompress_axis_from_byte(self.read_u8()?) } else { 0.0 };
        let yaw = if self.read_bit()? { decompress_axis_from_byte(self.read_u8()?) } else { 0.0 };
        let roll = if self.read_bit()? { decompress_axis_from_byte(self.read_u8()?) } else { 0.0 };
        Ok(Rotator { pitch, yaw, roll })
    }

    pub fn read_rotator_compressed_short(&mut self) -> Result<Rotator, BitError> {
        let pitch = if self.read_bit()? { decompress_axis_from_short(self.read_u16()?) } else { 0.0 };
        let yaw = if self.read_bit()? { decompress_axis_from_short(self.read_u16()?) } else { 0.0 };
        let roll = if self.read_bit()? { decompress_axis_from_short(self.read_u16()?) } else { 0.0 };
        Ok(Rotator { pitch, yaw, roll })
    }

    pub fn read_rotator_net_quantize(&mut self) -> Result<Rotator, BitError> {
        let pitch = (f32::from(self.read_i8()?) / 127.0) * 180.0;
        let yaw = (f32::from(self.read_i8()?) / 127.0) * 180.0;
        let roll = (f32::from(self.read_i8()?) / 127.0) * 180.0;
        Ok(Rotator { pitch, yaw, roll })
    }

    pub fn read_rep_movement(&mut self) -> Result<RepMovement, BitError> {
        let simulated_physic_sleep = self.read_bit()?;
        let rep_physics = self.read_bit()?;
        let location = self.read_packed_vector::<1, 20>()?;
        let rotation = self.read_rotator_compressed_short()?;
        let linear_velocity = self.read_packed_vector::<1, 20>()?;
        let angular_velocity = if rep_physics {
            self.read_packed_vector::<1, 20>()?
        } else {
            Vec3::ZERO
        };
        Ok(RepMovement {
            linear_velocity,
            angular_velocity,
            location,
            rotation,
            simulated_physic_sleep,
            rep_physics,
        })
    }
}

fn clamp_axis(angle: f32) -> f32 {
    let mut a = angle % 360.0;
    if a < 0.0 {
        a += 360.0;
    }
    a
}

fn normalize_axis(angle: f32) -> f32 {
    let mut a = clamp_axis(angle);
    if a > 180.0 {
        a -= 360.0;
    }
    a
}

fn compress_axis_to_byte(angle: f32) -> u8 {
    (((angle * 256.0) / 360.0).floor() as i32 & 0xff) as u8
}

fn decompress_axis_from_byte(byte: u8) -> f32 {
    (f32::from(byte) * 360.0) / 256.0
}

fn compress_axis_to_short(angle: f32) -> u16 {
    (((angle * 65536.0) / 360.0).floor() as i32 & 0xffff) as u16
}

fn decompress_axis_from_short(short: u16) -> f32 {
    (f32::from(short) * 360.0) / 65536.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bits_bytes_and_packet_sentinel_round_trip() {
        let mut w = BitWriter::new();
        w.write_bit(true);
        w.write_bit(false);
        w.write_bit(true);
        w.write_u8(0xA5);
        w.write_u16(0x1234);
        w.write_i32(-42_123);
        w.write_u64(0x0123_4567_89ab_cdef);
        w.write_f32(3.25);
        w.write_f64(-99.5);
        let raw_bits = w.num_bits();
        let pkt = w.finish_packet();

        let mut r = BitReader::from_packet(&pkt).unwrap();
        assert_eq!(r.num_bits(), raw_bits);
        assert!(r.read_bit().unwrap());
        assert!(!r.read_bit().unwrap());
        assert!(r.read_bit().unwrap());
        assert_eq!(r.read_u8().unwrap(), 0xA5);
        assert_eq!(r.read_u16().unwrap(), 0x1234);
        assert_eq!(r.read_i32().unwrap(), -42_123);
        assert_eq!(r.read_u64().unwrap(), 0x0123_4567_89ab_cdef);
        assert_eq!(r.read_f32().unwrap(), 3.25);
        assert_eq!(r.read_f64().unwrap(), -99.5);
        assert!(r.at_end());
    }

    #[test]
    fn adaptive_write_int_wrapped_matches_non_power_of_two_ranges() {
        // Test ARK's MAX_CHANNELS = 0x2800 (10240), MAX_PACKET_ID = 0x4000, and small ranges.
        for max in [2u32, 3, 5, 8, 17, 100, 0x2800, 0x4000] {
            let mut w = BitWriter::new();
            let samples: Vec<u32> = if max <= 128 {
                (0..max).collect()
            } else {
                vec![0, 1, 2, 3, 7, 255, 1023, 1024, 4095, 8191, max - 2, max - 1]
            };
            for &v in &samples {
                w.write_int_wrapped(v, max);
            }
            let bits = w.num_bits();
            let bytes = w.into_bytes();
            let mut r = BitReader::new(&bytes, bits).unwrap();
            for &v in &samples {
                assert_eq!(r.read_int(max).unwrap(), v, "max={max} v={v}");
            }
            assert!(r.at_end());
        }

        // Verify exact bit-saving behavior for max=5, value=3 -> only 2 bits (1, 1).
        let mut w = BitWriter::new();
        w.write_int_wrapped(3, 5);
        assert_eq!(w.num_bits(), 2);
        assert_eq!(w.as_bytes()[0], 0b11);
    }

    #[test]
    fn packed_u32_matches_ue45_continuation_bit_layout() {
        // 0 -> [0x00]
        let mut w = BitWriter::new();
        w.write_packed_u32(0);
        assert_eq!(w.as_bytes(), &[0x00]);

        // 127 -> [(127 << 1) | 0] = [0xFE]
        let mut w = BitWriter::new();
        w.write_packed_u32(127);
        assert_eq!(w.as_bytes(), &[0xfe]);

        // 128 -> [(0 << 1) | 1, (1 << 1) | 0] = [0x01, 0x02]
        let mut w = BitWriter::new();
        w.write_packed_u32(128);
        assert_eq!(w.as_bytes(), &[0x01, 0x02]);

        let cases = [0u32, 1, 63, 127, 128, 255, 16_383, 16_384, 1_000_000, u32::MAX];
        let mut w = BitWriter::new();
        for &c in &cases {
            w.write_packed_u32(c);
        }
        let bits = w.num_bits();
        let bytes = w.into_bytes();
        let mut r = BitReader::new(&bytes, bits).unwrap();
        for &c in &cases {
            assert_eq!(r.read_packed_u32().unwrap(), c);
        }
        assert!(r.at_end());
    }

    #[test]
    fn strings_names_vectors_rotators_and_rep_movement_round_trip() {
        let mut w = BitWriter::new();
        w.write_fstring("");
        w.write_fstring("TheIsland");
        w.write_fstring("Brontë ü");
        w.write_fname(&NetName::new("FloatProperty"));
        w.write_fname(&NetName::with_number("DinoCharacter_BP_C", 42));
        w.write_packed_vector::<1, 20>(Vec3::new(1024.0, -512.0, 77.0));
        w.write_packed_vector::<10, 24>(Vec3::new(12.3, -45.6, 0.9));
        w.write_packed_vector::<100, 30>(Vec3::new(-1.25, 3.75, 99.12));
        w.write_vector_quantize_normal(Vec3::new(0.0, 1.0, -0.5));
        w.write_rotator_compressed(Rotator::new(90.0, 180.0, 0.0));
        w.write_rotator_compressed_short(Rotator::new(45.0, 270.0, 15.0));
        w.write_rotator_net_quantize(Rotator::new(-45.0, 90.0, 0.0));
        let rm = RepMovement {
            linear_velocity: Vec3::new(100.0, -20.0, 5.0),
            angular_velocity: Vec3::new(1.0, 2.0, -3.0),
            location: Vec3::new(5000.0, -3000.0, 250.0),
            rotation: Rotator::new(0.0, 90.0, 0.0),
            simulated_physic_sleep: false,
            rep_physics: true,
        };
        w.write_rep_movement(&rm);

        let pkt = w.finish_packet();
        let mut r = BitReader::from_packet(&pkt).unwrap();
        assert_eq!(r.read_fstring().unwrap(), "");
        assert_eq!(r.read_fstring().unwrap(), "TheIsland");
        assert_eq!(r.read_fstring().unwrap(), "Brontë ü");
        assert_eq!(r.read_fname().unwrap(), NetName::new("FloatProperty"));
        assert_eq!(r.read_fname().unwrap(), NetName::with_number("DinoCharacter_BP_C", 42));

        let v1 = r.read_packed_vector::<1, 20>().unwrap();
        assert!((v1.x - 1024.0).abs() < 1.0 && (v1.y + 512.0).abs() < 1.0 && (v1.z - 77.0).abs() < 1.0);
        let v10 = r.read_packed_vector::<10, 24>().unwrap();
        assert!((v10.x - 12.3).abs() < 0.11 && (v10.y + 45.6).abs() < 0.11 && (v10.z - 0.9).abs() < 0.11);
        let v100 = r.read_packed_vector::<100, 30>().unwrap();
        assert!((v100.x + 1.25).abs() < 0.02 && (v100.y - 3.75).abs() < 0.02 && (v100.z - 99.12).abs() < 0.02);
        let vn = r.read_vector_quantize_normal().unwrap();
        assert!(vn.x.abs() < 1e-4 && (vn.y - 1.0).abs() < 1e-4 && (vn.z + 0.5).abs() < 1e-3);

        let r8 = r.read_rotator_compressed().unwrap();
        assert!((r8.pitch - 90.0).abs() < 2.0 && (r8.yaw - 180.0).abs() < 2.0 && r8.roll == 0.0);
        let r16 = r.read_rotator_compressed_short().unwrap();
        assert!((r16.pitch - 45.0).abs() < 0.02 && (r16.yaw - 270.0).abs() < 0.02 && (r16.roll - 15.0).abs() < 0.02);
        let rq = r.read_rotator_net_quantize().unwrap();
        assert!((rq.pitch + 45.0).abs() < 2.0 && (rq.yaw - 90.0).abs() < 2.0 && rq.roll.abs() < 2.0);

        let rm_out = r.read_rep_movement().unwrap();
        assert_eq!(rm_out.rep_physics, rm.rep_physics);
        assert_eq!(rm_out.simulated_physic_sleep, rm.simulated_physic_sleep);
        assert!((rm_out.location.x - rm.location.x).abs() < 1.0);
        assert!((rm_out.angular_velocity.z - rm.angular_velocity.z).abs() < 1.0);
        assert!(r.at_end());
    }

    #[test]
    fn sentinel_rejects_empty_or_zero_tail() {
        assert_eq!(BitReader::from_packet(&[]).unwrap_err(), BitError::InvalidPacketSentinel);
        assert_eq!(BitReader::from_packet(&[0xaa, 0x00]).unwrap_err(), BitError::InvalidPacketSentinel);
    }
}
