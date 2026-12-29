"""What every question needs: the list of families, the dice both sides roll, and the answers file."""

from collections import Counter
from contextlib import contextmanager
from functools import cache
from pathlib import Path
import re

import unicorn as U

from ark_image import Unanswered, bits
from world import STATUS

FAMILIES = {}


def family(name, *functions):
    def keep(f):
        FAMILIES[name] = (f, functions)
        return f
    return keep


def hexed(v):
    return f"{bits(v):08x}"


@cache
def decisive_names():
    """The values some thing of the content sets and the server reads: no other is worth noting."""
    names = (Path(__file__).parent.parent / "ark-server-list" / "names.tsv").read_text().splitlines()
    return {n.split("::")[1] for n in names if "::" in n}


@cache
def switches(function):
    """The values that decide whether ARK's function looks at others at all (`ark-server-list/switches.tsv`)."""
    lines = (Path(__file__).parent.parent / "ark-server-list" / "switches.tsv").read_text().splitlines()
    cells = [line.split("\t") for line in lines if line and not line.startswith("#")]
    return {m[0] for c in cells if c[1] == function for way in c[2].split(",") if (m := re.match(r"\w+", way))}


def stands_at(a, obj, kind, field):
    """A switch as one number: a list says how many it holds, a class or an object whether there is one."""
    decl = a.layouts.field(kind, field)[4]
    if decl.startswith(("TArray", "FString")):
        return a.u32(obj + a.layouts.field(kind, field)[0] + 8)
    v = a.get(obj, kind, field)
    return int(v != 0) if "*" in decl or decl.startswith("TSubclassOf") else v


def text_number(text):
    """A text as a number both sides can say (FNV-1a, its lowest 24 bits, which a float holds): nothing is 0."""
    h = 0x811C9DC5
    for b in text.encode():
        h = (h ^ b) * 0x01000193 & 0xFFFFFFFF
    return float(h & 0xFFFFFF) if text else 0.0


def stats(a, status, field="MaxStatusValues"):
    return [a.get(status, STATUS, field, i) for i in range(12)]


def spread(count):
    """Which of the open stats each level goes to: any roll is right, so both sides are given these."""
    return [(k * k + k // 3) for k in range(count)]


def dice(seed, count):
    """The server's own generator (`we_next_rand`), as the 15-bit numbers C's `rand` gives. Both sides roll these."""
    out = []
    for _ in range(count):
        seed = (seed * 6364136223846793005 + 1442695040888963407) & (1 << 64) - 1
        out.append(seed >> 33 & 0x7FFF)
    return out


class Scripts:
    """What the scripts of a creature, an attack or a damage type said while ARK's function ran. A question carries it as an
    input: a script's answer is given to both sides, and what differs is ARK's own code."""
    UNASKED = -1.0

    def __init__(self, a, yes_or_no=(), numbers=()):
        """`yes_or_no` are the ARK functions that ask a script whether; `numbers` those that hand it a number and take one
        back, each with the place of that number among its arguments."""
        self.said = {}
        for name in yes_or_no:
            a.hear(name, lambda a: None, lambda _, number, word, name=name: self.said.update({name: float(word & 0xFF != 0)}))
        for name, at in numbers:
            a.hear(name, lambda a, at=at: a.farg(at), lambda asked, number, _, name=name: self.said.update({name: (asked, number)}))

    def fresh(self):
        self.said.clear()

    def yes(self, name):
        return self.said.get(name, self.UNASKED)

    def number(self, name):
        return list(self.said.get(name, (self.UNASKED, self.UNASKED)))


class Rows:
    """The answers of one family, about every `shares`th subject from the `share`th on."""

    def __init__(self, w, some, share, shares):
        self.some, self.share, self.shares = some, share, shares
        self.w, self.a = w, w.ark
        self.heads, self.answers, self.unanswered = [], [], Counter()
        self.functions, self.missed, self.facts, self.noted = {}, [], {}, set()

    def head(self, function, inputs, outputs):
        self.functions[function] = self.a.watch(function)
        self.heads.append(f"# {function}\t{' '.join(inputs)}\t{' '.join(outputs)}")

    def given(self, name, text):
        """Something many questions share, written once: `@ <name>` and what ARK's cooked files say of it."""
        self.facts[name] = text

    def add(self, function, subject, inputs, outputs):
        text = lambda v: hexed(v) if isinstance(v, float) else str(v)
        line = "\t".join((function, subject, " ".join(map(text, inputs)), " ".join(map(text, outputs))))
        self.answers.append(((self.subject, len(self.answers)), line))

    @contextmanager
    def reading(self, function, subject, obj, kind, marks=(), unsaid=(), only=(), *, compared_as=None):
        """Notes which of a thing's own values ARK's code reads in the questions asked inside: `& <function> <subject> <values>`.
        Yes-or-no values share a byte, so a read does not say which was meant: `marks` names those the function tests. `unsaid` are those it reads for something
        the question does not compare, which proves nothing of them. `only` names the
        thing's own values where it is read through the object that uses it.
        When the result belongs to another subject, keep its package in a fourth column.
        A switch is noted with how it stood each time ARK read it: `bNeverAllowXP=1`."""
        read = set()
        fields = self.a.layouts.of(kind)[1]
        turned = [(name, *fields[name][:2]) for name in sorted(switches(function)) if name in fields]
        stood = set()

        def noted(uc, access, address, size, value, _):
            read.add(address - obj)
            for name, at, wide in turned:
                if at < address - obj + size and address - obj < at + wide:
                    stood.add(f"{name}={stands_at(self.a, obj, kind, name):g}")
        hook = self.a.uc.hook_add(U.UC_HOOK_MEM_READ, noted, begin=obj, end=obj + self.a.layouts.size(kind) - 1)
        try:
            yield
        finally:
            self.a.uc.hook_del(hook)
        names = []
        for name, (at, size, _, bits, _) in fields.items():
            if (not bits or name in marks or name in switches(function)) and (not only or name in only) and any(at <= k < at + size for k in read):
                names.append(name)
        names = sorted((set(names) & decisive_names()) - set(unsaid))
        line = f"& {function}\t{subject}\t{' '.join(names + sorted(stood))}"
        if compared_as is not None:
            if not subject or not compared_as or "\t" in compared_as or "\n" in compared_as:
                raise ValueError("a read needs both its owner and its comparison subject")
            line += "\t" + compared_as
        if line not in self.noted:
            self.noted.add(line)
            self.answers.append(((self.subject, len(self.answers)), line))

    def _left_out(self, e, part=""):
        why = part + str(e).split(" < ")[0]
        self.unanswered[why] += 1
        name = self.about if isinstance(self.about, str) else self.about[1]
        self.missed.append(((self.subject, len(self.answers)), f"! {name}\t{why}"))

    def part(self, name, ask):
        """Asks about one part of a subject. When ARK's code cannot answer here, only this part is left out."""
        try:
            ask()
        except Unanswered as e:
            self._left_out(e, f"{name}: ")

    def each(self, subjects, ask):
        """Asks about every subject. One that ARK's code cannot answer here is counted by its reason and left out."""
        chosen = subjects[::self.some]
        for self.subject in range(self.share, len(chosen), self.shares):
            mark, self.about = self.a.mark(), chosen[self.subject]
            try:
                ask(self.about)
            except Unanswered as e:
                self._left_out(e)
            self.a.rolls[:] = []
            self.a.release(mark)
