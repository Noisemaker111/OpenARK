"""What every function of ARK's server program calls, and only on the ways through it that a dedicated server can take.

    python stock-answers/server_calls.py <decompiled folder> <output>

A call through a table names only a place in it, and thousands of classes have something there. The symbol file keeps for each
such call the class of the object it is made on (`S_CALLSITEINFO`). One line for each function: its address, a tab,
`slot:Class` for each such call, a tab, and the address of everything else it calls or points to. `?` stands for a class
nobody can tell, `.` for one with a template's name.

A branch is only left out where the program itself decides it: what `NEVER` holds never changes on a server, and a function
that gives the same on every way through it gives that to whoever asks. So `IsFirstPerson` is false, as no player sits at a
server, and what follows only when it is true does not run. `tools/ark-server-list.sh` runs this, and
`ark-server-list/reach.blood` walks with it."""
import collections
import re
import sys
from pathlib import Path
from struct import unpack_from

from iced_x86 import ConditionCode as If, Decoder, FlowControl, MemorySizeExt, Mnemonic as M, OpKind, Register as R, RegisterExt

import ark_image
import native_codeview

CALL_SITE, IMPORTS, EXPORTS = 0x1139, 0xF7, 0xF8
METHOD, CLASS, STRUCT = 0x1009, 0x1504, 0x1505
NEXT, CALL, TABLE_CALL, TABLE_JUMP = FlowControl.NEXT, FlowControl.CALL, FlowControl.INDIRECT_CALL, FlowControl.INDIRECT_BRANCH
JUMP, BRANCH, RETURN = FlowControl.UNCONDITIONAL_BRANCH, FlowControl.CONDITIONAL_BRANCH, FlowControl.RETURN
# Set once as the program starts: a dedicated server is no client and no games console.
NEVER = ("GIsClient", "GIsConsoleServer")


def named_stream(root, name):
    size, = unpack_from("<I", root, 28)
    text, at = root[32:32 + size], 32 + size
    count, = unpack_from("<I", root, at)
    at += 8
    for _ in range(2):
        at += 4 + 4 * unpack_from("<I", root, at)[0]
    for _ in range(count):
        key, stream = unpack_from("<II", root, at)
        if text[key:text.index(0, key)] == name:
            return stream
        at += 8
    raise ark_image.Unanswered(f"the symbol file has no {name}")


class Types:
    """Which class a method's type belongs to."""

    def __init__(self, data):
        _, at, self.low, high, _ = unpack_from("<5I", data)
        self.data, self.places = data, []
        for _ in range(high - self.low):
            self.places.append(at)
            at += 2 + unpack_from("<H", data, at)[0]

    def owner(self, kind):
        """The class, or nothing for a plain function."""
        if kind < self.low:
            return None
        at = self.places[kind - self.low]
        if unpack_from("<H", self.data, at + 2)[0] != METHOD:
            return None
        at = self.places[unpack_from("<I", self.data, at + 8)[0] - self.low]
        if unpack_from("<H", self.data, at + 2)[0] not in (CLASS, STRUCT):
            return None
        size, = unpack_from("<H", self.data, at + 20)
        at += 22 + {0x8002: 2, 0x8004: 4, 0x800A: 8}.get(size, 0)
        return self.data[at:self.data.index(0, at)].decode()


def sites(ark):
    """The classes at each call through a pointer, by the call's address; nothing where it is no method's."""
    stream = native_codeview.streams(ark_image.PROGRAM.with_suffix(".pdb").read_bytes())
    types, names, modules = Types(stream(2)), stream(named_stream(stream(1), b"/names"))[12:], stream(3)
    parts, at, end = [], 64, 64 + unpack_from("<I", modules, 24)[0]
    while at < end:
        index, symbols, old, rest = unpack_from("<HIII", modules, at + 34)
        stop = modules.index(0, at + 64)
        name = modules[at + 64:stop].decode(errors="replace").lower()
        at = (modules.index(0, stop + 1) + 4) & ~3
        if index != 0xFFFF:
            parts.append((name, stream(index), symbols, symbols + old, symbols + old + rest))
    # A type another file of the program defines goes by its number there.
    gives, takes = {}, {}
    for name, data, _, at, end in parts:
        while at < end:
            kind, size = unpack_from("<II", data, at)
            at += 8
            if kind == EXPORTS:
                gives[name] = dict(unpack_from("<II", data, k) for k in range(at, at + size, 8))
            elif kind == IMPORTS:
                k, held = at, takes.setdefault(name, [])
                while k < at + size:
                    who, count = unpack_from("<II", data, k)
                    held.append((names[who:names.index(0, who)].decode(errors="replace").lower(), unpack_from(f"<{count}I", data, k + 8)))
                    k += 8 + 4 * count
            at += (size + 3) & ~3
    out = {}
    for name, data, end, _, _ in parts:
        at = 4
        while at < end:
            size, kind = unpack_from("<HH", data, at)
            if kind == CALL_SITE:
                where, section, _, kind = unpack_from("<IHHI", data, at + 4)
                if kind >> 31:
                    other, numbers = takes[name][kind >> 20 & 0x7FF]
                    kind = gives[other][numbers[kind & 0xFFFFF]]
                out.setdefault(ark.sections[section - 1][1] + where, set()).add(types.owner(kind))
            at += 2 + size
    return out


NUMBERS = {getattr(OpKind, k) for k in dir(OpKind) if k.startswith("IMMEDIATE")}
LOST = (R.RAX, R.RCX, R.RDX, R.R8, R.R9, R.R10, R.R11)
# These leave the flags of the last comparison alone.
QUIET = {getattr(M, k) for k in dir(M) if re.match(r"MOV|LEA$|NOP|CMOV|SET|PUSH|POP$|XORPS|XORPD|PXOR|ANDPS|CVT|ADDS|MULS|SUBS|DIVS|SHUF|UNPCK|MAXS|MINS|PREFETCH", k)}
# These write registers that are not among their operands.
WIDE = {getattr(M, k) for k in dir(M) if re.match(r"I?MUL$|I?DIV$|CDQ|CQO|CPUID|XCHG|CMPXCHG|XADD|(REP|LODS|STOS|SCAS|CMPS|MOVS[BWDQ]$)|RDTSC|XGETBV", k)}
full, size_of = RegisterExt.full_register, MemorySizeExt.size


def width(register):
    return 8 * RegisterExt.size(register)


class Program:
    def __init__(self, folder):
        ark = self.ark = ark_image.Ark()
        self.where = sites(ark)
        _, self.first, size, held, off = next(s for s in ark.sections if s[0] == ".text")
        self.end, self.code = self.first + size, ark_image.PROGRAM.read_bytes()[off:off + held]
        # Functions with the same code were kept once, under one of their names, and with one's classes.
        self.owners = collections.defaultdict(set)
        for name, places in ark.by_name.items():
            for place in places:
                self.owners[place[0]].add(name.rpartition("::")[0])
        rows = [line.split("\t")[:2] for line in (folder / "index.tsv").read_text(errors="replace").splitlines()]
        self.starts = sorted({int(at, 16) - ark_image.BASE for _, at in rows if re.fullmatch("[0-9a-f]+", at)})
        self.ends = dict(zip(self.starts, [*self.starts[1:], self.end]))
        self.never = {ark.rva(name) for name in NEVER}
        self.tables = {r for m, r in ark.by_mangled.items() if m.startswith("??_7")}
        # A pointer to a virtual function leads to a step that only goes through the table: one for all classes with that place.
        self.pointers = collections.defaultdict(set)
        for mangled, rva in ark.by_mangled.items():
            if found := re.match(r"\?\?_9(\w+)@@", mangled):
                self.pointers[rva].add(found[1])
        self.held = self._held()
        self.below = collections.defaultdict(set)
        for kind in self.held:
            self.below[kind].add(kind)
            for _, up in ark.layouts.of(kind)[2] if ark.layouts.known(kind) else ():
                self.below[up].add(kind)
        # What a function gives on every way through it: `(number, bits)`.
        self.gives = {}
        self.lost = 0

    def _held(self):
        """The functions in every table of each class."""
        out, order = collections.defaultdict(list), sorted(self.tables)
        after = dict(zip(order, [*order[1:], order[-1] + 8]))
        for mangled, rva in self.ark.by_mangled.items():
            found = re.match(r"\?\?_7(\w+)@@6B", mangled)
            if not found:
                continue
            held = [int.from_bytes(self.ark.read(ark_image.BASE + at, 8), "little") - ark_image.BASE for at in range(rva, after[rva], 8)]
            out[found[1]].append(held[:next((i for i, to in enumerate(held) if not self.first <= to < self.end), len(held))])
        return out

    def answers(self, kind, slot):
        """What a call through a table gives, when every class it may be made on gives the same."""
        found = None
        for low in self.below.get(kind, ()):
            # The class at a call is the same when it goes by an interface of that class: any of its tables may be meant.
            for held in self.held[low]:
                if slot // 8 >= len(held):
                    continue
                gives = self.gives.get(held[slot // 8])
                if gives is None or found is not None and gives[0] != found[0]:
                    return None
                found = gives if found is None else (gives[0], min(gives[1], found[1]))
        return found

    def steps(self, rva):
        stop = min(self.ends[rva], rva + 400000)
        return list(Decoder(64, self.code[rva - self.first:stop - self.first], ip=rva))

    def switch(self, rva, steps, i):
        """Where a jump by a table of distances goes, or nothing when it is no such jump."""
        for y in reversed(steps[max(0, i - 12):i]):
            if y.mnemonic == M.MOV and y.op1_kind == OpKind.MEMORY and size_of(y.memory_size) == 4 and y.memory_index_scale == 4 and y.memory_index != R.NONE:
                at, out = y.memory_displacement, []
                while self.first <= at < self.end:
                    to, = unpack_from("<I", self.code, at - self.first)
                    if not rva <= to < self.ends[rva]:
                        break
                    out.append(to)
                    at += 4
                return out
        return []

    def walk(self, rva, steps):
        """The steps a server can come to, and what the function gives if that is always the same."""
        place = {x.ip: i for i, x in enumerate(steps)}
        into, todo, seen, gives, always = {0: ({}, None)}, [0], set(), None, True
        while todo:
            i = todo.pop()
            known, flags = dict(into[i][0]), into[i][1]
            while i < len(steps):
                x = steps[i]
                seen.add(i)
                flow = x.flow_control
                if flow == NEXT:
                    flags = self._step(x, known, flags)
                    after = [i + 1]
                elif flow in (CALL, TABLE_CALL):
                    gave = self._called(x, steps, i, rva)
                    for r in LOST:
                        known.pop(r, None)
                    if gave:
                        known[R.RAX] = gave
                    flags, after = None, [i + 1]
                elif flow == BRANCH:
                    taken = decided(x.condition_code, flags) if x.condition_code != If.NONE else None
                    after = [i + 1] if taken is not True else []
                    if taken is not False:
                        if x.near_branch_target not in place:
                            always = False
                        else:
                            after.append(place[x.near_branch_target])
                elif flow == JUMP and x.near_branch_target in place:
                    after = [place[x.near_branch_target]]
                else:
                    after, gave = [], None
                    if flow == RETURN:
                        gave = known.get(R.RAX)
                    elif flow == JUMP:
                        gave = self.gives.get(x.near_branch_target)
                    elif flow == TABLE_JUMP:
                        after = [place[to] for to in self.switch(rva, steps, i) if to in place]
                        gave = None if after else self._called(x, steps, i, rva)
                        if not after and gave is None and x.op0_kind == OpKind.REGISTER and not any(self.where.get(x.ip, ())):
                            # Nobody can say where this goes: it may be anywhere in here.
                            return set(range(len(steps))), None
                    elif flow in (FlowControl.INTERRUPT, FlowControl.EXCEPTION):
                        after = [i + 1] if x.mnemonic == M.INT else []
                        gave = (0, 0)
                    if not after and gave != (0, 0):
                        if gave is None or gives is not None and gives[0] != gave[0]:
                            always = False
                        gives = gave if gives is None or gave is None else (gave[0], min(gave[1], gives[1]))
                following = None
                for to in after:
                    if to >= len(steps):
                        continue
                    if to not in into:
                        into[to] = (dict(known), flags)
                    else:
                        old, was = into[to]
                        both = {r: v for r, v in old.items() if known.get(r) == v}
                        now = was if was == flags else None
                        if len(both) == len(old) and now == was:
                            continue
                        into[to] = (both, now)
                    if to == i + 1 and following is None:
                        following = to
                    else:
                        todo.append(to)
                if following is None:
                    break
                i = following
                known, flags = dict(into[i][0]), into[i][1]
        return seen, gives if always else None

    def _called(self, x, steps, i, rva):
        if x.flow_control in (CALL, JUMP):
            return self.gives.get(x.near_branch_target)
        classes = [c for c in self.where.get(x.ip, ()) if c]
        if len(classes) != 1 or len(self.owners[rva]) > 1:
            return None
        slot = slot_of(steps, i)
        return self.answers(classes[0], slot) if slot is not None else None

    def _value(self, x, k, known):
        """An operand's number and how many bits of it are sure."""
        kind = x.op_kind(k)
        if kind in NUMBERS:
            return x.immediate(k), 64
        if kind == OpKind.REGISTER:
            r = x.op_register(k)
            found = known.get(full(r))
            return found if found and found[1] >= width(r) and r not in (R.AH, R.BH, R.CH, R.DH) else None
        if kind == OpKind.MEMORY and x.memory_base == R.RIP and x.memory_displacement in self.never and size_of(x.memory_size) == 1:
            return 0, 8
        return None

    def _step(self, x, known, flags):
        does = x.mnemonic
        if does in (M.CMP, M.TEST):
            a, b = self._value(x, 0, known), self._value(x, 1, known)
            bits = 8 * size_of(x.memory_size) if OpKind.MEMORY in (x.op0_kind, x.op1_kind) else width(x.op0_register)
            if does == M.TEST and (a and a[0] & (1 << bits) - 1 == 0 or b and b[0] & (1 << bits) - 1 == 0):
                return "test", 0, 0, bits
            return (("test" if does == M.TEST else "cmp"), a[0], b[0], bits) if a and b else None
        if does in WIDE or not x.op_count and does not in QUIET:
            for r in (R.RAX, R.RCX, R.RDX, R.RSI, R.RDI):
                known.pop(r, None)
        if x.op_count and x.op0_kind == OpKind.REGISTER and RegisterExt.is_gpr(x.op0_register):
            r, to = x.op0_register, full(x.op0_register)
            value = None
            if does == M.MOV:
                value = self._value(x, 1, known)
            elif does == M.MOVZX:
                value = self._value(x, 1, known)
                if value:
                    part = 8 * size_of(x.memory_size) if x.op1_kind == OpKind.MEMORY else width(x.op1_register)
                    value = value[0] & (1 << part) - 1, 64
            elif does == M.XOR and x.op1_kind == OpKind.REGISTER and x.op1_register == r:
                value = 0, 64
            elif x.condition_code != If.NONE and does in QUIET and x.op_count == 1:
                taken = decided(x.condition_code, flags)
                value = None if taken is None else (int(taken), 8)
            if value:
                bits = min(value[1], width(r) if width(r) < 32 else 64)
                known[to] = value[0] & (1 << (64 if width(r) == 64 else width(r))) - 1, bits
            else:
                known.pop(to, None)
        if x.op_count > 1 and does == M.XCHG and x.op1_kind == OpKind.REGISTER:
            known.pop(full(x.op1_register), None)
        return flags if does in QUIET else None

    def learn(self):
        """Every function that gives the same however it goes, from those that call nothing up."""
        small = [r for r in self.starts if self.ends[r] - r <= 1200]
        texts = {r: self.steps(r) for r in small}
        while True:
            before = len(self.gives)
            for r in small:
                if r not in self.gives:
                    _, gives = self.walk(r, texts[r])
                    if gives and gives[1] >= 8:
                        self.gives[r] = gives
            print(f"{len(self.gives)} functions always give the same", flush=True)
            if len(self.gives) == before:
                return

    def calls(self, rva):
        """`(slot, class)` of every call through a table, and every function and table named outright."""
        through, names = set(), set()
        if rva in self.pointers:
            slot = next(x.memory_displacement for x in self.steps(rva) if x.flow_control == TABLE_JUMP)
            return {(slot, kind) for kind in self.pointers[rva]}, names
        steps, owners = self.steps(rva), self.owners[rva]
        for i in self.walk(rva, steps)[0]:
            x = steps[i]
            if x.is_ip_rel_memory_operand:
                names.add(x.ip_rel_memory_address)
            if x.flow_control in (CALL, JUMP, BRANCH):
                names.add(x.near_branch_target)
            if x.flow_control not in (TABLE_CALL, TABLE_JUMP):
                continue
            for c in filter(None, self.where.get(x.ip, ())):
                slot = slot_of(steps, i)
                if slot is None or slot % 8 or slot >= 0x4000:
                    # One made on an object whose kind is certain reads the table's entry straight away. No class of the engine's own has any.
                    self.lost += 1
                    continue
                # On itself: the same code was written in each of those classes.
                every = {c} if len(owners) == 1 else owners if c in owners else {"?"} if any(re.match("[AU][A-Z]", o) for o in owners) else {"."}
                through |= {(slot, w if re.fullmatch(r"\w+|\?", w) else ".") for w in every}
        return through, {to for to in names if to != rva and (to in self.ends or to in self.tables)}


def decided(condition, flags):
    """Whether a branch after this comparison is taken, or nothing when that is open."""
    if flags is None:
        return None
    does, a, b, bits = flags
    mask, top = (1 << bits) - 1, 1 << bits - 1
    a, b = a & mask, b & mask
    if does == "test":
        a, b = a & b, 0
    signed = lambda v: v - (mask + 1) if v & top else v
    return {
        If.E: a == b, If.NE: a != b, If.B: a < b, If.AE: a >= b, If.BE: a <= b, If.A: a > b,
        If.L: signed(a) < signed(b), If.GE: signed(a) >= signed(b), If.LE: signed(a) <= signed(b), If.G: signed(a) > signed(b),
        If.S: bool(a - b & top), If.NS: not a - b & top,
    }.get(condition)


def slot_of(steps, i):
    """The place in the table that this call takes: in the call itself, or where the register it goes by was filled."""
    x = steps[i]
    if x.op0_kind == OpKind.MEMORY:
        return x.memory_displacement if x.memory_index == R.NONE and x.memory_base not in (R.RSP, R.RIP) else None
    for y in reversed(steps[max(0, i - 40):i]):
        if y.op_count and y.op0_kind == OpKind.REGISTER and full(y.op0_register) == x.op0_register:
            return y.memory_displacement if y.mnemonic == M.MOV and y.op1_kind == OpKind.MEMORY else None
    return None


def main():
    program = Program(Path(sys.argv[1]))
    program.learn()
    base, known, every = ark_image.BASE, 0, 0
    out = Path(sys.argv[2])
    part = out.with_name(out.name + ".part")
    with part.open("w") as f:
        for rva in program.starts:
            through, names = program.calls(rva)
            known += sum(whose != "?" for _, whose in through)
            every += len(through)
            f.write(f"{base + rva:#x}\t{' '.join(f'{slot}:{whose}' for slot, whose in sorted(through))}\t{' '.join(f'{base + to:x}' for to in sorted(names))}\n")
    part.replace(out)
    print(f"{len(program.starts)} functions; the class is known for {known} of {every} calls through a table, the place for all but {program.lost}")


if __name__ == "__main__":
    main()
