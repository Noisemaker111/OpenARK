//! A recorded session decoded as the server and client read it, then written back: every datagram
//! is decoded ([`packet`]); each connection's bunches run through their channels the way
//! `UChannel::ReceivedRawBunch` takes them (exports first, then reliable bunches in sequence order,
//! a resent one once, partial bunches merged); each merged bunch decodes by channel type (control
//! messages, actor channels); then every bunch's bits are rebuilt from what decoded and every
//! datagram is written back from its rebuilt bunches, to compare with the recording byte for byte.
//! With the session's layout dump ([`Index`]) each content block payload is also read through its
//! object's class ([`props`]) and written back from what was read.
use crate::actor::{self, ActorBunch, ObjRef, Target};
use crate::bits::{Bits, Reader, Writer};
use crate::control::{self, Control};
use crate::layout::{class_of_default, class_of_default_subobject, Index};
use crate::packet::{self, Datagram, Entry, CHTYPE_ACTOR, CHTYPE_CONTROL, MAX_CH_SEQUENCE};
use crate::props;
use ark_contracts::net_record::{Recording, IN};
use std::collections::{BTreeMap, HashMap};

/// What one merged bunch decoded to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Content {
    Control(Control),
    Actor(ActorBunch),
    /// A channel type this layer does not read (voice, file), or a channel opened before the recording.
    Raw(Bits),
}

/// Bits by what read them, over the whole session.
#[derive(Clone, Debug, Default)]
pub struct Coverage {
    pub framing: u64,
    pub exports: u64,
    pub control: u64,
    pub spawn: u64,
    pub must_be_mapped: u64,
    pub block_headers: u64,
    /// Content block payloads read through the layouts (properties, RPC parameters, field headers).
    pub payload_decoded: u64,
    /// Content block payloads delimited but not read (no layouts, a struct with no reader yet, custom delta fields).
    pub payloads: u64,
    /// Bits nothing decoded (unknown control messages, unknown channels, stops on error).
    pub raw: u64,
}

#[derive(Clone, Debug, Default)]
pub struct Report {
    /// Peers whose session is SteamNetworkingSockets (encrypted UE inside): not decoded here.
    pub sns_peers: u64,
    pub sns_datagrams: u64,
    pub datagrams: [u64; 2],
    pub identical: [u64; 2],
    pub init: u64,
    pub packets: u64,
    pub acks: u64,
    pub bunches: u64,
    pub resent: u64,
    /// Resends whose bits differ from the first copy's.
    pub resent_differ: u64,
    pub merged: u64,
    pub partials_dropped: u64,
    pub control_messages: BTreeMap<String, u64>,
    pub actor_bunches: u64,
    pub spawns: u64,
    pub blocks: u64,
    pub exports: u64,
    /// Payloads read to their end, of all with a payload; property values, RPCs, custom delta fields.
    pub payloads_whole: [u64; 2],
    pub properties: u64,
    pub rpcs: u64,
    pub delta_fields: u64,
    /// Why payload reading stopped: count and an example.
    pub payload_stops: BTreeMap<String, (u64, String)>,
    pub decode_errors: BTreeMap<String, (u64, String)>,
    pub cover: Coverage,
}

impl Report {
    fn error(&mut self, kind: &str, example: String) {
        let e = self.decode_errors.entry(kind.to_string()).or_default();
        e.0 += 1;
        if e.1.is_empty() {
            e.1 = example;
        }
    }
}

/// Where a bunch sits: datagram, entry.
type At = (usize, usize);

struct Partial {
    open: bool,
    must_be_mapped: bool,
    bits: Bits,
    /// Each part's position and length in `bits`.
    parts: Vec<(At, usize, usize)>,
}

#[derive(Default)]
struct Chan {
    ch_type: u32,
    /// Next reliable sequence per direction.
    next: [Option<u32>; 2],
    queued: [BTreeMap<u32, At>; 2],
    partial: [Option<Partial>; 2],
    /// The first copy of each reliable sequence taken or queued, per direction.
    first: [HashMap<u32, At>; 2],
    /// The actor and its archetype, from the server's first bunch.
    actor: Option<ObjRef>,
    archetype: Option<ObjRef>,
}

/// What the payload readers need: the dump, and the path every exported NetGUID named.
struct Names<'a> {
    ix: Option<&'a Index>,
    paths: HashMap<u32, String>,
}

impl Names<'_> {
    fn learn(&mut self, o: &ObjRef) {
        if let (Some(full), Some(p)) = (o.full_path(), &o.path) {
            self.paths.insert(o.guid, full);
            self.learn(&p.outer);
        }
    }

    fn path(&self, guid: u32) -> Option<String> {
        self.ix.and_then(|ix| ix.path(guid)).map(str::to_string).or_else(|| self.paths.get(&guid).cloned())
    }

    /// The class of the object a content block targets on channel `ch`.
    fn class(&self, ch: &Chan, target: &Target) -> Option<String> {
        let ix = self.ix?;
        match target {
            Target::Actor => {
                let actor = ch.actor.as_ref()?;
                let arch = ch.archetype.as_ref().map(|a| a.guid);
                ix.class(actor.guid)
                    .map(str::to_string)
                    .or_else(|| arch.and_then(|a| ix.class(a)).map(str::to_string))
                    .or_else(|| arch.and_then(|a| self.path(a)).and_then(|p| class_of_default(&p)))
            }
            Target::Stable { obj, .. } | Target::ClientSubobject { obj } => ix
                .class(obj.guid)
                .map(str::to_string)
                .or_else(|| self.path(obj.guid).and_then(|p| class_of_default_subobject(&p)))
                .or_else(|| obj.full_path().and_then(|p| class_of_default_subobject(&p))),
            Target::Dynamic { class, .. } => self.path(class.guid),
        }
    }
}

fn ahead(seq: u32, next: u32) -> u32 {
    seq.wrapping_sub(next) & (MAX_CH_SEQUENCE - 1)
}

/// Decodes and writes back a whole recording; `ix` (the session's layout dump) reads payloads too.
pub fn roundtrip(rec: &Recording, ix: Option<&Index>) -> Report {
    let mut rep = Report::default();
    let mut names = Names { ix, paths: HashMap::new() };
    let mut decoded: Vec<Option<Datagram>> = Vec::with_capacity(rec.datagrams.len());
    let mut sns = std::collections::HashSet::new();
    for d in &rec.datagrams {
        if d.dir == IN && packet::is_sns_challenge(&d.data) {
            sns.insert((d.peer_ip, d.peer_port));
        }
    }
    rep.sns_peers = sns.len() as u64;
    for (i, d) in rec.datagrams.iter().enumerate() {
        if sns.contains(&(d.peer_ip, d.peer_port)) {
            rep.sns_datagrams += 1;
            decoded.push(None);
            continue;
        }
        let side = usize::from(d.dir != IN);
        rep.datagrams[side] += 1;
        match packet::decode(&d.data, d.dir == IN) {
            Ok((dg, sizes)) => {
                rep.cover.framing += sizes.framing as u64;
                match &dg {
                    Datagram::Init { .. } => rep.init += 1,
                    Datagram::Packet(p) => {
                        rep.packets += 1;
                        for e in &p.entries {
                            match e {
                                Entry::Ack { .. } => rep.acks += 1,
                                Entry::Bunch(_) => rep.bunches += 1,
                            }
                        }
                    }
                }
                decoded.push(Some(dg));
            }
            Err(e) => {
                rep.error("packet", format!("datagram {i} ({} bytes): {e}", d.data.len()));
                decoded.push(None);
            }
        }
    }
    // Rebuilt payload bits per bunch; a bunch with none keeps its recorded bits.
    let mut rebuilt: HashMap<At, Bits> = HashMap::new();
    let mut conns: HashMap<([u8; 4], u16), HashMap<u32, Chan>> = HashMap::new();
    let mut resends: Vec<(At, At)> = Vec::new();
    for (i, d) in rec.datagrams.iter().enumerate() {
        let Some(Datagram::Packet(p)) = &decoded[i] else { continue };
        let side = usize::from(d.dir != IN);
        let chans = conns.entry((d.peer_ip, d.peer_port)).or_default();
        for (j, e) in p.entries.iter().enumerate() {
            let Entry::Bunch(b) = e else { continue };
            let at = (i, j);
            let ch = chans.entry(b.ch_index).or_default();
            if b.ch_type != 0 && (b.reliable || b.open) {
                ch.ch_type = b.ch_type;
            }
            if b.open && b.reliable && ch.next[side].is_none() {
                ch.next[side] = Some(b.ch_sequence);
            }
            if !b.reliable {
                take(&mut rep, &mut names, &decoded, &mut rebuilt, ch, side, at, b.ch_index, d.dir == IN);
                continue;
            }
            let next = *ch.next[side].get_or_insert(b.ch_sequence);
            let a = ahead(b.ch_sequence, next);
            if a >= MAX_CH_SEQUENCE / 2 || ch.queued[side].contains_key(&b.ch_sequence) {
                // A resend of what was already taken: it writes back as its first copy does.
                rep.resent += 1;
                if let Some(&first) = ch.first[side].get(&b.ch_sequence) {
                    resends.push((at, first));
                }
                continue;
            }
            ch.first[side].insert(b.ch_sequence, at);
            if a > 0 {
                ch.queued[side].insert(b.ch_sequence, at);
                continue;
            }
            take(&mut rep, &mut names, &decoded, &mut rebuilt, ch, side, at, b.ch_index, d.dir == IN);
            let mut n = (b.ch_sequence + 1) & (MAX_CH_SEQUENCE - 1);
            while let Some(q) = ch.queued[side].remove(&n) {
                take(&mut rep, &mut names, &decoded, &mut rebuilt, ch, side, q, b.ch_index, d.dir == IN);
                n = (n + 1) & (MAX_CH_SEQUENCE - 1);
            }
            ch.next[side] = Some(n);
        }
    }
    for (again, first) in resends {
        match (bunch_at(&decoded, again), bunch_at(&decoded, first), rebuilt.get(&first)) {
            (Some(a), Some(f), Some(bits)) if a.data == f.data => {
                let bits = bits.clone();
                rebuilt.insert(again, bits);
            }
            (Some(a), Some(f), _) if a.data != f.data => rep.resent_differ += 1,
            _ => {}
        }
    }
    for (i, d) in rec.datagrams.iter().enumerate() {
        let side = usize::from(d.dir != IN);
        let Some(dg) = &decoded[i] else { continue };
        let out = match dg {
            Datagram::Init { .. } => packet::encode(dg, d.dir == IN),
            Datagram::Packet(p) => {
                let mut p = p.clone();
                for (j, e) in p.entries.iter_mut().enumerate() {
                    if let (Entry::Bunch(b), Some(bits)) = (e, rebuilt.get(&(i, j))) {
                        b.data = bits.clone();
                    }
                }
                packet::encode(&Datagram::Packet(p), d.dir == IN)
            }
        };
        if out == d.data {
            rep.identical[side] += 1;
        } else {
            rep.error("written back differently", format!("datagram {i} ({} bytes)", d.data.len()));
        }
    }
    rep
}

fn bunch_at(decoded: &[Option<Datagram>], at: At) -> Option<&packet::Bunch> {
    match decoded.get(at.0)? {
        Some(Datagram::Packet(p)) => match p.entries.get(at.1)? {
            Entry::Bunch(b) => Some(b),
            Entry::Ack { .. } => None,
        },
        _ => None,
    }
}

/// One raw bunch taken in channel order: its exports, then its part of a merged bunch.
#[allow(clippy::too_many_arguments)]
fn take(rep: &mut Report, names: &mut Names, decoded: &[Option<Datagram>], rebuilt: &mut HashMap<At, Bits>, ch: &mut Chan, side: usize, at: At, ch_index: u32, from_client: bool) {
    let Some(b) = bunch_at(decoded, at) else { return };
    let mut r = Reader::of(&b.data);
    let mut head = Writer::default();
    if b.has_exports {
        match actor::read_exports(&mut r) {
            Ok(e) => {
                rep.exports += e.entries.len() as u64;
                e.entries.iter().for_each(|o| names.learn(o));
                actor::write_exports(&mut head, &e);
                rep.cover.exports += head.bits.len as u64;
            }
            Err(e) => {
                rep.error("exports", format!("datagram {} channel {ch_index}: {e}", at.0));
                rep.cover.raw += b.data.len as u64;
                return;
            }
        }
    }
    let body_from = r.pos();
    let body = r.rest();
    let part = |p: &mut Partial| {
        let start = p.bits.len;
        p.bits.append(&body);
        p.parts.push((at, start, body.len));
    };
    let merged = if b.partial {
        if b.partial_initial {
            let mut p = Partial { open: b.open, must_be_mapped: b.has_must_be_mapped, bits: Bits::default(), parts: Vec::new() };
            part(&mut p);
            if ch.partial[side].replace(p).is_some() {
                rep.partials_dropped += 1;
            }
        } else if let Some(p) = ch.partial[side].as_mut() {
            part(p);
        } else {
            rep.partials_dropped += 1;
            rep.cover.raw += body.len as u64;
            return;
        }
        // The rebuilt exports wait here until the merged content is written back.
        rebuilt.insert(at, head.bits.clone());
        if !b.partial_final {
            return;
        }
        rep.merged += 1;
        ch.partial[side].take()
    } else {
        Some(Partial { open: b.open, must_be_mapped: b.has_must_be_mapped, bits: body, parts: vec![(at, 0, b.data.len - body_from)] })
    };
    let Some(m) = merged else { return };
    rebuilt.insert(at, head.bits);
    let content = match (ch_index, ch.ch_type) {
        (0, _) | (_, CHTYPE_CONTROL) => Content::Control(control::decode(&m.bits)),
        (_, CHTYPE_ACTOR) => {
            let from_server = !from_client;
            let spawn = m.open && from_server;
            let first = actor::read_actor_bunch_dir(&m.bits, m.must_be_mapped, spawn, from_server, false);
            // The archetype's path (exports just read, or the dump) may name a PlayerController
            // whose trailing NetPlayerIndex byte the first pass could not know about: re-read.
            let player_controller = first
                .spawn
                .as_ref()
                .and_then(|s| s.info.as_ref())
                .is_some_and(|i| {
                    i.net_player_index.is_none()
                        && (names.path(i.archetype.guid).is_some_and(|p| actor::is_player_controller_path(&p))
                            || names.ix.and_then(|ix| ix.class(i.archetype.guid)).is_some_and(actor::is_player_controller_path))
                });
            let bunch = if player_controller {
                actor::read_actor_bunch_dir(&m.bits, m.must_be_mapped, spawn, from_server, true)
            } else {
                first
            };
            Content::Actor(bunch)
        }
        _ => Content::Raw(m.bits.clone()),
    };
    if let Content::Actor(a) = &content
        && let Some(s) = &a.spawn
    {
        ch.actor = Some(s.actor.clone());
        ch.archetype = s.info.as_ref().map(|i| i.archetype.clone());
    }
    let written = count(rep, names, ch, &content, at.0, ch_index);
    if written != m.bits {
        rep.error("bunch content written back differently", format!("datagram {} channel {ch_index}: {} of {} bits", at.0, written.len, m.bits.len));
        return;
    }
    for (pat, start, len) in m.parts {
        let mut w = Writer::default();
        if let Some(h) = rebuilt.remove(&pat) {
            w.bits(&h);
        }
        w.bits(&written.slice(start, start + len));
        rebuilt.insert(pat, w.bits);
    }
}

/// Tallies what a merged bunch decoded to and writes it back.
fn count(rep: &mut Report, names: &Names, ch: &Chan, c: &Content, datagram: usize, ch_index: u32) -> Bits {
    match c {
        Content::Control(ctl) => {
            for m in &ctl.messages {
                *rep.control_messages.entry(m.name().to_string()).or_default() += 1;
            }
            let bits = control::encode(ctl);
            rep.cover.control += (bits.len - ctl.rest.len) as u64;
            rep.cover.raw += ctl.rest.len as u64;
            if ctl.rest.len >= 8 {
                let kind = Reader::of(&ctl.rest).byte().unwrap_or(0);
                rep.error(&format!("control message type {kind} not read"), format!("datagram {datagram}: {} bits", ctl.rest.len));
            }
            bits
        }
        Content::Actor(a) => {
            rep.actor_bunches += 1;
            let mut w = Writer::default();
            if let Some(list) = &a.must_be_mapped {
                w.u16(list.len() as u16);
                list.iter().for_each(|&g| w.u32(g));
                rep.cover.must_be_mapped += w.bits.len as u64;
            }
            if let Some(s) = &a.spawn {
                rep.spawns += 1;
                let before = w.bits.len;
                actor::write_spawn(&mut w, s);
                rep.cover.spawn += (w.bits.len - before) as u64;
            }
            for b in &a.blocks {
                rep.blocks += 1;
                let before = w.bits.len;
                actor::write_block_dir(&mut w, b, a.from_server);
                let payload = b.payload.as_ref().map_or(0, |p| p.0.len);
                rep.cover.block_headers += (w.bits.len - before - payload) as u64;
                match (&b.payload, names.ix) {
                    (Some((bits, _)), Some(ix)) => read_payload(rep, ix, names.class(ch, &b.target).as_deref(), b.has_rep_layout, bits, datagram, ch_index),
                    _ => rep.cover.payloads += payload as u64,
                }
            }
            w.bits(&a.rest);
            rep.cover.raw += a.rest.len as u64;
            if let Some(e) = &a.error {
                rep.error(&format!("actor bunch: {}", e.split(':').next().unwrap_or(e)), format!("datagram {datagram} channel {ch_index}: {e}"));
            }
            w.bits
        }
        Content::Raw(b) => {
            rep.cover.raw += b.len as u64;
            b.clone()
        }
    }
}

/// One content block payload through the layouts: tallied, and written back from its tape.
#[allow(clippy::too_many_arguments)]
fn read_payload(rep: &mut Report, ix: &Index, class: Option<&str>, has_rep_layout: bool, bits: &Bits, datagram: usize, ch_index: u32) {
    let p = props::read_payload(ix, class, has_rep_layout, bits);
    let mut w = Writer::default();
    props::write(&mut w, &p.tape);
    if w.bits != *bits {
        rep.error("payload written back differently", format!("datagram {datagram} channel {ch_index} ({}): {} of {} bits", class.unwrap_or("?"), w.bits.len, bits.len));
    }
    let raw = props::raw_bits(&p.tape) as u64;
    rep.cover.payloads += raw;
    rep.cover.payload_decoded += bits.len as u64 - raw;
    rep.payloads_whole[1] += 1;
    rep.properties += u64::from(p.properties);
    rep.rpcs += u64::from(p.rpcs);
    rep.delta_fields += u64::from(p.delta_fields);
    match p.stop {
        None => rep.payloads_whole[0] += 1,
        Some(why) => {
            // Group by the reason's kind: up to its first object path.
            let kind = why.split(" /").next().unwrap_or(&why).to_string();
            let e = rep.payload_stops.entry(kind).or_default();
            e.0 += 1;
            if e.1.is_empty() {
                e.1 = format!("datagram {datagram} channel {ch_index}: {why}");
            }
        }
    }
}
