"""A Blueprint script as a tree: what its bytecode says, which statements can be reached, and what it reads.

The bytes are those the running game holds (`blueprints.py`), so a statement's place here is its place there and in
`blood-ark-bpvm`.
"""
import struct
from dataclasses import dataclass, field

LOCAL, INSTANCE, RETURN, JUMP, JUMP_IF_NOT, LET, LET_BOOL, SELF, CONTEXT, CONTEXT_SILENT = 0x00, 0x01, 0x04, 0x06, 0x07, 0x0F, 0x14, 0x17, 0x19, 0x1A
VIRTUAL, FINAL, INT, FLOAT, STRING, OBJECT, NAME, ROTATION, VECTOR, BYTE, ZERO, ONE, TRUE, FALSE = 0x1B, 0x1C, 0x1D, 0x1E, 0x1F, 0x20, 0x21, 0x22, 0x23, 0x24, 0x25, 0x26, 0x27, 0x28
NO_OBJECT, SMALL_INT, STRUCT, SET_ARRAY, WIDE, MEMBER, LET_MANY, LET_ONE, OUT, PUSH, POP, COMPUTED, POP_IF_NOT, INTERFACE = 0x2A, 0x2C, 0x2F, 0x31, 0x34, 0x42, 0x43, 0x44, 0x48, 0x4C, 0x4D, 0x4E, 0x4F, 0x51
END, SKIP_TO, ADD_MANY, CLEAR_MANY, LET_OBJECT, LET_WEAK, BIND, REMOVE_MANY, CALL_MANY = 0x53, 0x5B, 0x5C, 0x5D, 0x5F, 0x60, 0x61, 0x62, 0x63
LETS = (LET, LET_BOOL, LET_OBJECT, LET_WEAK, LET_ONE, LET_MANY)
CAST, NOTHING = 0x2E, 0x0B
PLACE, DOUBLE, TRANSLATED = 0x2B, 0x64, 0x65
# Statements that change what their first operand names.
CHANGES = (*LETS, SET_ARRAY, ADD_MANY, CLEAR_MANY, REMOVE_MANY, BIND)

NODE_ONLY, POINTER, NUMBER = (0x04, 0x4E, 0x4F, 0x51, 0x5D), (0x00, 0x01, 0x48, 0x20), (0x06, 0x4C, 0x5B, 0x1D, 0x1E)
TWO, POINTER_NODE = (0x0F, 0x14, 0x43, 0x44, 0x5C, 0x5F, 0x60, 0x62, 0x65), (0x13, 0x2E, 0x42, 0x52, 0x54)

# The answers of ARK's own code in a dedicated server, whatever the script's object is.
ON_A_SERVER = {"IsDedicatedServer": True, "IsServer": True, "IsStandalone": False, "IsClient": False, "IsRunningOnClient": False}


@dataclass
class Node:
    op: int
    at: int
    subs: list = field(default_factory=list)
    number: int = 0
    text: object = None


class Code:
    """`places` are what the script names: `{offset: path}` for an object and `{offset: (number, text)}` for a name."""
    server = True

    def __init__(self, code, places):
        self.code, self.places = code, dict(places)
        self.statements, self.i = {}, 0
        while self.i < len(code):
            at = self.i
            self.statements[at] = self._node()
        self.order = sorted(self.statements)
        self.after = dict(zip(self.order, [*self.order[1:], None]))

    def _take(self, form):
        v = struct.unpack_from("<" + form, self.code, self.i)
        self.i += struct.calcsize("<" + form)
        return v[0] if len(v) == 1 else v

    def _pointer(self):
        self.i += 8
        return self.places.get(self.i - 8)

    def _until(self, end):
        out = []
        while True:
            n = self._node()
            if n.op == end:
                return out
            out.append(n)

    def _node(self):
        n = Node(self.code[self.i], self.i)
        self.i += 1
        op = n.op
        if op in POINTER:
            n.text = self._pointer()
        elif op in NODE_ONLY:
            n.subs = [self._node()]
        elif op in NUMBER:
            n.number = self._take("f" if op == FLOAT else "i")
        elif op in (0x07, 0x18):
            n.number = self._take("I")
            n.subs = [self._node()]
        elif op == 0x09:
            self.i += 3
            n.subs = [self._node()]
        elif op in TWO:
            n.subs = [self._node(), self._node()]
        elif op in POINTER_NODE:
            n.text = self._pointer()
            n.subs = [self._node()]
        elif op in (CONTEXT, CONTEXT_SILENT):
            thing = self._node()
            self.i += 13
            n.subs = [thing, self._node()]
        elif op == VIRTUAL:
            n.text = self.places.get(self.i)
            self.i += 12
            n.subs = self._until(0x16)
        elif op in (FINAL, CALL_MANY):
            n.text = self._pointer()
            n.subs = self._until(0x16)
        elif op == STRING:
            end = self.code.index(0, self.i)
            n.text = self.code[self.i:end].decode("latin-1")
            self.i = end + 1
        elif op in (NAME, 0x4B):
            n.text = self.places.get(self.i)
            self.i += 12
        elif op in (ROTATION, VECTOR):
            n.text = self._take("3f")
        elif op in (BYTE, SMALL_INT):
            n.number = self._take("B")
        elif op == 0x29:
            n.subs = [self._node(), self._node(), self._node()]
        elif op == 0x2B:
            n.text = self._take("10f")
        elif op == STRUCT:
            n.text = self._pointer()
            self.i += 4
            n.subs = self._until(0x30)
        elif op == SET_ARRAY:
            n.subs = [self._node(), *self._until(0x32)]
        elif op == WIDE:
            end = self.i
            while self.code[end:end + 2] != b"\0\0":
                end += 2
            n.text = self.code[self.i:end].decode("utf-16-le")
            self.i = end + 2
        elif op == 0x38:
            n.number = self._take("B")
            n.subs = [self._node()]
        elif op == BIND:
            n.text = self.places.get(self.i)
            self.i += 12
            n.subs = [self._node(), self._node()]
        elif op == 0x64:
            n.text = self._take("d")
        return n

    def inside(self, node):
        yield node
        for s in node.subs:
            yield from self.inside(s)

    def _always(self, n):
        """What a condition is on every dedicated server, or nothing: only what asks which kind of program it is in, and what
        the script itself writes down as the condition."""
        if n.op in (TRUE, FALSE):
            return n.op == TRUE
        if n.op == LOCAL and (made := [m.subs[1] for m in self.statements.values() if m.op in LETS and m.subs[0].op == LOCAL and m.subs[0].text == n.text]) and all(m.op == FALSE for m in made) and not self._handed(n):
            return False  # nothing else than no is ever put there
        if not self.server:
            return None
        while n.op in (CONTEXT, CONTEXT_SILENT):
            n = n.subs[1]
        if n.op == LOCAL:
            made = [m.subs[1] for m in self.statements.values() if m.op in LETS and m.subs[0].op == LOCAL and m.subs[0].text == n.text]
            each = {self._always(m) if m.op != LOCAL else None for m in made}
            return each.pop() if len(each) == 1 else None
        if n.op not in (FINAL, VIRTUAL):
            return None
        name = called(n)
        if name == "Not_PreBool":
            inside = self._always(n.subs[0])
            return None if inside is None else not inside
        return ON_A_SERVER.get(name)

    def _handed(self, n):
        """Whether a variable is given to a call, which may put its own answer there."""
        return any(c.op in (FINAL, VIRTUAL) and any(x.op == LOCAL and x.text == n.text for x in c.subs) for m in self.statements.values() for c in self.inside(m))

    def reach(self, entry=0):
        """The statements that can run from `entry` on. A jump to a computed place goes nowhere here: who calls with the
        place asks from there. What only a player's own program does is left out, and nothing else."""
        found, waiting = set(), [entry]
        while waiting:
            at = waiting.pop()
            if at in found or at not in self.statements:
                continue
            found.add(at)
            n = self.statements[at]
            always = self._always(n.subs[0]) if n.op in (JUMP_IF_NOT, POP_IF_NOT) else None
            if n.op in (JUMP, PUSH) or n.op == JUMP_IF_NOT and always is not True:
                waiting.append(n.number)
            if n.op not in (JUMP, RETURN, POP, COMPUTED, END) and always is not False and self.after[at] is not None:
                waiting.append(self.after[at])
        return found

    def later(self, found):
        """The places among `found` that a latent action goes on from."""
        return {s.number for at in found for n in self.inside(self.statements[at]) if n.op == STRUCT and str(n.text).endswith("LatentActionInfo") for s in n.subs if s.op == SKIP_TO}

    def graph_calls(self, found):
        """`(function, place)` of every start of the class's event graph among `found`."""
        for at in found:
            for n in self.inside(self.statements[at]):
                if n.op in (FINAL, VIRTUAL) and called(n).startswith("ExecuteUbergraph_") and n.subs:
                    yield called(n), constant(n.subs[0]) or 0


def called(n):
    return n.text[1] if isinstance(n.text, tuple) else str(n.text).rsplit(".", 1)[-1]


def constant(n):
    return {ZERO: 0, ONE: 1, TRUE: True, FALSE: False}.get(n.op, n.number if n.op in (INT, FLOAT, BYTE, SMALL_INT) else None)
