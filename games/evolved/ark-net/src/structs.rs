//! Struct values with a native `NetSerialize`: the server has 21 (`UScriptStruct::TCppStructOps<T>::
//! NetSerialize` in ShooterGameServer.pdb), named here as the layout dump names them (no `F`). Each
//! reader follows its disassembly; a struct with no reader yet stops the payload there (raw).
//! - `Vector` (`FVector::NetSerialize` 0x1ef2ef0): X, Y, Z as 4 raw bytes each; `Vector2D` (0x1ef3010): X, Y.
//! - `Vector_NetQuantize` / `10` / `100` / `Low`: `ReadPackedVector<1,20>` / `<10,24>` / `<1000,31>`
//!   (ARK's scale) / `<1,11>`: `SerializeInt(bits, max bits)`, then each axis in
//!   `SerializeInt(.., 1 << (bits + 2))`, the shift in 32 bits by the count mod 32 as the exe does it.
//! - `Vector_NetQuantizeNormal` (`SerializeFixedVector<1,16>` 0x2d4eb90): each axis `SerializeInt(.., 0x10000)`.
//! - `Rotator` (`FRotator::SerializeCompressedShort`): per axis a bit, then a `u16` when set.
//! - `NetworkGUID`: 4 raw bytes.
use crate::bits::{Error, Result};
use crate::props::Tape;

pub fn read(t: &mut Tape, name: &str) -> Result<()> {
    match name {
        "Vector" => (0..3).try_for_each(|_| t.bytes(4).map(drop)),
        "Vector2D" => (0..2).try_for_each(|_| t.bytes(4).map(drop)),
        "Vector_NetQuantize" => packed_vector(t, 20),
        "Vector_NetQuantize10" => packed_vector(t, 24),
        "Vector_NetQuantize100" => packed_vector(t, 31),
        "Vector_NetQuantizeLow" => packed_vector(t, 11),
        "Vector_NetQuantizeNormal" => (0..3).try_for_each(|_| t.int(0x10000).map(drop)),
        "Rotator" => (0..3).try_for_each(|_| if t.bit()? { t.u16().map(drop) } else { Ok(()) }),
        "NetworkGUID" => t.bytes(4).map(drop),
        other => Err(Error(format!("no reader for struct {other}"))),
    }
}

fn packed_vector(t: &mut Tape, max_bits: u32) -> Result<()> {
    let bits = t.int(max_bits)?;
    let max = 1u32.wrapping_shl(bits + 2);
    (0..3).try_for_each(|_| t.int(max).map(drop))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bits::{Reader, Writer};
    use crate::props::write;

    #[test]
    fn packed_vectors_round_trip_and_a_30_bit_axis_wraps_like_the_exe() {
        let mut w = Writer::default();
        w.int(5, 24);
        [1u32, 100, 127].iter().for_each(|&d| w.int(d, 1 << 7));
        w.int(30, 31); // 1 << 32 in 32 bits is 1 << 0: SerializeInt(.., 1) reads nothing
        let mut t = Tape::new(Reader::of(&w.bits));
        read(&mut t, "Vector_NetQuantize10").unwrap();
        read(&mut t, "Vector_NetQuantize100").unwrap();
        assert!(t.r.at_end());
        let mut back = Writer::default();
        write(&mut back, &t.out);
        assert_eq!(back.bits, w.bits);
        assert!(read(&mut Tape::new(Reader::of(&w.bits)), "RepMovement").is_err());
    }
}
