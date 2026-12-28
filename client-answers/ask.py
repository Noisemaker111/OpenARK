#!/usr/bin/env python3
"""Asks ARK's own client functions for their numbers and writes them down.

    bash tools/client-answers.sh ask [sky|clouds] [family ...]     (every family by default)

It runs the functions of `ShooterGame.exe` and of the sky and cloud libraries that come with it (trueSKY) in the emulator of `stock-answers/` (no game, window or graphics card). Each family is a
file of `answers/`, in the same form as the server's: a `#` line with a function's inputs and outputs, a `%` line with how
many of its basic blocks the questions went through and how many it has, then one line a call. A `%!` line is what ARK could not be asked and why. A `%=` line names the packages of
the game that the answers about one subject prove as a whole. A last output `heard...` is written as `heard#1 heard#2 ...`, as
many as the longest answer has; a shorter one ends in zeros, so that every answer of a function has as many numbers. A number that is a float in
ARK is written as its 32 bits, so nothing is rounded.
"""
import re
import importlib
import struct
import sys
import time
from pathlib import Path

HERE = Path(__file__).parent
sys.path.insert(0, str(HERE.parent / "stock-answers"))
import ark_image  # noqa: E402

# The emulator holds one program. `sky` or `clouds` as the first word asks that library, anything else ARK's client.
LIBRARY = sys.argv[1] if sys.argv[1:2] in (["sky"], ["clouds"]) else ""
if LIBRARY:
    import sky_libraries
    sky_libraries.choose(ark_image, LIBRARY)
else:
    ark_image.PROGRAM = ark_image.PROGRAM.with_name("ShooterGame.exe")
    import engine_calls

    # FName's "the table is ready" flag, from FName::Init's first `cmp byte ptr [rip...]` in the client program.
    engine_calls.NAMES_READY = 0x4BF2DB9
from ark_image import Ark, Unanswered, bits  # noqa: E402

FAMILIES = {}


def family(name):
    def keep(f):
        FAMILIES[name] = f
        return f
    return keep


def leave_generated(folder, names):
    """A function is asked in one file. The generated questions (`tools/native-answers.sh`) are for those nothing else asks."""
    for path in folder.glob("native-*.tsv"):
        lines = path.read_text().splitlines()
        kept = [line for line in lines if (line.split("\t")[0].split(" ", 1)[1] if line[0] in "#%" else line.split("\t")[0]) not in names]
        if len(kept) < len(lines):
            path.write_text("\n".join(kept) + "\n")


def names_functions(proof):
    """Whether a `%=` line names functions of ARK's, not files, calls or values."""
    named = proof.split("\t")[2]
    return "::" in named and not named.startswith("/")


class Sheet:
    """The answers of one family."""

    def __init__(self, ark):
        self.a, self.heads, self.lines, self.missed, self.proofs = ark, {}, [], [], []

    def function(self, name, inputs, outputs, code=None):
        """`code` is the mangled name, when several functions share `name`; False for one of a library beside the program,
        whose blocks are not counted."""
        self.heads[name] = (inputs, outputs, None if code is False else self.a.watch(code or name))

    def add(self, name, subject, inputs, outputs):
        text = lambda v: f"{bits(v):08x}" if isinstance(v, float) else str(v)
        self.lines.append("\t".join((name, subject, " ".join(map(text, inputs)), " ".join(map(text, outputs)))))

    def proves(self, function, subject, packages):
        """The answers of `function` about `subject` say all there is to say of `packages`, the game's own files."""
        self.proofs.append(f"%= {function}\t{subject}\t{' '.join(packages)}")

    def write(self, path):
        out = []
        for name, (inputs, outputs, reached) in self.heads.items():
            if outputs.endswith("..."):
                *first, last = outputs[:-3].split(" ")
                mine = {k: line.count(" ", line.rindex("\t")) + 1 for k, line in enumerate(self.lines) if line.startswith(f"{name}\t")}
                most = max(mine.values(), default=0)
                for k, count in mine.items():
                    self.lines[k] += " 0" * (most - count)
                outputs = " ".join(first + [f"{last}#{k + 1}" for k in range(most - len(first))])
            out.append(f"# {name}\t{inputs}\t{outputs}")
            if reached:
                out.append(f"% {name}\t{len(reached[0])}\t{len(reached[1])}")
        # The functions `reached.py` found these answers to hang on stay, for what is still asked.
        still = {tuple(line.split("\t")[:2]) for line in self.lines}
        hung = [line for line in path.read_text().splitlines() if line.startswith("%= ") and names_functions(line)] if path.exists() else []
        self.proofs += [line for line in hung if tuple(line[3:].split("\t")[:2]) in still and line not in self.proofs]
        path.write_text("\n".join(out + sorted(set(self.missed)) + self.lines + self.proofs) + "\n")
        leave_generated(path.parent, set(self.heads))

    def each(self, subjects, ask):
        """Asks about every subject. One ARK's code cannot answer here is written down with the reason."""
        for s in subjects:
            mark = self.a.mark()
            try:
                ask(s)
            except Unanswered as e:
                name = str(s[0]) if isinstance(s, (tuple, list)) else str(s)
                self.missed.append(f"%! {name}\t{str(e).split(' < ')[0]}")
            self.a.release(mark)


def floats(a, *values):
    """Those floats in memory."""
    at = a.alloc(4 * len(values))
    a.write(at, struct.pack(f"<{len(values)}f", *values))
    return at


def read_floats(a, at, count):
    return list(struct.unpack(f"<{count}f", a.read(at, 4 * count)))


def array(a, data, count):
    """A `TArray` whose `count` elements are `data`."""
    items = a.alloc(max(len(data), 16))
    a.write(items, data)
    at = a.alloc(16)
    a.write(at, struct.pack("<Qii", items, count, count))
    return at


def main():
    # Each adds its families: a library's from its own file, the client's from every other `*_questions.py`.
    libraries = [f"{name}_questions" for name in ("sky", "clouds")]
    for file in sorted(HERE.glob("*_questions.py")):
        if file.stem == f"{LIBRARY}_questions" if LIBRARY else file.stem not in libraries:
            importlib.import_module(file.stem)
    wanted = sys.argv[2 if LIBRARY else 1:] or list(FAMILIES)
    ark = Ark()
    (HERE / "answers").mkdir(exist_ok=True)
    for name in wanted:
        start = time.time()
        sheet = Sheet(ark)
        FAMILIES[name](ark, sheet)
        sheet.write(HERE / "answers" / f"{name}.tsv")
        print(f"{name}: {len(sheet.lines)} answers, {len(sheet.missed)} not answered, {time.time() - start:.0f} s")
        for line in sheet.missed[:5]:
            print("  ", line)


if __name__ == "__main__":
    # The questions import this file by name, so the families must be kept in that one copy of it.
    sys.modules["ask"] = sys.modules["__main__"]
    main()
