//! The net layout dump: what a testmap server's net driver built for a session
//! (`ark_server_abi::netlayout`, asked for with [`NET_LAYOUT_REQ`] while the rig player is still
//! connected, because class net caches live on the connection), which `arknet` decodes property and
//! RPC payloads with (module 3 of the native server). Tab-separated lines:
//! - `G <guid> <outer guid> <object path> <class path>`: every NetGUID the driver assigned
//!   (`FNetGUIDCache::ObjectLookup`); `-` for an object that is gone.
//! - `N <class path> <fields base> <field count> <super class path>`: a class net cache
//!   (`FClassNetCache`), then `F <field net index> <P|R> <name>` per field (property or RPC).
//! - `L <owner path> <class|function> <parent count> <command count>`: a rep layout
//!   (`FRepLayout`), then `P <property> <array index> <cmd start> <cmd end> <role swap index>
//!   <condition> <flags>` per parent and `D <type> <end cmd> <element size> <offset>
//!   <relative handle> <parent index> <property class> <detail>` per command; `detail` is the
//!   enum's name count for a byte property with an enum, the struct's name for a struct, else `-`.
//!
//! Paths have `.` between every level.

/// Request in the testmap's state dir; answered at the next game-mode tick.
pub const NET_LAYOUT_REQ: &str = "net-layout.req";
/// The dump, written atomically next to it.
pub const NET_LAYOUT_TXT: &str = "net-layout.txt";
/// The line arkfix logs once the dump is written.
pub const NET_LAYOUT_DONE: &str = "arkfix: net layout: ";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Guid {
    pub guid: u32,
    pub outer: u32,
    pub path: String,
    pub class: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Field {
    pub index: i32,
    pub rpc: bool,
    pub name: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClassCache {
    pub class: String,
    pub fields_base: i32,
    pub field_count: i32,
    pub super_class: String,
    pub fields: Vec<Field>,
}

impl ClassCache {
    /// `FClassNetCache::GetMaxIndex`: fields of the class and every super.
    pub fn max_index(&self) -> i32 {
        self.fields_base + self.field_count
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Parent {
    pub property: String,
    pub array_index: i32,
    pub cmd_start: u16,
    pub cmd_end: u16,
    pub role_swap: i32,
    pub condition: i32,
    pub flags: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Cmd {
    pub kind: u8,
    pub end_cmd: u16,
    pub element_size: u16,
    pub offset: i32,
    pub relative_handle: u16,
    pub parent: u16,
    pub property_class: String,
    pub detail: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Layout {
    pub owner: String,
    pub function: bool,
    pub parents: Vec<Parent>,
    pub cmds: Vec<Cmd>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Dump {
    pub guids: Vec<Guid>,
    pub classes: Vec<ClassCache>,
    pub layouts: Vec<Layout>,
}

pub fn guid_line(g: &Guid) -> String {
    format!("G\t{}\t{}\t{}\t{}\n", g.guid, g.outer, g.path, g.class)
}

pub fn class_line(c: &ClassCache) -> String {
    format!("N\t{}\t{}\t{}\t{}\n", c.class, c.fields_base, c.field_count, c.super_class)
}

pub fn field_line(f: &Field) -> String {
    format!("F\t{}\t{}\t{}\n", f.index, if f.rpc { "R" } else { "P" }, f.name)
}

pub fn layout_line(l: &Layout) -> String {
    format!("L\t{}\t{}\t{}\t{}\n", l.owner, if l.function { "function" } else { "class" }, l.parents.len(), l.cmds.len())
}

pub fn parent_line(p: &Parent) -> String {
    format!("P\t{}\t{}\t{}\t{}\t{}\t{}\t{:#x}\n", p.property, p.array_index, p.cmd_start, p.cmd_end, p.role_swap, p.condition, p.flags)
}

pub fn cmd_line(c: &Cmd) -> String {
    format!(
        "D\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
        c.kind, c.end_cmd, c.element_size, c.offset, c.relative_handle, c.parent, c.property_class, c.detail
    )
}

fn num<T: std::str::FromStr>(s: Option<&str>, line: usize, what: &str) -> Result<T, String> {
    let s = s.ok_or_else(|| format!("line {line}: no {what}"))?;
    let s2 = s.trim_start_matches("0x");
    if s2.len() != s.len() {
        if let Some(v) = u64::from_str_radix(s2, 16).ok().and_then(|v| v.to_string().parse().ok()) {
            return Ok(v);
        }
    }
    s.parse().map_err(|_| format!("line {line}: {what} {s:?}"))
}

/// Reads a dump back.
pub fn parse(text: &str) -> Result<Dump, String> {
    let mut d = Dump::default();
    for (i, l) in text.lines().enumerate() {
        let n = i + 1;
        let mut f = l.split('\t');
        let s = |x: Option<&str>| x.unwrap_or_default().to_string();
        match f.next() {
            Some("G") => d.guids.push(Guid { guid: num(f.next(), n, "guid")?, outer: num(f.next(), n, "outer")?, path: s(f.next()), class: s(f.next()) }),
            Some("N") => d.classes.push(ClassCache {
                class: s(f.next()),
                fields_base: num(f.next(), n, "fields base")?,
                field_count: num(f.next(), n, "field count")?,
                super_class: s(f.next()),
                fields: Vec::new(),
            }),
            Some("F") => {
                let field = Field { index: num(f.next(), n, "field index")?, rpc: f.next() == Some("R"), name: s(f.next()) };
                d.classes.last_mut().ok_or(format!("line {n}: a field before any class"))?.fields.push(field);
            }
            Some("L") => d.layouts.push(Layout { owner: s(f.next()), function: f.next() == Some("function"), parents: Vec::new(), cmds: Vec::new() }),
            Some("P") => {
                let p = Parent {
                    property: s(f.next()),
                    array_index: num(f.next(), n, "array index")?,
                    cmd_start: num(f.next(), n, "cmd start")?,
                    cmd_end: num(f.next(), n, "cmd end")?,
                    role_swap: num(f.next(), n, "role swap")?,
                    condition: num(f.next(), n, "condition")?,
                    flags: num(f.next(), n, "flags")?,
                };
                d.layouts.last_mut().ok_or(format!("line {n}: a parent before any layout"))?.parents.push(p);
            }
            Some("D") => {
                let c = Cmd {
                    kind: num(f.next(), n, "type")?,
                    end_cmd: num(f.next(), n, "end cmd")?,
                    element_size: num(f.next(), n, "element size")?,
                    offset: num(f.next(), n, "offset")?,
                    relative_handle: num(f.next(), n, "relative handle")?,
                    parent: num(f.next(), n, "parent")?,
                    property_class: s(f.next()),
                    detail: s(f.next()),
                };
                d.layouts.last_mut().ok_or(format!("line {n}: a command before any layout"))?.cmds.push(c);
            }
            _ if l.is_empty() => {}
            _ => return Err(format!("line {n}: not a NetGUID, class cache, field, layout, parent or command")),
        }
    }
    Ok(d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dump_reads_back() {
        let g = Guid { guid: 6, outer: 3, path: "/Game/Maps/TheIsland.TheIsland.PersistentLevel.Rex_C_1".into(), class: "/Game/Dinos/Rex.Rex_C".into() };
        let c = ClassCache { class: "/Script/Engine.Actor".into(), fields_base: 0, field_count: 2, super_class: "-".into(), fields: vec![Field { index: 0, rpc: false, name: "bHidden".into() }, Field { index: 1, rpc: true, name: "ServerUpdate".into() }] };
        let p = Parent { property: "bHidden".into(), array_index: 0, cmd_start: 0, cmd_end: 1, role_swap: -1, condition: 0, flags: 0x10 };
        let cmd = Cmd { kind: 3, end_cmd: 1, element_size: 1, offset: 0x58, relative_handle: 1, parent: 0, property_class: "BoolProperty".into(), detail: "-".into() };
        let l = Layout { owner: "/Script/Engine.Actor".into(), function: false, parents: vec![p.clone()], cmds: vec![cmd.clone()] };
        let text = [guid_line(&g), class_line(&c), field_line(&c.fields[0]), field_line(&c.fields[1]), layout_line(&l), parent_line(&p), cmd_line(&cmd)].concat();
        let d = parse(&text).unwrap();
        assert_eq!(d, Dump { guids: vec![g], classes: vec![c.clone()], layouts: vec![l] });
        assert_eq!(c.max_index(), 2);
        assert!(parse("F\t0\tP\tx\n").unwrap_err().contains("before any class"));
        assert!(parse("Q\n").is_err());
    }
}
