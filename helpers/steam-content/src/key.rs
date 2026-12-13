//! Depot key holder and SteamKit2's "symmetric decrypt":
//! `AES-256-ECB(IV, 16 B) || AES-256-CBC/PKCS7(body, IV)`.
//! Used for both chunk bodies and encrypted manifest filenames.

use aes::Aes256;
use aes::cipher::{BlockDecrypt, KeyInit, generic_array::GenericArray};
use zeroize::{Zeroize, Zeroizing};

use crate::{Error, Result};

/// A 32-byte AES-256 depot key. Zeroized on drop; `Debug` is redacted and there
/// is no `Display`, `Clone`, or byte accessor outside this crate.
pub struct DepotKey(Zeroizing<[u8; 32]>);

impl DepotKey {
    /// Wrap raw key bytes (the caller's array is copied; zero it afterwards).
    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        DepotKey(Zeroizing::new(bytes))
    }

    /// Parse the 64-hex-digit form Steam stores in `config.vdf`.
    pub fn from_hex(hex: &str) -> Result<Self> {
        let h = hex.as_bytes();
        if h.len() != 64 {
            return Err(Error::Format(format!(
                "depot key must be 64 hex digits, got {}",
                h.len()
            )));
        }
        let mut out = Zeroizing::new([0u8; 32]);
        for (i, pair) in h.as_chunks::<2>().0.iter().enumerate() {
            let (hi, lo) = (hex_val(pair[0]), hex_val(pair[1]));
            match (hi, lo) {
                (Some(hi), Some(lo)) => out[i] = (hi << 4) | lo,
                _ => return Err(Error::Format("depot key is not hex".into())),
            }
        }
        Ok(DepotKey(out))
    }

    fn cipher(&self) -> Aes256 {
        Aes256::new(GenericArray::from_slice(&self.0[..]))
    }

    /// SteamKit2 `SymmetricDecrypt`: first block is the ECB-encrypted IV, the rest is
    /// CBC with PKCS7 padding. Fails on bad lengths or padding (the usual wrong-key symptom).
    pub(crate) fn symmetric_decrypt(&self, enc: &[u8]) -> Result<Vec<u8>> {
        if enc.len() < 32 || !enc.len().is_multiple_of(16) {
            return Err(Error::Verify(format!(
                "ciphertext length {} is not 16 + n*16 (n >= 1)",
                enc.len()
            )));
        }
        let cipher = self.cipher();
        let mut iv = GenericArray::clone_from_slice(&enc[..16]);
        cipher.decrypt_block(&mut iv);
        let mut out = enc[16..].to_vec();
        let mut prev = iv;
        for block in out.as_chunks_mut::<16>().0 {
            let ct = GenericArray::from(*block);
            let b = GenericArray::from_mut_slice(&mut block[..]);
            cipher.decrypt_block(b);
            for (x, p) in b.iter_mut().zip(prev.iter()) {
                *x ^= p;
            }
            prev = ct;
        }
        iv.as_mut_slice().zeroize();
        let pad = *out.last().unwrap_or(&0) as usize;
        if pad == 0 || pad > 16 || out[out.len() - pad..].iter().any(|&b| b as usize != pad) {
            out.zeroize();
            return Err(Error::Verify(
                "bad PKCS7 padding (wrong depot key or corrupt data)".into(),
            ));
        }
        out.truncate(out.len() - pad);
        Ok(out)
    }

    /// Inverse of [`Self::symmetric_decrypt`] with a caller-chosen IV. Test fixtures only.
    #[cfg(test)]
    pub(crate) fn symmetric_encrypt(&self, plain: &[u8], iv: [u8; 16]) -> Vec<u8> {
        use aes::cipher::BlockEncrypt;
        let cipher = self.cipher();
        let mut ivb = GenericArray::clone_from_slice(&iv);
        cipher.encrypt_block(&mut ivb);
        let mut out = ivb.to_vec();
        let pad = 16 - plain.len() % 16;
        let mut body = plain.to_vec();
        body.extend(std::iter::repeat_n(pad as u8, pad));
        let mut prev = GenericArray::clone_from_slice(&iv);
        for block in body.as_chunks_mut::<16>().0 {
            let b = GenericArray::from_mut_slice(&mut block[..]);
            for (x, p) in b.iter_mut().zip(prev.iter()) {
                *x ^= p;
            }
            cipher.encrypt_block(b);
            prev = *b;
        }
        out.extend_from_slice(&body);
        out
    }
}

impl std::fmt::Debug for DepotKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("DepotKey(<redacted>)")
    }
}

fn hex_val(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_redacted_debug() {
        let key = DepotKey::from_hex(&"ab".repeat(32)).unwrap();
        for len in [0usize, 1, 15, 16, 17, 1000] {
            let plain: Vec<u8> = (0..len).map(|i| i as u8).collect();
            let enc = key.symmetric_encrypt(&plain, [7; 16]);
            assert_eq!(key.symmetric_decrypt(&enc).unwrap(), plain);
        }
        let dbg = format!("{key:?}");
        assert_eq!(dbg, "DepotKey(<redacted>)");
        assert!(!dbg.to_lowercase().contains("ab"));
    }

    #[test]
    fn rejects_bad_hex() {
        assert!(DepotKey::from_hex("abc").is_err());
        assert!(DepotKey::from_hex(&"zz".repeat(32)).is_err());
    }
}
