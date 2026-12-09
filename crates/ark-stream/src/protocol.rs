//! Compact framed binary RPC protocol over persistent keep-alive TCP.
//!
//! Eliminates HTTP header bloat and per-file TCP/TLS handshakes: one persistent connection
//! multiplexes catalog sync, batched multi-chunk fetches (1 RTT for N chunks), and
//! server-driven spatial prefetch hints.

use std::io::{self, Read, Write};

use crate::texwire_meta::{TexWireMeta, WireCodec};

pub const OP_GET_CATALOG: u8 = 1;
pub const OP_FETCH_CHUNKS: u8 = 2;
pub const OP_SPATIAL_HINT: u8 = 3;

pub const RESP_OK: u8 = 0;
pub const RESP_ERR: u8 = 1;

#[derive(Clone, Debug)]
pub enum Request {
    GetCatalog,
    FetchChunks(Vec<[u8; 32]>),
    /// Player position & velocity from `liblivemods.so` 10–120 Hz stream:
    /// server returns prioritized `(hash, raw_len, is_zstd)` list + pre-fetched chunk blobs
    /// for assets entering view distance!
    SpatialHint {
        x_cm: i32,
        y_cm: i32,
        vx_cm_s: i32,
        vy_cm_s: i32,
        radius_cm: i32,
        max_chunks: u32,
    },
}

#[derive(Clone, Debug)]
pub struct WireChunk {
    pub hash: [u8; 32],
    pub raw_len: u32,
    pub is_zstd: bool,
    pub codec: WireCodec,
    pub texwire: Option<TexWireMeta>,
    pub wire_bytes: Vec<u8>,
}

impl WireChunk {
    pub fn standard(hash: [u8; 32], raw_len: u32, is_zstd: bool, wire_bytes: Vec<u8>) -> Self {
        Self {
            hash,
            raw_len,
            is_zstd,
            codec: if is_zstd { WireCodec::Zstd } else { WireCodec::Raw },
            texwire: None,
            wire_bytes,
        }
    }
}

pub fn write_u32(w: &mut impl Write, v: u32) -> io::Result<()> {
    w.write_all(&v.to_le_bytes())
}

pub fn read_u32(r: &mut impl Read) -> io::Result<u32> {
    let mut b = [0u8; 4];
    r.read_exact(&mut b)?;
    Ok(u32::from_le_bytes(b))
}

pub fn write_i32(w: &mut impl Write, v: i32) -> io::Result<()> {
    w.write_all(&v.to_le_bytes())
}

pub fn read_i32(r: &mut impl Read) -> io::Result<i32> {
    let mut b = [0u8; 4];
    r.read_exact(&mut b)?;
    Ok(i32::from_le_bytes(b))
}

pub fn write_request(w: &mut impl Write, req: &Request) -> io::Result<()> {
    match req {
        Request::GetCatalog => {
            w.write_all(&[OP_GET_CATALOG])?;
        }
        Request::FetchChunks(hashes) => {
            w.write_all(&[OP_FETCH_CHUNKS])?;
            write_u32(w, hashes.len() as u32)?;
            for h in hashes {
                w.write_all(h)?;
            }
        }
        Request::SpatialHint {
            x_cm,
            y_cm,
            vx_cm_s,
            vy_cm_s,
            radius_cm,
            max_chunks,
        } => {
            w.write_all(&[OP_SPATIAL_HINT])?;
            write_i32(w, *x_cm)?;
            write_i32(w, *y_cm)?;
            write_i32(w, *vx_cm_s)?;
            write_i32(w, *vy_cm_s)?;
            write_i32(w, *radius_cm)?;
            write_u32(w, *max_chunks)?;
        }
    }
    w.flush()
}

pub fn read_request(r: &mut impl Read) -> io::Result<Option<Request>> {
    let mut op = [0u8; 1];
    match r.read_exact(&mut op) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    }
    match op[0] {
        OP_GET_CATALOG => Ok(Some(Request::GetCatalog)),
        OP_FETCH_CHUNKS => {
            let count = read_u32(r)? as usize;
            let mut hashes = Vec::with_capacity(count);
            for _ in 0..count {
                let mut h = [0u8; 32];
                r.read_exact(&mut h)?;
                hashes.push(h);
            }
            Ok(Some(Request::FetchChunks(hashes)))
        }
        OP_SPATIAL_HINT => Ok(Some(Request::SpatialHint {
            x_cm: read_i32(r)?,
            y_cm: read_i32(r)?,
            vx_cm_s: read_i32(r)?,
            vy_cm_s: read_i32(r)?,
            radius_cm: read_i32(r)?,
            max_chunks: read_u32(r)?,
        })),
        other => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("unknown RPC op {other}"),
        )),
    }
}

pub fn write_chunks_response(w: &mut impl Write, chunks: &[WireChunk]) -> io::Result<()> {
    w.write_all(&[RESP_OK])?;
    write_u32(w, chunks.len() as u32)?;
    for c in chunks {
        w.write_all(&c.hash)?;
        write_u32(w, c.raw_len)?;
        w.write_all(&[c.codec as u8])?;
        if c.codec.is_texwire() {
            let meta = c.texwire.ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "texwire chunk missing TexWireMeta",
                )
            })?;
            w.write_all(&meta.encode_compact())?;
        }
        write_u32(w, c.wire_bytes.len() as u32)?;
        w.write_all(&c.wire_bytes)?;
    }
    w.flush()
}

pub fn read_chunks_response(r: &mut impl Read) -> io::Result<Vec<WireChunk>> {
    let mut status = [0u8; 1];
    r.read_exact(&mut status)?;
    if status[0] != RESP_OK {
        return Err(io::Error::new(io::ErrorKind::Other, "server error response"));
    }
    let count = read_u32(r)? as usize;
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        let mut hash = [0u8; 32];
        r.read_exact(&mut hash)?;
        let raw_len = read_u32(r)?;
        let mut flag = [0u8; 1];
        r.read_exact(&mut flag)?;
        let codec = WireCodec::from_byte(flag[0])?;
        let texwire = if codec.is_texwire() {
            let mut raw_meta = [0u8; TexWireMeta::COMPACT_LEN];
            r.read_exact(&mut raw_meta)?;
            Some(TexWireMeta::decode_compact(&raw_meta)?)
        } else {
            None
        };
        let wire_len = read_u32(r)? as usize;
        let mut wire_bytes = vec![0u8; wire_len];
        r.read_exact(&mut wire_bytes)?;
        out.push(WireChunk {
            hash,
            raw_len,
            is_zstd: codec == WireCodec::Zstd,
            codec,
            texwire,
            wire_bytes,
        });
    }
    Ok(out)
}
