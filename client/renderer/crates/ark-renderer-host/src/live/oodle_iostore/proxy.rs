//! IoStore paks discovery, virtual streaming proxy, global bulk reader, and texture-mip reads via IoStore/proxy.

use super::*;

// ---------------------------------------------------------------------------
// 2. Auto-Discovery of ShooterGame/Content/Paks & Virtual Streaming Proxy
// ---------------------------------------------------------------------------

pub(super) fn current_exe_dir() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
}

/// Reads `"paks_dir"` and `"listen_addr"` from a sibling `ark-stream.json` when present.
fn read_stream_config_hints(exe_dir: &Path) -> (Option<PathBuf>, Option<String>) {
    let cfg_path = exe_dir.join(STREAM_CONFIG_FILENAME);
    let Ok(text) = std::fs::read_to_string(&cfg_path) else {
        return (None, None);
    };
    let Ok(val) = serde_json::from_str::<serde_json::Value>(&text) else {
        return (None, None);
    };
    let paks_dir = val
        .get("paks_dir")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from);
    let listen_addr = val
        .get("listen_addr")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string);
    (paks_dir, listen_addr)
}

/// Pure, testable `ShooterGame/Content/Paks` discovery respecting `ASA_PAKS_DIR`, sibling
/// `ark-stream.json`, relative layout from `ArkAscended.exe`, and (on Windows) default Steam path.
pub(crate) fn discover_paks_dir_from(
    exe_dir: Option<&Path>,
    env_override: Option<&Path>,
    allow_default_steam: bool,
) -> Option<PathBuf> {
    if let Some(dir) = env_override.filter(|p| !p.as_os_str().is_empty()) {
        if dir.is_dir() {
            return Some(dir.to_path_buf());
        }
    }

    if let Some(dir) = exe_dir {
        let (cfg_paks, _) = read_stream_config_hints(dir);
        if let Some(p) = cfg_paks.filter(|p| p.is_dir()) {
            return Some(p);
        }
        for rel in [
            "../../Content/Paks",
            "../../../ShooterGame/Content/Paks",
            "ShooterGame/Content/Paks",
            "Content/Paks",
        ] {
            let candidate = dir.join(rel);
            if candidate.is_dir() {
                return Some(candidate);
            }
        }
    }

    if allow_default_steam && cfg!(windows) {
        let steam = PathBuf::from(DEFAULT_STEAM_PAKS_DIR);
        if steam.is_dir() {
            return Some(steam);
        }
    }
    None
}

pub(super) fn discover_paks_dir() -> Option<PathBuf> {
    let exe_dir = current_exe_dir();
    let env_dir = std::env::var_os("ASA_PAKS_DIR").map(PathBuf::from);
    discover_paks_dir_from(exe_dir.as_deref(), env_dir.as_deref(), env_dir.is_none())
}

/// Parsed HTTP endpoint for `asa-client-stream` (`GET /ucas/<stem>` with `Range: bytes=s-e`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct VirtualStreamEndpoint {
    pub(crate) addr: SocketAddr,
    pub(crate) host_header: String,
    pub(crate) base_path: String,
}

impl VirtualStreamEndpoint {
    pub(crate) fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        let rest = trimmed.strip_prefix("http://").unwrap_or(trimmed);
        let (authority, path) = match rest.find('/') {
            Some(i) => (&rest[..i], &rest[i..]),
            None => (rest, ""),
        };
        let addr: SocketAddr = authority.parse().ok()?;
        let base_path = path.trim_end_matches('/').to_string();
        Some(Self {
            addr,
            host_header: authority.to_string(),
            base_path,
        })
    }

    fn request_path_for_stem(&self, stem: &str) -> String {
        if self.base_path.is_empty() {
            format!("/ucas/{stem}")
        } else if self.base_path.ends_with("/ucas") {
            format!("{}/{stem}", self.base_path)
        } else {
            self.base_path.clone()
        }
    }
}

struct VirtualUtocContainer {
    stem: String,
    index: UtocIndex,
}

/// Fallback reader for streamed `.utoc` containers whose `.ucas` is not present on disk
/// (e.g., thin-client `pakchunk99-Windows.utoc` backed by `asa-client-stream` on `127.0.0.1:18791`).
pub(crate) struct VirtualStreamProxy {
    endpoint: VirtualStreamEndpoint,
    containers: Vec<VirtualUtocContainer>,
}

impl VirtualStreamProxy {
    pub(crate) fn new(endpoint: VirtualStreamEndpoint) -> Self {
        Self {
            endpoint,
            containers: Vec::new(),
        }
    }

    pub(crate) fn mount_utoc_bytes(
        &mut self,
        stem: impl Into<String>,
        utoc_bytes: &[u8],
    ) -> Result<usize, IoStoreBulkError> {
        let index = UtocIndex::parse(utoc_bytes)?;
        let count = index.chunk_ids.len();
        self.containers.push(VirtualUtocContainer {
            stem: stem.into(),
            index,
        });
        Ok(count)
    }

    fn contains_chunk(&self, id: &IoChunkId) -> bool {
        self.locate_chunk(id).is_some()
    }

    fn locate_chunk(&self, id: &IoChunkId) -> Option<(usize, usize)> {
        if !id.is_valid() {
            return None;
        }
        for (ci, c) in self.containers.iter().enumerate().rev() {
            if let Some(idx) = c.index.lookup_chunk_index(id) {
                return Some((ci, idx));
            }
        }
        None
    }

    fn fetch_ucas_range(&self, stem: &str, start: u64, len: usize) -> Result<Vec<u8>, IoStoreBulkError> {
        if len == 0 {
            return Ok(Vec::new());
        }
        let end = start
            .checked_add((len - 1) as u64)
            .ok_or_else(|| IoStoreBulkError::Io("virtual proxy range overflow".to_string()))?;
        let mut stream = TcpStream::connect_timeout(&self.endpoint.addr, VIRTUAL_PROXY_TIMEOUT)
            .map_err(|e| IoStoreBulkError::Io(format!("virtual proxy connect {}: {e}", self.endpoint.addr)))?;
        let _ = stream.set_nodelay(true);
        let _ = stream.set_read_timeout(Some(VIRTUAL_PROXY_TIMEOUT));
        let _ = stream.set_write_timeout(Some(VIRTUAL_PROXY_TIMEOUT));

        let req_path = self.endpoint.request_path_for_stem(stem);
        let req = format!(
            "GET {req_path} HTTP/1.1\r\nHost: {}\r\nRange: bytes={start}-{end}\r\nConnection: close\r\n\r\n",
            self.endpoint.host_header
        );
        stream
            .write_all(req.as_bytes())
            .and_then(|_| stream.flush())
            .map_err(|e| IoStoreBulkError::Io(format!("virtual proxy write: {e}")))?;

        let mut reader = BufReader::new(stream);
        let mut status_line = String::new();
        reader
            .read_line(&mut status_line)
            .map_err(|e| IoStoreBulkError::Io(format!("virtual proxy status read: {e}")))?;
        let status_code = status_line
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse::<u16>().ok())
            .unwrap_or(0);
        if status_code != 206 && status_code != 200 {
            return Err(IoStoreBulkError::Io(format!(
                "virtual proxy HTTP {status_code} for {req_path} [{start}-{end}]"
            )));
        }
        loop {
            let mut line = String::new();
            let n = reader
                .read_line(&mut line)
                .map_err(|e| IoStoreBulkError::Io(format!("virtual proxy header read: {e}")))?;
            if n == 0 || line == "\r\n" || line == "\n" {
                break;
            }
        }
        let mut body = vec![0u8; len];
        reader
            .read_exact(&mut body)
            .map_err(|e| IoStoreBulkError::Io(format!("virtual proxy body read ({len} B): {e}")))?;
        Ok(body)
    }

    /// Reads an exact uncompressed byte slice from a streamed `.ucas` container via HTTP Range.
    pub(crate) fn read_chunk_slice(
        &self,
        chunk_id: IoChunkId,
        offset: u64,
        length: usize,
    ) -> Result<Vec<u8>, IoStoreBulkError> {
        if !chunk_id.is_valid() {
            return Err(IoStoreBulkError::InvalidChunkId);
        }
        if length > format::MAX_SAFE_BULK_SLICE_BYTES {
            return Err(IoStoreBulkError::SliceTooLarge {
                requested: length,
                limit: format::MAX_SAFE_BULK_SLICE_BYTES,
            });
        }
        if length == 0 {
            return Ok(Vec::new());
        }
        let (ci, entry_idx) = self
            .locate_chunk(&chunk_id)
            .ok_or(IoStoreBulkError::ChunkNotFound(chunk_id))?;
        let container = &self.containers[ci];
        let ol = *container
            .index
            .offset_lengths
            .get(entry_idx)
            .ok_or(IoStoreBulkError::ChunkNotFound(chunk_id))?;
        let slice_end = offset
            .checked_add(length as u64)
            .ok_or(IoStoreBulkError::SliceOutOfBounds {
                offset,
                length,
                chunk_length: ol.length,
            })?;
        if slice_end > ol.length {
            return Err(IoStoreBulkError::SliceOutOfBounds {
                offset,
                length,
                chunk_length: ol.length,
            });
        }

        let block_size = u64::from(container.index.header.compression_block_size);
        let abs_start = ol
            .offset
            .checked_add(offset)
            .ok_or(IoStoreBulkError::SliceOutOfBounds {
                offset,
                length,
                chunk_length: ol.length,
            })?;
        let abs_end = abs_start
            .checked_add(length as u64)
            .ok_or(IoStoreBulkError::SliceOutOfBounds {
                offset,
                length,
                chunk_length: ol.length,
            })?;
        let first_block = usize::try_from(abs_start / block_size).map_err(|_| IoStoreBulkError::BlockOutOfBounds {
            block_index: usize::MAX,
            block_count: container.index.compression_blocks.len(),
        })?;
        let last_block =
            usize::try_from((abs_end - 1) / block_size).map_err(|_| IoStoreBulkError::BlockOutOfBounds {
                block_index: usize::MAX,
                block_count: container.index.compression_blocks.len(),
            })?;

        let mut out = Vec::with_capacity(length);
        let mut offset_in_block = (abs_start % block_size) as usize;
        let mut remaining = length;

        for bi in first_block..=last_block {
            if remaining == 0 {
                break;
            }
            let blk = container
                .index
                .compression_blocks
                .get(bi)
                .ok_or(IoStoreBulkError::BlockOutOfBounds {
                    block_index: bi,
                    block_count: container.index.compression_blocks.len(),
                })?;
            let expected_uncomp = blk.uncompressed_size as usize;
            if expected_uncomp == 0 || expected_uncomp > format::MAX_SAFE_DECOMPRESSED_BLOCK_BYTES {
                return Err(IoStoreBulkError::TruncatedBlock {
                    block_index: bi,
                    expected: expected_uncomp,
                    actual: 0,
                });
            }
            let raw = self.fetch_ucas_range(&container.stem, blk.offset, blk.compressed_size as usize)?;
            let method = container.index.method_name(blk.compression_method_index)?;
            let decoded = decompress_iostore_block(method, &raw, expected_uncomp).map_err(|detail| {
                IoStoreBulkError::DecompressionFailed {
                    method: method.to_string(),
                    detail,
                }
            })?;
            if offset_in_block >= decoded.len() {
                return Err(IoStoreBulkError::TruncatedBlock {
                    block_index: bi,
                    expected: offset_in_block + 1,
                    actual: decoded.len(),
                });
            }
            let take = remaining.min(decoded.len() - offset_in_block);
            out.extend_from_slice(&decoded[offset_in_block..offset_in_block + take]);
            remaining -= take;
            offset_in_block = 0;
        }
        Ok(out)
    }

    pub(crate) fn read_bulk_descriptor_slice(
        &self,
        desc: &BulkDataDescriptor,
        relative_offset: u64,
        length: usize,
    ) -> Result<Vec<u8>, IoStoreBulkError> {
        if desc.is_unused() {
            return Err(IoStoreBulkError::InvalidBulkDescriptor("BULKDATA_Unused flag is set"));
        }
        if !desc.chunk_id.is_valid() {
            return Err(IoStoreBulkError::InvalidChunkId);
        }
        let base_offset = desc
            .bulk_offset
            .ok_or(IoStoreBulkError::InvalidBulkDescriptor("BulkDataOffset is INDEX_NONE"))?;
        let rel_end = relative_offset
            .checked_add(length as u64)
            .ok_or(IoStoreBulkError::SliceOutOfBounds {
                offset: relative_offset,
                length,
                chunk_length: desc.bulk_size,
            })?;
        if rel_end > desc.bulk_size {
            return Err(IoStoreBulkError::SliceOutOfBounds {
                offset: relative_offset,
                length,
                chunk_length: desc.bulk_size,
            });
        }
        let chunk_offset = base_offset
            .checked_add(relative_offset)
            .ok_or(IoStoreBulkError::SliceOutOfBounds {
                offset: relative_offset,
                length,
                chunk_length: desc.bulk_size,
            })?;

        let resolved_id = if self.contains_chunk(&desc.chunk_id) {
            desc.chunk_id
        } else if desc.is_optional_payload() {
            let opt_id = desc.chunk_id.with_chunk_type(IoChunkType::OptionalBulkData);
            if self.contains_chunk(&opt_id) {
                opt_id
            } else {
                return Err(IoStoreBulkError::ChunkNotFound(desc.chunk_id));
            }
        } else {
            return Err(IoStoreBulkError::ChunkNotFound(desc.chunk_id));
        };
        self.read_chunk_slice(resolved_id, chunk_offset, length)
    }
}

fn discover_virtual_proxy_endpoint() -> Option<VirtualStreamEndpoint> {
    if let Ok(url) = std::env::var("ASA_VIRTUAL_UCAS_URL") {
        if let Some(ep) = VirtualStreamEndpoint::parse(&url) {
            return Some(ep);
        }
    }
    if let Some(exe_dir) = current_exe_dir() {
        let (_, listen_addr) = read_stream_config_hints(&exe_dir);
        if let Some(addr) = listen_addr {
            if let Some(ep) = VirtualStreamEndpoint::parse(&addr) {
                return Some(ep);
            }
        }
    }
    None
}

// ---------------------------------------------------------------------------
// 3. Lazy Process-Wide IoStoreBulkReader Singleton (OnceLock, zero outer lock: the reader's
//    cache is interior-locked only around brief get/insert, disk reads are positional on
//    persistent `&File` handles, and each worker decompresses its own block concurrently)
// ---------------------------------------------------------------------------

static GLOBAL_IOSTORE: OnceLock<IoStoreBulkReader> = OnceLock::new();
static GLOBAL_VIRTUAL_PROXY: OnceLock<Option<VirtualStreamProxy>> = OnceLock::new();

fn mount_paks_into_readers(paks_dir: &Path) -> (IoStoreBulkReader, Option<VirtualStreamProxy>) {
    let mut reader =
        IoStoreBulkReader::with_decompressor(format::DEFAULT_CACHE_CAPACITY_BYTES, Box::new(decompress_iostore_block));
    let mut proxy = discover_virtual_proxy_endpoint().map(VirtualStreamProxy::new);

    let Ok(entries) = std::fs::read_dir(paks_dir) else {
        return (reader, None);
    };
    let mut utocs: Vec<PathBuf> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("utoc"))
        {
            utocs.push(path);
        }
    }
    utocs.sort();

    for utoc in utocs {
        let Some(stem) = utoc.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let ucas_path = paks_dir.join(format!("{stem}.ucas"));
        if ucas_path.is_file() {
            let _ = reader.mount_utoc_file(&utoc);
        } else if let Some(ref mut vp) = proxy {
            if let Ok(bytes) = std::fs::read(&utoc) {
                let _ = vp.mount_utoc_bytes(stem, &bytes);
            }
        }
    }

    let proxy = proxy.filter(|vp| !vp.containers.is_empty());
    (reader, proxy)
}

fn ensure_global_initialized() {
    if GLOBAL_IOSTORE.get().is_some() {
        return;
    }
    let (reader, proxy) = if let Some(paks_dir) = discover_paks_dir() {
        mount_paks_into_readers(&paks_dir)
    } else {
        (
            IoStoreBulkReader::with_decompressor(
                format::DEFAULT_CACHE_CAPACITY_BYTES,
                Box::new(decompress_iostore_block),
            ),
            None,
        )
    };
    let _ = GLOBAL_VIRTUAL_PROXY.set(proxy);
    let _ = GLOBAL_IOSTORE.set(reader);
}

fn global_iostore() -> &'static IoStoreBulkReader {
    ensure_global_initialized();
    GLOBAL_IOSTORE.get().expect("GLOBAL_IOSTORE initialized")
}

fn global_virtual_proxy() -> Option<&'static VirtualStreamProxy> {
    ensure_global_initialized();
    GLOBAL_VIRTUAL_PROXY.get().and_then(Option::as_ref)
}

/// Returns a snapshot of the global IoStore bounded LRU cache telemetry.
#[allow(dead_code)]
pub(crate) fn iostore_stats() -> IoStoreCacheStats {
    global_iostore().stats()
}

// ---------------------------------------------------------------------------
// 4. Nanite Leaf-Cluster Decode Helper (Closes E001)
// ---------------------------------------------------------------------------

/// Decodes a `UStaticMesh`'s Nanite clusters via an explicit [`IoStoreBulkReader`] (and optional
/// [`VirtualStreamProxy`] fallback for streamed `.ucas` containers), fetching ONLY the minimal
/// coarse-to-fine streaming pages needed to satisfy `max_triangles` and `target_lod_error`
/// without holes, parent/child overlap, or full-mesh leaf page blowup.
pub(crate) fn decode_nanite_mesh_with_reader_budgeted<R: MemoryReader>(
    iostore: &IoStoreBulkReader,
    virtual_proxy: Option<&VirtualStreamProxy>,
    reader: &R,
    exe_base: u64,
    static_mesh_ptr: u64,
    target_lod_error: f32,
    max_triangles: usize,
) -> Option<DecodedNaniteMesh> {
    let meta = read_static_mesh_nanite_header(reader, static_mesh_ptr).filter(|m| m.has_nanite_data())?;
    let streamable_desc = read_nanite_streamable_bulk_descriptor(reader, meta.resources_ptr)
        .filter(BulkDataDescriptor::has_iostore_location);

    decode_static_mesh_nanite_budgeted(
        reader,
        exe_base,
        static_mesh_ptr,
        target_lod_error,
        max_triangles,
        |_page_idx, state| {
            let desc = streamable_desc.as_ref()?;
            let bulk_size = state.bulk_size as usize;
            if bulk_size == 0 || bulk_size > nanite::offsets::MAX_SAFE_PAGE_BYTES {
                return None;
            }
            if let Ok(bytes) = iostore.read_nanite_streamable_page_bytes(desc, state) {
                return Some(bytes);
            }
            virtual_proxy.and_then(|proxy| {
                proxy
                    .read_bulk_descriptor_slice(desc, u64::from(state.bulk_offset), bulk_size)
                    .ok()
            })
        },
    )
}

/// Decodes a `UStaticMesh`'s Nanite clusters via an explicit [`IoStoreBulkReader`] (unbounded).
#[cfg(test)]
#[allow(dead_code)]
pub(crate) fn decode_nanite_mesh_with_reader<R: MemoryReader>(
    iostore: &IoStoreBulkReader,
    virtual_proxy: Option<&VirtualStreamProxy>,
    reader: &R,
    exe_base: u64,
    static_mesh_ptr: u64,
    target_lod_error: f32,
) -> Option<DecodedNaniteMesh> {
    decode_nanite_mesh_with_reader_budgeted(
        iostore,
        virtual_proxy,
        reader,
        exe_base,
        static_mesh_ptr,
        target_lod_error,
        usize::MAX,
    )
}

/// Process-wide Nanite IoStore fallback entry point used by `cache_mesh.rs`, enforcing strict
/// per-mesh `max_triangles` so large Nanite assets never decompress all leaf pages or exhaust VRAM.
pub(crate) fn try_decode_nanite_mesh_iostore_budgeted<R: MemoryReader>(
    reader: &R,
    exe_base: u64,
    static_mesh_ptr: u64,
    target_lod_error: f32,
    max_triangles: usize,
) -> Option<DecodedNaniteMesh> {
    let iostore = global_iostore();
    let proxy = global_virtual_proxy();
    if iostore.container_count() == 0 && proxy.is_none() {
        return None;
    }
    decode_nanite_mesh_with_reader_budgeted(
        iostore,
        proxy,
        reader,
        exe_base,
        static_mesh_ptr,
        target_lod_error,
        max_triangles,
    )
}

// ---------------------------------------------------------------------------
// 5. Texture Mip (VT + Non-VT BC1/BC3/BC4/BC5/BC7) IoStore Helper (Closes E003)
// ---------------------------------------------------------------------------

fn read_u32_tarray_local<R: MemoryReader>(reader: &R, addr: u64, max_elems: usize) -> Option<Vec<u32>> {
    let hdr = reader.read_tarray_header(addr)?;
    let count = hdr.num as usize;
    if count == 0 {
        return Some(Vec::new());
    }
    if count > max_elems || !is_valid_user_range(hdr.data, count * 4) {
        return None;
    }
    let mut raw = vec![0u8; count * 4];
    if !reader.read_bytes(hdr.data, &mut raw) {
        return None;
    }
    Some(
        raw.chunks_exact(4)
            .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
            .collect(),
    )
}

fn read_vt_mip_via_proxy<R: MemoryReader>(
    proxy: &VirtualStreamProxy,
    reader: &R,
    exe_base: u64,
    vt_ptr: u64,
    layer_index: u32,
    max_dim: u32,
) -> Option<TextureMipData> {
    let info = read_virtual_texture_info(reader, exe_base, vt_ptr)?;
    if layer_index >= info.num_layers || layer_index >= 8 {
        return None;
    }
    let chunks_hdr = reader
        .read_tarray_header(vt_ptr + VT_CHUNKS)
        .filter(|h| (1..=64).contains(&h.num))?;
    let chunk_index_per_mip = read_u32_tarray_local(reader, vt_ptr + VT_CHUNK_INDEX_PER_MIP, 32)?;
    let tile_offset_in_chunk =
        read_u32_tarray_local(reader, vt_ptr + VT_TILE_OFFSET_IN_CHUNK, 1 << 18).unwrap_or_default();
    let tile_index_per_mip = if !tile_offset_in_chunk.is_empty() {
        read_u32_tarray_local(reader, vt_ptr + VT_TILE_INDEX_PER_MIP, 32)?
    } else {
        Vec::new()
    };
    let tile_index_per_chunk = if !tile_offset_in_chunk.is_empty() {
        read_u32_tarray_local(reader, vt_ptr + VT_TILE_INDEX_PER_CHUNK, 128)?
    } else {
        Vec::new()
    };
    let base_offset_per_mip = if tile_offset_in_chunk.is_empty() {
        read_u32_tarray_local(reader, vt_ptr + VT_BASE_OFFSET_PER_MIP, 32)?
    } else {
        Vec::new()
    };
    let tile_data_offset_per_layer = if tile_offset_in_chunk.is_empty() {
        read_u32_tarray_local(reader, vt_ptr + VT_TILE_DATA_OFFSET_PER_LAYER, 16)?
    } else {
        Vec::new()
    };
    let tile_offset_data_hdr = if tile_offset_in_chunk.is_empty() {
        reader.read_tarray_header(vt_ptr + VT_TILE_OFFSET_DATA)?
    } else {
        Default::default()
    };

    for v_level in 0..info.num_mips {
        let mip_w = (info.block_width >> v_level).max(1);
        let mip_h = (info.block_height >> v_level).max(1);
        if mip_w > max_dim || mip_h > max_dim {
            continue;
        }
        let Some(&chunk_idx) = chunk_index_per_mip.get(v_level as usize) else {
            continue;
        };
        if chunk_idx >= chunks_hdr.num {
            continue;
        }
        let chunk_addr = chunks_hdr.data + u64::from(chunk_idx) * VT_CHUNK_STRIDE;
        if !is_valid_user_range(chunk_addr, VT_CHUNK_STRIDE as usize) {
            continue;
        }
        let Some(chunk_size_in_bytes) = read_u32_le(reader, chunk_addr + VT_CHUNK_SIZE_IN_BYTES) else {
            continue;
        };
        let codec = reader
            .read_u8(chunk_addr + VT_CHUNK_CODEC_TYPE + u64::from(layer_index))
            .unwrap_or(format::VT_CODEC_RAW_GPU);
        if codec != format::VT_CODEC_RAW_GPU {
            continue;
        }
        let Some(desc) = read_vt_chunk_bulk_descriptor(reader, chunk_addr) else {
            continue;
        };
        let read_len = usize::try_from(desc.bulk_size)
            .ok()
            .filter(|&n| n > 0 && n <= format::MAX_SAFE_BULK_SLICE_BYTES)
            .or_else(|| {
                (chunk_size_in_bytes > 0 && (chunk_size_in_bytes as usize) <= format::MAX_SAFE_BULK_SLICE_BYTES)
                    .then_some(chunk_size_in_bytes as usize)
            });
        let Some(read_len) = read_len else {
            continue;
        };
        let Ok(chunk_bytes) = proxy.read_bulk_descriptor_slice(&desc, 0, read_len) else {
            continue;
        };
        let (v2_addresses, v2_offsets) = if tile_offset_in_chunk.is_empty() {
            if v_level >= tile_offset_data_hdr.num {
                continue;
            }
            let tod = tile_offset_data_hdr.data + u64::from(v_level) * VT_TILE_OFFSET_DATA_STRIDE;
            let Some(addrs) = read_u32_tarray_local(reader, tod + VT_TILE_OFFSET_ADDRESSES, 1 << 16) else {
                continue;
            };
            let Some(offs) = read_u32_tarray_local(reader, tod + VT_TILE_OFFSET_OFFSETS, 1 << 16) else {
                continue;
            };
            (addrs, offs)
        } else {
            (Vec::new(), Vec::new())
        };
        let layout = VtMipLayout {
            info,
            v_level,
            layer_index,
            chunk_size_in_bytes,
            tile_offset_in_chunk: &tile_offset_in_chunk,
            tile_index_per_mip: &tile_index_per_mip,
            tile_index_per_chunk: &tile_index_per_chunk,
            chunk_index_per_mip: &chunk_index_per_mip,
            base_offset_per_mip: &base_offset_per_mip,
            tile_data_offset_per_layer: &tile_data_offset_per_layer,
            v2_addresses: &v2_addresses,
            v2_offsets: &v2_offsets,
        };
        if let Ok((mip, decoded, _)) = stitch_vt_mip_from_chunk_bytes(&layout, &chunk_bytes) {
            if decoded > 0 {
                return Some(mip);
            }
        }
    }
    None
}

fn read_non_vt_mip_with_iostore<R: MemoryReader>(
    iostore: &IoStoreBulkReader,
    virtual_proxy: Option<&VirtualStreamProxy>,
    reader: &R,
    exe_base: u64,
    platform: u64,
    max_dim: u32,
) -> Option<TextureMipData> {
    let fmt_id = u32::from(reader.read_u8(platform + PLATFORM_DATA_PIXEL_FORMAT)?);
    let format = resolve_pixel_format(reader, exe_base, fmt_id)?;
    let mips = reader.read_tarray_header(platform + PLATFORM_DATA_MIPS)?;
    if !(1..=16).contains(&mips.num) {
        return None;
    }

    let is_bc = matches!(
        format,
        PixelFormatKind::Bc1
            | PixelFormatKind::Bc2
            | PixelFormatKind::Bc3
            | PixelFormatKind::Bc4
            | PixelFormatKind::Bc5
            | PixelFormatKind::Bc7
    );

    let mut fallback: Option<(u32, u32, BulkDataDescriptor, usize)> = None;
    for i in 0..mips.num {
        let Some(mip_ptr) = reader
            .read_u64(mips.data + u64::from(i) * 8)
            .filter(|&p| is_valid_user_range(p, 0x50))
        else {
            continue;
        };
        let width = u32::from(read_u16_le(reader, mip_ptr + MIP_SIZE_X)?);
        let height = u32::from(read_u16_le(reader, mip_ptr + MIP_SIZE_Y)?);
        if width == 0 || height == 0 || width > 4096 || height > 4096 {
            continue;
        }
        if is_bc && (width < 4 || height < 4 || width % 4 != 0 || height % 4 != 0) {
            continue;
        }
        let expected = expected_mip_bytes(width, height, format);
        if expected == 0 || expected > format::MAX_SAFE_BULK_SLICE_BYTES {
            continue;
        }
        let Some(desc) = BulkDataDescriptor::read_from_memory(reader, mip_ptr + MIP_BULK_DATA) else {
            continue;
        };
        if !desc.has_iostore_location() || (desc.bulk_size as usize) < expected {
            continue;
        }

        if width <= max_dim && height <= max_dim {
            if let Ok(bytes) = iostore
                .read_bulk_descriptor_slice(&desc, 0, expected)
                .or_else(|e| match virtual_proxy {
                    Some(vp) => vp.read_bulk_descriptor_slice(&desc, 0, expected),
                    None => Err(e),
                })
            {
                if bytes.len() == expected {
                    return Some(TextureMipData {
                        width,
                        height,
                        format,
                        bytes,
                    });
                }
            }
        } else if fallback.is_none() {
            fallback = Some((width, height, desc, expected));
        }
    }

    if let Some((width, height, desc, expected)) = fallback {
        if let Ok(bytes) = iostore
            .read_bulk_descriptor_slice(&desc, 0, expected)
            .or_else(|e| match virtual_proxy {
                Some(vp) => vp.read_bulk_descriptor_slice(&desc, 0, expected),
                None => Err(e),
            })
        {
            if bytes.len() == expected {
                return Some(TextureMipData {
                    width,
                    height,
                    format,
                    bytes,
                });
            }
        }
    }
    None
}

/// Reads a high-res (512–1024 px) `UTexture2D` mip (either Virtual Texture via
/// `read_texture2d_vt_mip_with_iostore` or non-VT mip chain via `read_bulk_descriptor_slice`)
/// using an explicit [`IoStoreBulkReader`] (and optional [`VirtualStreamProxy`]).
/// Returns `(mip, is_virtual_texture)`.
pub(crate) fn read_texture_mip_with_reader<R: MemoryReader>(
    iostore: &IoStoreBulkReader,
    virtual_proxy: Option<&VirtualStreamProxy>,
    reader: &R,
    exe_base: u64,
    tex_ptr: u64,
    layer_index: u32,
    max_dim: u32,
) -> Option<(TextureMipData, bool)> {
    if !is_valid_user_range(tex_ptr, 0x168) {
        return None;
    }
    let platform = reader
        .read_u64(tex_ptr + TEX2D_PLATFORM_DATA)
        .filter(|&p| is_valid_user_range(p, 0x38))?;
    let vt_ptr = reader.read_u64(platform + PLATFORM_DATA_VT_DATA).unwrap_or(0);
    if vt_ptr != 0 {
        if let Ok(mip) = iostore.read_texture2d_vt_mip_with_iostore(reader, exe_base, tex_ptr, layer_index, max_dim) {
            return Some((mip, true));
        }
        if let Some(proxy) = virtual_proxy {
            if let Some(mip) = read_vt_mip_via_proxy(proxy, reader, exe_base, vt_ptr, layer_index, max_dim) {
                return Some((mip, true));
            }
        }
    }
    if layer_index > 0 {
        return None;
    }
    read_non_vt_mip_with_iostore(iostore, virtual_proxy, reader, exe_base, platform, max_dim).map(|mip| (mip, false))
}

/// Process-wide texture IoStore fallback entry point used by `cache_tex.rs`.
pub(crate) fn try_read_texture_mip_iostore<R: MemoryReader>(
    reader: &R,
    exe_base: u64,
    tex_ptr: u64,
    layer_index: u32,
    max_dim: u32,
) -> Option<(TextureMipData, bool)> {
    let iostore = global_iostore();
    let proxy = global_virtual_proxy();
    if iostore.container_count() == 0 && proxy.is_none() {
        return None;
    }
    read_texture_mip_with_reader(iostore, proxy, reader, exe_base, tex_ptr, layer_index, max_dim)
}
