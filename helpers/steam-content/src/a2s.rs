//! Steam server query (A2S) split replies.
//!
//! A reply too big for one UDP packet (an `A2S_RULES` listing many `MOD<n>_s` keys) arrives
//! as parts headed `FF FF FF FE`, i32 message id, u8 part count, u8 part number, u16 max
//! part size, then payload; joined in part order the payload is the whole single-packet
//! reply (`FF FF FF FF 'E' ...`). Compressed replies (id high bit set), inconsistent or
//! duplicate parts, and oversized replies are refused rather than guessed at.

/// Split header: `FF FF FF FE`.
pub const SPLIT_HEADER: [u8; 4] = [0xFF, 0xFF, 0xFF, 0xFE];
const MAX_PARTS: usize = 32;
const MAX_LEN: usize = 64 * 1024;

#[derive(Debug, PartialEq, Eq)]
pub enum Feed {
    /// More parts to come.
    Pending,
    /// Every part arrived: the joined single-packet reply.
    Complete(Vec<u8>),
    /// Not a usable split reply; drop it and keep waiting for a fresh answer.
    Invalid,
}

/// One split reply being reassembled.
#[derive(Debug, Default)]
pub struct Split {
    id: i32,
    parts: Vec<Option<Vec<u8>>>,
    have: usize,
    len: usize,
}

impl Split {
    /// Adds one `FF FF FF FE` packet. A part of another message id starts over.
    pub fn feed(&mut self, packet: &[u8]) -> Feed {
        if packet.len() < 12 || packet[..4] != SPLIT_HEADER {
            return Feed::Invalid;
        }
        let id = i32::from_le_bytes(packet[4..8].try_into().unwrap());
        let (total, number) = (usize::from(packet[8]), usize::from(packet[9]));
        let payload = &packet[12..];
        if id < 0 || total == 0 || total > MAX_PARTS || number >= total || payload.is_empty() {
            return Feed::Invalid;
        }
        if self.parts.len() != total || self.id != id {
            *self = Split { id, parts: vec![None; total], have: 0, len: 0 };
        }
        if self.parts[number].is_some() {
            return Feed::Invalid;
        }
        self.len += payload.len();
        if self.len > MAX_LEN {
            *self = Split::default();
            return Feed::Invalid;
        }
        self.parts[number] = Some(payload.to_vec());
        self.have += 1;
        if self.have < total {
            return Feed::Pending;
        }
        let full = self.parts.iter_mut().flat_map(|p| p.take().unwrap_or_default()).collect();
        *self = Split::default();
        Feed::Complete(full)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn part(id: i32, total: u8, n: u8, payload: &[u8]) -> Vec<u8> {
        let mut p = SPLIT_HEADER.to_vec();
        p.extend_from_slice(&id.to_le_bytes());
        p.extend_from_slice(&[total, n]);
        p.extend_from_slice(&1248u16.to_le_bytes());
        p.extend_from_slice(payload);
        p
    }

    #[test]
    fn joins_parts_in_order_even_when_they_arrive_out_of_order() {
        let mut s = Split::default();
        assert_eq!(s.feed(&part(7, 3, 2, b"MOD6_s\0x\0")), Feed::Pending);
        assert_eq!(s.feed(&part(7, 3, 0, b"\xFF\xFF\xFF\xFFE\x02\x00")), Feed::Pending);
        assert_eq!(
            s.feed(&part(7, 3, 1, b"MOD0_s\0y\0")),
            Feed::Complete(b"\xFF\xFF\xFF\xFFE\x02\x00MOD0_s\0y\0MOD6_s\0x\0".to_vec())
        );
    }

    #[test]
    fn refuses_compressed_duplicate_and_malformed_parts() {
        let mut s = Split::default();
        assert_eq!(s.feed(&part(-5, 2, 0, b"a")), Feed::Invalid, "compressed (id high bit)");
        assert_eq!(s.feed(&part(1, 2, 2, b"a")), Feed::Invalid, "part number past count");
        assert_eq!(s.feed(&part(1, 0, 0, b"a")), Feed::Invalid, "zero parts");
        assert_eq!(s.feed(b"\xFF\xFF\xFF\xFFE"), Feed::Invalid, "not a split packet");
        assert_eq!(s.feed(&part(1, 2, 0, b"a")), Feed::Pending);
        assert_eq!(s.feed(&part(1, 2, 0, b"a")), Feed::Invalid, "duplicate part");
    }

    #[test]
    fn a_new_message_id_starts_over() {
        let mut s = Split::default();
        assert_eq!(s.feed(&part(1, 2, 0, b"old")), Feed::Pending);
        assert_eq!(s.feed(&part(2, 2, 0, b"new0")), Feed::Pending);
        assert_eq!(s.feed(&part(2, 2, 1, b"new1")), Feed::Complete(b"new0new1".to_vec()));
    }
}
