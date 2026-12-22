//! Reads a RenderDoc recording exported as `<name>.zip.xml` + `<name>.zip`: the calls as a tree per chunk, and the
//! byte blobs they refer to.
use quick_xml::Reader;
use quick_xml::events::{BytesStart, Event};
use rayon::prelude::*;
use std::path::{Path, PathBuf};

pub type Error = Box<dyn std::error::Error + Send + Sync>;

/// One value of a call. Leaves hold their number as raw bits (floats as `f32` bits, bools as 0/1).
#[derive(Debug, Default, Clone)]
pub struct Node {
    pub name: String,
    pub tag: Tag,
    pub text: String,
    pub children: Vec<Node>,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum Tag {
    #[default]
    Struct,
    Array,
    Null,
    Uint,
    Int,
    Enum,
    Float,
    Bool,
    Text,
    Id,
    Blob,
}

impl Node {
    pub fn get(&self, name: &str) -> Result<&Node, Error> {
        self.find(name).ok_or_else(|| format!("no `{name}` in `{}`", self.name).into())
    }
    pub fn find(&self, name: &str) -> Option<&Node> {
        self.children.iter().find(|c| c.name == name)
    }
    pub fn u64(&self) -> u64 {
        match self.tag {
            Tag::Bool => (self.text == "true") as u64,
            Tag::Float => self.text.parse::<f32>().unwrap_or(0.0).to_bits() as u64,
            Tag::Int => self.text.parse::<i64>().unwrap_or(0) as u64,
            _ => self.text.parse().unwrap_or_else(|_| self.text.parse::<i64>().unwrap_or(0) as u64),
        }
    }
    pub fn u32(&self) -> u32 {
        self.u64() as u32
    }
    pub fn f32(&self) -> f32 {
        f32::from_bits(self.u32())
    }
    pub fn num(&self, name: &str) -> Result<u32, Error> {
        Ok(self.get(name)?.u32())
    }
    pub fn id(&self, name: &str) -> Result<u64, Error> {
        Ok(self.get(name)?.u64())
    }
    pub fn ids(&self, name: &str) -> Result<Vec<u64>, Error> {
        Ok(self.get(name)?.children.iter().map(Node::u64).collect())
    }
    pub fn nums(&self, name: &str) -> Result<Vec<u32>, Error> {
        Ok(self.get(name)?.children.iter().map(Node::u32).collect())
    }
    /// Every number below this node in order: a D3D11 description whose fields are all 4 bytes wide.
    pub fn words(&self) -> Vec<u32> {
        let mut out = vec![];
        self.each_leaf(&mut |n| out.push(n.u32()));
        out
    }
    fn each_leaf(&self, f: &mut impl FnMut(&Node)) {
        match self.tag {
            Tag::Struct | Tag::Array => self.children.iter().for_each(|c| c.each_leaf(f)),
            Tag::Null | Tag::Text => {}
            _ => f(self),
        }
    }
}

/// One recorded call: what it was, when the game made it and how long it took there (microseconds).
#[derive(Debug, Clone)]
pub struct Chunk {
    pub id: u32,
    pub name: String,
    pub thread: u32,
    pub at_us: f64,
    pub took_us: f64,
    pub root: Node,
}

pub struct Recording {
    pub chunks: Vec<Chunk>,
    pub blobs: Vec<Vec<u8>>,
}

fn attr(e: &BytesStart, key: &str) -> Option<String> {
    let a = e.try_get_attribute(key).ok()??;
    Some(String::from_utf8_lossy(&a.value).into_owned())
}

fn tag_of(e: &BytesStart) -> Tag {
    match e.name().as_ref() {
        b"struct" | b"chunk" => Tag::Struct,
        b"array" => Tag::Array,
        b"null" => Tag::Null,
        b"uint" => Tag::Uint,
        b"int" => Tag::Int,
        b"enum" => Tag::Enum,
        b"float" => Tag::Float,
        b"bool" => Tag::Bool,
        b"ResourceId" => Tag::Id,
        b"buffer" => Tag::Blob,
        _ => Tag::Text,
    }
}

fn read_chunks(path: &Path) -> Result<Vec<Chunk>, Error> {
    let mut r = Reader::from_file(path)?;
    let mut buf = Vec::new();
    let mut out: Vec<Chunk> = vec![];
    let mut stack: Vec<Node> = vec![];
    let mut head: Option<Chunk> = None;
    let mut per_us = 1.0;
    let node = |e: &BytesStart| Node { name: attr(e, "name").unwrap_or_default(), tag: tag_of(e), ..Default::default() };
    loop {
        match r.read_event_into(&mut buf)? {
            Event::Start(e) if e.name().as_ref() == b"chunk" => {
                let n = |k: &str| attr(&e, k).and_then(|v| v.parse::<f64>().ok()).unwrap_or(0.0);
                head = Some(Chunk {
                    id: n("id") as u32,
                    name: attr(&e, "name").unwrap_or_default(),
                    thread: n("threadID") as u32,
                    at_us: n("timestamp") / per_us,
                    took_us: n("duration") / per_us,
                    root: Node::default(),
                });
                stack.push(node(&e));
            }
            Event::Start(e) if head.is_some() => stack.push(node(&e)),
            Event::Empty(e) if e.name().as_ref() == b"timebase" => {
                per_us = attr(&e, "frequency").and_then(|v| v.parse().ok()).unwrap_or(1.0);
            }
            Event::Empty(e) if head.is_some() => {
                let n = node(&e);
                stack.last_mut().ok_or("value outside a call")?.children.push(n);
            }
            Event::Text(t) => {
                if let Some(top) = stack.last_mut()
                    && !matches!(top.tag, Tag::Struct | Tag::Array)
                {
                    top.text.push_str(&t.decode()?);
                }
            }
            Event::End(_) => {
                if let Some(done) = stack.pop() {
                    match stack.last_mut() {
                        Some(parent) => parent.children.push(done),
                        None => {
                            let mut c = head.take().ok_or("unbalanced call")?;
                            c.root = done;
                            out.push(c);
                        }
                    }
                }
            }
            Event::Eof => return Ok(out),
            _ => {}
        }
        buf.clear();
    }
}

fn read_blobs(path: &Path) -> Result<Vec<Vec<u8>>, Error> {
    let count = zip::ZipArchive::new(std::fs::File::open(path)?)?.len();
    let workers = 8.min(count.max(1));
    let parts: Result<Vec<Vec<(usize, Vec<u8>)>>, Error> = (0..workers)
        .into_par_iter()
        .map(|w| {
            let mut z = zip::ZipArchive::new(std::io::BufReader::with_capacity(1 << 20, std::fs::File::open(path)?))?;
            (w..count)
                .step_by(workers)
                // The recording's thumbnail sits in the same file under a name that is not a number.
                .filter_map(|i| {
                    let index = z.name_for_index(i)?.ok()?.parse::<usize>().ok()?;
                    Some((i, index))
                })
                .collect::<Vec<_>>()
                .into_iter()
                .map(|(i, index)| {
                    let mut f = z.by_index(i)?;
                    let mut v = Vec::with_capacity(f.size() as usize);
                    std::io::Read::read_to_end(&mut f, &mut v)?;
                    Ok((index, v))
                })
                .collect()
        })
        .collect();
    let mut out = vec![];
    for (i, v) in parts?.into_iter().flatten() {
        if out.len() <= i {
            out.resize_with(i + 1, Vec::new);
        }
        out[i] = v;
    }
    Ok(out)
}

impl Recording {
    /// `path` is the `.zip.xml` file; the data sits next to it as `.zip`.
    pub fn load(path: &Path) -> Result<Self, Error> {
        let zip = PathBuf::from(path.to_string_lossy().strip_suffix(".xml").ok_or("expected a .zip.xml file")?);
        let (chunks, blobs) = rayon::join(|| read_chunks(path), || read_blobs(&zip));
        Ok(Self { chunks: chunks?, blobs: blobs? })
    }
    pub fn blob(&self, n: &Node) -> &[u8] {
        self.blobs.get(n.u64() as usize).map_or(&[], |v| v)
    }
}
