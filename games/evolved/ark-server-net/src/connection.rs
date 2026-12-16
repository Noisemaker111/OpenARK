//! Reliable UDP packet layer (`UNetConnection` + `UChannel`):
//! - 14-bit packet sequence numbers & ack tracking
//! - NACK (gap detection) + timeout retransmission window for reliable bunches
//! - Automatic partial bunch splitting & reassembly (`bPartialInitial` .. `bPartialFinal`)
//! - Channel open / close / dormancy lifecycle & per-connection netspeed bandwidth tracking

use std::collections::{BTreeMap, HashMap, VecDeque};

use crate::bitstream::{BitError, BitWriter};
use crate::packet::{
    Bunch, BunchHeader, ChannelType, DEFAULT_MAX_PACKET_BYTES, MAX_CHANNELS, MAX_PARTIAL_BUNCH_BYTES,
    PacketRecord, RawPacket, unwrap_ch_sequence, unwrap_packet_id,
};

/// Default retransmit timeout when the trailing packet itself is lost and no newer ack arrives.
pub const DEFAULT_RETRANSMIT_TIMEOUT_SECS: f64 = 0.25;
/// Default connection netspeed in bytes/sec (ARK default 100 KB/s).
pub const DEFAULT_NETSPEED_BYTES_PER_SEC: u32 = 100_000;
/// Maximum reliable bunches buffered per channel before overflow (`RELIABLE_BUFFER` in UE 4.5 = 256).
pub const MAX_RELIABLE_BUFFER: usize = 256;

/// Lifecycle state of one channel on a [`NetConnection`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChannelState {
    Open,
    Dormant,
    Closed,
}

/// Delivery outcome of outgoing packets reported back to PackageMap / FRepLayout shadow state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PacketDelivery {
    Acked(i32),
    Nacked(i32),
}

/// Cumulative network counters for diagnostics and tests.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NetStats {
    pub packets_sent: u64,
    pub packets_received: u64,
    pub bytes_sent: u64,
    pub bytes_received: u64,
    pub in_packets_lost: u64,
    pub out_packets_nacked: u64,
    pub retransmits: u64,
    pub dropped_stale: u64,
    pub bunches_delivered: u64,
}

#[derive(Clone, Debug)]
struct PendingReliable {
    bunch: Bunch,
    /// All packet IDs this bunch has been transmitted in (so any ack clears it).
    sent_in_packets: Vec<i32>,
    last_sent_time: f64,
    needs_resend: bool,
}

#[derive(Clone, Debug)]
struct PartialAssembler {
    header: BunchHeader,
    writer: BitWriter,
}

#[derive(Clone, Debug)]
struct ChannelSlot {
    ch_type: ChannelType,
    state: ChannelState,
    out_reliable_seq: i32,
    in_reliable_seq: i32,
    out_reliable: VecDeque<PendingReliable>,
    in_reliable_buf: BTreeMap<i32, Bunch>,
    partial_reliable: Option<PartialAssembler>,
    partial_unreliable: Option<PartialAssembler>,
}

impl ChannelSlot {
    fn new(ch_type: ChannelType) -> Self {
        Self {
            ch_type,
            state: ChannelState::Open,
            out_reliable_seq: 0,
            in_reliable_seq: 0,
            out_reliable: VecDeque::new(),
            in_reliable_buf: BTreeMap::new(),
            partial_reliable: None,
            partial_unreliable: None,
        }
    }
}

/// Reliable UDP connection implementing UE 4.5 / ARK framing, acks, resends, and channel muxing.
pub struct NetConnection {
    pub max_packet_bytes: usize,
    pub retransmit_timeout_secs: f64,
    pub netspeed_bytes_per_sec: u32,
    pub ack_crc_enabled: bool,
    out_packet_id: i32,
    in_packet_id: i32,
    out_ack_packet_id: i32,
    /// Sent packet IDs still awaiting ack or nack.
    unacked_packets: BTreeMap<i32, f64>,
    pending_acks: VecDeque<i32>,
    pending_unreliable: VecDeque<Bunch>,
    channels: HashMap<u32, ChannelSlot>,
    /// Accumulated bandwidth debt in bits (decreases with elapsed time).
    queued_bits: f64,
    last_tick_time: f64,
    pub stats: NetStats,
}

impl Default for NetConnection {
    fn default() -> Self {
        Self::new()
    }
}

impl NetConnection {
    pub fn new() -> Self {
        let mut channels = HashMap::new();
        // Channel 0 is always the Control channel.
        channels.insert(0, ChannelSlot::new(ChannelType::Control));
        Self {
            max_packet_bytes: DEFAULT_MAX_PACKET_BYTES,
            retransmit_timeout_secs: DEFAULT_RETRANSMIT_TIMEOUT_SECS,
            netspeed_bytes_per_sec: DEFAULT_NETSPEED_BYTES_PER_SEC,
            ack_crc_enabled: false,
            out_packet_id: 1,
            in_packet_id: 0,
            out_ack_packet_id: 0,
            unacked_packets: BTreeMap::new(),
            pending_acks: VecDeque::new(),
            pending_unreliable: VecDeque::new(),
            channels,
            queued_bits: 0.0,
            last_tick_time: 0.0,
            stats: NetStats::default(),
        }
    }

    pub fn in_packet_id(&self) -> i32 {
        self.in_packet_id
    }

    pub fn out_packet_id(&self) -> i32 {
        self.out_packet_id
    }

    pub fn out_ack_packet_id(&self) -> i32 {
        self.out_ack_packet_id
    }

    pub fn channel_state(&self, ch_index: u32) -> Option<ChannelState> {
        self.channels.get(&ch_index).map(|c| c.state)
    }

    pub fn open_channel(&mut self, ch_index: u32, ch_type: ChannelType) -> Result<(), BitError> {
        if ch_index >= MAX_CHANNELS {
            return Err(BitError::InvalidData(format!("channel index {ch_index} >= MAX_CHANNELS")));
        }
        self.channels.insert(ch_index, ChannelSlot::new(ch_type));
        Ok(())
    }

    pub fn set_channel_dormant(&mut self, ch_index: u32) {
        if let Some(ch) = self.channels.get_mut(&ch_index) {
            ch.state = ChannelState::Dormant;
        }
    }

    pub fn close_channel(&mut self, ch_index: u32) {
        if let Some(ch) = self.channels.get_mut(&ch_index) {
            ch.state = ChannelState::Closed;
        }
    }

    /// Number of unacknowledged reliable bunches across all channels.
    pub fn pending_reliable_count(&self) -> usize {
        self.channels.values().map(|c| c.out_reliable.len()).sum()
    }

    /// Advances the connection's bandwidth bucket to `now_secs`.
    pub fn update_bandwidth(&mut self, now_secs: f64) {
        let dt = (now_secs - self.last_tick_time).max(0.0);
        self.last_tick_time = now_secs;
        let drain = f64::from(self.netspeed_bytes_per_sec) * 8.0 * dt;
        self.queued_bits = (self.queued_bits - drain).max(0.0);
    }

    /// Returns true if the connection still has bandwidth headroom to send additional replication data.
    pub fn is_net_ready(&self) -> bool {
        let max_burst_bits = f64::from(self.netspeed_bytes_per_sec) * 8.0 * 0.1;
        self.queued_bits < max_burst_bits.max((self.max_packet_bytes * 8) as f64)
    }

    /// Remaining byte budget for this tick given `dt_secs`.
    pub fn tick_byte_budget(&self, dt_secs: f64) -> usize {
        let per_tick = (f64::from(self.netspeed_bytes_per_sec) * dt_secs.max(0.001)) as isize;
        let debt_bytes = (self.queued_bits / 8.0) as isize;
        (per_tick - debt_bytes).max(0) as usize
    }

    /// Maximum payload bits that safely fit inside one UDP packet (reserving packet + bunch header + sentinel).
    fn max_single_bunch_bits(&self) -> usize {
        self.max_packet_bytes.saturating_mul(8).saturating_sub(144).max(64)
    }

    /// Queues a bunch for transmission, automatically splitting oversized bunches into partial chunks.
    pub fn send_bunch(&mut self, mut bunch: Bunch) -> Result<(), BitError> {
        if bunch.header.ch_index >= MAX_CHANNELS {
            return Err(BitError::InvalidData(format!("channel index {} out of range", bunch.header.ch_index)));
        }
        let ch_index = bunch.header.ch_index;
        let ch_type = bunch.header.ch_type;
        let max_bits = self.max_single_bunch_bits();

        if !self.channels.contains_key(&ch_index) {
            self.channels.insert(ch_index, ChannelSlot::new(ch_type));
        }

        if bunch.num_bits <= max_bits {
            self.enqueue_single_bunch(bunch)?;
            return Ok(());
        }

        // Split oversized bunch into partial chunks (`bPartialInitial` .. `bPartialFinal`).
        let total_bits = bunch.num_bits;
        let mut reader = bunch.reader()?;
        let mut offset = 0usize;
        let mut chunk_idx = 0usize;
        while offset < total_bits {
            let take = (total_bits - offset).min(max_bits);
            let data = reader.read_bits(take)?;
            let is_first = chunk_idx == 0;
            let is_last = offset + take >= total_bits;
            let part = Bunch {
                header: BunchHeader {
                    ch_index,
                    ch_type,
                    ch_sequence: 0,
                    is_open: is_first && bunch.header.is_open,
                    is_close: is_last && bunch.header.is_close,
                    is_dormant: is_last && bunch.header.is_dormant,
                    is_reliable: bunch.header.is_reliable,
                    is_partial: true,
                    is_partial_initial: is_first,
                    is_partial_final: is_last,
                    has_guids: is_first && bunch.header.has_guids,
                    has_must_be_mapped_guids: is_first && bunch.header.has_must_be_mapped_guids,
                },
                data,
                num_bits: take,
            };
            self.enqueue_single_bunch(part)?;
            offset += take;
            chunk_idx += 1;
        }
        // Clear unused warning on mut binding if needed:
        bunch.header.is_partial = true;
        Ok(())
    }

    fn enqueue_single_bunch(&mut self, mut bunch: Bunch) -> Result<(), BitError> {
        let ch = self.channels.entry(bunch.header.ch_index).or_insert_with(|| ChannelSlot::new(bunch.header.ch_type));
        if bunch.header.is_open {
            ch.state = ChannelState::Open;
        }
        if bunch.header.is_reliable {
            if ch.out_reliable.len() >= MAX_RELIABLE_BUFFER {
                return Err(BitError::Overflow("reliable bunch buffer overflow"));
            }
            ch.out_reliable_seq += 1;
            bunch.header.ch_sequence = ch.out_reliable_seq;
            ch.out_reliable.push_back(PendingReliable {
                bunch,
                sent_in_packets: Vec::new(),
                last_sent_time: f64::NEG_INFINITY,
                needs_resend: true,
            });
        } else {
            if bunch.header.is_partial {
                ch.out_reliable_seq += 1;
                bunch.header.ch_sequence = ch.out_reliable_seq;
            }
            self.pending_unreliable.push_back(bunch);
        }
        Ok(())
    }

    /// Processes an incoming UDP datagram. Returns reassembled, ordered bunches ready for dispatch
    /// plus packet ack/nack notifications for outgoing packets.
    pub fn receive_packet(&mut self, raw: &[u8]) -> Result<(Vec<Bunch>, Vec<PacketDelivery>), BitError> {
        self.stats.packets_received += 1;
        self.stats.bytes_received += raw.len() as u64;

        let lookup = |ch_idx: u32| self.channels.get(&ch_idx).map(|c| c.ch_type);
        let pkt = RawPacket::decode(raw, self.in_packet_id, self.max_packet_bytes, self.ack_crc_enabled, lookup)?;

        if pkt.packet_id <= self.in_packet_id {
            self.stats.dropped_stale += 1;
            return Ok((Vec::new(), Vec::new()));
        }
        if self.in_packet_id > 0 && pkt.packet_id > self.in_packet_id + 1 {
            self.stats.in_packets_lost += (pkt.packet_id - self.in_packet_id - 1) as u64;
        }
        self.in_packet_id = pkt.packet_id;
        self.pending_acks.push_back(pkt.packet_id);

        let mut deliveries = Vec::new();
        let mut delivered_bunches = Vec::new();

        for rec in pkt.records {
            match rec {
                PacketRecord::Ack { packet_id: raw_ack, .. } => {
                    let ack_id = unwrap_packet_id(raw_ack as u32, self.out_ack_packet_id);
                    if ack_id > self.out_ack_packet_id && ack_id < self.out_packet_id {
                        self.handle_ack(ack_id, &mut deliveries);
                    }
                }
                PacketRecord::Bunch(bunch) => {
                    self.handle_incoming_bunch(bunch, &mut delivered_bunches)?;
                }
            }
        }

        Ok((delivered_bunches, deliveries))
    }

    fn handle_ack(&mut self, ack_id: i32, deliveries: &mut Vec<PacketDelivery>) {
        // Any packet strictly between out_ack_packet_id and ack_id that is still in unacked_packets was lost (NACK).
        let nacked: Vec<i32> = self
            .unacked_packets
            .range((self.out_ack_packet_id + 1)..ack_id)
            .map(|(&pid, _)| pid)
            .collect();

        for lost_pid in nacked {
            self.unacked_packets.remove(&lost_pid);
            self.stats.out_packets_nacked += 1;
            deliveries.push(PacketDelivery::Nacked(lost_pid));
            for ch in self.channels.values_mut() {
                for pending in &mut ch.out_reliable {
                    if pending.sent_in_packets.contains(&lost_pid) {
                        pending.needs_resend = true;
                    }
                }
            }
        }

        // Ack `ack_id` itself.
        self.unacked_packets.remove(&ack_id);
        deliveries.push(PacketDelivery::Acked(ack_id));
        for ch in self.channels.values_mut() {
            ch.out_reliable.retain(|p| !p.sent_in_packets.contains(&ack_id));
        }

        if ack_id > self.out_ack_packet_id {
            self.out_ack_packet_id = ack_id;
        }
    }

    fn handle_incoming_bunch(&mut self, mut bunch: Bunch, out: &mut Vec<Bunch>) -> Result<(), BitError> {
        let ch_idx = bunch.header.ch_index;
        let ch = self.channels.entry(ch_idx).or_insert_with(|| ChannelSlot::new(bunch.header.ch_type));
        if bunch.header.is_open {
            ch.state = ChannelState::Open;
        }

        if bunch.header.is_reliable {
            let seq = unwrap_ch_sequence(bunch.header.ch_sequence as u32, ch.in_reliable_seq);
            if seq <= ch.in_reliable_seq {
                // Duplicate retransmit: already delivered.
                return Ok(());
            }
            bunch.header.ch_sequence = seq;
            ch.in_reliable_buf.entry(seq).or_insert(bunch);

            while let Some(next) = ch.in_reliable_buf.remove(&(ch.in_reliable_seq + 1)) {
                ch.in_reliable_seq += 1;
                if let Some(complete) = reassemble_partial(&mut ch.partial_reliable, next)? {
                    apply_channel_close_state(ch, &complete.header);
                    self.stats.bunches_delivered += 1;
                    out.push(complete);
                }
            }
        } else if let Some(complete) = reassemble_partial(&mut ch.partial_unreliable, bunch)? {
            apply_channel_close_state(ch, &complete.header);
            self.stats.bunches_delivered += 1;
            out.push(complete);
        }
        Ok(())
    }

    /// Marks any unacknowledged reliable bunches whose retransmit timer has expired as needing resend.
    pub fn check_retransmits(&mut self, now_secs: f64) -> Vec<PacketDelivery> {
        let mut timed_out_packets = Vec::new();
        for (&pid, &sent_at) in &self.unacked_packets {
            if now_secs - sent_at >= self.retransmit_timeout_secs {
                timed_out_packets.push(pid);
            }
        }
        let mut deliveries = Vec::new();
        for pid in timed_out_packets {
            self.unacked_packets.remove(&pid);
            self.stats.out_packets_nacked += 1;
            deliveries.push(PacketDelivery::Nacked(pid));
            for ch in self.channels.values_mut() {
                for pending in &mut ch.out_reliable {
                    if pending.sent_in_packets.contains(&pid) {
                        pending.needs_resend = true;
                    }
                }
            }
        }
        // Also ensure any reliable bunch waiting past timeout is flagged even if its packet was already cleared.
        for ch in self.channels.values_mut() {
            for pending in &mut ch.out_reliable {
                if !pending.needs_resend && now_secs - pending.last_sent_time >= self.retransmit_timeout_secs {
                    pending.needs_resend = true;
                }
            }
        }
        deliveries
    }

    /// Packs all pending acks, reliable sends/retransmits, and unreliable bunches into one or more
    /// finalized UDP datagrams, returning `(packet_id, wire_bytes)` pairs.
    pub fn flush(&mut self, now_secs: f64) -> Vec<(i32, Vec<u8>)> {
        self.update_bandwidth(now_secs);

        // Collect all bunches to transmit in this flush: reliable first (ordered by channel & seq), then unreliable.
        let mut to_send: Vec<(Option<(u32, i32)>, Bunch)> = Vec::new();
        let mut ch_ids: Vec<u32> = self.channels.keys().copied().collect();
        ch_ids.sort_unstable();
        for ch_id in ch_ids {
            if let Some(ch) = self.channels.get_mut(&ch_id) {
                for pending in &mut ch.out_reliable {
                    if pending.needs_resend {
                        if !pending.sent_in_packets.is_empty() {
                            self.stats.retransmits += 1;
                        }
                        pending.needs_resend = false;
                        pending.last_sent_time = now_secs;
                        to_send.push((Some((ch_id, pending.bunch.header.ch_sequence)), pending.bunch.clone()));
                    }
                }
            }
        }
        while let Some(b) = self.pending_unreliable.pop_front() {
            to_send.push((None, b));
        }

        if self.pending_acks.is_empty() && to_send.is_empty() {
            return Vec::new();
        }

        let max_bits = self.max_packet_bytes * 8;
        // 14 bits packet_id + 1 sentinel bit + 7 rounding slack = 22 bits overhead.
        let base_overhead_bits = 22usize;
        let ack_bits = if self.ack_crc_enabled { 48usize } else { 15usize };

        let mut packets_out = Vec::new();
        let mut cur_records: Vec<PacketRecord> = Vec::new();
        let mut cur_rel_tags: Vec<(u32, i32)> = Vec::new();
        let mut cur_bits = base_overhead_bits;

        let mut finish_current = |this: &mut Self,
                                  records: &mut Vec<PacketRecord>,
                                  rel_tags: &mut Vec<(u32, i32)>,
                                  bits: &mut usize| {
            if records.is_empty() {
                return;
            }
            let pid = this.out_packet_id;
            this.out_packet_id += 1;
            let raw = RawPacket { packet_id: pid, records: std::mem::take(records) }
                .encode(this.max_packet_bytes, this.ack_crc_enabled);
            let sent_bytes = raw.len();
            this.stats.packets_sent += 1;
            this.stats.bytes_sent += sent_bytes as u64;
            this.queued_bits += (sent_bytes * 8) as f64;

            if !rel_tags.is_empty() {
                this.unacked_packets.insert(pid, now_secs);
                for (ch_id, seq) in rel_tags.drain(..) {
                    if let Some(ch) = this.channels.get_mut(&ch_id) {
                        if let Some(p) = ch.out_reliable.iter_mut().find(|p| p.bunch.header.ch_sequence == seq) {
                            p.sent_in_packets.push(pid);
                        }
                    }
                }
            }
            *bits = base_overhead_bits;
            packets_out.push((pid, raw));
        };

        while let Some(ack_id) = self.pending_acks.pop_front() {
            if cur_bits + ack_bits > max_bits && !cur_records.is_empty() {
                finish_current(self, &mut cur_records, &mut cur_rel_tags, &mut cur_bits);
            }
            cur_records.push(PacketRecord::Ack { packet_id: ack_id, crc: None });
            cur_bits += ack_bits;
        }

        for (rel_tag, bunch) in to_send {
            let b_bits = bunch.encoded_bits(self.max_packet_bytes);
            if cur_bits + b_bits > max_bits && !cur_records.is_empty() {
                finish_current(self, &mut cur_records, &mut cur_rel_tags, &mut cur_bits);
            }
            if let Some(tag) = rel_tag {
                cur_rel_tags.push(tag);
            }
            cur_records.push(PacketRecord::Bunch(bunch));
            cur_bits += b_bits;
        }

        finish_current(self, &mut cur_records, &mut cur_rel_tags, &mut cur_bits);
        packets_out
    }
}

fn apply_channel_close_state(ch: &mut ChannelSlot, h: &BunchHeader) {
    if h.is_close {
        ch.state = if h.is_dormant { ChannelState::Dormant } else { ChannelState::Closed };
    }
}

fn reassemble_partial(slot: &mut Option<PartialAssembler>, bunch: Bunch) -> Result<Option<Bunch>, BitError> {
    if !bunch.header.is_partial {
        return Ok(Some(bunch));
    }
    if bunch.header.is_partial_initial {
        let mut writer = BitWriter::with_capacity_bits(bunch.num_bits);
        writer.write_bits(&bunch.data, bunch.num_bits);
        let mut header = bunch.header.clone();
        header.is_partial = false;
        header.is_partial_initial = false;
        header.is_partial_final = false;
        if bunch.header.is_partial_final {
            *slot = None;
            return Ok(Some(Bunch::from_writer(header, writer)));
        }
        *slot = Some(PartialAssembler { header, writer });
        return Ok(None);
    }

    let Some(asm) = slot.as_mut() else {
        // Orphan partial continuation without initial chunk: drop gracefully.
        return Ok(None);
    };
    if asm.writer.num_bytes() + bunch.data.len() > MAX_PARTIAL_BUNCH_BYTES {
        *slot = None;
        return Err(BitError::Overflow("partial bunch exceeded MAX_PARTIAL_BUNCH_BYTES"));
    }
    asm.writer.write_bits(&bunch.data, bunch.num_bits);
    if bunch.header.is_close {
        asm.header.is_close = true;
        asm.header.is_dormant = bunch.header.is_dormant;
    }
    if bunch.header.is_partial_final {
        let done = slot.take().unwrap();
        Ok(Some(Bunch::from_writer(done.header, done.writer)))
    } else {
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_reliable_bunch(ch_index: u32, payload: &[u8]) -> Bunch {
        let mut w = BitWriter::new();
        w.write_bytes(payload);
        Bunch::from_writer(
            BunchHeader {
                ch_index,
                ch_type: if ch_index == 0 { ChannelType::Control } else { ChannelType::Actor },
                ch_sequence: 0,
                is_open: false,
                is_close: false,
                is_dormant: false,
                is_reliable: true,
                is_partial: false,
                is_partial_initial: false,
                is_partial_final: false,
                has_guids: false,
                has_must_be_mapped_guids: false,
            },
            w,
        )
    }

    #[test]
    fn packet_loss_nack_and_timeout_retransmit_recover_ordered_stream() {
        let mut tx = NetConnection::new();
        let mut rx = NetConnection::new();

        // Send 3 reliable bunches in 3 separate packets; drop packet #2 in flight.
        let mut wire_packets = Vec::new();
        for i in 1u8..=3 {
            tx.send_bunch(make_reliable_bunch(0, &[i; 16])).unwrap();
            wire_packets.extend(tx.flush(f64::from(i) * 0.01));
        }
        assert_eq!(wire_packets.len(), 3);

        // Deliver packet 1 -> bunch 1 delivered immediately.
        let (b1, _) = rx.receive_packet(&wire_packets[0].1).unwrap();
        assert_eq!(b1.len(), 1);
        assert_eq!(b1[0].data, vec![1u8; 16]);

        // Drop packet 2! Deliver packet 3 -> buffered out-of-order until bunch 2 arrives.
        let (b3, _) = rx.receive_packet(&wire_packets[2].1).unwrap();
        assert!(b3.is_empty(), "bunch 3 must wait for missing bunch 2");
        assert_eq!(rx.stats.in_packets_lost, 1);

        // Receiver flushes acks (for packet 1 and 3); sender detects gap on packet 2 (NACK!).
        let ack_pkts = rx.flush(0.05);
        let mut deliveries = Vec::new();
        for (_, raw) in ack_pkts {
            let (_, d) = tx.receive_packet(&raw).unwrap();
            deliveries.extend(d);
        }
        assert!(deliveries.contains(&PacketDelivery::Nacked(2)));
        assert!(deliveries.contains(&PacketDelivery::Acked(3)));

        // Sender flushes retransmission of bunch 2.
        let resend = tx.flush(0.06);
        assert_eq!(resend.len(), 1);
        assert_eq!(tx.stats.retransmits, 1);

        // Receiver receives retransmitted bunch 2 -> delivers BOTH bunch 2 and buffered bunch 3 in order!
        let (delivered, _) = rx.receive_packet(&resend[0].1).unwrap();
        assert_eq!(delivered.len(), 2);
        assert_eq!(delivered[0].data, vec![2u8; 16]);
        assert_eq!(delivered[1].data, vec![3u8; 16]);

        // Test tail-packet loss timeout retransmit: send bunch 4, drop it, advance time past RTO.
        tx.send_bunch(make_reliable_bunch(0, &[4u8; 16])).unwrap();
        let _lost = tx.flush(0.10);
        assert_eq!(tx.pending_reliable_count(), 1);
        let timed_out = tx.check_retransmits(0.50);
        assert!(!timed_out.is_empty());
        let retry = tx.flush(0.50);
        assert_eq!(retry.len(), 1);
        let (b4, _) = rx.receive_packet(&retry[0].1).unwrap();
        assert_eq!(b4.len(), 1);
        assert_eq!(b4[0].data, vec![4u8; 16]);
    }

    #[test]
    fn oversized_bunch_splits_into_partials_and_reassembles_across_packets() {
        let mut tx = NetConnection::new();
        let mut rx = NetConnection::new();

        // 2400 bytes >> 512 byte max packet -> splits into multiple partial bunches.
        let payload: Vec<u8> = (0..2400).map(|i| (i % 251) as u8).collect();
        let mut big = make_reliable_bunch(7, &payload);
        big.header.is_open = true;
        big.header.has_guids = true;
        tx.send_bunch(big).unwrap();

        let packets = tx.flush(0.0);
        assert!(packets.len() >= 5, "expected >=5 packets for 2400B bunch, got {}", packets.len());

        let mut got = Vec::new();
        for (_, raw) in packets {
            let (bunches, _) = rx.receive_packet(&raw).unwrap();
            got.extend(bunches);
        }
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].header.ch_index, 7);
        assert!(got[0].header.is_open);
        assert!(got[0].header.has_guids);
        assert!(!got[0].header.is_partial);
        assert_eq!(got[0].data, payload);
        assert_eq!(rx.channel_state(7), Some(ChannelState::Open));
    }

    #[test]
    fn channel_dormancy_and_close_transitions_work() {
        let mut tx = NetConnection::new();
        let mut rx = NetConnection::new();

        let mut open = make_reliable_bunch(12, b"spawn");
        open.header.is_open = true;
        tx.send_bunch(open).unwrap();
        for (_, p) in tx.flush(0.0) {
            let _ = rx.receive_packet(&p).unwrap();
        }
        assert_eq!(rx.channel_state(12), Some(ChannelState::Open));

        let mut dorm = make_reliable_bunch(12, b"");
        dorm.header.is_close = true;
        dorm.header.is_dormant = true;
        tx.send_bunch(dorm).unwrap();
        for (_, p) in tx.flush(0.02) {
            let _ = rx.receive_packet(&p).unwrap();
        }
        assert_eq!(rx.channel_state(12), Some(ChannelState::Dormant));

        let mut close = make_reliable_bunch(12, b"");
        close.header.is_close = true;
        close.header.is_dormant = false;
        tx.send_bunch(close).unwrap();
        for (_, p) in tx.flush(0.04) {
            let _ = rx.receive_packet(&p).unwrap();
        }
        assert_eq!(rx.channel_state(12), Some(ChannelState::Closed));
    }
}
