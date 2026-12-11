//! `dump <file or folder> <hash|list>`: prints one shader's declarations and instructions, numbered the
//! way `difftest --probe` counts them, with operand modifiers (`-r8.y`, `|r2.x|`).
use dxbc::decode::{Comps, Index, Modifier, Operand};

fn operand(o: &Operand) -> String {
    let idx: Vec<String> = o
        .index
        .iter()
        .map(|i| match i {
            Index::Imm(n) => n.to_string(),
            Index::Rel(r) => format!("{}", operand(r)),
            Index::ImmPlusRel(n, r) => format!("{n}+{}", operand(r)),
        })
        .collect();
    let comps = match o.comps {
        Comps::Mask(m) if m != 0 => format!(".{}", (0..4).filter(|k| m & (1 << k) != 0).map(|k| b"xyzw"[k] as char).collect::<String>()),
        Comps::Swizzle(s) => format!(".{}", s.iter().map(|&k| b"xyzw"[k as usize] as char).collect::<String>()),
        Comps::Select(k) => format!(".{}", b"xyzw"[k as usize] as char),
        _ => String::new(),
    };
    let imm = if o.imm.is_empty() { String::new() } else { format!("{:x?}", o.imm) };
    let base = format!("ty{}[{}]{comps}{imm}", o.ty, idx.join(","));
    match o.modifier {
        Modifier::None => base,
        Modifier::Neg => format!("-{base}"),
        Modifier::Abs => format!("|{base}|"),
        Modifier::AbsNeg => format!("-|{base}|"),
    }
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    dxbc::each_shader([&a[1]], |h, blob| {
        // `dump <file or folder> list` prints every shader's hash and stage (0 pixel, 1 vertex, 2 geometry, 5 compute).
        if a[2] == "list" {
            if let Some(p) = dxbc::program(blob) {
                println!("{h:016x} {}", p.stage);
            }
            return;
        }
        if format!("{h:016x}") != a[2] {
            return;
        }
        let prog = dxbc::program(blob).unwrap();
        let sigs = dxbc::sig::read(blob);
        for (side, list) in [("in", &sigs.inputs), ("out", &sigs.outputs)] {
            for e in list.iter() {
                println!("  {side:<3} {}{} reg {} mask {:#x} sv {} type {}", e.name, e.index, e.register, e.mask, e.system_value, e.component_type);
            }
        }
        for (k, ins) in dxbc::decode::decode(&prog.tokens).unwrap().iter().enumerate() {
            let ops: Vec<String> = ins.operands.iter().map(operand).collect();
            let raw = if ins.raw.is_empty() { String::new() } else { format!(" raw={:?}", ins.raw) };
            println!("{k:>4} {:<22} {}{raw} ctl={:#x}", dxbc::opcode_name(ins.op), ops.join(", "), ins.control);
        }
    });
}
