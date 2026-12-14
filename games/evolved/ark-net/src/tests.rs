use crate::bits::{packed_len, Bits, Reader, UeString, Writer};
use crate::packet::{self, Bunch, Datagram, Entry, Packet, INIT_LEN, INIT_MAGIC};

fn written(f: impl FnOnce(&mut Writer)) -> Bits {
    let mut w = Writer::default();
    f(&mut w);
    w.bits
}

#[test]
fn serialize_int_width_follows_the_value_below_a_non_power_of_two_max() {
    for (v, max, len) in [(5, 6, 3), (1, 6, 3), (2, 3, 2), (0x27ff, 0x2800, 14), (0x1fff, 0x2800, 13), (3, 8, 3), (4095, 4096, 12)] {
        let b = written(|w| w.int(v, max));
        assert_eq!(b.len, len, "{v} of {max}");
        assert_eq!(Reader::of(&b).int(max).unwrap(), v);
    }
}

#[test]
fn packed_ints_keep_their_length_even_when_not_the_shortest() {
    let b = written(|w| w.packed(300, packed_len(300)));
    assert_eq!(b.data, [89, 4]);
    assert_eq!(Reader::of(&b).packed().unwrap(), (300, 2));
    let long = written(|w| w.packed(5, 2));
    assert_eq!(long.data, [11, 0]);
    assert_eq!(Reader::of(&long).packed().unwrap(), (5, 2));
}

#[test]
fn strings_write_back_in_their_own_encoding() {
    let ansi = UeString { save_num: 3, units: vec![72, 105, 0] };
    let wide = UeString { save_num: -3, units: vec![0x48, 0x2603, 0] };
    let empty = UeString::default();
    let b = written(|w| {
        w.bit(true);
        w.string(&ansi);
        w.string(&wide);
        w.string(&empty);
    });
    let mut r = Reader::of(&b);
    assert!(r.bit().unwrap());
    assert_eq!((r.string().unwrap(), r.string().unwrap(), r.string().unwrap()), (ansi.clone(), wide.clone(), empty));
    assert!(r.at_end());
    assert_eq!((ansi.text(), wide.text()), ("Hi".to_string(), "H\u{2603}".to_string()));
}

#[test]
fn the_last_bytes_highest_set_bit_ends_a_packet() {
    assert_eq!(packet::packet_bits(&[0xff, 0b0000_0101]).unwrap().len, 10);
    assert!(packet::packet_bits(&[1, 0]).is_err());
    let bits = Bits::from_bytes(&[0b1011], 3);
    assert_eq!(packet::finish(&bits), [0b1011]);
    assert_eq!(packet::packet_bits(&packet::finish(&bits)).unwrap(), bits);
}

#[test]
fn packets_write_back_byte_for_byte() {
    let data = written(|w| w.bytes(&[1, 2, 3]));
    let bunch = Bunch { open: true, reliable: true, ch_index: 3, partial: true, ch_sequence: 0x1abc, partial_initial: true, ch_type: 2, data, ..Bunch::default() };
    let p = Packet {
        id: 0x3ffe,
        entries: vec![
            Entry::Ack { id: 32, hash: Some(Some(0xdead_beef)) },
            Entry::Ack { id: 48, hash: Some(None) },
            Entry::Ack { id: 49, hash: None },
            Entry::Bunch(bunch),
            Entry::Bunch(Bunch { close: true, dormant: true, ch_index: 0x27ff, ..Bunch::default() }),
        ],
    };
    let d = Datagram::Packet(p);
    let raw = packet::encode(&d, true);
    let (back, sizes) = packet::decode(&raw, true).unwrap();
    assert_eq!(back, d);
    assert_eq!(packet::encode(&back, true), raw);
    assert_eq!(sizes.payload, 24);
    // Server packets have no hash field: the same bits read as a different packet, never as this one.
    assert_ne!(packet::decode(&raw, false).map(|x| x.0).ok(), Some(d));
    let mut init = vec![0u8; INIT_LEN];
    init[0x40..0x50].copy_from_slice(&INIT_MAGIC);
    init[0x50] = 0x69;
    init[0x51] = 1;
    let (d, _) = packet::decode(&init, true).unwrap();
    assert_eq!(d, Datagram::Init { bytes: init.clone() });
    assert_eq!(packet::encode(&d, true), init);
}

#[test]
fn a_steam_sockets_session_is_named_not_decoded() {
    use ark_contracts::net_record::{Datagram, Recording, IN};
    let mut challenge = vec![0u8; 512];
    challenge[..8].copy_from_slice(&[0x20, 0x10, 0, 0x0d, 0xcf, 0xa5, 0x7e, 0xaa]);
    let frame = vec![0x80, 0x92, 0x0e, 0x9b, 0xcf, 0x01, 0x00, 0x80];
    let d = |data: Vec<u8>| Datagram { t_ns: 0, dir: IN, peer_ip: [1, 2, 3, 4], peer_port: 5, data };
    let rec = Recording { port: 7777, datagrams: vec![d(challenge), d(frame)] };
    let r = crate::session::roundtrip(&rec, None);
    assert_eq!((r.sns_peers, r.sns_datagrams, r.datagrams), (1, 2, [0, 0]));
    assert!(r.decode_errors.is_empty());
}
