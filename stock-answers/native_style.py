"""Run the client's own Slate style startup before asking ordinary native questions."""
import struct
from pathlib import PureWindowsPath

import ark_image as image
from ark_image import BASE, Unanswered


class NamePool:
    """Publish the emulator's interned names where code using FName::GetNames reads them directly."""

    kind = "TStaticIndirectArrayThreadSafeRead<FNameEntry,4194304,16384>"

    def __init__(self, a):
        self.a = a
        self.table = a.call("FName::GetNames")
        if a.get(self.table, self.kind, "NumElements"):
            raise Unanswered("name pool already in use")
        self.chunks = {}
        self.count = self.at = self.end = 0
        for index, text in a.name_of_index.items():
            self.add(index, text)

    def add(self, index, text):
        # Interning lasts as long as name_of_index, including across a restarted constructor.
        # The pool owns these writes. The calling script's other writes still roll back.
        a = self.a
        before, a.journal = a.journal, None
        try:
            chunk, slot = divmod(index, 16384)
            if chunk not in self.chunks:
                if index >= 4194304:
                    raise Unanswered("client name pool exhausted")
                self.chunks[chunk] = a.alloc(16384 * 8, zero=False, keep=True)
                a.set(self.table, self.kind, "Chunks", self.chunks[chunk], chunk)
                a.set(self.table, self.kind, "NumChunks", max(self.chunks) + 1)
            if index >= self.count:
                self.count = index + 1
                a.set(self.table, self.kind, "NumElements", self.count)
            wide = not text.isascii()
            raw = (text + "\0").encode("utf-16-le" if wide else "ascii")
            offset, capacity, *_ = a.layouts.field("FNameEntry", "WideName" if wide else "AnsiName")
            if len(raw) > capacity:
                raise Unanswered("name exceeds FNameEntry")
            size = (offset + len(raw) + 7) & -8
            if self.at + size > self.end:
                self.at = a.alloc(65536, zero=False, keep=True)
                self.end = self.at + 65536
            a.set(self.at, "FNameEntry", "Index", 2 * index + wide)
            a.write(self.at + offset, raw)
            a.write(self.chunks[chunk] + slot * 8, struct.pack("<Q", self.at))
            self.at += size
        finally:
            a.journal = before


def start(frame, engine, fill):
    """Boot the style before a Slate application exists. Never change replies in the function being measured."""
    a = frame.a
    frame.budget = 4000000
    executable = PureWindowsPath(image.PROGRAM.resolve())
    root = executable.parents[3] / "Engine"
    engine = engine.resolve(strict=True)

    def module(a):
        raw = str(executable).encode("utf-16-le")
        if a.arg(0) != BASE or len(raw) // 2 >= a.arg(2):
            raise Unanswered("unknown application module or short path buffer")
        a.write(a.arg(1), raw + bytes(2))
        return len(raw) // 2

    def directory(a):
        if PureWindowsPath(a.wide(a.arg(0))) != executable.parent:
            raise Unanswered("unexpected application working directory")
        return 1

    def attributes(a):
        relative = PureWindowsPath(a.wide(a.arg(0))).relative_to(root)
        path = engine.joinpath(*relative.parts).resolve()
        if path.is_relative_to(engine):
            if path.is_dir():
                return 0x10
            if path.is_file():
                return 0x80
        raise Unanswered(f"need Engine/{relative.as_posix()} from the Steam depot")

    # The style copies obsolete fields (e.g. FSlateBrush::Tint_DEPRECATED) that were never initialized.
    # As in the screen comparison, every answer must repeat with a different initial allocation pattern.
    def allocate(slot):
        def new(a):
            size = max(a.arg(slot), 1)
            at = a.alloc(size, note="memory ARK allocated")
            if fill:
                a.write(at, bytes([fill]) * size)
            return at
        return new

    startup = {"KERNEL32!GetModuleFileNameW": module, "KERNEL32!SetCurrentDirectoryW": directory,
               "KERNEL32!GetFileAttributesW": attributes, "GMalloc->Malloc": allocate(1),
               "FMemory::Malloc": allocate(0)}
    before = {name: a.handlers[name] for name in startup}
    a.handlers.update(startup)
    try:
        # BaseDir checks the first wide character of its cached path before requesting the module filename.
        rva, size, _ = frame.p.variants("FWindowsPlatformProcess::BaseDir")[0]
        code = frame.p.md.disasm(a.read(BASE + rva, size), BASE + rva)
        test = next(op for op in code if op.mnemonic == "cmp" and "word ptr [rip" in op.op_str)
        path = test.address + test.size + test.disp
        a.set_global("hInstance", struct.pack("<Q", BASE))
        a.write(path, bytes(2))
        if a.call("FWindowsPlatformProcess::BaseDir") != path:
            raise Unanswered("unexpected base directory cache")
        a.name_pool = NamePool(a)
        for name in ("FCoreStyle::Instance", "FSlateApplicationBase::CurrentBaseApplication"):
            size, = {n for _, n, kind, _ in a.by_name[name] if kind == "data" and n}
            a.set_global(name, bytes(size))
        a.call("FCoreStyle::ResetToDefault")
        if not a.u64(BASE + a.rva("FCoreStyle::Instance")):
            raise Unanswered("client did not register its style")
    finally:
        a.handlers.update(before)
