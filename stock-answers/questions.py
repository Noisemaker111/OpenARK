"""What every question needs: the list of families, the dice both sides roll, and the answers file."""

from collections import Counter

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


class Rows:
    """The answers of one family, about every `shares`th subject from the `share`th on."""

    def __init__(self, w, some, share, shares):
        self.some, self.share, self.shares = some, share, shares
        self.w, self.a = w, w.ark
        self.heads, self.answers, self.unanswered = [], [], Counter()
        self.functions, self.missed, self.facts = {}, [], {}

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

    def each(self, subjects, ask):
        """Asks about every subject. One that ARK's code cannot answer here is counted by its reason and left out."""
        chosen = subjects[::self.some]
        for self.subject in range(self.share, len(chosen), self.shares):
            mark = self.a.mark()
            try:
                ask(chosen[self.subject])
            except Unanswered as e:
                why = str(e).split(" < ")[0]
                self.unanswered[why] += 1
                name = chosen[self.subject] if isinstance(chosen[self.subject], str) else chosen[self.subject][1]
                self.missed.append(((self.subject, 0), f"! {name}\t{why}"))
            self.a.rolls[:] = []
            self.a.release(mark)
            self.a.layouts.save()
