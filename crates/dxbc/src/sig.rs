//! Input/output signatures (ISGN, OSGN, OSG5): what each shader register carries —
//! its semantic, system value, component type and mask. Vulkan needs these to type
//! inputs/outputs and to pick built-ins (position, depth, vertex id...).

#[derive(Clone, Debug)]
pub struct Element {
    pub name: String,
    pub index: u32,
    pub system_value: u32,
    /// 1 uint, 2 sint, 3 float.
    pub component_type: u32,
    pub register: u32,
    pub mask: u8,
    pub stream: u32,
}

impl Element {
    /// Where a vertex shader input is fed from. D3D11 input layouts bind vertex buffers
    /// to inputs by semantic, and Unreal names them ATTRIBUTEn after vertex element n,
    /// while the compiler often places ATTRIBUTEn in another register (859 of 1300
    /// material vertex shaders). So the location is n, not the register.
    pub fn vertex_location(&self) -> u32 {
        if self.name == "ATTRIBUTE" { self.index } else { self.register }
    }
}

pub mod sv {
    pub const POSITION: u32 = 1;
    pub const CLIP_DISTANCE: u32 = 2;
    pub const CULL_DISTANCE: u32 = 3;
    pub const RENDER_TARGET_ARRAY_INDEX: u32 = 4;
    pub const VIEWPORT_ARRAY_INDEX: u32 = 5;
    pub const VERTEX_ID: u32 = 6;
    pub const PRIMITIVE_ID: u32 = 7;
    pub const INSTANCE_ID: u32 = 8;
    pub const IS_FRONT_FACE: u32 = 9;
    pub const SAMPLE_INDEX: u32 = 10;
    pub const TARGET: u32 = 64;
    pub const DEPTH: u32 = 65;
    pub const COVERAGE: u32 = 66;
}

fn u32_at(b: &[u8], o: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(o..o + 4)?.try_into().ok()?))
}

/// Finds a chunk by fourcc and returns its body.
pub fn chunk<'a>(container: &'a [u8], fourcc: &[u8; 4]) -> Option<&'a [u8]> {
    let n = u32_at(container, 28)? as usize;
    for i in 0..n.min(64) {
        let off = u32_at(container, 32 + i * 4)? as usize;
        if container.get(off..off + 4)? == fourcc {
            let size = u32_at(container, off + 4)? as usize;
            return container.get(off + 8..off + 8 + size);
        }
    }
    None
}

/// Parses a signature chunk. `stride` 24 for ISGN/OSGN/PCSG, 28 for OSG5 (stream first).
pub fn parse(body: &[u8], with_stream: bool) -> Option<Vec<Element>> {
    let count = u32_at(body, 0)? as usize;
    let first = u32_at(body, 4)? as usize;
    let stride = if with_stream { 28 } else { 24 };
    let mut out = vec![];
    for i in 0..count {
        let mut e = first + i * stride;
        let stream = if with_stream {
            e += 4;
            u32_at(body, e - 4)?
        } else {
            0
        };
        let name_off = u32_at(body, e)? as usize;
        let name_end = body.get(name_off..)?.iter().position(|&c| c == 0)? + name_off;
        out.push(Element {
            name: String::from_utf8_lossy(&body[name_off..name_end]).into_owned(),
            index: u32_at(body, e + 4)?,
            system_value: u32_at(body, e + 8)?,
            component_type: u32_at(body, e + 12)?,
            register: u32_at(body, e + 16)?,
            mask: *body.get(e + 20)?,
            stream,
        });
    }
    Some(out)
}

pub struct Signatures {
    pub inputs: Vec<Element>,
    pub outputs: Vec<Element>,
}

pub fn read(container: &[u8]) -> Signatures {
    let inputs = chunk(container, b"ISGN").and_then(|b| parse(b, false)).unwrap_or_default();
    let outputs = chunk(container, b"OSG5")
        .and_then(|b| parse(b, true))
        .or_else(|| chunk(container, b"OSGN").and_then(|b| parse(b, false)))
        .unwrap_or_default();
    Signatures { inputs, outputs }
}

/// Writes an ISGN/OSGN chunk body. `rw` per element: for inputs the components the
/// shader reads, for outputs the components it never writes.
pub fn write(elements: &[(Element, u8)]) -> Vec<u8> {
    let mut head = vec![];
    head.extend((elements.len() as u32).to_le_bytes());
    head.extend(8u32.to_le_bytes());
    let mut names: Vec<u8> = vec![];
    let names_at = 8 + 24 * elements.len();
    let mut rows = vec![];
    for (e, rw) in elements {
        let off = (names_at + names.len()) as u32;
        names.extend(e.name.as_bytes());
        names.push(0);
        rows.extend(off.to_le_bytes());
        rows.extend(e.index.to_le_bytes());
        rows.extend(e.system_value.to_le_bytes());
        rows.extend(e.component_type.to_le_bytes());
        rows.extend(e.register.to_le_bytes());
        rows.extend([e.mask, *rw, 0, 0]);
    }
    while names.len() % 4 != 0 {
        names.push(0xab);
    }
    [head, rows, names].concat()
}
