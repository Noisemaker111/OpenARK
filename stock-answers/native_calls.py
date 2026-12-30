"""Observe calls in the shared x64 emulator. A block ends at a transfer, the next begins at its actual target."""
from dataclasses import replace
from functools import lru_cache

import unicorn as U

from iced_x86 import Decoder, FlowControl, InstructionInfoFactory, MemorySizeExt, Mnemonic, OpAccess, OpKind, Register, RegisterExt
from ark_image import BASE, TRAPS, XMM, X, Unanswered
from script_questions import quoted
from native_ranges import forwarding_slots
from ark_image import HEAP, HEAP_SIZE, STACK, STACK_SIZE


def spills_only(code):
    """The x64 caller reserves one home slot per argument register. A variadic helper
    which only saves registers there and returns never consumes any of the arguments.
    Keep the call itself. A read, a branch, a result or any other write rules this out.
    """
    slots = {Register.RCX: 8, Register.RDX: 16, Register.R8: 24, Register.R9: 32}
    for op in Decoder(64, code):
        if op.is_invalid or op.has_segment_prefix or op.has_lock_prefix:
            return False
        if op.mnemonic == Mnemonic.RET:
            return op.next_ip == len(code) and op.op_count == 0 and op.stack_pointer_increment == 8
        if (op.mnemonic != Mnemonic.MOV or op.op0_kind != OpKind.MEMORY or op.op1_kind != OpKind.REGISTER
                or op.memory_base != Register.RSP or op.memory_index != Register.NONE
                or slots.get(op.op1_register) != op.memory_displacement):
            return False
    return False


class StackProbe:
    """Prove an outgoing slot still holding scratch or a stale pointer is unused.
    Watch them until overwritten, including reads by nested calls and services."""

    def __init__(self, fill):
        self.fill = fill
        self.written = set()
        self.unused = set()

    def omit(self, at, size, stale=False):
        if not STACK + STACK_SIZE - 0x20000 <= at <= STACK + STACK_SIZE - 0x10000 - size:
            return False
        slot = range(at, at+size)
        if not stale and not self.written.isdisjoint(slot):
            return False
        self.unused.update(slot)
        return True

    def write(self, address, size):
        slot = range(address, address+size)
        self.written.update(slot)
        self.unused.difference_update(slot)

    def check_read(self, address, size):
        if self.unused and not self.unused.isdisjoint(range(address, address+size)):
            raise Unanswered("read of unassigned stack argument")


class Calls:
    def __init__(self, program, frame):
        self.frame = frame
        self.p = program
        self.a = program.a
        self.reset()

    def reset(self):
        self.last = None
        self.heard = []
        self.names = {}
        self.entered = []
        self.dispatch = []
        self.parent = None
        self.service_reads = set()
        self.fresh = self.a.top
        self.released = {}
        self.realloc_old = None
        self.pending = {}
        self.saves = {}
        self.spilled = {}

    @lru_cache(maxsize=16)
    def service_method(self, name):
        possible = [(slot, sig) for (kind, slot), entries in self.p.virtual_slots.items()
                    if kind == "FMalloc" for method, sig in entries if method == name]
        if len(possible) != 1:
            raise Unanswered("ambiguous allocator method " + name)
        return possible[0]

    def release(self, ptr):
        # Only a whole allocation made during this call can be temporary.
        # Earlier storage is part of the input, even if the callee frees it.
        if not self.fresh <= ptr < self.a.top:
            return
        size = next((size for p, size, _, note in reversed(self.a.objects)
                     if p == ptr and note in ("memory ARK allocated", "text")), None)
        if not size or ptr in self.released:
            raise Unanswered("unknown or repeated free")
        self.released[ptr] = size
        self.a.unfill(ptr, size)

    def allocator(self, address, label):
        """Observe the emulator's existing heap service using the executable's FMalloc declaration."""
        from native_program import Signature
        a = self.a
        obj = a.u64(BASE + a.rva("GMalloc"))
        if not obj or a.arg(0) != obj:
            raise Unanswered("allocator receiver mismatch")
        table = a.u64(obj)
        name = label.split("->", 1)[1]
        slot, sig = self.service_method(name)
        if a.u64(table+slot) != address:
            raise Unanswered("allocator slot mismatch " + name)
        if name in ("Malloc", "Realloc"):
            alignment = a.arg(len(sig[2])) & 0xffffffff
            if alignment and (alignment > 16 or alignment & (alignment-1)):
                raise Unanswered(f"unsupported heap alignment {alignment}")
        if name in ("Realloc", "Free") and a.arg(1):
            old = a.arg(1)
            if not any(start == old for start, *_ in reversed(a.objects)):
                raise Unanswered("unowned allocator input")
        self.service_reads.update(((obj, 8), (table+slot, 8)))
        self.frame.labels[obj] = "GMalloc"
        args = list(self.arguments(Signature(*sig), 4))
        self.heard.append(">FMalloc::" + name + "(" + ",".join(args) + ")")
        if name == "Free":
            self.release(a.arg(1))
        elif name == "Realloc" and a.arg(1):
            self.realloc_old = a.arg(1)

    @lru_cache(maxsize=65536)
    def transfer(self, address, length):
        end = None
        for op in Decoder(64, self.a.read(address, length), ip=address):
            end = op.flow_control
        return end

    @lru_cache(maxsize=8192)
    def imported(self, address, length):
        # A call through the import jump must be observed once, at the resolved trap.
        if length not in (5, 6):
            return False
        op = next(iter(Decoder(64, self.a.read(address, length), ip=address)))
        if op.flow_control == FlowControl.UNCONDITIONAL_BRANCH:
            # The incremental linker puts a direct jump in front of library bodies.
            # Its destination will be traced as a tail call by the next block.
            return op.near_branch_target-BASE in self.p.names
        if op.flow_control != FlowControl.INDIRECT_BRANCH or not op.is_ip_rel_memory_operand:
            return False
        delta = self.a.u64(op.ip_rel_memory_address) - TRAPS
        return 0 <= delta < 16*len(self.a.traps) and delta % 16 == 0 and "!" in self.a.traps[delta//16]

    def use(self, address, length, slot):
        """The reader and shared pointer signatures need a register-width verdict.
        Saving an address consumes it even if the next instruction clears the register.
        Only the running frame can additionally prove a saved copy was discarded.
        """
        state, saves = self.register_use(address, length, slot)
        if saves:
            return "read pointer width" if saves[0][1] == 8 else "read"
        return state

    @lru_cache(maxsize=8192)
    def register_use(self, address, length, slot):
        """Track a register and any copies stored in its Windows x64 home slot."""
        if address >= TRAPS or not length:
            return "unknown", ()
        reg = (Register.RCX, Register.RDX, Register.R8, Register.R9)[slot]
        factory = InstructionInfoFactory()
        saves = []
        for op in Decoder(64, self.a.read(address, length), ip=address):
            if op.is_invalid:
                return "unknown", ()
            uses = [r for r in factory.info(op).used_registers() if RegisterExt.full_register(r.register) == reg]
            if (op.mnemonic == Mnemonic.MOV and op.op0_kind == OpKind.MEMORY and op.op1_kind == OpKind.REGISTER
                    and not op.has_segment_prefix and op.memory_base == Register.RSP and op.memory_index == Register.NONE
                    and op.memory_displacement == 8 * (slot + 1) and RegisterExt.full_register(op.op1_register) == reg):
                saves.append((op.ip, RegisterExt.size(op.op1_register)))
                continue
            if any(r.access == OpAccess.READ and r.register == reg for r in uses):
                return "read pointer width", tuple(saves)
            if any(r.access != OpAccess.WRITE for r in uses):
                return "read", tuple(saves)
            if any(r.register == reg for r in uses) or op.flow_control == FlowControl.RETURN:
                return "dead", tuple(saves)
            # No inference through calls, tail jumps, or a transfer to a handler.
            if op.flow_control not in (FlowControl.NEXT, FlowControl.CONDITIONAL_BRANCH):
                return "unknown", tuple(saves)
        return "later", tuple(saves)

    def stack_access(self, uc, access, address, size, value, _):
        """A discarded register can still have a live copy. Require every byte to be
        overwritten by the program before it is read, passed to a service or left behind."""
        if not self.frame.active:
            return
        if self.a.stack_probe is not None:
            if access == U.UC_MEM_READ:
                try:
                    self.a.stack_probe.check_read(address, size)
                except Unanswered as error:
                    self.a._stop(error)
            else:
                self.a.stack_probe.write(address, size)
        if not (self.saves or self.spilled):
            return
        touched = range(address, address+size)
        if access == U.UC_MEM_READ:
            for at in touched:
                if at in self.spilled:
                    self.a._stop(Unanswered(self.spilled[at]))
                    return
            return
        save = self.saves.pop(uc.reg_read(X.UC_X86_REG_RIP), None) if self.saves else None
        if save:
            expected, width, why = save
            if address != expected or size != width:
                self.a._stop(Unanswered(why))
                return
            self.spilled.update(dict.fromkeys(touched, why))
        else:
            for at in touched:
                self.spilled.pop(at, None)

    def check_saved(self):
        if self.saves:
            raise Unanswered(next(iter(self.saves.values()))[2])
        if self.spilled:
            raise Unanswered(next(iter(self.spilled.values())))

    def block(self, address, length):
        if self.realloc_old and address < TRAPS:
            old, self.realloc_old = self.realloc_old, None
            self.release(old)
        if self.saves or address >= TRAPS:
            self.check_saved()
        self.enter(address, length)
        for slot in list(self.pending):
            state, saves = self.register_use(address, length, slot)
            if saves:
                home = self.a.uc.reg_read(X.UC_X86_REG_RSP) + 8 * (slot + 1)
                for ip, width in saves:
                    self.saves[ip] = home, width, self.pending[slot]
            if state == "dead":
                del self.pending[slot]
            elif state != "later":
                raise Unanswered(self.pending[slot])

    def enter(self, address, length):
        last, self.last = self.last, (address, length)
        if last is None or last[0] >= TRAPS:
            return
        how = self.transfer(*last)
        dest = self.p.names.get(address-BASE)
        if how == FlowControl.CONDITIONAL_BRANCH:
            # A final conditional jump can enter a different function directly
            # with the caller's arguments. Ignore loops and the untaken edge.
            if not dest or address == last[0] + last[1] or address - BASE == self.a._function_at(last[0] - BASE):
                return
        elif how not in (FlowControl.CALL, FlowControl.INDIRECT_CALL):
            if how not in (FlowControl.UNCONDITIONAL_BRANCH, FlowControl.INDIRECT_BRANCH):
                return
            if not dest and not (address >= TRAPS and (address-TRAPS)//16 < len(self.a.traps)
                                 and self.a.traps[(address-TRAPS)//16].startswith("GMalloc->")):
                return
        # Each transfer already consumes the frame's block budget. Keep
        # the complete trace even when a serializer makes hundreds of calls.
        if not dest:
            if address >= TRAPS and (i := (address-TRAPS)//16) < len(self.a.traps):
                if self.a.traps[i].startswith("GMalloc->"):
                    self.allocator(address, self.a.traps[i])
                    return
                if "!" in self.a.traps[i]:
                    # The trap records the arguments and response in order.
                    return
                raise Unanswered("external " + self.a.traps[i])
            if self.imported(address, length):
                return
            raise Unanswered("no call signature for " + self.a.name_of(address))
        if address - BASE == self.a.first_bytes.get("FMemory::Free", (None,))[0]:
            self.release(self.a.arg(0))
        elif address - BASE == self.a.first_bytes.get("FMemory::Realloc", (None,))[0] and self.a.arg(0):
            self.realloc_old = self.a.arg(0)
        # The compiler's own checks have no C++ type records. They still run
        # inside the image. Keep their actual arguments without publishing the
        # runtime cookie, whose identity is verified against this image.
        if dest[0] == "__security_check_cookie":
            if self.a.arg(0) != self.a.u64(BASE + self.a.rva("__security_cookie")):
                raise Unanswered("runtime cookie mismatch in " + self.a.name_of(last[0]))
            self.heard.append(">__security_check_cookie(@symbol __security_cookie;)")
            return
        if dest[0] in ("__chkstk", "_alloca_probe"):
            # These are two public names for the same x64 stack probe.
            size = self.a.uc.reg_read(X.UC_X86_REG_RAX)
            self.heard.append(f">__chkstk({size})")
            return
        # The child runs with its own return address on the stack. Discard the
        # previous invocation on return, including a sibling reusing the same slot.
        stack = self.a.uc.reg_read(X.UC_X86_REG_RSP)
        while self.entered and self.entered[-1][0] <= stack:
            self.entered.pop()
        while self.dispatch and self.dispatch[-1][0] <= stack:
            self.dispatch.pop()
        self.parent = None
        if self.entered:
            _, caller, obj = self.entered[-1]
            if obj and self.a._function_at(last[0]-BASE) == caller:
                self.parent = caller, obj
        try:
            name, symbol = self.p.callee(address-BASE, self.frame)
        except Unanswered:
            target = self.virtual(address, last) if how in (FlowControl.INDIRECT_CALL, FlowControl.INDIRECT_BRANCH) else None
            if target:
                name, symbol = target
            elif self.simple_leaf(address, length):
                return
            elif self.shared_slots(address-BASE, stack):
                return
            elif self.folded_printf(address-BASE, stack, last):
                return
            elif address-BASE not in self.p.diverted and spills_only(self.a.read(address, length)):
                self.heard.append(">" + quoted(self.p.folded_name(address-BASE)) + "()")
                return
            else:
                raise
        if name in ("FDebug::AssertFailed", "FError::LowLevelFatal"):
            # The assertion text is game code. Only its location belongs in a report.
            raise Unanswered("ARK assertion in " + self.a.name_of(last[0]))
        try:
            sig = self.call_signature(address-BASE, name, symbol)
        except Unanswered as error:
            if address-BASE not in self.p.diverted and spills_only(self.a.read(address, length)):
                self.heard.append(">" + quoted(name) + "()")
                return
            raise Unanswered(f"no call signature for {name}: {error}") from None
        if name == "UObject::ProcessEvent" and sig.member and sig.params[:2] == ("UFunction *", "void *"):
            self.dispatch.append((stack, self.a.arg(1), self.a.arg(2)))
        self.entered.append((stack, address-BASE, self.a.arg(0) if sig.member else None))
        args = self.arguments(sig, self.forwarded(*last), watched=True, caller=last)
        self.heard.append(">" + quoted(name) + "(" + ",".join(args) + ")")

    def call_signature(self, rva, name, symbol):
        try:
            return self.p.prototype(rva, name, symbol)
        except Unanswered as error:
            if str(error) != "variadic procedure" or not name.lower().endswith("printf__va"):
                raise
            text = self.p.signatures.get(symbol, "")
            if not text.endswith(", ...)"):
                raise
            from native_program import signature
            from native_outside import wide_format
            sig = signature(text.removesuffix(", ...)") + ")")
            if not sig.params or sig.params[-1] != "wchar_t *":
                raise
            first = int(sig.member) + int(self.frame.storage(sig)) + len(sig.params)
            _, types = wide_format(self.p, self.a.arg(first-1))
            for slot, t in enumerate(types, first):
                if slot < 4 and t == "double" and self.a.arg(slot) != self.a.uc.reg_read(XMM[slot]) & ((1 << 64)-1):
                    raise Unanswered("inconsistent promoted float")
            return replace(sig, params=sig.params + types)

    @lru_cache(maxsize=8192)
    def forwarded(self, address, length):
        return forwarding_slots(self.p, self.frame, address, length)

    @lru_cache(maxsize=8192)
    def slot(self, address, length):
        """Only a fixed displacement from a live register can identify a table slot here."""
        from capstone import x86
        ops = list(self.p.md.disasm(self.a.read(address, length), address))
        if not ops or not ops[-1].operands or ops[-1].operands[0].type != x86.X86_OP_MEM:
            return None
        op = ops[-1]
        mem = op.operands[0].mem
        if not mem.base or mem.index or mem.disp < 0 or mem.disp % 8:
            return None
        register = op.reg_name(mem.base).upper()
        if register in ("RSP", "RIP"):
            return None
        return getattr(X, "UC_X86_REG_" + register), mem.disp

    def virtual(self, address, last):
        target = self.slot(*last)
        if not target:
            return None
        reg, offset = target
        table = self.a.uc.reg_read(reg)
        obj = self.a.arg(0)
        if table-BASE not in self.a.names or not obj or self.a.u64(obj) != table:
            return None
        return self.p.virtual_target(table-BASE, offset, address-BASE)

    def pointer_slots(self, r):
        """The static reader only accepts declarations made entirely of pointers."""
        bounds = self.slot_bounds(r)
        if bounds and not bounds[2]:
            return bounds[:2]

    @lru_cache(maxsize=4096)
    def slot_bounds(self, r):
        """Map every declaration to physical x64 slots before comparing them.

        A constructor's receiver can occupy the same slot as a static
        function's result buffer. Both are recorded by storage identity.
        """
        sizes = set()
        scalars = set()
        for name, symbol in self.p.aliases(r):
            try:
                sig = self.p.prototype(r, name, symbol)
                if sig.params[:2] == ("UFunction *", "void *") or sig.params[-2:] == ("FFrame &", "void *"):
                    return None
                first = int(sig.member) + int(self.frame.storage(sig))
                for slot, t in enumerate(sig.params, first):
                    if not t.endswith(("*", "&")):
                        if t not in ("bool", "int", "unsigned int") and not t.startswith("enum "):
                            return None
                        scalars.add(slot)
                sizes.add(first + len(sig.params))
            except (Unanswered, KeyError):
                return None
        if not sizes:
            return None
        # The common prefix must consist entirely of storage identities.
        # An optional integer register can only be accepted when proven unused.
        common = min(min(sizes), min(scalars, default=min(sizes)))
        if common == max(sizes) or max(sizes) <= 4:
            return common, max(sizes), frozenset(scalars)

    def folded_printf(self, r, stack, last):
        """ICF-folded `FString::Printf<...>` instantiations all share `(FString *sret, wchar_t const *fmt, ...)`."""
        aliases = self.p.aliases(r)
        if not aliases or not all(n == "FString::Printf" or n.startswith("FString::Printf<") for n, _ in aliases):
            return False
        from native_program import Signature
        from native_outside import wide_format
        _, types = wide_format(self.p, self.a.arg(1))
        for slot, t in enumerate(types, 2):
            if slot < 4 and t == "double" and self.a.arg(slot) != self.a.uc.reg_read(XMM[slot]) & ((1 << 64)-1):
                raise Unanswered("inconsistent promoted float")
        sig = Signature(False, "FString", ("wchar_t *", *types))
        self.entered.append((stack, r, None))
        args = self.arguments(sig, self.forwarded(*last), watched=True, caller=last)
        self.heard.append(">" + quoted("FString::Printf") + "(" + ",".join(args) + ")")
        return True

    def shared_slots(self, r, stack):
        bounds = self.slot_bounds(r)
        if not bounds:
            return False
        common, possible, scalars = bounds
        args = [self.frame.describe("void *", self.a.arg(i)) for i in range(common)]
        # A full-width read in the entry block proves a live address slot
        # when every signature that mentions it uses a pointer. Otherwise
        # require the executed path to discard it without a read.
        name = self.p.folded_name(r)
        for i in range(common, possible):
            if i not in scalars and self.use(*self.last, i) == "read pointer width":
                args.append(self.frame.describe("void *", self.a.arg(i)))
                continue
            self.pending[i] = f"ambiguous argument {i} of {name}"
            args.append("~")
        self.entered.append((stack, r, None))
        self.heard.append(">" + quoted(name) + "(" + ",".join(args) + ")")
        return True

    def simple_leaf(self, address, length):
        """Record only live inputs for a complete return block with no other effects."""
        from capstone import x86
        ops = list(self.p.md.disasm(self.a.read(address, length), address))
        if (not ops or ops[-1].address + ops[-1].size != address + length
                or ops[-1].mnemonic != "ret" or ops[-1].op_str not in ("", "0")):
            return False
        if len(ops) == 1 or (len(ops) == 2 and ops[0].mnemonic == "xor" and ops[0].op_str in ("eax, eax", "al, al")):
            self.heard.append(">" + quoted(self.p.folded_name(address-BASE)) + "()")
            return True
        if (len(ops) == 5
                and ops[0].mnemonic == "xor" and ops[0].op_str == "eax, eax"
                and ops[1].mnemonic == "mov" and ops[1].op_str == "qword ptr [rcx], rax"
                and ops[2].mnemonic == "mov" and ops[2].op_str == "qword ptr [rcx + 8], rax"
                and ops[3].mnemonic == "mov" and ops[3].op_str == "rax, rcx"):
            arg = self.frame.describe("void *", self.a.arg(0))
            self.heard.append(">" + quoted(self.p.folded_name(address-BASE)) + "(" + arg + ")")
            return True
        if len(ops) != 2 or ops[0].mnemonic != "mov":
            return False
        if (ops[0].operands[0].type == x86.X86_OP_REG and ops[0].operands[1].type == x86.X86_OP_IMM
                and ops[0].reg_name(ops[0].operands[0].reg) in ("al", "ax", "eax", "rax")):
            # No argument registers or stack slots are read. Use the entire
            # alias group, never one guessed source-level parameter list.
            self.heard.append(">" + quoted(self.p.folded_name(address-BASE)) + "()")
            return True
        # The second register alone supplies the return. Preserve a full
        # address by identity, or exactly the 32 bits the instruction copies.
        if ops[0].op_str in ("rax, rdx", "eax, edx"):
            value = self.a.arg(1)
            if ops[0].op_str == "rax, rdx":
                arg = self.frame.describe("void *", value)
            else:
                value &= 0xffffffff
                if HEAP <= value < HEAP + HEAP_SIZE:
                    raise Unanswered("possible heap address in folded scalar")
                arg = str(value)
            self.heard.append(">" + quoted(self.p.folded_name(address-BASE)) + "(~," + arg + ")")
            return True
        value = self.a.arg(0)
        if ops[0].op_str == "rax, rcx":
            arg = self.frame.describe("void *", value)
            kind = "pointer"
        elif ops[0].op_str == "eax, ecx":
            if value in self.names:
                arg = self.names[value]
            else:
                value &= 0xffffffff
                if HEAP <= value < HEAP + HEAP_SIZE:
                    raise Unanswered("possible heap address in folded scalar")
                arg = str(value)
            kind = "low32"
        else:
            return False
        self.heard.append(f">folded-{kind}({arg})")
        return True

    @lru_cache(maxsize=8192)
    def stack_argument(self, address, length, slot):
        """Evidence that this small class travels indirectly, even though it fits in one register."""
        reg = (Register.RCX, Register.RDX, Register.R8, Register.R9)[slot]
        info = InstructionInfoFactory()
        for op in reversed(list(Decoder(64, self.a.read(address, length)))[:-1]):
            if op.is_invalid or op.flow_control != FlowControl.NEXT:
                return False
            if any(RegisterExt.full_register(r.register) == reg and r.access != OpAccess.READ
                   for r in info.info(op).used_registers()):
                return (op.mnemonic == Mnemonic.LEA and op.op0_register == reg
                        and op.memory_base in (Register.RSP, Register.RBP) and not op.memory_index)
        return False

    @lru_cache(maxsize=4096)
    def boolean_byte(self, address, length, slot):
        """A caller can set just the low byte while the high bytes still look like a pointer."""
        byte = (Register.CL, Register.DL, Register.R8L, Register.R9L)[slot]
        reg = RegisterExt.full_register(byte)
        factory = InstructionInfoFactory()
        assigned = False
        for op in Decoder(64, self.a.read(address, length), ip=address):
            if op.is_invalid:
                return False
            for operand in factory.info(op).used_registers():
                if RegisterExt.full_register(operand.register) != reg or operand.access == OpAccess.READ:
                    continue
                assigned = operand.register == byte and operand.access == OpAccess.WRITE
        return assigned

    @lru_cache(maxsize=8192)
    def stack_boolean_byte(self, address, length, slot):
        """A caller can write just the low byte of a stack slot (`[rsp+8*slot]`) while the high bytes hold an old pointer."""
        target = 8 * slot
        assigned = False
        for op in Decoder(64, self.a.read(address, length), ip=address):
            if op.is_invalid:
                return False
            if op.op0_kind == OpKind.MEMORY and op.memory_base == Register.RSP and op.memory_index == Register.NONE:
                if op.memory_displacement == target:
                    assigned = MemorySizeExt.size(op.memory_size) == 1
        return assigned

    def arguments(self, sig, forwarded, *, watched=False, caller=None):
        # Capture the actual ABI slots now, before the callee reuses any register.
        kinds = ["this *"] if sig.member else []
        if self.frame.storage(sig):
            kinds.append("result *")
        kinds.extend(sig.params)
        for i, t in enumerate(kinds):
            if forwarded <= i < 4:
                yield "~"
                continue
            probe = getattr(self.a, "stack_probe", None)
            if probe and i >= 4:
                # Reading a slot for the trace is not an access by the program.
                at = self.a.uc.reg_read(X.UC_X86_REG_RSP) + 8*(i+1)
                value = int.from_bytes(self.a.uc.mem_read(at, 8), "little")
            else:
                value = self.a.uc.reg_read(XMM[i]) if i < 4 and t in ("float", "double") else self.a.arg(i)
            n = self.frame.size(t)
            if n not in (1, 2, 4, 8):
                t, n = t + " &", 8
            stack = STACK <= value < STACK + STACK_SIZE
            if stack and not t.endswith(("*", "&")) and self.a.layouts.known(t):
                if t.startswith("TEnumAsByte<") and n == 1 and i < 4 and caller and self.boolean_byte(*caller, i):
                    stack = False
                elif not caller or i >= 4 or not self.stack_argument(*caller, i):
                    raise Unanswered(f"unresolved stack argument {i} of {self.a.where()}")
                else:
                    # The caller took the address of its copy. Observe its storage identity,
                    # just like the ABI's larger by-value aggregates.
                    t, n = t + " &", 8
            address = stack or BASE <= value < TRAPS
            # An optimized call can leave a pointer in an unused Boolean slot.
            # Truncating it first would turn arena alignment into a true/false
            # answer. Require the executed path to discard the whole register.
            if t == "bool" and i < 4 and HEAP <= value < HEAP+HEAP_SIZE and any(
                    p <= value < p+size for p, size, *_ in self.a.objects + self.a.lasting):
                address = True
            value &= (1 << (8*n))-1
            if address and t == "bool" and value <= 1 and caller and (
                    (i < 4 and self.boolean_byte(*caller, i))
                    or (i >= 4 and self.stack_boolean_byte(*caller, i))):
                address = False
            if (probe and probe.fill is not None and watched and value == int.from_bytes(bytes([probe.fill])*n, "little")
                    and not t.endswith(("*", "&")) and not self.a.layouts.known(t)):
                if i >= 4:
                    unused = probe.omit(at, n)
                else:
                    unused = self.register_use(*self.last, i) == ("dead", ())
                if unused:
                    yield "~"
                    continue
            # Optimisation can leave an old pointer in the register of an
            # unused scalar. Never publish the address as an integer.
            if t in ("bool", "int", "unsigned int", "__int64", "unsigned __int64", "long", "unsigned long"):
                if address or (HEAP <= value < HEAP+HEAP_SIZE and any(
                        p <= value < p+size for p, size, *_ in self.a.objects + self.a.lasting)):
                    why = f"address in scalar call argument {i} of {self.a.where()}"
                    if watched and i >= 4 and address and n in (1, 4):
                        # A complete 64-bit image/stack pointer left over in a
                        # 32-bit slot is no scalar. Reject any subsequent use.
                        if probe is None:
                            probe = self.a.stack_probe = StackProbe(None)
                        at = self.a.uc.reg_read(X.UC_X86_REG_RSP) + 8*(i+1)
                        if probe.omit(at, 8, stale=True):
                            yield "~"
                            continue
                    if i >= 4 or not watched:
                        raise Unanswered(why)
                    # The trace is provisional until the executed instructions prove
                    # this slot was overwritten or returned past without a read.
                    self.pending[i] = why
                    yield "~"
                    continue
            if t.startswith("enum ") and not t.endswith(("*", "&")):
                members = self.a.layouts.enum(t[5:]).values()
                if members and not any((v & ((1 << (8*n))-1)) == value for v in members):
                    why = f"undeclared enum call argument {i} of {self.a.where()}: {t}"
                    if not watched or i >= 4:
                        raise Unanswered(why)
                    self.pending[i] = why
                    yield "~"
                    continue
            if (self.frame.registry and t == "void *" and sig.params[-2:] == ("FFrame &", "void *")
                    and self.frame.registry.empty_result(self.a, self.last[0], i, value, self.dispatch)):
                yield "@no result;"
                continue
            arg = self.frame.describe(t, value)
            # Event dispatch takes the function and its parameter block first.
            # A frame constructor instead takes an owner, a function and fresh local storage.
            if self.frame.registry and i == int(sig.member) + 1 and sig.params[:2] == ("UFunction *", "void *"):
                arg += self.frame.registry.arguments(self.frame, self.a.arg(i-1), value)
            if t == "FName":
                self.names[value] = arg
            yield arg
