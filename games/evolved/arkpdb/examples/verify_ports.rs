//! Static check of private batch translations. Never execute the game or the candidates.
//! Compare the complete reachable body, excluding trailing alignment and adjacent functions.
use arkpdb::scan::{hash_file_128, pdb_fingerprint, pe_read_bytes};
use iced_x86::{Decoder, DecoderOptions, FlowControl, Instruction, Mnemonic, OpKind, Register};
use object::{Architecture, BinaryFormat, Object, ObjectSection, ObjectSymbol, SectionKind, SymbolKind};
use std::{collections::HashMap, env, fs, path::Path};

#[path = "verify_ports/float_flow.rs"]
mod float_flow;
#[path = "verify_ports/flow.rs"]
mod flow;
#[path = "verify_ports/linked.rs"]
mod linked;
#[path = "verify_ports/pointer_flow.rs"]
mod pointer_flow;

fn leaf(code: &[u8]) -> Option<&[u8]> {
    let mut decoder = Decoder::new(64, code, DecoderOptions::NONE);
    while decoder.can_decode() {
        let ins = decoder.decode();
        if ins.is_invalid() || ins.is_ip_rel_memory_operand() {
            return None;
        }
        if ins.mnemonic() == Mnemonic::Ret && ins.op_count() == 0 {
            return Some(&code[..decoder.position()]);
        }
        if ins.flow_control() != FlowControl::Next {
            return None;
        }
    }
    None
}

// Exact instruction bytes can also prove an internal branch. Follow both
// successors and check that each target is an instruction boundary in this
// function. External dependencies need their own verifier.
fn reachable_body(code: &[u8]) -> Option<&[u8]> {
    walk_body(code, 0, |_, _| None, |_, _| None).map(|end| &code[..end])
}

// A recognized direct transfer either returns to the next instruction or
// exits via a verified tail call. Other transfers must stay in this body.
fn walk_body(
    code: &[u8],
    entry: u64,
    mut direct: impl FnMut(usize, &Instruction) -> Option<()>,
    mut indirect: impl FnMut(usize, &Instruction) -> Option<()>,
) -> Option<usize> {
    let mut pending = vec![0usize];
    let mut ownership = vec![None; code.len()];
    let mut end = 0;
    while let Some(offset) = pending.pop() {
        match *ownership.get(offset)? {
            Some(start) if start == offset => continue,
            Some(_) => return None,
            None => (),
        }
        let ins = Decoder::with_ip(64, &code[offset..], entry + offset as u64, DecoderOptions::NONE).decode();
        let next = offset + ins.len();
        if ins.is_invalid()
            || ins.is_ip_rel_memory_operand()
            || ownership.get(offset..next)?.iter().any(Option::is_some)
        {
            return None;
        }
        ownership[offset..next].fill(Some(offset));
        end = end.max(next);
        match ins.flow_control() {
            FlowControl::Next => pending.push(next),
            FlowControl::Return if ins.mnemonic() == Mnemonic::Ret && ins.op_count() == 0 => (),
            FlowControl::Call if ins.op0_kind() == OpKind::NearBranch64 => {
                direct(offset, &ins)?;
                pending.push(next);
            }
            FlowControl::IndirectCall => {
                indirect(offset, &ins)?;
                pending.push(next);
            }
            FlowControl::IndirectBranch => {
                indirect(offset, &ins)?;
            }
            FlowControl::UnconditionalBranch if direct(offset, &ins).is_some() => (),
            FlowControl::UnconditionalBranch | FlowControl::ConditionalBranch
                if ins.op0_kind() == OpKind::NearBranch64 =>
            {
                pending.push(usize::try_from(ins.near_branch_target().checked_sub(entry)?).ok()?);
                if ins.flow_control() == FlowControl::ConditionalBranch {
                    pending.push(next);
                }
            }
            _ => return None,
        }
    }
    Some(end)
}

// This inventories machine call sites. It does not establish receiver or
// argument equivalence, or add an edge to the verified closure.
fn indirect_slots(code: &[u8], entry: u64) -> Option<Vec<(usize, u64)>> {
    let mut slots = Vec::new();
    walk_body(
        code,
        entry,
        |_, ins| (ins.flow_control() == FlowControl::Call).then_some(()),
        |offset, ins| {
            if ins.op0_kind() != OpKind::Memory
                || !ins.memory_base().is_gpr64()
                || ins.memory_index() != Register::None
                || ins.memory_size().size() != 8
            {
                return None;
            }
            slots.push((offset, ins.memory_displacement64()));
            Some(())
        },
    )?;
    slots.sort_unstable();
    Some(slots)
}

fn reachable_calls(
    code: &[u8],
    entry: u64,
    labels: &[&str],
    reloc: Option<&HashMap<usize, String>>,
) -> Option<(Vec<u8>, HashMap<usize, u32>)> {
    let targets = labels
        .iter()
        .map(|&label| {
            let (rva, _) = label.strip_prefix("dep_")?.split_once('_')?;
            Some((u32::from_str_radix(rva, 16).ok()?, label))
        })
        .collect::<Option<HashMap<_, _>>>()?;
    if targets.len() != labels.len() {
        return None;
    }
    let mut calls = HashMap::new();
    let end = walk_body(
        code,
        entry,
        |offset, ins| {
            if ins.op0_kind() != OpKind::NearBranch64 || ins.len() != 5 || !matches!(code[offset], 0xe8 | 0xe9) {
                return None;
            }
            let pos = offset + 1;
            let rva = if let Some(reloc) = reloc {
                let label = reloc.get(&pos)?;
                let (&rva, _) = targets.iter().find(|(_, target)| **target == label)?;
                if code[pos..pos + 4] != [0; 4] {
                    return None;
                }
                rva
            } else {
                let rva = u32::try_from(ins.near_branch_target()).ok()?;
                if ins.mnemonic() == Mnemonic::Jmp && (entry..entry + code.len() as u64).contains(&u64::from(rva)) {
                    return None;
                }
                targets.get(&rva)?;
                rva
            };
            calls.insert(pos, rva);
            Some(())
        },
        |_, _| None,
    )?;
    if calls.len() < targets.len()
        || targets.keys().any(|id| !calls.values().any(|target| id == target))
        || reloc.is_some_and(|reloc| reloc.len() != calls.len())
    {
        return None;
    }
    let mut normalized = code[..end].to_vec();
    for &pos in calls.keys() {
        normalized[pos..pos + 4].fill(0);
    }
    Some((normalized, calls))
}

fn compare_reachable_calls(
    stock: &[u8],
    entry: u32,
    generated: &[u8],
    abi: &str,
    labels: &[&str],
    reloc: &HashMap<usize, String>,
) -> &'static str {
    match (
        reachable_calls(stock, u64::from(entry), labels, None),
        reachable_calls(generated, 0, labels, Some(reloc)),
    ) {
        (Some(a), Some(b))
            if a == b
                || flow::branch_equivalent(&stock[..a.0.len()], entry, &generated[..b.0.len()], abi, labels, reloc)
                    == Some(true) =>
        {
            "call-flow"
        }
        (Some(_), Some(_)) => "different-flow",
        _ => "unsupported-flow",
    }
}

// MSVC often stores this and the second argument in Win64 home slots,
// then reloads them before a single field access. Recognize only the exact
// register copies below. Compare the entire remaining operation and RET.
// The slots are caller-provided scratch, disjoint from the object.
fn home_slot_access(code: &[u8]) -> Option<Instruction> {
    let mut ops = Decoder::new(64, code, DecoderOptions::NONE)
        .into_iter()
        .collect::<Vec<_>>();
    let ret = ops.pop()?;
    if ret.mnemonic() != Mnemonic::Ret || ret.len() != 1 {
        return None;
    }
    let mut access = ops.pop()?;
    if !matches!(
        access.mnemonic(),
        Mnemonic::Mov | Mnemonic::Movss | Mnemonic::Movsd | Mnemonic::Movzx
    ) || access.memory_index() != Register::None
        || access.has_segment_prefix()
        || access.has_lock_prefix()
        || access.op_count() != 2
    {
        return None;
    }
    let read = access.op1_kind() == OpKind::Memory && access.op0_kind() == OpKind::Register;
    let write = access.op0_kind() == OpKind::Memory && access.op1_kind() == OpKind::Register;
    if !read && !write {
        return None;
    }
    let prelude = &code[..code.len() - ret.len() - access.len()];
    match prelude {
        [] if access.memory_base() == Register::RCX => (),
        [0x48, 0x89, 0x4c, 0x24, 8, 0x48, 0x8b, 0x44, 0x24, 8] if read && access.memory_base() == Register::RAX => {
            access.set_memory_base(Register::RCX)
        }
        [
            0x89,
            0x54,
            0x24,
            16,
            0x48,
            0x89,
            0x4c,
            0x24,
            8,
            0x48,
            0x8b,
            0x44,
            0x24,
            8,
            0x8b,
            0x4c,
            0x24,
            16,
        ] if write && access.memory_base() == Register::RAX && access.op1_register() == Register::ECX => {
            access.set_memory_base(Register::RCX);
            access.set_op1_register(Register::EDX);
        }
        _ => return None,
    }
    Some(access)
}

fn compare(stock: &[u8], generated: &[u8]) -> &'static str {
    if reachable_body(stock).is_some_and(|code| Some(code) == reachable_body(generated)) {
        return "identical";
    }
    match (leaf(stock), leaf(generated)) {
        (Some(a), Some(b)) if home_slot_access(a).is_some_and(|access| Some(access) == home_slot_access(b)) => {
            "home-slots"
        }
        (Some(_), Some(_)) => "different",
        _ => "unsupported",
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    let [exe, idx, obj, rest @ ..] = args.as_slice() else {
        return Err("expected exe, winidx, obj, [flows.tsv]".into());
    };
    let zero_guards = obj == "--float-zero-guards";
    let audit = match rest {
        [mode, tag] if mode == "--float-audit-branches" || mode == "--virtual-audit" => {
            Some((mode == "--virtual-audit", tag.to_str().ok_or("bad audit tag")?))
        }
        _ => None,
    };
    let audit_tag = audit.map(|(_, tag)| tag);
    let manifest = if zero_guards || audit_tag.is_some() {
        String::new()
    } else {
        match rest {
            [] => String::new(),
            [path] | [path, _] => fs::read_to_string(path)?,
            _ => return Err("unexpected arguments".into()),
        }
    };
    let mut flows = HashMap::new();
    let mut pointers = HashMap::new();
    let mut leaves = HashMap::new();
    for line in manifest.lines() {
        let (name, labels) = line.split_once('\t').ok_or("bad call manifest")?;
        if let Some(spec) = labels.strip_prefix("pointers:") {
            let (arity, result) = match spec.split_once(':') {
                None => (spec, pointer_flow::ReturnKind::Byte),
                Some((arity, "pointer")) => (arity, pointer_flow::ReturnKind::Pointer),
                _ => return Err("invalid pointer result mode".into()),
            };
            let argc: usize = arity.parse()?;
            if !name.starts_with("port_") || !(1..=4).contains(&argc) || pointers.insert(name, (argc, result)).is_some()
            {
                return Err("invalid pointer verification row".into());
            }
            continue;
        }
        if let Some(abi) = labels.strip_prefix("registers:") {
            if !name.starts_with("port_") || leaves.insert(name, abi).is_some() {
                return Err("invalid register verification row".into());
            }
            continue;
        }
        let (labels, reachable) = match labels.split_once('\t') {
            None => (labels, false),
            Some((labels, "reachable")) => (labels, true),
            _ => return Err("invalid call verification mode".into()),
        };
        if labels.is_empty()
            || flows
                .insert(name, (labels.split(' ').collect::<Vec<_>>(), reachable))
                .is_some()
        {
            return Err("empty or duplicate call manifest row".into());
        }
    }
    let index = fs::read(idx)?;
    let path = Path::new(exe);
    if index.get(12..28) != Some(&hash_file_128(path)?[..])
        || index.get(28..44) != Some(&pdb_fingerprint(&path.with_extension("pdb"))?[..])
    {
        return Err("stale Windows symbol index".into());
    }
    let image = fs::read(exe)?;
    let pe = object::File::parse(image.as_slice())?;
    if pe.format() != BinaryFormat::Pe || pe.architecture() != Architecture::X86_64 {
        return Err("expected Windows x64 server image".into());
    }
    let sections: Vec<_> = pe
        .sections()
        .filter(|s| s.kind() == SectionKind::Text)
        .map(|s| {
            (
                (s.address() - pe.relative_address_base()) as u32,
                s.data().unwrap_or_default(),
            )
        })
        .collect();
    if zero_guards {
        let [tags] = rest else {
            return Err("expected guard tag list".into());
        };
        for tag in fs::read_to_string(tags)?.lines() {
            let (rva, size) = tag.split_once('_').ok_or("bad guard tag")?;
            let code = pe_read_bytes(&sections, u32::from_str_radix(rva, 16)?, size.parse()?).ok_or("bad guard RVA")?;
            if let Some(tests) = reachable_body(code).and_then(float_flow::zero_guard) {
                let fields = tests
                    .into_iter()
                    .map(|(field, unordered)| {
                        format!(
                            "{}:{}:{}:{}",
                            field.offset,
                            field.width,
                            u8::from(field.signals_quiet_nan),
                            u8::from(unordered)
                        )
                    })
                    .collect::<Vec<_>>();
                println!("{tag}\t{}", fields.join(" "));
            }
        }
        return Ok(());
    }
    let compiled = fs::read(obj)?;
    let linked_bytes = if audit_tag.is_some() {
        None
    } else {
        rest.get(1).map(fs::read).transpose()?
    };
    let linked = linked_bytes.as_deref().map(linked::Image::parse).transpose()?;
    let coff = object::File::parse(compiled.as_slice())?;
    if coff.format() != BinaryFormat::Coff || coff.architecture() != Architecture::X86_64 {
        return Err("expected Windows x64 Rust object".into());
    }
    let mut functions: Vec<_> = coff
        .symbols()
        .filter(|s| s.kind() == SymbolKind::Text && s.is_definition())
        .collect();
    functions.sort_by_key(|s| (s.section_index().map(|i| i.0), s.address()));
    for (i, sym) in functions.iter().enumerate() {
        let name = sym.name()?;
        let pointer_args = pointers.remove(name);
        let leaf_abi = leaves.remove(name);
        let (tag, spec) = if let Some(tag) = name.strip_prefix("port_") {
            (tag, None)
        } else if let Some(flow) = name.strip_prefix("flow_") {
            let end = flow.match_indices('_').nth(1).ok_or("bad caller tag")?.0;
            if audit_tag.is_some() {
                (&flow[..end], None)
            } else {
                (
                    &flow[..end],
                    Some((&flow[end + 1..], flows.remove(name).ok_or("missing call manifest")?)),
                )
            }
        } else {
            continue;
        };
        if audit_tag.is_some_and(|target| target != tag) {
            continue;
        }
        let (rva, size) = tag.split_once('_').ok_or("bad symbol")?;
        let entry = u32::from_str_radix(rva, 16)?;
        let section = coff.section_by_index(sym.section_index().ok_or("no section")?)?;
        let start = sym.address().checked_sub(section.address()).ok_or("bad start")?;
        let end = functions[i + 1..]
            .iter()
            .take_while(|s| s.section_index() == sym.section_index())
            .find(|s| s.address() > sym.address())
            .map_or(section.size(), |s| s.address() - section.address());
        let body = section.data()?.get(start as usize..end as usize).ok_or("bad body")?;
        let stock = pe_read_bytes(&sections, entry, size.parse::<usize>()?).ok_or("bad RVA")?;
        if let Some((slots, _)) = audit {
            if slots {
                for (label, code, start) in [("stock", stock, u64::from(entry)), ("generated", body, 0)] {
                    let sites = indirect_slots(code, start).ok_or("unsupported indirect transfer during slot audit")?;
                    for (site, slot) in sites {
                        println!("{label}\t{site:x}\t{slot:x}");
                    }
                }
            } else {
                float_flow::report_branches("stock", stock);
                float_flow::report_branches("generated", body);
            }
            return Ok(());
        }
        let status = if let Some((abi, (calls, reachable))) = spec {
            let mut reloc = HashMap::new();
            let mut unsupported = false;
            for (off, r) in section.relocations().filter(|(off, _)| (start..end).contains(off)) {
                let object::RelocationTarget::Symbol(id) = r.target() else {
                    unsupported = true;
                    break;
                };
                let symbol = coff.symbol_by_index(id)?;
                if !matches!(
                    r.flags(),
                    object::RelocationFlags::Coff {
                        typ: object::pe::IMAGE_REL_AMD64_REL32
                    }
                ) || !symbol.is_undefined()
                    || reloc
                        .insert((off - start) as usize, symbol.name()?.to_owned())
                        .is_some()
                {
                    unsupported = true;
                    break;
                }
            }
            let status = if unsupported {
                "unsupported-flow"
            } else if reachable {
                compare_reachable_calls(stock, entry, body, abi, &calls, &reloc)
            } else {
                flow::compare(stock, entry, body, abi, &calls, &reloc)
            };
            if let Some(image) = &linked {
                image.check(name, body, &reloc)?;
            }
            status
        } else if reachable_body(body).is_some_and(|b| {
            section
                .relocations()
                .any(|(off, _)| (start..start + b.len() as u64).contains(&off))
        }) {
            "relocation"
        } else {
            if let Some(image) = &linked {
                image.check(name, body, &HashMap::new())?;
            }
            let exact = compare(stock, body);
            if let Some((argc, result)) = pointer_args
                && !matches!(exact, "identical" | "home-slots")
                && let (Some(a), Some(b)) = (reachable_body(stock), reachable_body(body))
                && pointer_flow::equivalent(a, b, argc, result) == Some(true)
            {
                "pointer-flow"
            } else if let Some(abi) = leaf_abi
                && !matches!(exact, "identical" | "home-slots")
                && let (Some(a), Some(b)) = (reachable_body(stock), reachable_body(body))
                && (flow::leaf_equivalent(a, b, abi) == Some(true)
                    || flow::branch_equivalent(a, entry, b, abi, &[], &HashMap::new()) == Some(true))
            {
                "register-flow"
            } else if !matches!(exact, "identical" | "home-slots")
                && let (Some(a), Some(b)) = (reachable_body(stock), reachable_body(body))
                && float_flow::zero_guard(a).is_some()
            {
                match float_flow::equivalent(a, b) {
                    Some(true) => "float-flow",
                    Some(false) => "different-float",
                    None => exact,
                }
            } else {
                exact
            }
        };
        println!("{tag} {status}");
    }
    if audit_tag.is_some() {
        return Err("requested audit symbol is absent from the object".into());
    }
    if !flows.is_empty() || !pointers.is_empty() || !leaves.is_empty() {
        return Err("missing compiled functions".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_branches_include_every_target_and_reject_external_or_overlapping_code() {
        let code = [0x89, 0xc8, 0x85, 0xc9, 0x74, 0x01, 0xc3, 0x31, 0xc0, 0xc3];
        let mut padded = code.to_vec();
        padded.extend([0xcc, 0xcc]);
        assert_eq!(compare(&code, &padded), "identical");
        for (offset, byte) in [(4, 0x75), (5, 0x02), (7, 0x29)] {
            let mut wrong = code;
            wrong[offset] = byte;
            assert_ne!(compare(&code, &wrong), "identical");
        }
        assert_eq!(reachable_body(&[0x74, 0x01, 0x31, 0xc0, 0xc3]), None);
        assert_eq!(reachable_body(&[0xeb, 0x03, 0xc3]), None);
        assert_eq!(reachable_body(&[0xe8, 0, 0, 0, 0, 0xc3]), None);
    }

    #[test]
    fn direct_calls_in_cycles_need_identical_predicates_counts_and_targets() {
        let mut stock = [
            0xbb, 3, 0, 0, 0, // mov ebx,3
            0x85, 0xdb, // test ebx,ebx
            0x74, 9, // jz ret
            0xe8, 0xf2, 0, 0, 0, // call 0x200
            0xff, 0xcb, // dec ebx
            0xeb, 0xf3, // jmp test
            0xc3,
        ];
        let mut generated = stock;
        generated[10..14].fill(0);
        let label = "dep_200_v_0";
        let reloc = HashMap::from([(10, label.to_owned())]);
        let check =
            |stock: &[u8], generated: &[u8]| compare_reachable_calls(stock, 0x100, generated, "v_0", &[label], &reloc);
        assert_eq!(check(&stock, &generated), "call-flow");
        for (offset, wrong) in [(1, 2), (7, 0x75), (17, 0xf4), (10, 0xf3)] {
            let old = std::mem::replace(&mut stock[offset], wrong);
            assert_ne!(check(&stock, &generated), "call-flow");
            stock[offset] = old;
        }
        generated[9..14].fill(0x90);
        assert_ne!(check(&stock, &generated), "call-flow");
        generated[9] = 0xe8;
        generated[10..14].fill(0);
        let wrong = HashMap::from([(10, "dep_201_v_0".to_owned())]);
        assert_ne!(
            compare_reachable_calls(&stock, 0x100, &generated, "v_0", &[label], &wrong),
            "call-flow"
        );
    }

    #[test]
    fn changed_branch_layout_preserves_the_call_guard_arguments_and_result() {
        let stock = [
            0x48, 0x85, 0xc9, // test rcx,rcx
            0x74, 5, // je zero
            0xe9, 0xf6, 0, 0, 0, // jmp 0x200
            0x31, 0xc0, 0xc3, // zero: xor eax,eax; ret
        ];
        let generated = [
            0x31, 0xc0, // xor eax,eax
            0x48, 0x85, 0xc9, // test rcx,rcx
            0x75, 1,    // jne tail
            0xc3, // ret
            0xe9, 0, 0, 0, 0, // tail: jmp dep_200
        ];
        let label = "dep_200_8_8";
        let reloc = HashMap::from([(9, label.to_owned())]);
        let check = |candidate: &[u8]| compare_reachable_calls(&stock, 0x100, candidate, "8_8", &[label], &reloc);
        assert_eq!(check(&generated), "call-flow");
        for (index, wrong) in [(1, 0xc8), (4, 0xd2), (5, 0x74)] {
            let mut candidate = generated;
            candidate[index] = wrong;
            assert_ne!(check(&candidate), "call-flow");
        }
        let wrong = HashMap::from([(9, "dep_201_8_8".to_owned())]);
        assert_ne!(
            compare_reachable_calls(&stock, 0x100, &generated, "8_8", &[label], &wrong),
            "call-flow"
        );
    }

    #[test]
    fn home_slots_require_the_same_operation_and_field() {
        let stock = [
            0x48, 0x89, 0x4c, 0x24, 8, 0x48, 0x8b, 0x44, 0x24, 8, 0x8b, 0x40, 12, 0xc3,
        ];
        assert_eq!(compare(&stock, &[0x8b, 0x41, 12, 0xc3]), "home-slots");
        for wrong in [[0x8b, 0x41, 16, 0xc3], [0x89, 0x41, 12, 0xc3], [0x8b, 0x42, 12, 0xc3]] {
            assert_eq!(compare(&stock, &wrong), "different");
        }
        let set = [
            0x89, 0x54, 0x24, 16, 0x48, 0x89, 0x4c, 0x24, 8, 0x48, 0x8b, 0x44, 0x24, 8, 0x8b, 0x4c, 0x24, 16, 0x89,
            0x48, 12, 0xc3,
        ];
        assert_eq!(compare(&set, &[0x89, 0x51, 12, 0xc3]), "home-slots");
        assert_eq!(compare(&set, &[0x89, 0x41, 12, 0xc3]), "different");
    }

    #[test]
    fn whole_instruction_and_return_required() {
        let get = [0x8b, 0x41, 0x08, 0xc3];
        assert_eq!(compare(&get, &[0x8b, 0x41, 8, 0xc3, 0xcc]), "identical");
        assert_eq!(compare(&get, &[0x8b, 0x41, 12, 0xc3]), "different");
        for bytes in [
            &[0x8b, 0x41, 0xc3][..],
            &[0xe8, 0, 0, 0, 0, 0xc3],
            &[0x8b, 5, 0, 0, 0, 0, 0xc3],
            &[0x75, 1, 0xc3],
        ] {
            assert_eq!(compare(bytes, bytes), "unsupported");
        }
    }

    #[test]
    fn indirect_slot_audit_does_not_certify_the_body() {
        let code = [
            0x48, 0x8b, 0x01, // mov rax,[rcx]
            0xff, 0x90, 0x28, 0, 0, 0, // call [rax+0x28]
            0xc3,
        ];
        assert_eq!(indirect_slots(&code, 0x100), Some(vec![(3, 0x28)]));
        assert_eq!(compare(&code, &code), "unsupported");
    }
}
