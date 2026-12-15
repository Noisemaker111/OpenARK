//! Chunk decrypt + decompress + verify (SteamKit2 `DepotChunk.Process`).
//! Wire form: `AES-256-ECB(IV) || AES-256-CBC/PKCS7(body)`. The body is one of
//! VSZa (zstd), VZa (LZMA), a single-entry PK zip (deflate/stored), or raw bytes.
//! The result must match the manifest's length, SHA-1 (of plaintext; the chunk id)
//! and Adler-32 with seed 0.

use sha1::{Digest, Sha1};
use zeroize::Zeroize;

use crate::{Chunk, DepotKey, Error, Result};

/// Decrypt, decompress and verify one chunk fetched from the CDN.
pub fn decrypt_chunk(enc: &[u8], key: &DepotKey, chunk: &Chunk) -> Result<Vec<u8>> {
    let id = chunk.id_hex();
    if enc.len() != chunk.compressed_len as usize {
        return Err(Error::Verify(format!(
            "chunk {id}: ciphertext is {} B, manifest says {}",
            enc.len(),
            chunk.compressed_len
        )));
    }
    let mut body = key
        .symmetric_decrypt(enc)
        .map_err(|e| Error::Verify(format!("chunk {id}: {e}")))?;
    let expected = chunk.uncompressed_len as usize;
    let raw = decompress(&body, expected).map_err(|e| Error::Verify(format!("chunk {id}: {e}")));
    body.zeroize();
    let raw = raw?;
    if raw.len() != expected {
        return Err(Error::Verify(format!(
            "chunk {id}: plaintext is {} B, manifest says {expected}",
            raw.len()
        )));
    }
    let sha: [u8; 20] = Sha1::digest(&raw).into();
    if sha != chunk.id {
        return Err(Error::Verify(format!("chunk {id}: SHA-1 mismatch")));
    }
    let adler = steam_adler32(&raw);
    if adler != chunk.checksum {
        return Err(Error::Verify(format!(
            "chunk {id}: Adler-32 {adler:#010x} != {:#010x}",
            chunk.checksum
        )));
    }
    Ok(raw)
}

/// Inflates one RFC 1950 zlib stream (used by ARK Workshop `.z` 128 KiB blocks) and checks its length.
pub fn inflate_zlib(data: &[u8], expected_len: usize) -> Result<Vec<u8>> {
    let out = miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(data, expected_len)
        .map_err(|e| Error::Verify(format!("zlib inflate failed: {e:?}")))?;
    if out.len() != expected_len {
        return Err(Error::Verify(format!(
            "zlib inflated to {} B, expected {expected_len} B",
            out.len()
        )));
    }
    Ok(out)
}

/// Compresses bytes into an RFC 1950 zlib stream (for test fixtures).
pub fn deflate_zlib(data: &[u8]) -> Vec<u8> {
    miniz_oxide::deflate::compress_to_vec_zlib(data, 6)
}

/// Adler-32 with Steam's seed 0 (A and B both start at 0, unlike RFC 1950's A = 1).
pub fn steam_adler32(data: &[u8]) -> u32 {
    const MOD: u32 = 65_521;
    let (mut a, mut b) = (0u32, 0u32);
    // 5552 is the largest n with no u32 overflow before reduction (zlib's NMAX).
    for block in data.chunks(5552) {
        for &x in block {
            a += x as u32;
            b += a;
        }
        a %= MOD;
        b %= MOD;
    }
    (b << 16) | a
}

fn decompress(dec: &[u8], expected: usize) -> std::result::Result<Vec<u8>, String> {
    if dec.len() >= 23 && dec.starts_with(b"VSZa") {
        // VZstd: [0..8) header, [8..len-15) zstd frame, 15-byte footer.
        let mut frame = &dec[8..dec.len() - 15];
        let mut dec = ruzstd::decoding::StreamingDecoder::new(&mut frame).map_err(|e| format!("zstd header: {e}"))?;
        let mut out = Vec::with_capacity(expected);
        std::io::Read::read_to_end(&mut dec, &mut out).map_err(|e| format!("zstd: {e}"))?;
        return Ok(out);
    }
    if dec.len() >= 22 && dec.starts_with(b"VZa") {
        // VZip: [0..3) "VZa", [3..7) crc/timestamp, [7..12) LZMA props+dict,
        // [12..len-10) raw LZMA stream, [len-10..len-6) crc32, [len-6..len-2) u32 size, "zv".
        let n = dec.len();
        if &dec[n - 2..] != b"zv" {
            return Err("VZa footer missing".into());
        }
        let orig = u32::from_le_bytes([dec[n - 6], dec[n - 5], dec[n - 4], dec[n - 3]]) as usize;
        if orig != expected {
            return Err(format!("VZa size {orig} != {expected}"));
        }
        let mut stream = Vec::with_capacity(n - 15);
        stream.extend_from_slice(&dec[7..12]);
        stream.extend_from_slice(&dec[12..n - 10]);
        let opts = lzma_rs::decompress::Options {
            unpacked_size: lzma_rs::decompress::UnpackedSize::UseProvided(Some(orig as u64)),
            ..Default::default()
        };
        let mut out = Vec::with_capacity(expected);
        lzma_rs::lzma_decompress_with_options(&mut stream.as_slice(), &mut out, &opts)
            .map_err(|e| format!("lzma: {e}"))?;
        stream.zeroize();
        return Ok(out);
    }
    if dec.len() >= 30 && dec.starts_with(b"PK\x03\x04") {
        let u16le = |o: usize| u16::from_le_bytes([dec[o], dec[o + 1]]) as usize;
        let method = u16le(8);
        let comp_len = u32::from_le_bytes([dec[18], dec[19], dec[20], dec[21]]) as usize;
        let start = 30 + u16le(26) + u16le(28);
        let data = match comp_len {
            0 => dec.get(start..),
            n => dec.get(start..start + n),
        }
        .ok_or("zip entry out of bounds")?;
        return match method {
            0 => Ok(data.to_vec()),
            8 => miniz_oxide::inflate::decompress_to_vec_with_limit(data, expected)
                .map_err(|e| format!("deflate: {e:?}")),
            m => Err(format!("zip method {m} unsupported")),
        };
    }
    if dec.len() == expected {
        // Uncompressed chunk; SHA-1 + Adler-32 in the caller prove it is genuine.
        return Ok(dec.to_vec());
    }
    let magic: String = dec.iter().take(4).map(|b| format!("{b:02x}")).collect();
    Err(format!(
        "unknown body magic {magic} ({} B, expected {expected})",
        dec.len()
    ))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) const KEY: [u8; 32] = [0x5A; 32];

    pub(crate) fn plain() -> Vec<u8> {
        (0..300_000u32).map(|i| ((i * 7 + (i >> 9)) & 0xFF) as u8).collect()
    }

    pub(crate) fn vsza(raw: &[u8]) -> Vec<u8> {
        let frame = ruzstd::encoding::compress_to_vec(raw, ruzstd::encoding::CompressionLevel::Fastest);
        [b"VSZa".as_slice(), &[0; 4], &frame, &[0; 15]].concat()
    }

    fn vza(raw: &[u8]) -> Vec<u8> {
        let opts = lzma_rs::compress::Options {
            unpacked_size: lzma_rs::compress::UnpackedSize::SkipWritingToHeader,
        };
        let mut lz = Vec::new();
        lzma_rs::lzma_compress_with_options(&mut &raw[..], &mut lz, &opts).unwrap();
        // lz = props(1) + dict(4) + stream.
        [
            b"VZa".as_slice(),
            &[0; 4],
            &lz[..5],
            &lz[5..],
            &[0; 4],
            &(raw.len() as u32).to_le_bytes(),
            b"zv",
        ]
        .concat()
    }

    fn zip(raw: &[u8]) -> Vec<u8> {
        let data = miniz_oxide::deflate::compress_to_vec(raw, 6);
        let mut h = vec![0u8; 30];
        h[..4].copy_from_slice(b"PK\x03\x04");
        h[8..10].copy_from_slice(&8u16.to_le_bytes());
        h[18..22].copy_from_slice(&(data.len() as u32).to_le_bytes());
        h[22..26].copy_from_slice(&(raw.len() as u32).to_le_bytes());
        [h, data].concat()
    }

    /// Encrypt a framed body the SteamPipe way and describe it as a manifest chunk.
    pub(crate) fn make(raw: &[u8], framed: &[u8], offset: u64) -> (Vec<u8>, Chunk) {
        let enc = DepotKey::from_bytes(KEY).symmetric_encrypt(framed, [0x11; 16]);
        let chunk = Chunk {
            id: Sha1::digest(raw).into(),
            checksum: steam_adler32(raw),
            offset,
            compressed_len: enc.len() as u32,
            uncompressed_len: raw.len() as u32,
        };
        (enc, chunk)
    }

    #[test]
    fn all_four_codecs_round_trip() {
        let raw = plain();
        let key = DepotKey::from_bytes(KEY);
        for (name, framed) in [
            ("zstd", vsza(&raw)),
            ("lzma", vza(&raw)),
            ("zip", zip(&raw)),
            ("raw", raw.clone()),
        ] {
            let (enc, chunk) = make(&raw, &framed, 0);
            assert_eq!(decrypt_chunk(&enc, &key, &chunk).unwrap(), raw, "{name}");
        }
    }

    #[test]
    fn wrong_key_tamper_and_bad_checksums_rejected() {
        let raw = plain();
        let key = DepotKey::from_bytes(KEY);
        let (enc, chunk) = make(&raw, &vsza(&raw), 0);
        assert!(matches!(
            decrypt_chunk(&enc, &DepotKey::from_bytes([1; 32]), &chunk),
            Err(Error::Verify(_))
        ));

        // Tamper a raw chunk mid-body: padding survives, SHA-1 catches it.
        let (mut enc_raw, chunk_raw) = make(&raw, &raw, 0);
        enc_raw[4000] ^= 1;
        let e = decrypt_chunk(&enc_raw, &key, &chunk_raw).unwrap_err().to_string();
        assert!(e.contains("SHA-1"), "{e}");

        let bad_adler = Chunk {
            checksum: chunk.checksum ^ 1,
            ..chunk.clone()
        };
        let e = decrypt_chunk(&enc, &key, &bad_adler).unwrap_err().to_string();
        assert!(e.contains("Adler-32"), "{e}");

        let bad_sha = Chunk {
            id: [0; 20],
            ..chunk.clone()
        };
        assert!(
            decrypt_chunk(&enc, &key, &bad_sha)
                .unwrap_err()
                .to_string()
                .contains("SHA-1")
        );

        let bad_len = Chunk {
            uncompressed_len: chunk.uncompressed_len + 1,
            ..chunk.clone()
        };
        assert!(decrypt_chunk(&enc, &key, &bad_len).is_err());
        assert!(decrypt_chunk(&enc[..enc.len() - 16], &key, &chunk).is_err());
    }

    #[test]
    fn adler_uses_zero_seed() {
        // RFC Adler-32("Wikipedia") = 0x11E60398; seed 0 drops 1 from A and len (9) from B.
        assert_eq!(steam_adler32(b"Wikipedia"), 0x11DD_0397);
        assert_eq!(steam_adler32(&[]), 0);
        // Long input crosses the NMAX reduction boundary.
        let big = vec![0xFFu8; 100_000];
        let (mut a, mut b) = (0u64, 0u64);
        for &x in &big {
            a = (a + x as u64) % 65_521;
            b = (b + a) % 65_521;
        }
        assert_eq!(steam_adler32(&big), ((b << 16) | a) as u32);
    }
}
