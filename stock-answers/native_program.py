"""The executable's call graph, PDB signatures and branch boundaries, shared by both askers."""
from bisect import bisect_right
from collections import Counter, defaultdict
from dataclasses import dataclass
from functools import cached_property, lru_cache
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile

import capstone
from capstone import x86
from iced_x86 import Decoder, FlowControl, OpKind

import ark_image as image
import native_codeview
from ark_image import BASE, Unanswered


def _find_undname():
    override = os.environ.get("OPENARK_UNDNAME", "").strip()
    if override and os.access(override, os.X_OK):
        return override
    tool = shutil.which("llvm-undname") or next((p for v in range(22, 14, -1) if (p := shutil.which(f"llvm-undname-{v}"))), None)
    if tool:
        return tool
    cached = Path.home() / ".cache" / "openark" / "openark-undname"
    if cached.is_file() and os.access(cached, os.X_OK):
        return str(cached)
    local = Path.home() / ".local" / "bin" / "openark-undname"
    if local.is_file() and os.access(local, os.X_OK):
        return str(local)
    crate = Path(__file__).resolve().parent / "undname" / "Cargo.toml"
    cargo = shutil.which("cargo")
    if cargo and crate.is_file():
        cached.parent.mkdir(parents=True, exist_ok=True)
        target_dir = cached.parent / "undname-target"
        res = subprocess.run(
            [cargo, "build", "--release", "--quiet", "--manifest-path", str(crate), "--target-dir", str(target_dir)],
            capture_output=True,
            text=True,
        )
        built = target_dir / "release" / ("openark-undname.exe" if os.name == "nt" else "openark-undname")
        if res.returncode == 0 and built.is_file():
            fd, tmp_name = tempfile.mkstemp(dir=str(cached.parent), prefix=".openark-undname-")
            os.close(fd)
            shutil.copy2(built, tmp_name)
            os.chmod(tmp_name, 0o755)
            os.replace(tmp_name, cached)
            return str(cached)
    raise SystemExit("Install LLVM's llvm-undname or Rust's cargo (to auto-build stock-answers/undname) to read PDB signatures.")


def demangle(names):
    tool = _find_undname()
    use_fallback = Path(tool).name == "openark-undname"
    sent = []
    for n in names:
        if use_fallback and "@@" in n:
            head, tail = n.split("@@", 1)
            sent.append(head + "@@" + re.sub(r"([PQ]E)I([ABCD])", r"\1\2", tail))
        else:
            sent.append(n)
    # llvm-undname echoes its input, so even one name it cannot read cannot shift the rest.
    out = subprocess.run([tool], input="\n".join(sent), text=True, capture_output=True)
    raw = {pair[0]: pair[1] for entry in out.stdout.split("\n\n") if len(pair := entry.splitlines()) == 2}
    return {orig: raw[s] for orig, s in zip(names, sent) if s in raw}


def arguments(text):
    depth = start = 0
    for i, c in enumerate(text + ","):
        if c in "(<":
            depth += 1
        if c in ")>":
            depth -= 1
        if c == "," and not depth:
            yield clean(text[start:i])
            start = i + 1


def clean(t):
    t = re.sub(r"(?<=[0-9_])(const|volatile)\b", "", t)
    return re.sub(r"\b(class|struct|const|volatile|__restrict)\b *", "", t).replace(" >", ">").replace(", ", ",").strip()


@dataclass(frozen=True)
class Signature:
    member: bool
    result: str
    params: tuple
    owner: str = ""
    constructor: bool = False


def owner(name):
    """Class part of a qualified method, including constructors that repeat nested template arguments."""
    depth = 0
    for i in range(len(name)-1, 0, -1):
        if name[i] == ">":
            depth += 1
        elif name[i] == "<":
            depth -= 1
        elif not depth and name[i-1:i+1] == "::":
            return name[:i-1]
    return ""


def layout_key(name):
    return re.sub(r"\b(?:enum|const|__ptr64)\b|\s+", "", name)


def signature(text):
    # llvm-undname includes the entire enclosing procedure in the name of a
    # local type. Only its qualified name is part of the type. Leave other
    # parentheses (e.g. a function pointer) for CodeView to resolve.
    if "`" in text:
        text = re.sub(r"`[^`'()]+ __cdecl ([^ ()`']+)\([^()`']*\)(?: const)?'::", r"`\1'::", text)
    # A constructor or destructor has no return type. Do not parse its access
    # specifier as a type, or put a hidden result pointer before its arguments.
    text = re.sub(r"^((?:public|private|protected): (?:virtual )?)__cdecl ", r"\1void __cdecl ", text)
    if "[thunk]" in text or "..." in text:
        raise Unanswered("no plain x64 signature")
    # Split off the trailing parameter list `(params)[ const]` without letting
    # function-pointer template arguments inside `<...>` break the method name.
    stripped = text[:-6] if text.endswith(" const") else text
    if not stripped.endswith(")"):
        raise Unanswered("no plain x64 signature")
    depth, open_at = 0, -1
    for i in range(len(stripped) - 1, -1, -1):
        c = stripped[i]
        if c == ")":
            depth += 1
        elif c == "(":
            depth -= 1
            if depth == 0:
                open_at = i
                break
    if open_at < 0:
        raise Unanswered("no plain x64 signature")
    params_text = stripped[open_at + 1:-1]
    head = stripped[:open_at]
    m = re.fullmatch(r"(?:(?:public|private|protected): )?(static |virtual )?(.+?) __cdecl .+", head)
    if not m or "(" in params_text:
        raise Unanswered("no plain x64 signature")
    return Signature(": " in text and m[1] != "static ", clean(m[2]), tuple(arguments(params_text)) if params_text != "void" else ())


def graph(ark):
    """Count distinct direct callers. A tail jump to another body is a call too."""
    _, start, size, *_ = ark.sections[0]
    code = ark.read(BASE + start, size)
    bodies = {r: n for places in ark.by_name.values() for r, n, k, _ in places if k == "func" and n}
    callers, leaves = Counter(), set()
    for r, n in bodies.items():
        if not start <= r < start + size:
            continue
        targets, leaf = set(), True
        for op in Decoder(64, code[r-start:r-start+n], ip=r):
            flow = op.flow_control
            if flow in (FlowControl.INDIRECT_CALL, FlowControl.INDIRECT_BRANCH):
                leaf = False
            if flow in (FlowControl.CALL, FlowControl.UNCONDITIONAL_BRANCH, FlowControl.CONDITIONAL_BRANCH) and op.op0_kind == OpKind.NEAR_BRANCH64:
                target = op.near_branch_target
                if flow == FlowControl.CALL or not r <= target < r+n:
                    # In incrementally linked libraries the call often names a jump
                    # outside all PDB procedures. Count the destination's callers.
                    pos = target-start
                    if target not in bodies and 0 <= pos <= size-5 and code[pos] == 0xe9:
                        body = target+5+int.from_bytes(code[pos+1:pos+5], "little", signed=True)
                        if body in bodies:
                            target = body
                    targets.add(target)
                    leaf = False
        callers.update(targets)
        if leaf:
            leaves.add(r)
    return callers, leaves


class Program:
    def __init__(self, ark):
        self.a = ark
        self.funcs = defaultdict(list)
        funcs = self.funcs
        max_size = self.max_size = {}
        names = self.names = {}
        folded = self.folded = defaultdict(set)
        for name, places in ark.by_name.items():
            key = name.replace(" ", "_") if " " in name else name
            bucket = None
            for r, size, kind, symbol in places:
                if kind == "func" and size:
                    if bucket is None:
                        bucket = funcs[key]
                    bucket.append((r, size, symbol))
                    prev_size = max_size.get(r, 0)
                    if size > prev_size:
                        max_size[r] = size
                    pair = (name, symbol)
                    first = names.get(r)
                    if first is None:
                        names[r] = pair
                    elif first != pair:
                        fset = folded[r]
                        fset.add(first)
                        fset.add(pair)
        # The private and public symbol streams spell pointer types differently.
        # Pair only identical addresses and names, never unrelated folded callees.
        self.typed = defaultdict(set)
        for name, places in self.funcs.items():
            if len(places) == 1 and places[0][2]:
                r, _, symbol = places[0]
                if r in self.folded:
                    self.typed[r, name.replace("___ptr64", "")].add(symbol)
        self.callers, self.leaves = image.cached("native-graph-jumps" if ark.default_at is None else "native-graph", lambda: graph(ark))
        self.diverted = {r for r, _ in ark.first_bytes.values()}
        self.md = capstone.Cs(capstone.CS_ARCH_X86, capstone.CS_MODE_64)
        self.md.detail = True

    @cached_property
    def signatures(self):
        sigs = image.cached("native-signatures", lambda: demangle(
            sorted({m for places in self.funcs.values() for _, _, m in places if m.startswith("?")})))
        # Some public records have the decorated spelling in the name
        # column alone. Let LLVM read it just like a separate mangled field.
        sigs.update(image.cached("native-decorated-names", lambda: demangle(
            sorted({k for k, items in self.a.by_name.items() if k.startswith("?")
                    and any(kind == "func" and size and not m for _, size, kind, m in items)}))))
        return sigs

    @cached_property
    def private(self):
        return image.cached("native-codeview-member-callbacks", lambda: native_codeview.signatures(self.a))

    @cached_property
    def constants(self):
        """Only initialized bytes from read-only PE sections, never executable or writable data."""
        return [(BASE+r, BASE+r+min(n, raw)) for name, r, n, raw, _ in self.a.sections
                if name in (".rdata", "_RDATA") and self.a.section_flags[r] & 0xe0000000 == 0x40000000]

    def constant_span(self, address, size):
        return size > 0 and any(lo <= address and address+size <= hi for lo, hi in self.constants)

    @cached_property
    def constant_ids(self):
        """An unnamed literal still has identity. Number the distinct read-only references of this
        build, independent of query order. Never publish the addresses or the literal bytes.
        Read the original file because the running emulator redirects a few procedure entries.
        """
        def find():
            _, first, size, stored, offset = self.a.sections[0]
            code = image.PROGRAM.read_bytes()[offset:offset+min(size, stored)]
            bodies = {(r, n) for entries in self.funcs.values() for r, n, _ in entries}
            refs = set()
            for r, n in bodies:
                if not first <= r < first+len(code):
                    continue
                for op in Decoder(64, code[r-first:r-first+n], ip=BASE+r):
                    if op.is_ip_rel_memory_operand and self.constant_span(op.ip_rel_memory_address, 1):
                        refs.add(op.ip_rel_memory_address-BASE)
            return sorted(refs)
        return {BASE+r: i for i, r in enumerate(image.cached("native-constant-refs", find), 1)}

    @lru_cache(maxsize=8192)
    def receivers(self, kind, offset):
        """All subobjects that start at offset, including embedded containers and base classes."""
        found, todo = set(), [(kind, offset)]
        while todo:
            name, delta = todo.pop()
            if delta == 0:
                if name in found:
                    continue
                found.add(name)
            if not self.a.layouts.known(name):
                continue
            _, fields, bases = self.a.layouts.of(name)
            found.update(base for at, base in bases if at == delta)
            for field, (at, n, _, bits, decl) in fields.items():
                if at <= delta < at+n and not bits and decl.endswith(" " + field):
                    child = decl[:-len(field)-1].removeprefix("const ")
                    if not child.endswith(("*", "&")) and child != name:
                        todo.append((child, delta-at))
        return found

    @lru_cache(maxsize=None)
    def above(self, kind):
        """A class and those it is made from."""
        return frozenset(self.receivers(kind, 0)) | {kind}

    @lru_cache(maxsize=None)
    def below(self, kind):
        """The classes made from one."""
        if kind in self.a.class_flags or kind in self.a.class_pointers:
            return [k for k in self.a.class_flags if k != kind and self.a.layouts.known(k) and kind in self.above(k)]
        return self.plain_below.get(kind, [])

    @cached_property
    def plain_below(self):
        """The classes made from each that is no engine object, where both begin at the same place."""
        def walk():
            out = {}
            for name in self.a.layouts.places:
                if "<" not in name and self.a.layouts.known(name):
                    for at, base in self.a.layouts.of(name)[2]:
                        if not at:
                            out.setdefault(base, []).append(name)
            return out
        return image.cached("native-plain-below", walk)

    @cached_property
    def class_of_bit(self):
        """The class each bit of `EClassCastFlags` stands for: the one all others that have it are made from."""
        out = {}
        for bit in range(64):
            some = [kind for kind, (_, cast) in self.a.class_flags.items() if cast >> bit & 1 and self.a.layouts.known(kind)]
            if top := [k for k in some if all(k in self.above(other) for other in some)]:
                out[bit] = top[0]
        return out

    @cached_property
    def return_tables(self):
        from native_results import return_tables
        return return_tables(self)

    @cached_property
    def variables(self):
        return image.cached("native-data-symbols", lambda: native_codeview.data_symbols(self.a))

    @cached_property
    def variable_starts(self):
        return sorted(self.variables)

    def variable_at(self, address, size, sizeof):
        """A local static's public name may be absent or duplicated. Use the
        private data record, bounded by both its type and the next record."""
        r = address - BASE
        i = bisect_right(self.variable_starts, r)
        if not i or size <= 0 or address < self.a.data_from or address+size > self.a.unset_to:
            return None
        start = self.variable_starts[i-1]
        entry = self.variables[start]
        if not entry:
            return None
        _, kind = entry
        try:
            end = start + sizeof(kind)
        except Unanswered:
            return None
        if r+size > end or BASE+end > self.a.unset_to or (
                i < len(self.variable_starts) and end > self.variable_starts[i]):
            return None
        return i, r-start, kind

    @cached_property
    def scalars(self):
        data = self.variables
        counts = Counter(v[0] for v in data.values() if v)
        return {BASE+r: v for r, v in data.items() if v and counts[v[0]] == 1
                and re.fullmatch(r"[a-zA-Z]\w*(?:::\w+)*", v[0])}

    @cached_property
    def virtual_slots(self):
        return image.cached("native-virtual-slots", native_codeview.virtual_slots)

    @lru_cache(maxsize=8192)
    def virtual_target(self, table, slot, r):
        """Match the observed slot to one declaration and the implementation in this class or a base."""
        label = self.a.names.get(table, "")
        if not label.endswith("::`vftable'"):
            return None
        kind = label.rsplit("::", 1)[0]
        if not self.a.layouts.known(kind) or self.a.u64(BASE+table+slot) != BASE+r:
            return None
        bases = self.a.layouts.of(kind)[2]
        # A secondary vtable names its interface in the decorated symbol.
        # Only declarations sharing that base offset describe these slots.
        symbols = {m for at, _, _, m in self.a.by_name[label] if at == table}
        offsets = {i for i, t in bases for m in symbols if m.endswith("@@6B" + t + "@@@")}
        if len(offsets) > 1:
            return None
        base = next(iter(offsets), 0)
        chain = [kind] + [t for offset, t in bases if offset == base]
        entries = {entry for t in (chain[1:] if base else chain) for entry in self.virtual_slots.get((t, slot), ())}
        if len(entries) != 1:
            return None
        method, declaration = entries.pop()
        _, result, params, declared, _ = declaration
        for t in chain:
            matches = []
            for name, m in self.folded[r]:
                if name != t+"::"+method:
                    continue
                try:
                    sig = self.prototype(r, name, m)
                except Unanswered:
                    continue
                if sig.member and clean(result) == clean(sig.result) and tuple(map(clean, params)) == tuple(map(clean, sig.params)):
                    matches.append((name, m))
            if len(matches) == 1:
                return matches[0]
            if matches or t == declared:
                break
        # The linker can retain just one of several overloaded public
        # signatures at a shared target. A unique secondary interface slot
        # still specifies exactly what the caller supplied. Name that
        # declaration when the destination also carries the method name.
        if base and any(name == kind+"::"+method for name, _ in self.folded[r]):
            return declared+"::"+method, Signature(*declaration)
        return None

    @cached_property
    def layout_aliases(self):
        names = defaultdict(list)
        all_types = list(self.a.layouts.places)
        for t, key in zip(all_types, image.batch_layout_keys(all_types)):
            names[key].append(t)
        return names

    @lru_cache(maxsize=4096)
    def shared_receivers(self, caller, offset):
        """A nested receiver is proven only by subobjects common to every possible caller layout."""
        shared = None
        kinds = {owner(k) for k, _ in self.folded.get(caller, (self.names[caller],))}
        for kind in sorted(kinds):
            layouts = [kind] if self.a.layouts.known(kind) else self.layout_aliases.get(layout_key(kind))
            if not layouts:
                return frozenset()
            for layout in layouts:
                if not self.a.layouts.known(layout) or not 0 <= offset < self.a.layouts.size(layout):
                    return frozenset()
                here = self.receivers(layout, offset)
                shared = here if shared is None else shared & here
                if not shared:
                    return frozenset()
        return frozenset(shared or ())

    @lru_cache(maxsize=8192)
    def single_symbol(self, r):
        spelled = {(name.replace(" __ptr64", ""), m) for name, m in self.folded[r] if m}
        if len(spelled) == 1:
            one, m = next(iter(spelled))
            if all(name.replace(" __ptr64", "") == one for name, _ in self.folded[r]):
                return one, m

    def callee(self, r, frame):
        """Resolve linker folding only when a single PDB signature fits the actual receiver."""
        if r not in self.folded:
            return self.names[r]
        if single := self.single_symbol(r):
            return single
        kinds, this = set(), self.a.arg(0)
        if frame.obj and frame.obj <= this < frame.obj + self.a.layouts.size(frame.kind):
            kinds = self.receivers(frame.kind, this-frame.obj)
        if frame.ret and frame.ret <= this < frame.ret + frame.size(frame.sig.result):
            kinds = self.receivers(frame.sig.result, this-frame.ret)
        for obj, kind, size in frame.live_buffers.values():
            if obj <= this < obj + size:
                kinds = self.receivers(kind, this-obj)
        if not kinds and frame.level:
            for obj, size, _, kind in frame.level.regions:
                if obj <= this < obj + size:
                    kinds = self.receivers(kind, this-obj)
                    break
        if not kinds and frame.registry and (offset := frame.registry.map_offset(this)) is not None:
            kinds = self.receivers("UClass", offset)
        if not kinds and frame.trace.parent:
            caller, base = frame.trace.parent
            if base and 0 <= this-base <= 1024*1024:
                kinds = self.shared_receivers(caller, this-base)
        if kinds:
            choice = self.member_at(r, frozenset(kinds))
            if choice:
                return choice
        result = self.common_call(r)
        if not result:
            raise Unanswered("shared call address for " + self.names[r][0])
        return result

    @lru_cache(maxsize=8192)
    def member_at(self, r, kinds):
        """Private procedure records also identify methods without a public symbol."""
        choices = []
        for name, m in self.folded[r]:
            # A conversion's target may itself contain a namespace separator.
            kind = name.partition("::operator ")[0] if "::operator " in name else name.rpartition("::")[0]
            if kind not in kinds:
                continue
            try:
                sig = self.prototype(r, name, m)
            except Unanswered:
                return None
            if not sig.member or sig.owner and sig.owner != kind:
                return None
            choices.append((name, m))
        if len(choices) == 1:
            return choices[0]

    @lru_cache(maxsize=4096)
    def aliases(self, r):
        entries = sorted(self.folded[r])
        published = {k for k, m in entries if m}
        return tuple((k, m) for k, m in entries if m or k.replace(" __ptr64", "") not in published)

    @lru_cache(maxsize=4096)
    def common_call(self, r):
        """A folded body can still have an unambiguous call frame. Do not pick one alias as its name."""
        candidates = self.aliases(r)
        try:
            sigs = [self.prototype(r, k, m) for k, m in candidates]
        except Unanswered:
            return None
        # A reference argument always carries the identity of its storage.
        # The folded call trace uses that identity, never a guessed pointee
        # type. By-value parameters and event-block pointers must still agree.
        def shape(s):
            result = "*" if s.result.endswith(("*", "&")) else s.result
            params = tuple("&" if t.endswith("&") else t for t in s.params)
            return s.member, result, params

        if len({shape(s) for s in sigs}) != 1:
            return None
        # Prefer a decorated name, which can be read without a private name key.
        symbol = next((m or k for k, m in candidates if (m or k) in self.signatures), None)
        if not symbol:
            return None
        return self.folded_name(r), symbol

    @lru_cache(maxsize=4096)
    def folded_name(self, r):
        names = sorted({k for k, _ in self.aliases(r)})
        if len(names) > 2:
            # Large template families may have thousands of aliases. Label the group
            # by its shortest PDB name and its size, independent of symbol order.
            names = [min(names, key=len), "+" + str(len(names)-1)]
        return "folded[" + "/".join(names) + "]"

    def order(self, name):
        return min(((r not in self.leaves, -self.callers[r], n, name) for r, n, _ in self.funcs.get(name, ())), default=(True, 0, 1 << 32, name))

    def variants(self, name):
        """Stable one-based selectors within this build, independent of caller ranking."""
        return sorted(set(self.funcs.get(name, ())))

    def body(self, name, variant=None):
        places = self.variants(name)
        if not places:
            raise Unanswered("no body in this image")
        if len(places) > 1 and variant is None:
            raise Unanswered(f"specify one of {len(places)} signatures")
        if variant is not None and not 1 <= variant <= len(places):
            raise Unanswered(f"no signature #{variant}")
        r, size, m = places[(variant or 1)-1]
        if r in self.diverted:
            raise Unanswered("entry handled by emulator")
        if not m:
            typed = self.typed.get((r, name.replace("___ptr64", "")), ())
            if len(typed) == 1:
                m, = typed
        return r, self.max_size.get(r, size), self.prototype(r, name, m)

    def prototype(self, r, name, symbol):
        if isinstance(symbol, Signature):
            return symbol
        try:
            return signature(self.signatures.get(symbol or name, ""))
        except Unanswered:
            private = self.private.get((r, name.replace(" ", "_")))
            if private is None and "<const " in name:
                # CodeView puts a class template argument's const after
                # the identifier and a space before the closing bracket.
                suffix = re.sub(r"<const (\w+)>", r"<\1 const >", name)
                private = self.private.get((r, suffix.replace(" ", "_")))
            if private is None:
                raise
            if isinstance(private, str):
                raise Unanswered(private) from None
            return Signature(*private)

    def explore(self, r, size):
        """Both edges of each conditional jump. Read integer thresholds and floating constants from this image."""
        edges, integers, floats = set(), {0, 1, -1}, {4: set(), 8: set()}
        for op in self.md.disasm(self.a.read(BASE + r, size), BASE + r):
            if op.mnemonic.startswith("j") and op.mnemonic != "jmp" and op.operands[0].type == x86.X86_OP_IMM:
                edges.add((op.address + op.size, op.operands[0].imm))
                edges.add((op.address + op.size, op.address + op.size))
            if op.mnemonic in ("test", "cmp", "and", "bt", "comiss", "ucomiss", "comisd", "ucomisd"):
                for arg in op.operands:
                    if arg.type == x86.X86_OP_IMM:
                        integers.add(arg.imm)
                    if arg.type == x86.X86_OP_MEM and arg.mem.base == x86.X86_REG_RIP:
                        at = op.address + op.size + arg.mem.disp
                        if op.mnemonic.endswith(("ss", "sd")) and arg.size in floats:
                            floats[arg.size].add(int.from_bytes(self.a.read(at, arg.size), "little"))
        return edges, integers, floats
