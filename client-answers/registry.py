"""Every class, struct, choice and function of ARK's own code as the running game knows them: ARK's registration code
(`Z_Construct_UClass_...`, 1,589 classes) runs as at the game's start and makes them, with ARK's own names, constructors and
links. Only what gives an object its memory and its package is answered here."""
import bisect
import re
import struct

import engine_calls
from ark_image import BASE, Ark, Unanswered


class Started(Ark):
    """The program while it starts, which reads and writes too much to be watched: memory nobody filled is not noticed here. A
    global with start-up code of its own is set by it when it is first read, and any other is the zeros the file gives it."""

    def _watch_memory(self, *_):
        pass

    def zeros(self):
        self.set_globals[:] = b"\1" * len(self.set_globals)
        for at in self.initialisers:
            if self.unset_from <= at < self.unset_to:
                rva = at - BASE
                start = self.sorted[bisect.bisect_right(self.sorted, rva) - 1]
                size = max((s for r, s, *_ in self.by_name[self.names[start]] if r == start), default=8)
                first, last = (start, max(rva + 8, start + size)) if rva < start + size else (rva, rva + 8)
                self.set_globals[first + BASE - self.unset_from:last + BASE - self.unset_from] = bytes(last - first)

    def _write_global(self, uc, access, address, size, value, _):
        at = address - self.unset_from
        self.set_globals[at:at + size] = b"\1" * size

    def _read_global(self, uc, access, address, size, value, _):
        at = address - self.unset_from
        if any(self.set_globals[at:at + size]):
            return
        self.set_globals[at:at + 8] = b"\1" * 8
        start = self.sorted[bisect.bisect_right(self.sorted, address - BASE) - 1]
        for place in (address, BASE + start):
            for code in self.initialisers.get(place, []):
                if code not in self.initialised:
                    self.initialised.add(code)
                    self._call(BASE + code, (), "int")


def text_functions(a):
    """Microsoft's text functions that registration needs beside those of `engine_calls.py`."""
    low = lambda t: re.sub("[A-Z]", lambda m: m[0].lower(), t)
    a.handlers["MSVCR120!toupper"] = lambda a: (a.arg(0) & 0xFFFFFFFF) - (32 if 97 <= a.arg(0) & 0xFFFFFFFF <= 122 else 0)
    a.handlers["MSVCR120!tolower"] = lambda a: (a.arg(0) & 0xFFFFFFFF) + (32 if 65 <= a.arg(0) & 0xFFFFFFFF <= 90 else 0)
    a.handlers["MSVCR120!towlower"] = lambda a: (a.arg(0) & 0xFFFF) + (32 if 65 <= a.arg(0) & 0xFFFF <= 90 else 0)
    a.handlers["MSVCR120!iswdigit"] = lambda a: int(48 <= a.arg(0) & 0xFFFF <= 57)
    for n, wide in (("_stricmp", 0), ("_strnicmp", 0), ("strcmp", 0), ("strncmp", 0), ("_wcsicmp", 1), ("_wcsnicmp", 1), ("wcscmp", 1), ("wcsncmp", 1)):
        def compare(a, n=n, wide=wide):
            x, y = (a.wide(a.arg(k)) if wide else a.text(a.arg(k)).decode("latin1") for k in (0, 1))
            if "n" in n[3:]:
                x, y = x[:a.arg(2)], y[:a.arg(2)]
            if "i" in n:
                x, y = low(x), low(y)
            return (x > y) - (x < y)
        a.handlers[f"MSVCR120!{n}"] = compare

    def copy(a):
        n = a.arg(2) & 0xFFFFFFFF
        a.write(a.arg(0), a.wide(a.arg(1))[:n].encode("utf-16-le").ljust(2 * n, b"\0"))
        return a.arg(0)
    a.handlers["MSVCR120!wcsncpy"] = copy

    def place(find):
        def answer(a):
            at = find(a.wide(a.arg(0)), a)
            return a.arg(0) + 2 * at if at >= 0 else 0
        return answer
    a.handlers["MSVCR120!wcsstr"] = place(lambda t, a: t.find(a.wide(a.arg(1))))
    a.handlers["MSVCR120!wcschr"] = place(lambda t, a: (t + "\0").find(chr(a.arg(1) & 0xFFFF)))
    a.handlers["MSVCR120!wcsrchr"] = place(lambda t, a: (t + "\0").rfind(chr(a.arg(1) & 0xFFFF)))

    def number(a):
        m = re.match(r"\s*([+-]?\d+)", a.wide(a.arg(0)))
        if a.arg(1):
            a.write(a.arg(1), struct.pack("<Q", a.arg(0) + (2 * m.end() if m else 0)))
        return int(m[1]) if m else 0
    a.handlers["MSVCR120!_wcstoi64"] = number


class Registry:
    def __init__(self):
        a = self.a = Started()
        self.packages, self.waiting, self.names, self.texts, self.classes = {}, {}, {}, {}, {}
        # ARK's own class makers and its own table of names, which the other questions answer themselves.
        for name, (rva, first) in a.first_bytes.items():
            if name.startswith(("GetPrivateStaticClassBody<", "FName::InitInternal_FindOrAddNameEntry<")) or "@FName@@" in name:
                a.uc.mem_write(BASE + rva, first)
        a.uc.mem_write(BASE + engine_calls.NAMES_READY, b"\0")
        a.zeros()
        a.set_global("GUObjectAllocator", bytes(a.layouts.size("FUObjectAllocator")))
        # The list of all objects is one piece.
        a.set(BASE + a.rva("GUObjectArray") + a.layouts.field("FUObjectArray", "ObjObjects")[0], "FChunkedFixedUObjectArray", "NumChunks", 1)
        a.handlers["KERNEL32!TryEnterCriticalSection"] = lambda a: 1
        text_functions(a)

        def failed(a):
            raise Unanswered(f"ARK's own check: {a.text(a.arg(0)).decode()} at line {a.arg(2)} of {a.text(a.arg(1)).decode()} by {a.where()}")
        if "FDebug::AssertFailed" in a.by_name:
            a.answer("FDebug::AssertFailed", failed)

        def fatal(a):
            raise Unanswered(f"ARK stops the game: {a.wide(a.arg(2))} by {a.where()}")
        if "FError::LowLevelFatal" in a.by_name:
            a.answer("FError::LowLevelFatal", fatal)
        # Copying a class's defaults into what registration makes: these are the first of their kind and have none.
        a.answer("FPostConstructInitializeProperties::~FPostConstructInitializeProperties", lambda a: None)
        a.answer("StaticAllocateObject", self._allocate)
        a.answer("UObjectBase::Register", self._register)
        a.answer("UObjectForceRegistration", lambda a: None)
        a.answer("UObjectBase::DeferredRegister", self._named)
        a.answer_all(r"Z_Construct_UPackage_(\w+)", lambda m: lambda a: self.package(m[1]))

        # The game's start also says how the structs without a header of their own copy, compare and send themselves: a rotation
        # crosses the wire packed, which nothing in its registration tells.
        for name in sorted(a.by_name):
            if re.fullmatch(r"`dynamic initializer for '\w+_Ops''", name):
                a.call(name)

    def all_classes(self):
        """Every class there is, by its C++ name."""
        for name in sorted(self.a.by_name):
            m = re.fullmatch(r"Z_Construct_UClass_(\w+)", name)
            if m and not name.endswith("_NoRegister"):
                self.classes[m[1]] = self.a.call(name)
        return self.classes

    def wide(self, text):
        at = self.a.alloc(2 * len(text) + 2)
        self.a.write(at, text.encode("utf-16-le") + b"\0\0")
        return at

    def package(self, name):
        if name not in self.packages:
            at = self.packages[name] = self.a.alloc(self.a.layouts.size("UPackage"), "UPackage", name)
            self.a.set(at, "UPackage", "Name", self.fname("/Script/" + name))
            self.a.set(at, "UPackage", "Class", self.static("UPackage"))
        return self.packages[name]

    def static(self, name):
        """The class the program keeps for a native type."""
        a, kept = self.a, BASE + min(self.a.class_pointers[name])
        if not a.u64(kept):
            a.call(f"GetPrivateStaticClassBody<{name}>", self.wide("/Script/CoreUObject"), self.wide(name[1:]), kept, 0)
        return a.u64(kept)

    def _allocate(self, a):
        cls, outer, name, flags = a.arg(0), a.arg(1), a.arg(2), a.arg(3) & 0xFFFFFFFF
        at = a.alloc(a.get(cls, "UClass", "PropertiesSize"), "UObject")
        for field, value in (("ObjectFlags", flags), ("Class", cls), ("Outer", outer), ("Name", struct.pack("<Q", name))):
            a.set(at, "UObject", field, value)
        return at

    def _register(self, a):
        """The game registers every class at its start, so each is as soon as it is made."""
        at = a.arg(0)
        engine_calls.register(a, at)
        a.call("UClass::DeferredRegister", at, a.call("UClass::StaticClass"), a.arg(1), a.arg(2))

    def _named(self, a):
        at = a.arg(0)
        for field, value in (("Class", a.arg(1)), ("Outer", self.package(a.wide(a.arg(2)).split("/")[-1])), ("Name", self.fname(a.wide(a.arg(3))))):
            a.set(at, "UObject", field, value)

    # ---- names -------------------------------------------------------------------------------------------------------

    def fname(self, text):
        """`FName(text)`, from ARK's own table."""
        if text not in self.names:
            at = self.a.alloc(16)
            self.a.call("??0FName@@QEAA@PEB_WW4EFindName@@_N@Z", at, self.wide(text), 1, 1)
            self.names[text] = self.a.read(at, 8)
        return self.names[text]

    def text(self, index):
        """The text at a place of ARK's table of names, nothing where the table has a hole."""
        a = self.a
        if index not in self.texts:
            entry = a.u64(a.call("TStaticIndirectArrayThreadSafeRead<FNameEntry,4194304,16384>::operator[]", a.call("FName::GetNames"), index))
            self.texts[index] = "" if not entry else a.wide(entry + 16) if a.u32(entry + a.layouts.field("FNameEntry", "Index")[0]) & 1 else a.text(entry + 16).decode()
        return self.texts[index]

    def name(self, obj):
        index, number = struct.unpack("<ii", self.a.read(obj + self.a.layouts.field("UObject", "Name")[0], 8))
        return self.text(index) + (f"_{number - 1}" if number else "")

    # ---- what is in them ---------------------------------------------------------------------------------------------

    def kind(self, obj):
        return self.name(self.a.get(obj, "UObject", "Class"))

    def list(self, obj, cls, field):
        """A `TArray` of pointers."""
        at, count = struct.unpack("<Qi", self.a.read(obj + self.a.layouts.field(cls, field)[0], 12))
        return [self.a.u64(at + 8 * k) for k in range(count)]

    def fields(self, struct_, above=False):
        """The properties and functions of a class, struct or function in the order ARK goes through them (`TFieldIterator`)."""
        a, out = self.a, []
        while struct_:
            at = a.get(struct_, "UStruct", "Children")
            while at:
                out.append(at)
                at = a.get(at, "UField", "Next")
            struct_ = a.get(struct_, "UStruct", "SuperStruct") if above else 0
        return out
