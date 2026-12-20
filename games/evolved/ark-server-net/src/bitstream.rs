//! UE 4.5 / ARK LSB-first network bitstream (`FBitWriter` / `FBitReader`), packed integers,
//! quantized vectors/rotators, `FString`, `FName`, `FGuid`, and `FUniqueNetIdRepl`.
//!
//! Verified against `ShooterGameServer.pdb`:
//! - `FBitWriter::WriteIntWrapped` (`0x01f3b130`): LSB-first bit order (`1 << (bit_pos & 7)`),
//!   variable bit count stopping as soon as `new_val + mask >= max`.
//! - `FArchive::SerializeIntPacked` (`0x01f37ba0`): 7 payload bits per byte shifted left by 1,
//!   with bit 0 as the continuation flag (`1` = more bytes follow, `0` = final byte).
//! - `UNetConnection::FlushNet` (`0x025f46b0`): every UDP packet ends with a single `1` bit
//!   followed by 0-padding to a byte boundary so receivers recover the exact bit length.
//! - `operator<<(FArchive&, FUniqueNetIdRepl&)` (`0x02613d50`): `i32` byte size (0 = invalid),
//!   followed when `> 0` by an `FString` carrying the SteamID64 decimal string.

use ue_archive::ArkStr;

/// 128-bit UE4 `FGuid` serialized as four little-endian `u32` words (`A, B, C, D`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Guid(pub [u32; 4]);

impl Guid {
    pub const ZERO: Guid = Guid([0, 0, 0, 0]);

    pub fn from_bytes(b: [u8; 16]) -> Self {
        Guid([
            u32::from_le_bytes(b[0..4].try_into().unwrap()),
            u32::from_le_bytes(b[4..8].try_into().unwrap()),
            u32::from_le_bytes(b[8..12].try_into().unwrap()),
            u32::from_le_bytes(b[12..16].try_into().unwrap()),
        ])
    }

    pub fn to_bytes(self) -> [u8; 16] {
        let mut out = [0u8; 16];
        for (i, w) in self.0.into_iter().enumerate() {
            out[i * 4..i * 4 + 4].copy_from_slice(&w.to_le_bytes());
        }
        out
    }

    /// Formats as ARK's 32 uppercase hex digits (used in `MOD<n>_s` A2S rules).
    pub fn to_ark_hex(self) -> String {
        format!("{:08X}{:08X}{:08X}{:08X}", self.0[0], self.0[1], self.0[2], self.0[3])
    }
}

/// Networked `FName`: either a hardcoded UE4 name index or a string + instance number.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum NetName {
    Hardcoded(u32),
    Dynamic { name: String, number: i32 },
}

/// Networked `FUniqueNetIdRepl` (typically a SteamID64 string like `"76561198000000000"`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct UniqueNetIdRepl(pub Option<String>);

impl UniqueNetIdRepl {
    pub fn steam(id: u64) -> Self {
        Self(Some(id.to_string()))
    }

    pub fn as_str(&self) -> Option<&str> {
        self.0.as_deref()
    }

    pub fn as_steam_id(&self) -> Option<u64> {
        self.0.as_deref()?.parse::<u64>().ok()
    }
}

/// 3D vector (`FVector`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Vec3 {
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

impl Vec3 {
    pub const ZERO: Vec3 = Vec3 { x: 0.0, y: 0.0, z: 0.0 };

    pub const fn new(x: f32, y: f32, z: f32) -> Self {
        Self { x, y, z }
    }

    pub fn dist_sq(self, other: Self) -> f32 {
        let dx = self.x - other.x;
        let dy = self.y - other.y;
        let dz = self.z - other.z;
        dx * dx + dy * dy + dz * dz
    }

    pub fn dot(self, other: Self) -> f32 {
        self.x * other.x + self.y * other.y + self.z * other.z
    }

    #[allow(clippy::should_implement_trait)]
    pub fn sub(self, other: Self) -> Self {
        Self::new(self.x - other.x, self.y - other.y, self.z - other.z)
    }

    pub fn len_sq(self) -> f32 {
        self.dot(self)
    }
}

/// Euler rotation in degrees (`FRotator`: Pitch, Yaw, Roll in `[0, 360)`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rotator {
    pub pitch: f32,
    pub yaw: f32,
    pub roll: f32,
}

impl Rotator {
    pub const ZERO: Rotator = Rotator { pitch: 0.0, yaw: 0.0, roll: 0.0 };

    pub const fn new(pitch: f32, yaw: f32, roll: f32) -> Self {
        Self { pitch, yaw, roll }
    }
}

/// UE 4.5 `UPackageMap::SerializeName` (`0x01f876f8`) hardcoded name table ceiling (`MAX_NETWORKED_HARDCODED_NAME = 0x19B`).
pub const MAX_NETWORKED_HARDCODED_NAME: u32 = 0x19B;

/// Replicated movement state (`FRepMovement`, verified against `FRepMovement::NetSerialize` `0x02d4e810`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RepMovement {
    pub simulated_physic_sleep: bool,
    pub rep_physics: bool,
    /// ARK custom flag (`+0x30 bit 2`): compress rotation to 8-bit yaw (+ optional 8-bit pitch).
    pub compressed_rotation: bool,
    /// ARK custom flag (`+0x30 bit 3`): when `compressed_rotation`, also serialize 8-bit pitch.
    pub compressed_rotation_pitch: bool,
    /// ARK custom flag (`+0x30 bit 4`): serialize `linear_velocity` with `<1, 20>` instead of `<1, 11>`.
    pub linear_velocity_hq: bool,
    pub location: Vec3,
    pub rotation: Rotator,
    pub linear_velocity: Vec3,
    pub angular_velocity: Vec3,
}

/// Precision for `FVector_NetQuantize*` packing (`WritePackedVector<Scale, MaxBits>`, `0x0264c9b0`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VectorQuantize {
    /// ARK `FVector_NetQuantizeLow` (`scale = 1`, `max_bits = 11`, verified at `0x02d4eaa2`).
    Low,
    /// Whole units (`scale = 1`, `max_bits = 20`, verified at `0x02d4e8e6`).
    Whole,
    /// 0.1 unit precision (`scale = 10`, `max_bits = 24`, verified at `0x0264c9b0`).
    Tenth,
    /// ARK `FVector_NetQuantize100`: `WritePackedVector<1000, 31>` (`0x02cc0fea` in
    /// `ShooterGameServer.pdb`, matching `ark-net/src/structs.rs`).
    Hundredth,
}

impl VectorQuantize {
    pub const fn scale(self) -> f32 {
        match self {
            Self::Low | Self::Whole => 1.0,
            Self::Tenth => 10.0,
            Self::Hundredth => 1000.0,
        }
    }

    pub const fn max_bits(self) -> u32 {
        match self {
            Self::Low => 11,
            Self::Whole => 20,
            Self::Tenth => 24,
            Self::Hundredth => 31,
        }
    }
}

/// UE 4.5 LSB-first bitstream writer (`FBitWriter`).
#[derive(Clone, Debug, Default)]
pub struct BitWriter {
    buf: Vec<u8>,
    num_bits: usize,
}

impl BitWriter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_bit_capacity(bits: usize) -> Self {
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

    /// Stock `FBitWriter::Reset`
    pub fn reset(&mut self) {
        self.buf.clear();
        self.num_bits = 0;
    }

    /// Writes a single bit in LSB-first order (`FBitWriter::WriteBit`).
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

    /// Writes `count` bits from `src` starting at bit 0 of `src[0]` (`FBitWriter::SerializeBits`).
    pub fn write_bits(&mut self, src: &[u8], count: usize) {
        if count == 0 {
            return;
        }
        if (self.num_bits & 7) == 0 && (count & 7) == 0 {
            let nbytes = count >> 3;
            self.buf.extend_from_slice(&src[..nbytes]);
            self.num_bits += count;
            return;
        }
        for i in 0..count {
            let b = (src[i >> 3] >> (i & 7)) & 1 != 0;
            self.write_bit(b);
        }
    }

    /// Writes raw bytes bit-aligned at the current bit cursor (`FBitWriter::Serialize`).
    pub fn write_bytes(&mut self, bytes: &[u8]) {
        self.write_bits(bytes, bytes.len() * 8);
    }

    /// Writes another `BitWriter`'s exact bit payload.
    pub fn write_bitwriter(&mut self, other: &BitWriter) {
        self.write_bits(other.as_bytes(), other.num_bits());
    }

    /// Writes `value` in `[0, max)` using UE4's exact `FBitWriter::WriteIntWrapped` (`0x01f3b130`).
    pub fn write_int_wrapped(&mut self, value: u32, max: u32) {
        if max <= 1 {
            return;
        }
        let mut mask = 1u32;
        let mut new_val = 0u32;
        while new_val.saturating_add(mask) < max && mask != 0 {
            if (value & mask) != 0 {
                self.write_bit(true);
                new_val += mask;
            } else {
                self.write_bit(false);
            }
            mask = mask.wrapping_shl(1);
        }
    }

    /// Writes `u32` in UE4's `FArchive::SerializeIntPacked` format (`0x01f37ba0`):
    /// 7 payload bits shifted left by 1, bit 0 = continuation flag.
    pub fn write_int_packed(&mut self, mut value: u32) {
        loop {
            let mut next = ((value & 0x7f) as u8) << 1;
            value >>= 7;
            if value != 0 {
                next |= 1;
            }
            self.write_u8(next);
            if value == 0 {
                break;
            }
        }
    }

    /// Writes `value` in `bits` LSB-first bits (up to 64).
    pub fn write_u64_bits(&mut self, value: u64, bits: usize) {
        debug_assert!(bits <= 64);
        let bytes = value.to_le_bytes();
        self.write_bits(&bytes, bits);
    }

    pub fn write_u8(&mut self, v: u8) {
        self.write_bytes(&[v]);
    }

    pub fn write_i8(&mut self, v: i8) {
        self.write_bytes(&v.to_le_bytes());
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

    pub fn write_guid(&mut self, g: Guid) {
        self.write_bytes(&g.to_bytes());
    }

    /// Writes an `ArkStr` in UE 4.5 `FString` format (`i32` signed length + NUL-terminated chars).
    pub fn write_ark_str(&mut self, s: &ArkStr) {
        match s {
            ArkStr::Empty => self.write_i32(0),
            ArkStr::Narrow(b) => {
                self.write_i32(b.len() as i32);
                self.write_bytes(b);
            }
            ArkStr::Wide(u) => {
                self.write_i32(-(u.len() as i32));
                for &c in u {
                    self.write_u16(c);
                }
            }
        }
    }

    /// Writes a UTF-8 `&str` as a UE 4.5 `FString`.
    pub fn write_fstring(&mut self, s: &str) {
        self.write_ark_str(&ArkStr::new(s));
    }

    /// Writes a UE 4.5 networked `FName` (`UPackageMap::SerializeName`, `0x01f876b0`).
    pub fn write_net_name(&mut self, name: &NetName) {
        match name {
            NetName::Hardcoded(idx) => {
                self.write_bit(true);
                self.write_int_wrapped(*idx, MAX_NETWORKED_HARDCODED_NAME);
            }
            NetName::Dynamic { name, number } => {
                self.write_bit(false);
                self.write_fstring(name);
                self.write_i32(*number);
            }
        }
    }

    /// Writes `FUniqueNetIdRepl` matching `0x02613d50`: `i32` size (0 when empty, else string byte count)
    /// followed by `FString`.
    pub fn write_unique_net_id(&mut self, id: &UniqueNetIdRepl) {
        match &id.0 {
            None => self.write_i32(0),
            Some(s) if s.is_empty() => self.write_i32(0),
            Some(s) => {
                // `FUniqueNetIdSteam::GetSize()` returns 8 (sizeof(uint64)), then serializes `ToString()`.
                self.write_i32(8);
                self.write_fstring(s);
            }
        }
    }

    /// Writes an uncompressed `FVector` (3x `f32`).
    pub fn write_vec3(&mut self, v: Vec3) {
        self.write_f32(v.x);
        self.write_f32(v.y);
        self.write_f32(v.z);
    }

    /// Writes a UE 4.5 `WritePackedVector<ScaleFactor, MaxBitsPerComponent>` (`0x0264c9b0`):
    /// - `bits = clamp(floor_log2(max(|x|, |y|, |z|)) + 1, 1, max_bits)` (with 0 -> 1)
    /// - `WriteIntWrapped(bits - 1, max_bits)`
    /// - `bias = 1 << bits`, `max_val = 1 << (bits + 1)`
    /// - Each component clamped to `[0, max_val - 1]` and written with `WriteIntWrapped(val, max_val)`.
    pub fn write_packed_vec3(&mut self, v: Vec3, q: VectorQuantize) {
        let scale = q.scale();
        let max_bits = q.max_bits();
        let (x, y, z) = if v.x.is_finite() && v.y.is_finite() && v.z.is_finite() {
            (v.x, v.y, v.z)
        } else {
            (0.0, 0.0, 0.0)
        };
        let sx = (x * scale).round() as i64;
        let sy = (y * scale).round() as i64;
        let sz = (z * scale).round() as i64;

        let max_abs = sx.unsigned_abs().max(sy.unsigned_abs()).max(sz.unsigned_abs());
        let needed_bits: u32 = if max_abs == 0 {
            1
        } else {
            (64 - max_abs.leading_zeros()).clamp(1, max_bits)
        };
        let bits = needed_bits.clamp(1, max_bits.min(30));
        self.write_int_wrapped(bits - 1, max_bits);

        let bias = 1i64 << bits;
        let max_val = 1u64 << (bits + 1);
        let max_u32 = 1u32.wrapping_shl(bits + 1);
        for comp in [sx, sy, sz] {
            let shifted = comp + bias;
            let clamped = if shifted < 0 {
                0u32
            } else if (shifted as u64) >= max_val {
                max_u32.saturating_sub(1)
            } else {
                shifted as u32
            };
            self.write_int_wrapped(clamped, max_u32);
        }
    }

    /// Writes `FVector_NetQuantizeNormal` (`SerializeFixedVector<1, 16>`, `0x2d4eb90`):
    /// each component in `[-1, 1]` quantized to 16 bits via `WriteIntWrapped(val, 0x10000)`.
    pub fn write_normal_vec3(&mut self, v: Vec3) {
        for c in [v.x, v.y, v.z] {
            let clamped = c.clamp(-1.0, 1.0);
            let q = ((clamped * 32767.0).round() as i32 + 32768).clamp(0, 65535) as u32;
            self.write_int_wrapped(q, 0x10000);
        }
    }

    /// Writes `FRotator::NetSerialize`: `short_precision = false` uses 8-bit axes (`CompressAxisToByte`),
    /// `short_precision = true` uses 16-bit axes (`CompressAxisToShort`).
    pub fn write_rotator_net(&mut self, r: Rotator, short_precision: bool) {
        let axes = [r.pitch, r.yaw, r.roll];
        if short_precision {
            let enc = axes.map(compress_axis_to_short);
            for v in enc {
                let nz = v != 0;
                self.write_bit(nz);
                if nz {
                    self.write_u16(v);
                }
            }
        } else {
            let enc = axes.map(compress_axis_to_byte);
            for v in enc {
                let nz = v != 0;
                self.write_bit(nz);
                if nz {
                    self.write_u8(v);
                }
            }
        }
    }

    /// Writes ARK's `FRepMovement::NetSerialize` (`0x02d4e810`):
    /// - `bRepCompressedRotation` (1 bit)
    /// - If `!bRepCompressedRotation`: `bSimulatedPhysicSleep` (1 bit), `bRepPhysics` (1 bit)
    ///   Else: `bRepCompressedRotationPitch` (1 bit)
    /// - `Location`: `WritePackedVector<1, 20>`
    /// - `Rotation`: `FRotator::SerializeCompressedShort` if `!bRepCompressedRotation`, else
    ///   8-bit signed yaw (+ optional 8-bit signed pitch)
    /// - `bRepLinearVelocityHQ` (1 bit)
    /// - `LinearVelocity`: `WritePackedVector<1, 20>` if HQ else `WritePackedVector<1, 11>`
    /// - If `!bRepCompressedRotation && bRepPhysics`: `AngularVelocity` (`WritePackedVector<1, 20>`)
    pub fn write_rep_movement(&mut self, m: &RepMovement) {
        self.write_bit(m.compressed_rotation);
        let rep_physics = if !m.compressed_rotation {
            self.write_bit(m.simulated_physic_sleep);
            self.write_bit(m.rep_physics);
            m.rep_physics
        } else {
            self.write_bit(m.compressed_rotation_pitch);
            false
        };
        self.write_packed_vec3(m.location, VectorQuantize::Whole);
        if !m.compressed_rotation {
            self.write_rotator_net(m.rotation, true);
        } else {
            self.write_i8(compress_signed_angle_byte(m.rotation.yaw));
            if m.compressed_rotation_pitch {
                self.write_i8(compress_signed_angle_byte(m.rotation.pitch));
            }
        }
        self.write_bit(m.linear_velocity_hq);
        let vel_q = if m.linear_velocity_hq { VectorQuantize::Whole } else { VectorQuantize::Low };
        self.write_packed_vec3(m.linear_velocity, vel_q);
        if rep_physics {
            self.write_packed_vec3(m.angular_velocity, VectorQuantize::Whole);
        }
    }

    /// Appends UE4's packet-terminating `1` bit (`UNetConnection::FlushNet` `0x025f46b0`)
    /// and returns the zero-padded UDP datagram bytes.
    pub fn finish_packet(mut self) -> Vec<u8> {
        self.write_bit(true);
        self.buf
    }
}

/// UE 4.5 LSB-first bitstream reader (`FBitReader`).
#[derive(Clone, Debug)]
pub struct BitReader<'a> {
    buf: &'a [u8],
    num_bits: usize,
    pos: usize,
}

impl<'a> BitReader<'a> {
    pub fn new(buf: &'a [u8], num_bits: usize) -> Result<Self, String> {
        if num_bits > buf.len().saturating_mul(8) {
            return Err(format!("BitReader num_bits {num_bits} exceeds buffer ({} bytes)", buf.len()));
        }
        Ok(Self { buf, num_bits, pos: 0 })
    }

    /// Parses a raw UDP datagram by stripping UE4's trailing `1` termination bit (`UNetConnection::ReceivedRawPacket`).
    pub fn from_packet_bytes(buf: &'a [u8]) -> Result<Self, String> {
        let Some(&last) = buf.last() else {
            return Err("empty UDP packet".into());
        };
        if last == 0 {
            return Err("UDP packet missing trailing termination 1-bit".into());
        }
        // Highest set bit in the final byte is the termination marker.
        let top_bit = 7 - last.leading_zeros() as usize;
        let num_bits = (buf.len() - 1) * 8 + top_bit;
        Ok(Self { buf, num_bits, pos: 0 })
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

    /// Stock `FBitReader::AtEnd`
    pub fn at_end(&self) -> bool {
        self.pos >= self.num_bits
    }

    /// Reads a single LSB-first bit.
    /// Stock `FBitReader::ReadBit`
    #[inline]
    pub fn read_bit(&mut self) -> Result<bool, String> {
        if self.pos >= self.num_bits {
            return Err(format!("bitstream EOF at bit {}/{}", self.pos, self.num_bits));
        }
        let b = (self.buf[self.pos >> 3] >> (self.pos & 7)) & 1 != 0;
        self.pos += 1;
        Ok(b)
    }

    /// Reads `count` bits into a fresh byte vector (LSB-first, trailing bits zeroed).
    pub fn read_bits(&mut self, count: usize) -> Result<Vec<u8>, String> {
        if count > self.bits_left() {
            return Err(format!("read_bits({count}) exceeds {} bits left", self.bits_left()));
        }
        let mut out = vec![0u8; count.div_ceil(8)];
        if (self.pos & 7) == 0 && (count & 7) == 0 {
            let start = self.pos >> 3;
            let nbytes = count >> 3;
            out[..nbytes].copy_from_slice(&self.buf[start..start + nbytes]);
            self.pos += count;
            return Ok(out);
        }
        for i in 0..count {
            if self.read_bit()? {
                out[i >> 3] |= 1u8 << (i & 7);
            }
        }
        Ok(out)
    }

    /// Reads `n` bytes bit-aligned at the current cursor.
    pub fn read_bytes(&mut self, n: usize) -> Result<Vec<u8>, String> {
        self.read_bits(n.checked_mul(8).ok_or("byte count overflow")?)
    }

    fn read_array<const N: usize>(&mut self) -> Result<[u8; N], String> {
        let v = self.read_bytes(N)?;
        Ok(v.try_into().expect("length checked"))
    }

    /// Reads a variable-width integer in `[0, max)` (`FBitReader::ReadInt`).
    pub fn read_int_wrapped(&mut self, max: u32) -> Result<u32, String> {
        if max <= 1 {
            return Ok(0);
        }
        let mut value = 0u32;
        let mut mask = 1u32;
        while value.saturating_add(mask) < max && mask != 0 {
            if self.read_bit()? {
                value += mask;
            }
            mask = mask.wrapping_shl(1);
        }
        Ok(value)
    }

    /// Reads a UE4 packed `u32` (`FArchive::SerializeIntPacked`, `0x01f37ba0`).
    pub fn read_int_packed(&mut self) -> Result<u32, String> {
        let mut value = 0u32;
        for cnt in 0..5u32 {
            let b = self.read_u8()?;
            let more = (b & 1) != 0;
            let part = u32::from(b >> 1);
            let shift = cnt * 7;
            if shift < 32 {
                value = value.wrapping_add(part.wrapping_shl(shift));
            }
            if !more {
                return Ok(value);
            }
        }
        Err("packed int exceeded 5 bytes".into())
    }

    pub fn read_u64_bits(&mut self, bits: usize) -> Result<u64, String> {
        if bits > 64 {
            return Err(format!("read_u64_bits({bits}) > 64"));
        }
        let bytes = self.read_bits(bits)?;
        let mut raw = [0u8; 8];
        raw[..bytes.len()].copy_from_slice(&bytes);
        Ok(u64::from_le_bytes(raw))
    }

    pub fn read_u8(&mut self) -> Result<u8, String> {
        Ok(self.read_array::<1>()?[0])
    }

    pub fn read_i8(&mut self) -> Result<i8, String> {
        Ok(i8::from_le_bytes(self.read_array()?))
    }

    pub fn read_u16(&mut self) -> Result<u16, String> {
        Ok(u16::from_le_bytes(self.read_array()?))
    }

    pub fn read_i16(&mut self) -> Result<i16, String> {
        Ok(i16::from_le_bytes(self.read_array()?))
    }

    pub fn read_u32(&mut self) -> Result<u32, String> {
        Ok(u32::from_le_bytes(self.read_array()?))
    }

    pub fn read_i32(&mut self) -> Result<i32, String> {
        Ok(i32::from_le_bytes(self.read_array()?))
    }

    pub fn read_u64(&mut self) -> Result<u64, String> {
        Ok(u64::from_le_bytes(self.read_array()?))
    }

    pub fn read_i64(&mut self) -> Result<i64, String> {
        Ok(i64::from_le_bytes(self.read_array()?))
    }

    pub fn read_f32(&mut self) -> Result<f32, String> {
        Ok(f32::from_le_bytes(self.read_array()?))
    }

    pub fn read_f64(&mut self) -> Result<f64, String> {
        Ok(f64::from_le_bytes(self.read_array()?))
    }

    pub fn read_guid(&mut self) -> Result<Guid, String> {
        Ok(Guid::from_bytes(self.read_array()?))
    }

    pub fn read_ark_str(&mut self) -> Result<ArkStr, String> {
        let n = self.read_i32()?;
        if n == 0 {
            return Ok(ArkStr::Empty);
        }
        if n > 0 {
            let len = n as usize;
            if len > 65536 {
                return Err(format!("FString narrow length {len} exceeds cap"));
            }
            return Ok(ArkStr::Narrow(self.read_bytes(len)?));
        }
        let units = n.checked_neg().and_then(|u| usize::try_from(u).ok()).ok_or("invalid wide FString length")?;
        if units > 65536 {
            return Err(format!("FString wide length {units} exceeds cap"));
        }
        let raw = self.read_bytes(units * 2)?;
        Ok(ArkStr::Wide(raw.as_chunks::<2>().0.iter().map(|&c| u16::from_le_bytes(c)).collect()))
    }

    pub fn read_fstring(&mut self) -> Result<String, String> {
        Ok(self.read_ark_str()?.to_string_lossy())
    }

    pub fn read_net_name(&mut self) -> Result<NetName, String> {
        if self.read_bit()? {
            Ok(NetName::Hardcoded(self.read_int_wrapped(MAX_NETWORKED_HARDCODED_NAME)?))
        } else {
            let name = self.read_fstring()?;
            let number = self.read_i32()?;
            Ok(NetName::Dynamic { name, number })
        }
    }

    pub fn read_unique_net_id(&mut self) -> Result<UniqueNetIdRepl, String> {
        let size = self.read_i32()?;
        if size <= 0 {
            return Ok(UniqueNetIdRepl(None));
        }
        let s = self.read_fstring()?;
        Ok(UniqueNetIdRepl(Some(s)))
    }

    pub fn read_vec3(&mut self) -> Result<Vec3, String> {
        Ok(Vec3 { x: self.read_f32()?, y: self.read_f32()?, z: self.read_f32()? })
    }

    pub fn read_packed_vec3(&mut self, q: VectorQuantize) -> Result<Vec3, String> {
        let max_bits = q.max_bits();
        let raw_bits = self.read_int_wrapped(max_bits)?;
        let bits = raw_bits + 1;
        if bits > max_bits {
            return Err(format!("packed vector bits {bits} exceeds max {max_bits}"));
        }
        let max_val = 1u32.wrapping_shl(raw_bits + 2);
        let bias = 1i64 << bits.min(30);
        let scale = q.scale();
        let ux = i64::from(self.read_int_wrapped(max_val)?);
        let uy = i64::from(self.read_int_wrapped(max_val)?);
        let uz = i64::from(self.read_int_wrapped(max_val)?);
        Ok(Vec3 {
            x: (ux - bias) as f32 / scale,
            y: (uy - bias) as f32 / scale,
            z: (uz - bias) as f32 / scale,
        })
    }

    pub fn read_normal_vec3(&mut self) -> Result<Vec3, String> {
        let x = (self.read_int_wrapped(0x10000)? as i32 - 32768) as f32 / 32767.0;
        let y = (self.read_int_wrapped(0x10000)? as i32 - 32768) as f32 / 32767.0;
        let z = (self.read_int_wrapped(0x10000)? as i32 - 32768) as f32 / 32767.0;
        Ok(Vec3 { x, y, z })
    }

    pub fn read_rotator_net(&mut self, short_precision: bool) -> Result<Rotator, String> {
        let mut axes = [0.0f32; 3];
        if short_precision {
            for a in &mut axes {
                if self.read_bit()? {
                    *a = decompress_axis_from_short(self.read_u16()?);
                }
            }
        } else {
            for a in &mut axes {
                if self.read_bit()? {
                    *a = decompress_axis_from_byte(self.read_u8()?);
                }
            }
        }
        Ok(Rotator { pitch: axes[0], yaw: axes[1], roll: axes[2] })
    }

    pub fn read_rep_movement(&mut self) -> Result<RepMovement, String> {
        let compressed_rotation = self.read_bit()?;
        let (simulated_physic_sleep, rep_physics, compressed_rotation_pitch) = if !compressed_rotation {
            (self.read_bit()?, self.read_bit()?, false)
        } else {
            (false, false, self.read_bit()?)
        };
        let location = self.read_packed_vec3(VectorQuantize::Whole)?;
        let rotation = if !compressed_rotation {
            self.read_rotator_net(true)?
        } else {
            let yaw = decompress_signed_angle_byte(self.read_i8()?);
            let pitch = if compressed_rotation_pitch {
                decompress_signed_angle_byte(self.read_i8()?)
            } else {
                0.0
            };
            Rotator::new(pitch, yaw, 0.0)
        };
        let linear_velocity_hq = self.read_bit()?;
        let vel_q = if linear_velocity_hq { VectorQuantize::Whole } else { VectorQuantize::Low };
        let linear_velocity = self.read_packed_vec3(vel_q)?;
        let angular_velocity = if rep_physics {
            self.read_packed_vec3(VectorQuantize::Whole)?
        } else {
            Vec3::ZERO
        };
        Ok(RepMovement {
            simulated_physic_sleep,
            rep_physics,
            compressed_rotation,
            compressed_rotation_pitch,
            linear_velocity_hq,
            location,
            rotation,
            linear_velocity,
            angular_velocity,
        })
    }
}

/// UE4 `FRotator::CompressAxisToByte`: maps degrees into `[0, 255]`.
pub fn compress_axis_to_byte(angle: f32) -> u8 {
    (((angle * 256.0 / 360.0).floor() as i32) & 0xff) as u8
}

/// UE4 `FRotator::DecompressAxisFromByte`.
pub fn decompress_axis_from_byte(byte: u8) -> f32 {
    (byte as f32) * (360.0 / 256.0)
}

/// UE4 `FRotator::CompressAxisToShort`: maps degrees into `[0, 65535]`.
pub fn compress_axis_to_short(angle: f32) -> u16 {
    (((angle * 65536.0 / 360.0).floor() as i32) & 0xffff) as u16
}

/// UE4 `FRotator::DecompressAxisFromShort`.
pub fn decompress_axis_from_short(short: u16) -> f32 {
    (short as f32) * (360.0 / 65536.0)
}

/// ARK `FRepMovement` 8-bit signed angle compression (`[-180, 180] -> [-127, 127]`, `0x02d4e95a`).
pub fn compress_signed_angle_byte(angle: f32) -> i8 {
    let mut a = angle % 360.0;
    if a < 0.0 {
        a += 360.0;
    }
    if a > 180.0 {
        a -= 360.0;
    }
    ((a / 180.0) * 127.0).trunc().clamp(-127.0, 127.0) as i8
}

/// ARK `FRepMovement` 8-bit signed angle decompression (`[-127, 127] -> [-180, 180]`, `0x02d4e988`).
pub fn decompress_signed_angle_byte(b: i8) -> f32 {
    (f32::from(b) / 127.0) * 180.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrapped_int_matches_ue4_variable_bit_rule() {
        // For max = 0x2800 (10240), values >= 2048 save a bit on the MSB when new_val + mask >= max.
        let mut w = BitWriter::new();
        let cases = [(0u32, 8u32), (7, 8), (0, 0x2800), (1, 0x2800), (2047, 0x2800), (10239, 0x2800), (16383, 0x4000)];
        for &(val, max) in &cases {
            w.write_int_wrapped(val, max);
        }
        let mut r = BitReader::new(w.as_bytes(), w.num_bits()).unwrap();
        for &(val, max) in &cases {
            assert_eq!(r.read_int_wrapped(max).unwrap(), val);
        }
        assert!(r.at_end());
    }

    #[test]
    fn packed_int_uses_bit0_continuation() {
        let mut w = BitWriter::new();
        w.write_int_packed(0);
        w.write_int_packed(127);
        w.write_int_packed(128);
        w.write_int_packed(0x0012_3456);
        w.write_int_packed(u32::MAX);
        // Verify exact first bytes: 0 -> 0x00, 127 -> 0xFE, 128 -> [0x01, 0x02].
        assert_eq!(&w.as_bytes()[..4], &[0x00, 0xFE, 0x01, 0x02]);
        let mut r = BitReader::new(w.as_bytes(), w.num_bits()).unwrap();
        assert_eq!(r.read_int_packed().unwrap(), 0);
        assert_eq!(r.read_int_packed().unwrap(), 127);
        assert_eq!(r.read_int_packed().unwrap(), 128);
        assert_eq!(r.read_int_packed().unwrap(), 0x0012_3456);
        assert_eq!(r.read_int_packed().unwrap(), u32::MAX);
        assert!(r.at_end());
    }

    #[test]
    fn packet_termination_bit_recovers_exact_bit_length() {
        for nbits in 0..32usize {
            let mut w = BitWriter::new();
            for i in 0..nbits {
                w.write_bit((i % 3) == 0);
            }
            let raw = w.finish_packet();
            let mut r = BitReader::from_packet_bytes(&raw).unwrap();
            assert_eq!(r.num_bits(), nbits);
            for i in 0..nbits {
                assert_eq!(r.read_bit().unwrap(), (i % 3) == 0);
            }
            assert!(r.at_end());
        }
    }

    #[test]
    fn quantized_vectors_rotators_strings_and_repmovement_round_trip() {
        let mut w = BitWriter::new();
        w.write_bit(true); // test unaligned bit cursor!
        w.write_fstring("TheIsland");
        w.write_fstring("Brontë");
        w.write_net_name(&NetName::Hardcoded(42));
        w.write_net_name(&NetName::Dynamic { name: "Dodo_Character_BP_C".into(), number: 3 });
        w.write_unique_net_id(&UniqueNetIdRepl::steam(76561198000000042));
        w.write_unique_net_id(&UniqueNetIdRepl(None));
        w.write_packed_vec3(Vec3::new(1234.0, -5678.0, 90.0), VectorQuantize::Whole);
        w.write_packed_vec3(Vec3::new(12.3, -45.6, 78.9), VectorQuantize::Tenth);
        w.write_packed_vec3(Vec3::new(1.23, -4.56, 7.89), VectorQuantize::Hundredth);
        w.write_normal_vec3(Vec3::new(0.0, 1.0, -0.5));
        let mov = RepMovement {
            simulated_physic_sleep: false,
            rep_physics: true,
            compressed_rotation: false,
            compressed_rotation_pitch: false,
            linear_velocity_hq: false,
            location: Vec3::new(-40000.0, 12500.0, 820.0),
            rotation: Rotator::new(0.0, 90.0, 0.0),
            linear_velocity: Vec3::new(150.0, -25.0, 0.0),
            angular_velocity: Vec3::new(0.0, 5.0, 0.0),
        };
        w.write_rep_movement(&mov);
        let mov_cmp = RepMovement {
            compressed_rotation: true,
            compressed_rotation_pitch: true,
            linear_velocity_hq: true,
            location: Vec3::new(100.0, -200.0, 50.0),
            rotation: Rotator::new(45.0, -90.0, 0.0),
            linear_velocity: Vec3::new(500.0, 0.0, -10.0),
            ..Default::default()
        };
        w.write_rep_movement(&mov_cmp);

        let mut r = BitReader::new(w.as_bytes(), w.num_bits()).unwrap();
        assert!(r.read_bit().unwrap());
        assert_eq!(r.read_fstring().unwrap(), "TheIsland");
        assert_eq!(r.read_fstring().unwrap(), "Brontë");
        assert_eq!(r.read_net_name().unwrap(), NetName::Hardcoded(42));
        assert_eq!(
            r.read_net_name().unwrap(),
            NetName::Dynamic { name: "Dodo_Character_BP_C".into(), number: 3 }
        );
        assert_eq!(r.read_unique_net_id().unwrap().as_steam_id(), Some(76561198000000042));
        assert_eq!(r.read_unique_net_id().unwrap().as_steam_id(), None);
        assert_eq!(r.read_packed_vec3(VectorQuantize::Whole).unwrap(), Vec3::new(1234.0, -5678.0, 90.0));
        let v10 = r.read_packed_vec3(VectorQuantize::Tenth).unwrap();
        assert!((v10.x - 12.3).abs() < 0.05 && (v10.y + 45.6).abs() < 0.05 && (v10.z - 78.9).abs() < 0.05);
        let v100 = r.read_packed_vec3(VectorQuantize::Hundredth).unwrap();
        assert!((v100.x - 1.23).abs() < 0.01 && (v100.y + 4.56).abs() < 0.01 && (v100.z - 7.89).abs() < 0.01);
        let vn = r.read_normal_vec3().unwrap();
        assert!((vn.y - 1.0).abs() < 0.001 && (vn.z + 0.5).abs() < 0.001);
        let got_mov = r.read_rep_movement().unwrap();
        assert_eq!(got_mov.location, mov.location);
        assert_eq!(got_mov.linear_velocity, mov.linear_velocity);
        assert_eq!(got_mov.angular_velocity, mov.angular_velocity);
        assert!((got_mov.rotation.yaw - 90.0).abs() < 0.02);
        let got_cmp = r.read_rep_movement().unwrap();
        assert!(got_cmp.compressed_rotation && got_cmp.compressed_rotation_pitch && got_cmp.linear_velocity_hq);
        assert_eq!(got_cmp.location, mov_cmp.location);
        assert_eq!(got_cmp.linear_velocity, mov_cmp.linear_velocity);
        assert!((got_cmp.rotation.yaw + 90.0).abs() < 2.0);
        assert!((got_cmp.rotation.pitch - 45.0).abs() < 2.0);
        assert!(r.at_end());
    }
}
