//! Single-function typed register, field, callee, and branch dataflow summary.
use super::{exact_mem_rw, format_rw, func_class, is_boilerplate, norm_reg, pe_func_slice};
use crate::linux_index::{default_map_path, LinuxMap};
use crate::scan::{demangle_full, is_notable_f32, is_notable_f64, is_notable_int_const, pe_read_bytes, pe_string_at};
use crate::types::{InheritedField, Types};
use crate::win_index::{WinIndex, RW_READ};
use iced_x86::{Decoder, DecoderOptions, Instruction, InstructionInfoFactory, Mnemonic, OpKind, Register};
use object::{Object, ObjectSection, SectionKind};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

struct ClassLayout {
    name: String,
    fields: Vec<InheritedField>,
    virtuals: HashMap<u32, String>,
    /// offset -> pointee class name for 1-hop pointer type propagation
    ptr_fields: HashMap<u64, String>,
}

fn load_class_layout(types: &Types, name: &str) -> Option<ClassLayout> {
    let (resolved, ti) = types.find_class(name)?;
    let fields = types.all_fields(ti);
    let virtuals = types.all_virtuals(ti);
    let mut ptr_fields = HashMap::new();
    for f in &fields {
        if let Some(target) = types.pointee_class(f.ty) {
            ptr_fields.insert(f.offset, target);
        }
    }
    Some(ClassLayout {
        name: resolved,
        fields,
        virtuals,
        ptr_fields,
    })
}

fn field_label(layout: &ClassLayout, disp: u64) -> Option<String> {
    // Prefer exact offset match; else enclosing array/struct field
    let matches: Vec<&InheritedField> = layout
        .fields
        .iter()
        .filter(|f| f.offset == disp)
        .collect();
    if !matches.is_empty() {
        if matches.len() == 1 {
            let f = matches[0];
            return Some(format!("{} ({})", f.name, f.ty_name));
        }
        // Multiple bitfields sharing the same byte/word offset
        let names: Vec<String> = matches
            .iter()
            .take(4)
            .map(|f| {
                if let Some((p, _)) = f.bitfield {
                    format!("{}:b{p}", f.name)
                } else {
                    f.name.clone()
                }
            })
            .collect();
        let more = if matches.len() > 4 { format!("+{}", matches.len() - 4) } else { String::new() };
        return Some(format!("[{}{more}]", names.join("|")));
    }
    // Enclosing array / embedded struct field
    if let Some(f) = layout
        .fields
        .iter()
        .find(|f| disp > f.offset && disp < f.offset + f.size)
    {
        return Some(format!("{}+{:#x} ({})", f.name, disp - f.offset, f.ty_name));
    }
    None
}

/// Infer pointer parameter classes from a demangled MSVC signature.
fn parse_sig_param_classes(full_sig: &str, is_member: bool) -> Vec<(Register, String)> {
    let Some(l) = full_sig.find('(') else { return vec![] };
    let Some(r) = full_sig.rfind(')') else { return vec![] };
    let inside = full_sig[l + 1..r].trim();
    if inside.is_empty() || inside == "void" {
        return vec![];
    }
    let regs: &[Register] = if is_member {
        &[Register::RDX, Register::R8, Register::R9]
    } else {
        &[Register::RCX, Register::RDX, Register::R8, Register::R9]
    };
    let mut out = Vec::new();
    // Split top-level commas (respecting <...>)
    let mut depth = 0i32;
    let mut start = 0usize;
    let mut params = Vec::new();
    for (i, ch) in inside.char_indices() {
        match ch {
            '<' => depth += 1,
            '>' => depth -= 1,
            ',' if depth == 0 => {
                params.push(inside[start..i].trim());
                start = i + 1;
            }
            _ => {}
        }
    }
    params.push(inside[start..].trim());

    for (pi, p) in params.iter().enumerate() {
        let Some(&reg) = regs.get(pi) else { break };
        if p.contains('*') || p.contains('&') {
            // Look for `class Foo *` or `struct Bar &`
            for kw in ["class ", "struct "] {
                if let Some(pos) = p.find(kw) {
                    let rest = &p[pos + kw.len()..];
                    let cname: String = rest
                        .chars()
                        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == ':')
                        .collect();
                    if !cname.is_empty() && !cname.starts_with("TArray") && !cname.starts_with("TMap") {
                        out.push((reg, cname));
                        break;
                    }
                }
            }
        }
    }
    out
}

/// Infer return class from `Cast<T>`, `CastChecked<T>`, and well-known UE4/ARK getters.
fn infer_callee_return_class(pretty: &str) -> Option<String> {
    for prefix in ["Cast<", "CastChecked<", "ExactCast<", "DynamicCast<"] {
        if let Some(rest) = pretty.strip_prefix(prefix) {
            if let Some(end) = rest.find(|c| c == '>' || c == ',') {
                let t = rest[..end].trim();
                if !t.is_empty() {
                    return Some(t.to_string());
                }
            }
        }
    }
    if pretty.ends_with("::GetAuthGameMode") || pretty.contains("GetAuthGameMode<") {
        return Some("AShooterGameMode".to_string());
    }
    if pretty.ends_with("::GetWorld") {
        return Some("UWorld".to_string());
    }
    if pretty.ends_with("::GetGameState") {
        return Some("AShooterGameState".to_string());
    }
    if pretty.ends_with("::GetGameInstance") {
        return Some("UShooterGameInstance".to_string());
    }
    if pretty.ends_with("::GetCharacterStatusComponent")
        || pretty.ends_with("::GetMyCharacterStatusComponent")
        || pretty.ends_with("::GetDefaultCharacterStatusComponent")
    {
        return Some("UPrimalCharacterStatusComponent".to_string());
    }
    if pretty.ends_with("::GetWorldSettings") {
        return Some("APrimalWorldSettings".to_string());
    }
    if pretty.ends_with("::GetFirstPlayerController") || pretty.ends_with("::GetPlayerController") {
        return Some("AShooterPlayerController".to_string());
    }
    if pretty.ends_with("::GetOwner") {
        return Some("AActor".to_string());
    }
    None
}

fn get_layout<'a>(
    cache: &'a mut HashMap<String, Option<ClassLayout>>,
    types: &Types,
    name: &str,
) -> Option<&'a ClassLayout> {
    if !cache.contains_key(name) {
        cache.insert(name.to_string(), load_class_layout(types, name));
    }
    cache.get(name).and_then(|o| o.as_ref())
}

pub fn cmd_summary(
    idx: &WinIndex,
    types: &Types,
    exe_path: &Path,
    query: &str,
    extra_classes: &[String],
    show_all: bool,
) {
    let hits = idx.resolve_funcs(query, 3);
    if hits.is_empty() {
        eprintln!("no function matches {query:?}");
        std::process::exit(1);
    }

    let exe_bytes = std::fs::read(exe_path).expect("read exe");
    let pe = object::read::pe::PeFile64::parse(&*exe_bytes).expect("parse PE");
    let data_secs: Vec<(u32, &[u8])> = pe
        .sections()
        .filter(|s| s.kind() != SectionKind::Text)
        .filter_map(|s| Some(((s.address() - idx.image_base) as u32, s.data().ok()?)))
        .collect();

    // Load cached Linux map if inspecting ShooterGameServer and map exists
    let linux_map = if exe_path
        .file_name()
        .and_then(|s| s.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case("ShooterGameServer.exe"))
    {
        LinuxMap::load(&default_map_path()).ok()
    } else {
        None
    };

    let mut layout_cache: HashMap<String, Option<ClassLayout>> = HashMap::new();

    for (hi, &fid) in hits.iter().take(2).enumerate() {
        if hi > 0 {
            println!("\n{}", "=".repeat(72));
        }
        let f = &idx.funcs[fid];
        let full_sig = demangle_full(&f.mangled);
        let is_static = full_sig.contains("static ");
        let this_class = if !is_static {
            func_class(&f.pretty).map(|s| s.to_string())
        } else {
            None
        };

        let Some(code) = pe_func_slice(&pe, idx.image_base, f.rva, f.size) else {
            eprintln!("could not slice bytes for {:08x}", f.rva);
            continue;
        };

        // Decode all instructions once
        let mut insns: Vec<Instruction> = Vec::new();
        {
            let mut dec = Decoder::with_ip(64, code, idx.image_base + f.rva as u64, DecoderOptions::NONE);
            let mut ins = Instruction::default();
            while dec.can_decode() {
                dec.decode_out(&mut ins);
                insns.push(ins);
            }
        }

        // Pre-load layouts for this_class + signature params + extra_classes
        if let Some(ref tc) = this_class {
            let _ = get_layout(&mut layout_cache, types, tc);
        }
        let param_classes = parse_sig_param_classes(&full_sig, this_class.is_some());
        for (_, pc) in &param_classes {
            let _ = get_layout(&mut layout_cache, types, pc);
        }
        for ec in extra_classes {
            let _ = get_layout(&mut layout_cache, types, ec);
        }

        // Initial register type environment + RSP/RBP frame tracking (essential for /Od ARK functions
        // that spill RCX into [rsp+8] before `sub rsp, N` and reload it from [rsp+N+8]).
        let mut reg_ty: HashMap<Register, String> = HashMap::new();
        let mut spill_ty: HashMap<i64, String> = HashMap::new();
        let mut rsp_delta: i64 = 0;
        let mut rbp_delta: Option<i64> = None;
        let mut prologue_eax_imm: Option<i64> = None;
        if let Some(ref tc) = this_class {
            if get_layout(&mut layout_cache, types, tc).is_some() {
                reg_ty.insert(Register::RCX, tc.clone());
            }
        }
        for (reg, pc) in &param_classes {
            if get_layout(&mut layout_cache, types, pc).is_some() {
                reg_ty.insert(*reg, pc.clone());
            }
        }

        let mut factory = InstructionInfoFactory::new();

        // Collected summary facts
        let mut strings_seen: Vec<(u32, String)> = Vec::new();
        let mut strings_dedup: HashSet<String> = HashSet::new();
        let mut consts_seen: Vec<(u32, String)> = Vec::new();
        let mut consts_dedup: HashSet<String> = HashSet::new();

        // (class_name, disp) -> (rw_flags, field_label, offsets)
        let mut field_accesses: BTreeMap<(String, u32), (u8, String, Vec<u32>)> = BTreeMap::new();
        let mut untyped_accesses: BTreeMap<u32, (u8, Vec<u32>)> = BTreeMap::new();

        // Ordered calls: (first_off, name, count, is_bp)
        let mut call_order: Vec<String> = Vec::new();
        let mut call_meta: HashMap<String, (u32, usize, bool)> = HashMap::new();

        // Branches & loops
        let mut branch_count = 0usize;
        let mut loops: Vec<(u32, u32)> = Vec::new(); // (header_off, backedge_off)
        let mut guards: Vec<String> = Vec::new();

        let mut last_field_read: Option<String> = None;
        let mut last_call_name: Option<String> = None;

        for ins in &insns {
            let ins_rva = ins.ip().wrapping_sub(idx.image_base) as u32;
            let foff = ins_rva - f.rva;
            let m = ins.mnemonic();

            // --- Track branches & loops ---
            if ins.is_jcc_short_or_near() {
                branch_count += 1;
                let target_rva = ins.near_branch_target().wrapping_sub(idx.image_base) as u32;
                if target_rva >= f.rva && target_rva < f.rva + f.size {
                    let toff = target_rva - f.rva;
                    if toff < foff {
                        loops.push((toff, foff));
                    } else if guards.len() < 18 {
                        if let Some(ref fld) = last_field_read {
                            guards.push(format!("+{foff:#05x}  {m:?} -> +{toff:#x}  (after {fld})"));
                            last_field_read = None;
                        } else if let Some(ref cn) = last_call_name {
                            guards.push(format!("+{foff:#05x}  {m:?} -> +{toff:#x}  (after call {cn})"));
                            last_call_name = None;
                        }
                    }
                }
            }

            // --- Track RIP-rel strings & float/double constants ---
            if ins.is_ip_rel_memory_operand() {
                let target = ins.ip_rel_memory_address();
                if target >= idx.image_base {
                    let trva = (target - idx.image_base) as u32;
                    if let Some((s, is_wide)) = pe_string_at(&data_secs, trva) {
                        let disp_s = if is_wide { format!("L{s:?}") } else { format!("{s:?}") };
                        if strings_dedup.insert(disp_s.clone()) {
                            strings_seen.push((foff, disp_s));
                        }
                    } else if matches!(
                        m,
                        Mnemonic::Movss
                            | Mnemonic::Addss
                            | Mnemonic::Subss
                            | Mnemonic::Mulss
                            | Mnemonic::Divss
                            | Mnemonic::Comiss
                            | Mnemonic::Ucomiss
                            | Mnemonic::Maxss
                            | Mnemonic::Minss
                            | Mnemonic::Vmovss
                    ) {
                        if let Some(b) = pe_read_bytes(&data_secs, trva, 4) {
                            let v = f32::from_bits(u32::from_le_bytes(b.try_into().unwrap()));
                            if is_notable_f32(v) {
                                let s = format!("{v:?}f");
                                if consts_dedup.insert(s.clone()) {
                                    consts_seen.push((foff, s));
                                }
                            }
                        }
                    } else if matches!(
                        m,
                        Mnemonic::Movsd
                            | Mnemonic::Addsd
                            | Mnemonic::Subsd
                            | Mnemonic::Mulsd
                            | Mnemonic::Divsd
                            | Mnemonic::Comisd
                            | Mnemonic::Ucomisd
                            | Mnemonic::Vmovsd
                    ) {
                        if let Some(b) = pe_read_bytes(&data_secs, trva, 8) {
                            let v = f64::from_bits(u64::from_le_bytes(b.try_into().unwrap()));
                            if is_notable_f64(v) {
                                let s = format!("{v:?}");
                                if consts_dedup.insert(s.clone()) {
                                    consts_seen.push((foff, s));
                                }
                            }
                        }
                    }
                }
            }

            // Notable int immediates
            if consts_seen.len() < 32 {
                for oi in 0..ins.op_count() {
                    if matches!(
                        ins.op_kind(oi),
                        OpKind::Immediate32 | OpKind::Immediate32to64 | OpKind::Immediate64
                    ) {
                        let v = ins.immediate(oi);
                        if is_notable_int_const(v) {
                            let s = if v > 0xffff {
                                format!("{v:#x}")
                            } else {
                                format!("{v} ({v:#x})")
                            };
                            if consts_dedup.insert(s.clone()) {
                                consts_seen.push((foff, s));
                            }
                        }
                    }
                }
            }

            // --- Direct calls & tail jumps ---
            if ins.is_call_near() || ins.is_jmp_near() {
                let target = ins.near_branch_target();
                if target >= idx.image_base {
                    let trva = (target - idx.image_base) as u32;
                    if let Some(tfid) = idx.func_by_rva(trva) {
                        if tfid != fid {
                            let cname = idx.funcs[tfid].pretty.clone();
                            let bp = is_boilerplate(&cname);
                            if let Some(entry) = call_meta.get_mut(&cname) {
                                entry.1 += 1;
                            } else {
                                call_order.push(cname.clone());
                                call_meta.insert(cname.clone(), (foff, 1, bp));
                            }
                            if !bp {
                                last_call_name = Some(cname.clone());
                                last_field_read = None;
                            }
                            // Volatile registers clobbered; set RAX if known getter
                            for vr in [
                                Register::RAX,
                                Register::RCX,
                                Register::RDX,
                                Register::R8,
                                Register::R9,
                                Register::R10,
                                Register::R11,
                            ] {
                                reg_ty.remove(&vr);
                            }
                            if let Some(ret_c) = infer_callee_return_class(&cname) {
                                if get_layout(&mut layout_cache, types, &ret_c).is_some() {
                                    reg_ty.insert(Register::RAX, ret_c);
                                }
                            }
                            continue;
                        }
                    }
                }
            }

            // --- Indirect virtual calls `call [reg + disp]` ---
            if m == Mnemonic::Call && ins.op0_kind() == OpKind::Memory {
                let breg = norm_reg(ins.memory_base());
                let disp = ins.memory_displacement64();
                let mut vname: Option<String> = None;
                // Pattern: vtable pointer in `breg` was loaded from `[obj+0]`; if `breg` carries the object's class, look up slot!
                if let Some(cname) = reg_ty.get(&breg).cloned() {
                    if disp % 8 == 0 {
                        if let Some(lay) = get_layout(&mut layout_cache, types, &cname) {
                            if let Some(vm) = lay.virtuals.get(&((disp / 8) as u32)) {
                                vname = Some(format!("vcall {vm} [+{disp:#x}]"));
                            }
                        }
                    }
                }
                let label = vname.unwrap_or_else(|| format!("vcall [+{disp:#x}]"));
                if let Some(entry) = call_meta.get_mut(&label) {
                    entry.1 += 1;
                } else {
                    call_order.push(label.clone());
                    call_meta.insert(label.clone(), (foff, 1, false));
                }
                last_call_name = Some(label);
                for vr in [
                    Register::RAX,
                    Register::RCX,
                    Register::RDX,
                    Register::R8,
                    Register::R9,
                    Register::R10,
                    Register::R11,
                ] {
                    reg_ty.remove(&vr);
                }
                continue;
            }

            // --- Track RSP/RBP prologue adjustments so stack spills match across `sub rsp, N` ---
            if foff < 0x50 {
                if m == Mnemonic::Push {
                    rsp_delta -= 8;
                    continue;
                }
                if m == Mnemonic::Mov
                    && ins.op_count() == 2
                    && ins.op0_kind() == OpKind::Register
                    && norm_reg(ins.op0_register()) == Register::RAX
                    && matches!(
                        ins.op1_kind(),
                        OpKind::Immediate32 | OpKind::Immediate32to64 | OpKind::Immediate64
                    )
                {
                    prologue_eax_imm = Some(ins.immediate(1) as i64);
                }
                if m == Mnemonic::Sub
                    && ins.op_count() == 2
                    && ins.op0_kind() == OpKind::Register
                    && norm_reg(ins.op0_register()) == Register::RSP
                {
                    if matches!(
                        ins.op1_kind(),
                        OpKind::Immediate8to64 | OpKind::Immediate32to64 | OpKind::Immediate32
                    ) {
                        rsp_delta -= ins.immediate(1) as i64;
                        continue;
                    } else if ins.op1_kind() == OpKind::Register
                        && norm_reg(ins.op1_register()) == Register::RAX
                    {
                        if let Some(imm) = prologue_eax_imm.take() {
                            rsp_delta -= imm;
                            continue;
                        }
                    }
                }
                if m == Mnemonic::Lea
                    && ins.op_count() == 2
                    && ins.op0_kind() == OpKind::Register
                    && norm_reg(ins.op0_register()) == Register::RBP
                    && norm_reg(ins.memory_base()) == Register::RSP
                {
                    rbp_delta = Some(rsp_delta + ins.memory_displacement64() as i64);
                    continue;
                }
                if m == Mnemonic::Mov
                    && ins.op_count() == 2
                    && ins.op0_kind() == OpKind::Register
                    && norm_reg(ins.op0_register()) == Register::RBP
                    && ins.op1_kind() == OpKind::Register
                    && norm_reg(ins.op1_register()) == Register::RSP
                {
                    rbp_delta = Some(rsp_delta);
                    continue;
                }
            }

            // --- Field accesses + register type propagation ---
            let base_reg = norm_reg(ins.memory_base());
            let disp_i = ins.memory_displacement64() as i64;

            // Stack spill / reload tracking using canonical entry-relative RSP slots
            if matches!(base_reg, Register::RSP | Register::RBP) {
                let slot = if base_reg == Register::RSP {
                    Some(rsp_delta + disp_i)
                } else {
                    rbp_delta.map(|d| d + disp_i)
                };
                if let Some(slot) = slot {
                    if m == Mnemonic::Mov && ins.op_count() == 2 {
                        if ins.op0_kind() == OpKind::Memory && ins.op1_kind() == OpKind::Register {
                            let src = norm_reg(ins.op1_register());
                            if let Some(t) = reg_ty.get(&src).cloned() {
                                spill_ty.insert(slot, t);
                            } else {
                                spill_ty.remove(&slot);
                            }
                        } else if ins.op0_kind() == OpKind::Register && ins.op1_kind() == OpKind::Memory {
                            let dst = norm_reg(ins.op0_register());
                            if let Some(t) = spill_ty.get(&slot).cloned() {
                                reg_ty.insert(dst, t);
                            } else {
                                reg_ty.remove(&dst);
                            }
                        }
                    }
                }
                continue;
            }

            // Record struct field access when base is a GPR and disp > 0
            if !matches!(base_reg, Register::None | Register::RIP | Register::EIP)
                && disp_i > 0
                && disp_i < 0x100_000
            {
                let disp = disp_i as u32;
                let rw = exact_mem_rw(&mut factory, ins);
                let mut resolved_owner: Option<(String, String)> = None;

                if let Some(cname) = reg_ty.get(&base_reg).cloned() {
                    if let Some(lay) = get_layout(&mut layout_cache, types, &cname) {
                        if let Some(lbl) = field_label(lay, disp as u64) {
                            resolved_owner = Some((lay.name.clone(), lbl));
                        }
                    }
                }
                // Fallback: try user-provided `--class` hints if reg wasn't tracked
                if resolved_owner.is_none() && !extra_classes.is_empty() {
                    for ec in extra_classes {
                        if let Some(lay) = get_layout(&mut layout_cache, types, ec) {
                            if let Some(lbl) = field_label(lay, disp as u64) {
                                resolved_owner = Some((format!("?{}", lay.name), lbl));
                                break;
                            }
                        }
                    }
                }

                if let Some((owner, lbl)) = resolved_owner {
                    let entry = field_accesses
                        .entry((owner.clone(), disp))
                        .or_insert_with(|| (0, lbl.clone(), Vec::new()));
                    entry.0 |= rw;
                    if entry.2.len() < 5 {
                        entry.2.push(foff);
                    }
                    if (rw & RW_READ) != 0 {
                        last_field_read = Some(format!("{owner}::{lbl}"));
                    }
                } else if disp >= 0x20 {
                    let entry = untyped_accesses
                        .entry(disp)
                        .or_insert_with(|| (0, Vec::new()));
                    entry.0 |= rw;
                    if entry.1.len() < 4 {
                        entry.1.push(foff);
                    }
                }
            }

            // Propagate register types on `mov` / `lea`
            if ins.op_count() >= 2 && ins.op0_kind() == OpKind::Register {
                let dst = norm_reg(ins.op0_register());
                if m == Mnemonic::Mov {
                    if ins.op1_kind() == OpKind::Register {
                        let src = norm_reg(ins.op1_register());
                        if let Some(t) = reg_ty.get(&src).cloned() {
                            reg_ty.insert(dst, t);
                        } else {
                            reg_ty.remove(&dst);
                        }
                    } else if ins.op1_kind() == OpKind::Memory && !matches!(base_reg, Register::None | Register::RIP) {
                        if disp_i == 0 {
                            // `mov rax, [rcx]` -> loading vtable pointer; keep class on `dst` so `call [rax+slot*8]` resolves!
                            if let Some(t) = reg_ty.get(&base_reg).cloned() {
                                reg_ty.insert(dst, t);
                            } else {
                                reg_ty.remove(&dst);
                            }
                        } else if disp_i > 0 {
                            // 1-hop pointer field dereference: `mov rax, [rbx+0x3d0]`
                            let next_ty = reg_ty.get(&base_reg).cloned().and_then(|cname| {
                                get_layout(&mut layout_cache, types, &cname)
                                    .and_then(|lay| lay.ptr_fields.get(&(disp_i as u64)).cloned())
                            });
                            if let Some(nt) = next_ty {
                                if get_layout(&mut layout_cache, types, &nt).is_some() {
                                    reg_ty.insert(dst, nt);
                                } else {
                                    reg_ty.remove(&dst);
                                }
                            } else {
                                reg_ty.remove(&dst);
                            }
                        } else {
                            reg_ty.remove(&dst);
                        }
                    } else {
                        reg_ty.remove(&dst);
                    }
                } else if matches!(
                    m,
                    Mnemonic::Xor | Mnemonic::Lea | Mnemonic::Pop | Mnemonic::Movzx | Mnemonic::Movsx
                ) {
                    reg_ty.remove(&dst);
                }
            }
        }

        // ---- Print concise summary ----
        println!("{:08x}  {full_sig}", f.rva);
        println!(
            "  size: {:#x} ({} insns, {} branches, {} loops)",
            f.size,
            insns.len(),
            branch_count,
            loops.len()
        );
        if let Some(ref lmap) = linux_map {
            if let Some(lhits) = lmap.by_name.get(&f.pretty) {
                let s: Vec<String> = lhits
                    .iter()
                    .map(|(a, sz)| format!("{a:#x} (size {sz:#x})"))
                    .collect();
                println!("  linux map: {}", s.join(", "));
            }
        }

        // Callers & vtable
        let callers = idx.func_callers(fid);
        let vts = idx.vtables_for_func(fid as u32);
        if !vts.is_empty() {
            let s: Vec<String> = vts
                .iter()
                .take(4)
                .map(|&(vi, slot)| format!("{}[{slot}]", idx.vtables[vi].class_name))
                .collect();
            println!("  vtable: {}", s.join(", "));
        }
        if !callers.is_empty() {
            let names: Vec<&str> = callers
                .iter()
                .take(6)
                .map(|&c| idx.funcs[c as usize].pretty.as_str())
                .collect();
            let more = if callers.len() > 6 {
                format!(" (+{} more)", callers.len() - 6)
            } else {
                String::new()
            };
            println!("  callers ({}): {}{more}", callers.len(), names.join(", "));
        }

        // Strings
        if !strings_seen.is_empty() {
            println!("\n  strings ({}):", strings_seen.len());
            for (off, s) in strings_seen.iter().take(if show_all { 100 } else { 16 }) {
                println!("    +{off:#05x}  {s}");
            }
            if !show_all && strings_seen.len() > 16 {
                println!("    ... (+{} more)", strings_seen.len() - 16);
            }
        }

        // Constants
        if !consts_seen.is_empty() {
            println!("\n  constants ({}):", consts_seen.len());
            let items: Vec<String> = consts_seen
                .iter()
                .take(if show_all { 60 } else { 18 })
                .map(|(off, s)| format!("{s} @+{off:#x}"))
                .collect();
            println!("    {}", items.join(", "));
        }

        // Field accesses by name
        if !field_accesses.is_empty() {
            println!("\n  fields ({}):", field_accesses.len());
            for ((owner, disp), (rw, lbl, offs)) in &field_accesses {
                let off_s: Vec<String> = offs.iter().map(|o| format!("+{o:#x}")).collect();
                println!(
                    "    {}  {owner}  +{disp:#06x}  {lbl}  @ {}",
                    format_rw(*rw),
                    off_s.join(",")
                );
            }
        }
        if !untyped_accesses.is_empty() && (field_accesses.len() < 6 || show_all) {
            let lim = if show_all { 40 } else { 12 };
            let items: Vec<String> = untyped_accesses
                .iter()
                .take(lim)
                .map(|(d, (rw, _))| format!("{}+{d:#x}", format_rw(*rw).trim()))
                .collect();
            println!(
                "\n  untyped offsets ({}, pass --class <Type> to name): {}",
                untyped_accesses.len(),
                items.join(", ")
            );
        }

        // Calls
        let visible_calls: Vec<(&String, u32, usize)> = call_order
            .iter()
            .filter_map(|c| {
                let &(off, cnt, bp) = call_meta.get(c)?;
                if show_all || !bp {
                    Some((c, off, cnt))
                } else {
                    None
                }
            })
            .collect();
        let hidden_bp = call_order.len() - visible_calls.len();
        if !visible_calls.is_empty() || hidden_bp > 0 {
            println!("\n  calls ({} shown, {hidden_bp} boilerplate hidden):", visible_calls.len());
            let lim = if show_all { 200 } else { 35 };
            for (cname, off, cnt) in visible_calls.iter().take(lim) {
                let mult = if *cnt > 1 { format!("  x{cnt}") } else { String::new() };
                println!("    +{off:#05x}  {cname}{mult}");
            }
            if visible_calls.len() > lim {
                println!("    ... (+{} more; pass --all)", visible_calls.len() - lim);
            }
        }

        // Loops & branch guards
        if !loops.is_empty() || !guards.is_empty() {
            println!("\n  control flow:");
            for (hdr, back) in loops.iter().take(8) {
                println!("    loop  +{hdr:#05x}..+{back:#05x}");
            }
            for g in guards.iter().take(if show_all { 30 } else { 10 }) {
                println!("    {g}");
            }
        }
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn infer_return_and_param_classes() {
        assert_eq!(
            infer_callee_return_class("Cast<AShooterGameMode>").as_deref(),
            Some("AShooterGameMode")
        );
        assert_eq!(
            infer_callee_return_class("CastChecked<APhysicsVolume>").as_deref(),
            Some("APhysicsVolume")
        );
        assert_eq!(
            infer_callee_return_class("UWorld::GetAuthGameMode").as_deref(),
            Some("AShooterGameMode")
        );
        let params = parse_sig_param_classes(
            "public: void __cdecl UUI_ListSessions::DoFindSessions(class AShooterGameSession *, enum EListSessionStatus::Type)",
            true,
        );
        assert_eq!(params, vec![(Register::RDX, "AShooterGameSession".to_string())]);
    }
}
