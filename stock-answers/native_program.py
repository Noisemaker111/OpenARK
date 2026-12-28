"""The executable's call graph, PDB signatures and branch boundaries, shared by both askers."""
from collections import Counter, defaultdict
from dataclasses import dataclass
import re
import shutil
import subprocess

import capstone
from capstone import x86
from iced_x86 import Decoder, FlowControl, OpKind

import ark_image as image
from ark_image import BASE, Unanswered


def demangle(names):
    tool = shutil.which("llvm-undname") or next((p for v in range(22, 14, -1) if (p := shutil.which(f"llvm-undname-{v}"))), None)
    if not tool:
        raise SystemExit("Install LLVM's llvm-undname to read the PDB signatures.")
    # llvm-undname echoes its input, so even one name it cannot read cannot shift the rest.
    out = subprocess.run([tool], input="\n".join(names), text=True, capture_output=True)
    return {pair[0]: pair[1] for entry in out.stdout.split("\n\n") if len(pair := entry.splitlines()) == 2}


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
    return re.sub(r"\b(class|struct|const|volatile)\b *", "", t).replace(" >", ">").replace(", ", ",").strip()


@dataclass(frozen=True)
class Signature:
    member: bool
    result: str
    params: tuple


def signature(text):
    m = re.fullmatch(r"(?:(?:public|private|protected): )?(static |virtual )?(.+?) __cdecl [^(]+\((.*)\)(?: const)?", text)
    if not m or "[thunk]" in text or "..." in text or "(" in m[3]:
        raise Unanswered("no plain x64 signature")
    return Signature(": " in text and m[1] != "static ", clean(m[2]), tuple(arguments(m[3])) if m[3] != "void" else ())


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
        self.names = {}
        self.folded = set()
        for name, places in ark.by_name.items():
            for r, size, kind, symbol in places:
                if kind == "func" and size:
                    self.funcs[name.replace(" ", "_")].append((r, size, symbol))
                    if self.names.setdefault(r, (name, symbol)) != (name, symbol):
                        self.folded.add(r)
        self.signatures = image.cached("native-signatures", lambda: demangle(
            sorted({m for places in self.funcs.values() for _, _, m in places if m.startswith("?")})))
        self.callers, self.leaves = image.cached("native-graph", lambda: graph(ark))
        self.diverted = {r for r, _ in ark.first_bytes.values()}
        self.md = capstone.Cs(capstone.CS_ARCH_X86, capstone.CS_MODE_64)
        self.md.detail = True

    def order(self, name):
        return min(((r not in self.leaves, -self.callers[r], n, name) for r, n, _ in self.funcs.get(name, ())), default=(True, 0, 1 << 32, name))

    def body(self, name):
        places = self.funcs.get(name)
        if not places:
            raise Unanswered("no body in this image")
        if len(places) > 1:
            raise Unanswered(f"overloaded name ({len(places)} signatures)")
        r, size, m = places[0]
        if r in self.diverted:
            raise Unanswered("entry handled by emulator")
        return r, size, signature(self.signatures.get(m, ""))

    def explore(self, r, size):
        """Both edges of each conditional jump. Read integer thresholds and floating constants from this image."""
        edges, integers, floats = set(), {0, 1, -1}, set()
        for op in self.md.disasm(self.a.read(BASE + r, size), BASE + r):
            if op.mnemonic.startswith("j") and op.mnemonic != "jmp" and op.operands[0].type == x86.X86_OP_IMM:
                edges.add((op.address + op.size, op.operands[0].imm))
                edges.add((op.address + op.size, op.address + op.size))
            if op.mnemonic in ("test", "cmp", "and", "bt", "comiss", "ucomiss", "comisd", "ucomisd"):
                for arg in op.operands:
                    if arg.type == x86.X86_OP_IMM:
                        integers.add(arg.imm)
                    if arg.type == x86.X86_OP_MEM and arg.mem.base == x86.X86_REG_RIP and op.mnemonic.endswith("ss"):
                        floats.add(self.a.u32(op.address + op.size + arg.mem.disp))
        return edges, integers, floats
