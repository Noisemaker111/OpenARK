//! The type layout dump: every native class and struct a running server holds, with its size,
//! alignment and the offset of each property it declares, as that platform's compiler laid them out
//! (`ark_server_abi::typelayout`, asked for with [`TYPE_LAYOUT_REQ`] on a testmap). The Linux server
//! has no debug info, so this is where Linux field offsets come from: `pdbscan map --linux-layout`
//! lines it up with the Windows server PDB. Same source, different compiler and platform `#if`s:
//! `AActor` sits 8 bytes lower on Linux from +0x88 on, `UWorld` 0x20 lower around `TimeSeconds`.
//! Tab-separated lines:
//! - `S <path> <Class|ScriptStruct> <size> <min alignment> <super path|->`: a native class or
//!   struct (`/Script/Engine.Actor`), then
//! - `P <name> <property class> <offset> <element size> <array dim> <bool>` per property it declares
//!   (not inherited), in declaration order; `bool` is `<field size>/<byte offset>/<byte mask>/<field mask>`
//!   for a `BoolProperty`, else `-`.
//!
//! Numbers are hex with `0x` except the array dim and the bool bytes.

/// Request in the testmap's state dir; answered at the next game-mode tick.
pub const TYPE_LAYOUT_REQ: &str = "type-layout.req";
/// The dump, written atomically next to it.
pub const TYPE_LAYOUT_TXT: &str = "type-layout.txt";
/// The line arkfix logs once the dump is written.
pub const TYPE_LAYOUT_DONE: &str = "arkfix: type layout: ";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Prop {
    pub name: String,
    pub class: String,
    pub offset: u32,
    pub size: u32,
    pub dim: u32,
    /// `UBoolProperty` `FieldSize`, `ByteOffset`, `ByteMask`, `FieldMask`.
    pub bool: Option<[u8; 4]>,
}

impl Prop {
    /// A bitfield bool's bit counted from the start of its struct; `None` for any other property and
    /// for a native `bool` (field mask 0xff), which owns its whole byte.
    pub fn bit(&self) -> Option<u64> {
        let [_, byte, mask, field] = self.bool?;
        (field != 0xff && mask != 0).then(|| (u64::from(self.offset) + u64::from(byte)) * 8 + u64::from(mask.trailing_zeros()))
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Struct {
    pub path: String,
    pub kind: String,
    pub size: u32,
    pub align: u32,
    pub sup: Option<String>,
    pub props: Vec<Prop>,
}

impl Struct {
    /// The name without its package: `Actor` for `/Script/Engine.Actor`.
    pub fn name(&self) -> &str {
        self.path.rsplit('.').next().unwrap_or(&self.path)
    }
}

pub fn struct_line(s: &Struct) -> String {
    format!("S\t{}\t{}\t{:#x}\t{:#x}\t{}\n", s.path, s.kind, s.size, s.align, s.sup.as_deref().unwrap_or("-"))
}

pub fn prop_line(p: &Prop) -> String {
    let b = p.bool.map_or("-".to_string(), |[a, b, c, d]| format!("{a}/{b}/{c}/{d}"));
    format!("P\t{}\t{}\t{:#x}\t{:#x}\t{}\t{b}\n", p.name, p.class, p.offset, p.size, p.dim)
}

fn hex(s: &str, line: usize) -> Result<u32, String> {
    u32::from_str_radix(s.trim_start_matches("0x"), 16).map_err(|_| format!("line {line}: bad number {s:?}"))
}

pub fn parse(text: &str) -> Result<Vec<Struct>, String> {
    let mut out: Vec<Struct> = Vec::new();
    for (i, line) in text.lines().enumerate().map(|(i, l)| (i + 1, l)) {
        let f: Vec<&str> = line.split('\t').collect();
        match f.as_slice() {
            ["S", path, kind, size, align, sup] => out.push(Struct {
                path: path.to_string(),
                kind: kind.to_string(),
                size: hex(size, i)?,
                align: hex(align, i)?,
                sup: (*sup != "-").then(|| sup.to_string()),
                props: Vec::new(),
            }),
            ["P", name, class, offset, size, dim, b] => {
                let bool = match *b {
                    "-" => None,
                    b => {
                        let v: Vec<u8> = b.split('/').map(|x| x.parse().map_err(|_| format!("line {i}: bad bool {b:?}"))).collect::<Result<_, _>>()?;
                        Some(<[u8; 4]>::try_from(v).map_err(|_| format!("line {i}: bad bool {b:?}"))?)
                    }
                };
                let prop = Prop { name: name.to_string(), class: class.to_string(), offset: hex(offset, i)?, size: hex(size, i)?, dim: dim.parse().map_err(|_| format!("line {i}: bad dim"))?, bool };
                out.last_mut().ok_or(format!("line {i}: a property before any struct"))?.props.push(prop);
            }
            [""] => {}
            _ => return Err(format!("line {i}: not a layout line: {line:?}")),
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_parse_back_and_bitfield_bools_name_their_bit() {
        let s = Struct {
            path: "/Script/Engine.Actor".into(),
            kind: "Class".into(),
            size: 0x470,
            align: 8,
            sup: Some("/Script/CoreUObject.Object".into()),
            props: vec![
                Prop { name: "bHidden".into(), class: "BoolProperty".into(), offset: 0x81, size: 1, dim: 1, bool: Some([1, 0, 4, 4]) },
                Prop { name: "bNative".into(), class: "BoolProperty".into(), offset: 0x90, size: 1, dim: 1, bool: Some([1, 0, 1, 0xff]) },
                Prop { name: "Owner".into(), class: "ObjectProperty".into(), offset: 0x90, size: 8, dim: 1, bool: None },
            ],
        };
        let text = struct_line(&s) + &s.props.iter().map(prop_line).collect::<String>();
        assert!(text.starts_with("S\t/Script/Engine.Actor\tClass\t0x470\t0x8\t/Script/CoreUObject.Object\nP\tbHidden\tBoolProperty\t0x81\t0x1\t1\t1/0/4/4\n"));
        let back = parse(&text).unwrap();
        assert_eq!(back, vec![s]);
        assert_eq!(back[0].name(), "Actor");
        assert_eq!(back[0].props[0].bit(), Some(0x81 * 8 + 2));
        assert_eq!(back[0].props[1].bit(), None);
        assert_eq!(back[0].props[2].bit(), None);
        assert!(parse("P\tx\tIntProperty\t0x0\t0x4\t1\t-\n").is_err());
    }
}
