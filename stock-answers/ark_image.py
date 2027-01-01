"""Calls single functions of ARK's Windows server program in an x64 emulator.

Only the program's file is read. No game, server or Steam starts: the image is copied into Unicorn's memory, the
objects a function reads are laid out from the symbol file, and one function runs until it returns.

Nothing is guessed. A call into Windows or the C runtime, a read of a global nobody set, or a read of an object field
nobody filled stops the call with an `Unanswered` error that names it.
"""
import json
import os
import pickle
import re
import struct
import subprocess
import sys
from functools import cached_property
from pathlib import Path

import unicorn as U
from unicorn import x86_const as X

HOME = Path.home()
PROGRAM = Path(os.environ.get("ARK_DIR", HOME / ".openark/ase-dev/ARK")) / "ShooterGame/Binaries/Win64/ShooterGameServer.exe"
KEEP = Path(os.environ.get("STOCK_ANSWERS_CACHE", "/var/tmp/stock-answers"))
BLOOD_RE_URL = "https://github.com/Noisemaker111/blood-re.git"
BLOOD_RE_REV = "57a3cce1a85e541e398c61ed74c3397d50c0768e"
BASE = 0x140000000
HEAP, HEAP_SIZE = 0x20000000, 0x8000000
STACK, STACK_SIZE = 0x7F0000000, 0x200000
# How many of the functions around it a stop names.
TOLD_DEEP = 7
TRAPS, TRAPS_SIZE = BASE + 0x8000000, 0x200000
THREAD = 0x7D0000000
# Beside the program: what an instruction names by its distance has to stay within two gigabytes of it.
MOVED, MOVED_SIZE, MOVED_EACH = TRAPS + TRAPS_SIZE, 0x8000, 48
# Where the bytecode of scripts is, by itself: who follows a script watches only its reads.
SCRIPTS, SCRIPTS_SIZE = 0x30000000, 0x8000000
INT_ARGS = (X.UC_X86_REG_RCX, X.UC_X86_REG_RDX, X.UC_X86_REG_R8, X.UC_X86_REG_R9)
XMM = [getattr(X, f"UC_X86_REG_XMM{i}") for i in range(16)]


# Globals that are zero until something this program does not run sets them, each with why zero is a server's answer.
STARTS_ZERO = {
    "GNumWorkerThreadsToIgnore": "a console setting's own number, before anybody sets it",
    "`dtVequal'::`2'::thr+0x28": "the first of the kinds of shaders, which have no name of their own: none so far",
    "GFastScheduler": "a console setting's own number, before anybody sets it",
    "GIsAsyncLoading": "raised only while files load beside the game",
    "GObjBeginLoadCount": "how many files are being loaded, none",
    "GIsInRadialDamageStack": "raised only while an explosion hurts",
    "GUseServerNetSpeedCheck": "off until a console command turns it on",
    "TempOwnerInventory": "whose bag a new item goes into, told only while one is made",
    "FTickableGameObject::TickableObjects": "what ticks without being an actor, none so far",
    "GIsSplitscreen": "two players at one screen",
    "GWorldIsLoadingSaveGame": "raised only while a save is being loaded",
    "UVictoryCore::bForceReturnIsXboxOneBuildOnPC": "a tester's",
    "GConstructedObject": "the object now being constructed",
    "IConsoleManager::Singleton": "made by whoever first asks for it",
    "CVarMinVertsToSplitNode": "a console setting's own number, before anybody sets it",
    "GFullStackTrace": "nothing in the program ever sets it",
    "GShouldOverrideProgressBarPercent": "a loading screen's",
    "GAllowActorScriptExecutionInEditor": "the editor's",
    "GScriptStack": "how deep the interpreter is in itself",
    "GNativeDuplicate": "the interpreter's count of its own steps listed twice",
    "GCastDuplicate": "the interpreter's count of its own casts listed twice",
    "GUseTameEffectivenessClamp": "a server option, off unless the command line turns it on",
    "ReportedTimersActive": "how many timers run, none before the first",
    "GWorldIsSaveGame": "raised only while a save is being loaded",
    "USkeletalMeshComponent::NextStaggeredUID": "the number of the first of its kind",
    "APrimalStructureTurret::bIntializedStaticLocalization": "raised by the first turret",
    "GUndo": "the editor's",
    "GObjTransientPkg": "where things nobody saves are put; compared with, never looked into",
    "GMaxRHIShaderPlatform": "only a graphics card's driver sets it, and the server has none",
    "GFastPathUniqueNameGeneration": "nothing in the program ever sets it",
    "bIsOverriden": "raised only by a console command",
    "GIsConsoleServer": "raised on a games console",
    "DefaultCollisionChannel": "the first channel",
    "FURL::UrlConfig": "read from the server's settings files, of which there are none",
    "GUseStructureStasisGrid": "official servers', or the command line's",
    "GInExecuteMove": "raised only while a player's stored moves are carried out",
    "bIsOverriden": "quality settings put in place of the usual ones: nothing in the program sets it",
    "GIsUpdatingFastPathAnimations": "raised only while a body moves on, which is when its blueprint runs: `script_questions.py` raises it for those",
    "bManualModificationDontFlushReplication": "raised only while a console command edits a character's stats",
    "GNPCNetworkStasisRangeScalePlayerCountStart": "a server option's count, zero until the command line sets it",
    "GNPCNetworkStasisRangeScalePlayerCountEnd": "a server option's count, zero until the command line sets it",
    "GIsSuperDetailMode": "a graphics quality setting, off on a dedicated server",
    "USkyLightComponent::SkyCapturesToUpdate": "pending skylight captures, empty before any skylight registers",
}


class Unanswered(Exception):
    """ARK's function asked for something this program has no true answer for."""


def tool():
    name = "binary-decompile.exe" if os.name == "nt" else "binary-decompile"
    here = HOME / ".local/bin" / name
    return str(here) if here.exists() else name


def cached(name, make):
    """Keeps `make()` on disk for as long as the program file stays the same."""
    stamp = PROGRAM.stat()
    path = KEEP / f"{name}-{stamp.st_size}-{int(stamp.st_mtime)}.pickle"
    if path.exists():
        return pickle.loads(path.read_bytes())
    value = make()
    KEEP.mkdir(parents=True, exist_ok=True)
    part = path.with_suffix(f".{os.getpid()}")
    part.write_bytes(pickle.dumps(value))
    part.replace(path)
    return value


def blood_re_dir():
    """Fetches and caches `Noisemaker111/blood-re` at `BLOOD_RE_REV` inside `KEEP`."""
    import tempfile
    dest = KEEP / f"blood-re-{BLOOD_RE_REV}"
    if (dest / "native-flow" / "package.blood").is_file() and (dest / "native-inputs" / "package.blood").is_file():
        return dest
    KEEP.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=KEEP) as d:
        repo = Path(d) / "repo"
        repo.mkdir()
        subprocess.run(["git", "init", "-q"], cwd=repo, check=True)
        subprocess.run(["git", "fetch", "-q", "--depth", "1", BLOOD_RE_URL, BLOOD_RE_REV], cwd=repo, check=True)
        subprocess.run(["git", "checkout", "-q", "--detach", "FETCH_HEAD"], cwd=repo, check=True)
        if not ((repo / "native-flow" / "package.blood").is_file()
                and (repo / "native-inputs" / "package.blood").is_file()):
            raise RuntimeError(f"blood-re@{BLOOD_RE_REV} missing native-flow or native-inputs")
        try:
            repo.replace(dest)
        except OSError:
            if not ((dest / "native-flow" / "package.blood").is_file()
                    and (dest / "native-inputs" / "package.blood").is_file()):
                raise
    return dest


def native_lib():
    """Builds and caches the compiled Blood native-flow cdylib (`ark_flow` and `ark_refs`)."""
    import ctypes
    import hashlib
    import tempfile
    source = blood_re_dir() / "native-flow"
    identity = hashlib.sha256(BLOOD_RE_REV.encode())
    identity.update(subprocess.check_output(["blood", "--version"]))
    for file in ("package.blood", "flow.blood"):
        identity.update((source / file).read_bytes())
    lib = KEEP / f"native-flow-{identity.hexdigest()[:20]}.so"
    if not lib.exists():
        KEEP.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(dir=KEEP) as d:
            part = Path(d).resolve() / "flow.so"
            subprocess.run(["blood", "build", "native_flow.flow", "--release", "--emit", "cdylib", "-o", part],
                           cwd=source, check=True, stdout=subprocess.DEVNULL)
            part.replace(lib)
    return ctypes.CDLL(str(lib.resolve()))


_NATIVE_LIFTER = None
_PARSE_TYPE_BUF = None


def native_lifter():
    """Builds and caches the in-repo compiled Blood `native-lifter` cdylib."""
    global _NATIVE_LIFTER
    if _NATIVE_LIFTER is not None:
        return _NATIVE_LIFTER
    import ctypes
    import hashlib
    import tempfile
    source = Path(__file__).resolve().parent / "native-lifter"
    identity = hashlib.sha256()
    identity.update(subprocess.check_output(["blood", "--version"]))
    for path in sorted(source.glob("*.blood")):
        if not path.is_file() or path.name.endswith("_tests.blood"):
            continue
        identity.update(path.name.encode())
        identity.update(path.read_bytes())
    lib_path = KEEP / f"native-lifter-{identity.hexdigest()[:20]}.so"
    if not lib_path.exists():
        KEEP.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(dir=KEEP) as d:
            part = Path(d).resolve() / "lifter.so"
            subprocess.run(
                ["blood", "build", "native_lifter.parse_type", "--release", "--emit", "cdylib", "-o", part],
                cwd=source, check=True, stdout=subprocess.DEVNULL,
            )
            part.replace(lib_path)
    lib = ctypes.CDLL(str(lib_path.resolve()))
    lib.ark_parse_type.argtypes = [ctypes.c_void_p, ctypes.c_uint64, ctypes.c_void_p, ctypes.c_uint64]
    lib.ark_parse_type.restype = ctypes.c_uint64
    lib.ark_template_keys.argtypes = [ctypes.c_void_p, ctypes.c_uint64, ctypes.c_void_p, ctypes.c_uint64]
    lib.ark_template_keys.restype = ctypes.c_uint64
    lib.ark_layout_keys.argtypes = [ctypes.c_void_p, ctypes.c_uint64, ctypes.c_void_p, ctypes.c_uint64]
    lib.ark_layout_keys.restype = ctypes.c_uint64
    lib.ark_decode_stream.argtypes = [
        ctypes.c_void_p, ctypes.c_uint64, ctypes.c_uint64,
        ctypes.c_void_p, ctypes.c_uint64, ctypes.c_void_p, ctypes.c_uint64,
    ]
    lib.ark_decode_stream.restype = ctypes.c_uint64
    lib.ark_decode_block.argtypes = lib.ark_decode_stream.argtypes
    lib.ark_decode_block.restype = ctypes.c_uint64
    _NATIVE_LIFTER = lib
    return lib


def batch_template_keys(names):
    """Applies `Layouts.template_key` to a list of strings in one compiled Blood call."""
    if not names:
        return []
    import ctypes
    blob = "\n".join(names).encode("utf-8")
    out = ctypes.create_string_buffer(len(blob))
    w = native_lifter().ark_template_keys(blob, len(blob), out, len(blob))
    return out.raw[:w].decode("utf-8").split("\n")


def batch_layout_keys(names):
    """Applies `native_program.layout_key` to a list of strings in one compiled Blood call."""
    if not names:
        return []
    import ctypes
    blob = "\n".join(names).encode("utf-8")
    out = ctypes.create_string_buffer(len(blob))
    w = native_lifter().ark_layout_keys(blob, len(blob), out, len(blob))
    return out.raw[:w].decode("utf-8").split("\n")


def read_references():
    """Every place in ARK's code that may name an address of its own data by how far away it is: (that address, less what is
    left of the instruction, and where the distance stands), by address."""
    import ctypes
    from array import array
    raw = PROGRAM.read_bytes()
    pe = struct.unpack_from("<I", raw, 0x3C)[0]
    table = pe + 24 + struct.unpack_from("<H", raw, pe + 20)[0]
    parts = {}
    for i in range(struct.unpack_from("<H", raw, pe + 6)[0]):
        at = table + 40 * i
        parts[raw[at:at + 8].rstrip(b"\0")] = struct.unpack_from("<4I", raw, at + 8)
    size, first, _, off = parts[b".text"]
    held, data = parts[b".data"][0], parts[b".data"][1]
    code = raw[off:off + size]
    scan = native_lib().ark_refs
    scan.argtypes = [ctypes.c_void_p, ctypes.c_uint64, ctypes.c_int64, ctypes.c_int64, ctypes.c_int64,
                     ctypes.c_void_p, ctypes.c_uint64, ctypes.c_void_p, ctypes.c_uint64]
    scan.restype = ctypes.c_uint64
    buf = (ctypes.c_uint8 * len(code)).from_buffer_copy(code)
    total = scan(buf, len(code), first, data, held, 0, 0, 0, 0)
    targets = array("q", [0]) * total
    sites = array("q", [0]) * total
    if total:
        scan(buf, len(code), first, data, held, *targets.buffer_info(), *sites.buffer_info())
    pairs = sorted(zip(targets, sites))
    return array("q", (a for a, _ in pairs)), array("q", (b for _, b in pairs))


def read_symbols():
    out = subprocess.run([tool(), "symbols", str(PROGRAM), "--pdb", str(PROGRAM.with_suffix(".pdb")), "--json"], capture_output=True, check=True).stdout
    return [(s["rva"], s["size"], s["kind"], s["name"], s["mangled"]) for s in json.loads(out)]


def read_types():
    """Every type of the symbol file as text, and where in it each name's stand: a name can have several."""
    every = subprocess.run([tool(), "struct", str(PROGRAM.with_suffix(".pdb"))], capture_output=True, text=True, check=True).stdout
    places, heads = {}, list(re.finditer(r"^(?:class|struct|union|enum) (.+?)  // size", every, re.M))
    for head, after in zip(heads, [*(h.start() for h in heads[1:]), len(every)]):
        places.setdefault(head[1], []).append((head.start(), after))
    return every, places


def _type_from_py(text):
    """Reference Python parser for one type block."""
    head, *lines = text.splitlines()
    fields, bases, values = {}, [], {}
    for line in lines:
        if m := re.match(r"  0x([0-9a-f]+)(?:\.(\d+))? +\+0x([0-9a-f]+) +(.+);$", line):
            decl = m[4]
            name = re.match(r".*?\((?:\w+::)*\*(\w+)\)()", decl) or re.match(r".*?(\w+)(?:\[\d+\])*(?: : (\d+))?$", decl)
            if name and name[1] != "__vfptr":
                fields.setdefault(name[1], (int(m[1], 16), int(m[3], 16), int(m[2] or 0), int(name[2] or 0), decl))
        elif m := re.match(r"  // .+ : base (.+), at 0x([0-9a-f]+), size", line):
            bases.append((int(m[2], 16), m[1]))
        elif m := re.match(r"  (\w+) = (-?\d+)$", line):
            values[m[1]] = int(m[2])
    return head.split(" ")[0], int(re.search(r"// size 0x([0-9a-f]+)", head)[1], 16), fields, bases, values


def type_from(text):
    """One type of that text: `(kind, size, fields, bases, values)`."""
    global _PARSE_TYPE_BUF
    from array import array
    if _PARSE_TYPE_BUF is None:
        _PARSE_TYPE_BUF = array("q", [0]) * 65536
    buf = _PARSE_TYPE_BUF
    is_ascii = text.isascii()
    raw = text.encode("ascii" if is_ascii else "utf-8")
    parse = native_lifter().ark_parse_type
    ptr, cap = buf.buffer_info()
    used = parse(raw, len(raw), ptr, cap)
    if used == 0:
        return _type_from_py(text)
    if used > cap:
        buf.extend([0] * (used - cap))
        ptr, cap = buf.buffer_info()
        used = parse(raw, len(raw), ptr, cap)
    kind = text[:buf[0]] if is_ascii else raw[:buf[0]].decode("utf-8")
    size = buf[1]
    recs = buf[2]
    fields, bases, values = {}, [], {}
    idx = 3
    if is_ascii:
        for _ in range(recs):
            tag = buf[idx]
            if tag == 1:
                np = buf[idx + 5]
                fname = text[np >> 32 : np & 0xFFFFFFFF]
                if fname not in fields:
                    dp = buf[idx + 6]
                    fields[fname] = (buf[idx + 1], buf[idx + 2], buf[idx + 3], buf[idx + 4], text[dp >> 32 : dp & 0xFFFFFFFF])
            elif tag == 2:
                bp = buf[idx + 2]
                bases.append((buf[idx + 1], text[bp >> 32 : bp & 0xFFFFFFFF]))
            elif tag == 3:
                ep = buf[idx + 2]
                values[text[ep >> 32 : ep & 0xFFFFFFFF]] = buf[idx + 1]
            idx += 8
    else:
        for _ in range(recs):
            tag = buf[idx]
            if tag == 1:
                np = buf[idx + 5]
                fname = raw[np >> 32 : np & 0xFFFFFFFF].decode("utf-8")
                if fname not in fields:
                    dp = buf[idx + 6]
                    fields[fname] = (buf[idx + 1], buf[idx + 2], buf[idx + 3], buf[idx + 4], raw[dp >> 32 : dp & 0xFFFFFFFF].decode("utf-8"))
            elif tag == 2:
                bp = buf[idx + 2]
                bases.append((buf[idx + 1], raw[bp >> 32 : bp & 0xFFFFFFFF].decode("utf-8")))
            elif tag == 3:
                ep = buf[idx + 2]
                values[raw[ep >> 32 : ep & 0xFFFFFFFF].decode("utf-8")] = buf[idx + 1]
            idx += 8
    return kind, size, fields, bases, values


class Layouts:
    """Field offsets of any type, from the symbol file."""

    def __init__(self):
        self.text, self.places = cached("types", read_types)
        self.types = {}
        # A failed aggregate lookup for "enum X" must not shadow the
        # enumerators of X. Both lookups occur while tracing a single RPC.
        self.enums = {}

    def _read(self, name):
        return [type_from(self.text[at:end]) for at, end in self.places.get(name, ())]

    @staticmethod
    def template_key(name):
        # Keep qualifiers and spaces between identifiers. Only template punctuation
        # changes spacing between CodeView and the public symbol demangler.
        return re.sub(r"\s*([<>,*&])\s*", r"\1", name)

    @cached_property
    def template_names(self):
        aliases = {}
        names = [name for name in self.places if "<" in name]
        if not names:
            return aliases
        keys1 = batch_template_keys(names)
        for name, key in zip(names, keys1):
            if aliases.setdefault(key, name) != name:
                aliases[key] = None
        # The list encodes spaces in a method's receiver as underscores.
        spaced = [(name, name.replace(" ", "_")) for name in names if " " in name]
        if spaced:
            keys2 = batch_template_keys([s for _, s in spaced])
            for (name, _), key in zip(spaced, keys2):
                if aliases.setdefault(key, name) != name:
                    aliases[key] = None
        return aliases

    def of(self, name):
        if name not in self.types:
            source = name
            if "<" in name and name not in self.places:
                source = self.template_names.get(self.template_key(name)) or name
            matches = [t[1:4] for t in self._read(source) if t[1] and t[0] != "enum"]
            if source != name and any(t != matches[0] for t in matches[1:]):
                raise Unanswered(f"conflicting layouts for {name}")
            self.types[name] = matches[0] if matches else None
        if self.types[name] is None:
            raise Unanswered(f"the symbol file has no layout for {name}")
        return self.types[name]

    def enum(self, name):
        if name not in self.enums:
            self.enums[name] = next((t[4] for t in self._read(name) if t[0] == "enum"), {})
        return self.enums[name]

    def known(self, name):
        try:
            return bool(self.of(name))
        except Unanswered:
            return False

    def size(self, name):
        return self.of(name)[0]

    def field(self, name, field):
        fields = self.of(name)[1]
        if field not in fields:
            raise KeyError(f"{name} has no field {field}")
        return fields[field]

    def at(self, name, offset):
        best = "?"
        for field, (at, size, _, bits, _) in self.of(name)[1].items():
            if at <= offset < at + max(size, 1):
                best = f"{field}+{offset - at:#x}" if offset > at else field
                if not bits:
                    break
        return best


def bits(v):
    return struct.unpack("<I", struct.pack("<f", v))[0]


def single(v):
    return struct.unpack("<f", struct.pack("<f", v))[0]


class Ark:
    def __init__(self):
        raw = PROGRAM.read_bytes()
        pe = struct.unpack_from("<I", raw, 0x3C)[0]
        count = struct.unpack_from("<H", raw, pe + 6)[0]
        opt = pe + 24
        table = opt + struct.unpack_from("<H", raw, pe + 20)[0]
        size = struct.unpack_from("<I", raw, opt + 56)[0]
        assert struct.unpack_from("<Q", raw, opt + 24)[0] == BASE
        self.sections = []
        self.section_flags = {}
        for i in range(count):
            at = table + 40 * i
            name = raw[at:at + 8].rstrip(b"\0").decode()
            vsize, rva, rsize, off = struct.unpack_from("<4I", raw, at + 8)
            self.sections.append((name, rva, vsize, rsize, off))
            self.section_flags[rva] = struct.unpack_from("<I", raw, at + 36)[0]
        image = bytearray((size + 0xFFF) & ~0xFFF)
        for _, rva, _, rsize, off in self.sections:
            image[rva:rva + rsize] = raw[off:off + rsize]
        self.layouts = Layouts()
        symbols = cached("symbols", read_symbols)
        self.by_name, self.by_mangled, self.names = {}, {}, {}
        for rva, sz, kind, name, mangled in symbols:
            self.by_name.setdefault(name, []).append((rva, sz, kind, mangled))
            if mangled:
                self.by_mangled[mangled] = rva
            self.names.setdefault(rva, name)
        self.sorted = sorted(self.names)
        self.starts = self.references = None

        uc = self.uc = U.Uc(U.UC_ARCH_X86, U.UC_MODE_64)
        uc.ctl_set_cpu_model(X.UC_CPU_X86_HASWELL)
        uc.mem_map(BASE, len(image))
        uc.mem_map(HEAP, HEAP_SIZE)
        uc.mem_map(STACK, STACK_SIZE)
        uc.mem_map(TRAPS, TRAPS_SIZE)
        uc.mem_map(THREAD, 0x4000)
        uc.mem_map(MOVED, MOVED_SIZE)
        uc.mem_map(SCRIPTS, SCRIPTS_SIZE)
        self.scripts_end = SCRIPTS
        self.moved = []
        uc.mem_write(TRAPS, b"\xc3" * TRAPS_SIZE)
        # gs: the thread block, whose +0x58 lists each module's thread-local memory.
        uc.reg_write(X.UC_X86_REG_GS_BASE, THREAD)
        uc.mem_write(THREAD + 0x30, struct.pack("<Q", THREAD))
        uc.mem_write(THREAD + 0x58, struct.pack("<Q", THREAD + 0x1000))
        uc.mem_write(THREAD + 0x1000, struct.pack("<Q", THREAD + 0x2000))
        self.journal, self.began, self.kept_before, self.rolls = None, 0, 0, []
        # Lists that handlers write down what ARK does in: taken back too when a call starts over.
        self.notes = []
        self.handlers, self.first_bytes, self.replaced = {}, {}, []
        self.traps = []
        self.why = None
        self.calls = self.running = 0
        self._imports(image, raw, opt)
        uc.mem_write(BASE, bytes(image))
        data = next(s for s in self.sections if s[0] == ".data")
        self.unset_from, self.unset_to = BASE + data[1] + data[3], BASE + data[1] + data[2]
        # Only the zero-filled tail needs a read check. A retry must restore writes to
        # the file-backed prefix too, including RegisterPlayer's next player number.
        self.data_from = BASE + data[1]
        # How much work whoever asks allows, counted in events rather than seconds so repeats match.
        self.work = 0
        self.work_limit = 0
        self.set_globals = bytearray(self.unset_to - self.data_from)
        self.set_globals[:data[3]] = b"\1" * data[3]
        self.top = HEAP + 0x1000
        self.filled = bytearray(HEAP_SIZE)
        self.objects, self.lasting, self.lasting_kinds, self.noted = [], [], {}, {}
        self.kept = HEAP + HEAP_SIZE
        self.registered, self.watchers = 0, []
        self.make_default = self.make_members = None
        # While up, whatever is made outlives the question that first needs it.
        self.keeping = False
        self.default_at = self.layouts.field("UClass", "ClassDefaultObject")[0] if self.layouts.known("UClass") else None
        self.members_at = self.layouts.field("UClass", "Children")[0] if self.layouts.known("UClass") else None
        self.make_templates = None
        self.templates_at = self.layouts.field("UBlueprintGeneratedClass", "ComponentTemplates")[0] if self.layouts.known("UBlueprintGeneratedClass") else None
        self.make_construction = None
        self.construction_offsets = ()
        if self.layouts.known("UBlueprintGeneratedClass"):
            # A native spawn may ask for the timeline array count before the construction script.
            timelines = self.layouts.field("UBlueprintGeneratedClass", "Timelines")[0]
            self.construction_offsets = (self.layouts.field("UBlueprintGeneratedClass", "SimpleConstructionScript")[0],
                                         timelines, timelines + 8)
        self.watching = [uc.hook_add(U.UC_HOOK_MEM_READ, self._read_global, begin=self.unset_from, end=self.unset_to - 1)]
        uc.hook_add(U.UC_HOOK_MEM_WRITE, self._write_global, begin=self.data_from, end=self.unset_to - 1)
        self.heap_watch = [self._watch_memory(U.UC_HOOK_MEM_READ, self._read_heap, HEAP, HEAP + HEAP_SIZE - 1)]
        self._watch_memory(U.UC_HOOK_MEM_WRITE, self._write_heap, HEAP, HEAP + HEAP_SIZE - 1)
        uc.hook_add(U.UC_HOOK_MEM_UNMAPPED, self._unmapped)
        uc.hook_add(U.UC_HOOK_CODE, self._trap, begin=TRAPS, end=TRAPS + TRAPS_SIZE - 1)
        uc.hook_add(U.UC_HOOK_BLOCK, self._count_block, begin=BASE, end=BASE + 0x10000000 - 1)
        self.initialisers = cached("initialisers", self._initialisers)
        self.initialised = set()
        self.class_pointers = cached("class-pointers-by-owner", self._class_pointers)
        self.class_flags = cached("class-flags-and-casts-of-every", self._class_flags)
        self.class_kept_at = {BASE + rva: kind for kind, places in self.class_pointers.items() for rva in places}
        for places in self.class_pointers.values():
            for rva in places:
                self.write(BASE + rva, bytes(8))
        from engine_calls import install
        install(self)

    # ---- names -------------------------------------------------------------------------------------------------------

    def _imports(self, image, raw, opt):
        text = lambda rva: bytes(image[rva:image.index(0, rva)]).decode()
        at = struct.unpack_from("<I", raw, opt + 112 + 8)[0]
        while True:
            lookup, _, _, name, table = struct.unpack_from("<5I", image, at)
            if not name:
                break
            k = 0
            while True:
                entry = struct.unpack_from("<Q", image, (lookup or table) + 8 * k)[0]
                if not entry:
                    break
                label = text(entry + 2) if not entry >> 63 else f"#{entry & 0xFFFF}"
                struct.pack_into("<Q", image, table + 8 * k, self._slot(f"{text(name).split('.')[0]}!{label}"))
                k += 1
            at += 20

    def _slot(self, label):
        self.traps.append(label)
        return TRAPS + 16 * (len(self.traps) - 1)

    def rva(self, name):
        """The address of a function or global by its full name, or by its mangled name when several share one."""
        if name in self.by_mangled:
            return self.by_mangled[name]
        # The step through which another of the object's faces reaches the same function bears its name too.
        found = {r for r, _, _, m in self.by_name.get(name, []) if not re.match(r"\?\w+(@\w+)*@@W[A-P\d]+@E", m or "")}
        if len(found) != 1:
            mangled = [m for *_, m in self.by_name.get(name, [])]
            raise KeyError(f"{name}: {len(found)} addresses {mangled[:6]}")
        return found.pop()

    def table_of(self, kind):
        """The virtual functions of a class. One that also has interfaces has several lists, and its own bears its engine parent's name."""
        head = f"??_7{kind}@@6B"
        # With multiple inheritance the unnamed table can belong to a secondary
        # interface. Prefer the table for a base whose PDB offset is zero.
        if self.layouts.known(kind):
            primary = {self.by_mangled[head + base + "@@@"] for offset, base in self.layouts.of(kind)[2]
                       if offset == 0 and head + base + "@@@" in self.by_mangled}
            if len(primary) > 1:
                raise Unanswered(f"ambiguous primary virtual table of {kind}")
            if primary:
                return primary.pop()
        if head + "@" in self.by_mangled:
            return self.by_mangled[head + "@"]
        own = [rva for name, rva in self.by_mangled.items() if name.startswith(head) and not re.match("I[A-Z]", name[len(head):])]
        if len(own) != 1:
            raise Unanswered(f"{len(own)} lists of the virtual functions of {kind}")
        return own[0]

    def name_of(self, address):
        import bisect
        rva = address - BASE
        if not 0 <= rva < 0x5000000:
            return hex(address)
        i = bisect.bisect_right(self.sorted, rva) - 1
        at = self.sorted[i]
        return self.names[at] + (f"+{rva - at:#x}" if rva != at else "")

    def where(self):
        """The functions now running, innermost first."""
        rsp = self.uc.reg_read(X.UC_X86_REG_RSP)
        out = [self.name_of(self.uc.reg_read(X.UC_X86_REG_RIP))]
        if not STACK <= rsp < STACK + STACK_SIZE:
            return f"{out[0]}, with no stack left"
        stack = bytes(self.uc.mem_read(rsp, min(0x800, STACK + STACK_SIZE - rsp)))
        for k in range(0, len(stack) - 7, 8):
            v = struct.unpack_from("<Q", stack, k)[0]
            if BASE + 0x1000 <= v < BASE + 0x391B000 and bytes(self.uc.mem_read(v - 5, 1)) == b"\xe8":
                out.append(self.name_of(v))
        return " < ".join(out[:TOLD_DEEP])

    def _initialisers(self):
        """The start-up code that sets each global: every address one of the program's dynamic initialisers names."""
        import capstone
        from capstone import x86
        md = capstone.Cs(capstone.CS_ARCH_X86, capstone.CS_MODE_64)
        md.detail = True
        found = {}
        for name, places in self.by_name.items():
            if "`dynamic initializer for '" not in name:
                continue
            for rva, size, *_ in places:
                for op in md.disasm(self.read(BASE + rva, size), BASE + rva):
                    for o in op.operands:
                        if o.type == x86.X86_OP_MEM and o.mem.base == x86.X86_REG_RIP and (o.access & capstone.CS_AC_WRITE or op.mnemonic == "lea"):
                            to = op.address + op.size + o.mem.disp
                            if self.unset_from <= to < self.unset_to and rva not in found.setdefault(to, []):
                                found[to].append(rva)
        return found

    def _class_pointers(self):
        """The globals that hold each native class. They are empty until its `GetPrivateStaticClassBody` call fills them."""
        head = "GetPrivateStaticClassBody<"
        targets = {}
        for n, places in self.by_name.items():
            for r, *_ in places if n.startswith(head) else ():
                targets.setdefault(r, set()).add(n[len(head):-1])
        _, rva, size, *_ = self.sections[0]
        code = self.read(BASE + rva, size)
        found = {}
        for op in (b"\xe8", b"\xe9"):
            at = code.find(op)
            while at >= 0:
                kind = targets.get(rva + at + 5 + struct.unpack_from("<i", code, at + 1)[0]) if at + 5 <= size else None
                if kind and len(kind) > 1:
                    # Classes of the same shape share one body: which of them it is, the function that calls it says.
                    kind = kind & {self.name_of(BASE + rva + at).split("::")[0]}
                kind = min(kind) if kind else None
                if kind:
                    k = code.rfind(b"\x4c\x8d\x05", max(0, at - 48), at)
                    if k < 0:
                        # Loaded into some register and tested: `if (!Class) GetPrivateStaticClassBody<Class>()`.
                        near = [m.start() for m in re.finditer(rb"\x48\x8b[\x05\x0d\x15\x1d\x2d\x35\x3d]....\x48\x85", code[max(0, at - 64):at], re.S)]
                        k = max(0, at - 64) + near[-1] if near else -1
                    if k >= 0:
                        found.setdefault(kind, []).append(rva + k + 7 + struct.unpack_from("<i", code, k + 3)[0])
                at = code.find(op, at + 1)
        return {kind: {max(set(at), key=at.count)} for kind, at in found.items()}

    def _class_flags(self):
        """Each C++ class's `EClassFlags` and `EClassCastFlags`: the numbers its `GetPrivateStaticClassBody` hands to the
        constructor of `UClass`, or writes itself where the compiler put that constructor's body in its place. A number that comes
        from a function is what that function returns. The sky library has no classes."""
        bodies = [(name, places) for name, places in self.by_name.items() if name.startswith("GetPrivateStaticClassBody<")]
        if not bodies:
            return {}
        import capstone
        cs = capstone.Cs(capstone.CS_ARCH_X86, capstone.CS_MODE_64)
        made = {hex(BASE + rva) for rva, *_ in self.by_name["UClass::UClass"]}
        found = {}
        written = {f"+ {self.layouts.field('UClass', field)[0]:#x}]": k for field, k in (("ClassFlags", "[rsp + 0x20]"), ("ClassCastFlags", "[rsp + 0x28]"))}
        for name, places in bodies:
            # What each register and stack place holds: a number, or the function that returned it.
            held = {}
            for op in cs.disasm(self.read(BASE + places[0][0], places[0][1]), BASE + places[0][0]):
                to, _, value = re.sub(r"\be(\w\w)\b", r"r\1", re.sub(r"[dq]word ptr |(?<=\d)d\b", "", op.op_str)).partition(", ")
                if op.mnemonic == "call":
                    if to in made:
                        break
                    held = {k: v for k, v in held.items() if k[0] == "[" or k in ("rbx", "rbp", "rsi", "rdi", "r12", "r13", "r14", "r15")}
                    held["rax"] = int(to, 16) if to.startswith("0x") else None
                elif op.mnemonic in ("mov", "movabs"):
                    held[to] = int(value, 0) if value[0].isdigit() else held.get(value)
                    if to[:4] != "[rsp" and (k := next((k for end, k in written.items() if to.endswith(end)), None)):
                        held[k] = held[to]
                        if k == "[rsp + 0x28]":
                            break
                elif op.mnemonic == "xor" and to == value:
                    held[to] = 0
                elif op.mnemonic not in ("cmp", "test"):
                    held.pop(to, None)
            else:
                continue
            if None not in (flags := held.get("[rsp + 0x20]"), cast := held.get("[rsp + 0x28]")):
                found[name[26:-1]] = flags, self._call(cast, (), "int") if BASE < cast < BASE + self.sections[0][1] + self.sections[0][2] else cast
        return found

    def trace(self):
        """Prints every ARK function entered from now on; for finding out what a call does."""
        def entered(uc, address, size, _):
            if address - BASE in self.names:
                print("  ", self.names[address - BASE], file=sys.stderr)
        self.uc.hook_add(U.UC_HOOK_BLOCK, entered, begin=BASE, end=BASE + 0x391B000)

    def watch(self, name):
        """Which basic blocks of an ARK function are entered from now on: `(entered, all)`, sets of places."""
        import capstone
        at = self.rva(name)
        size = max(size for places in self.by_name.values() for rva, size, *_ in places if rva == at)
        cs = capstone.Cs(capstone.CS_ARCH_X86, capstone.CS_MODE_64)
        cs.skipdata = True
        blocks, entered = {at}, set()
        for op in cs.disasm(self.read(BASE + at, size), at):
            if op.mnemonic[0] == "j" or op.mnemonic == "ret":
                blocks.add(op.address + op.size)
                if op.op_str.startswith("0x"):
                    blocks.add(int(op.op_str, 16))
        blocks = {b for b in blocks if at <= b < at + size and self.read(BASE + b, 1) != b"\xcc"}
        inside = sorted(blocks)

        def enter(uc, address, length, _):
            import bisect
            first = bisect.bisect_left(inside, address - BASE)
            while first < len(inside) and inside[first] < address - BASE + length:
                entered.add(inside[first])
                first += 1
        self.uc.hook_add(U.UC_HOOK_BLOCK, enter, begin=BASE + at, end=BASE + at + size - 1)
        # What already ran is kept translated without this hook, and would not be counted.
        self.uc.ctl_flush_tb()
        return entered, blocks

    # ---- answering calls ---------------------------------------------------------------------------------------------

    def answer(self, name, handler):
        """Answers calls of ARK function `name` with `handler(ark)`: its return value is the call's."""
        self._divert(self.rva(name), name, handler)

    @cached_property
    def _sorted_by_name(self):
        return sorted(self.by_name)

    def answer_all(self, pattern, make):
        """Answers every function whose full name matches `pattern` with `make(match)`, a handler of its own."""
        import bisect
        want = re.compile(pattern)
        done = set()
        # Narrow to a sorted prefix range when the regex has no top-level alternation.
        prefix = ""
        depth = 0
        has_top_alt = False
        for ch in pattern:
            if ch == "(":
                depth += 1
            elif ch == ")" and depth > 0:
                depth -= 1
            elif ch == "|" and depth == 0:
                has_top_alt = True
                break
        if not has_top_alt:
            pm = re.match(r"([^^$.*+?()\[\]{}|\\]+)", pattern)
            if pm:
                prefix = pm[1]
                if pm.end() < len(pattern) and pattern[pm.end()] in "?*{":
                    prefix = prefix[:-1]
        if len(prefix) >= 2:
            names = self._sorted_by_name
            i = bisect.bisect_left(names, prefix)
            by_name = self.by_name
            n = len(names)
            while i < n:
                name = names[i]
                if not name.startswith(prefix):
                    break
                i += 1
                m = want.fullmatch(name)
                if m:
                    for rva, _, kind, _ in by_name[name]:
                        if kind == "func" and rva not in done:
                            done.add(rva)
                            self._divert(rva, name, make(m))
        else:
            for name, places in self.by_name.items():
                m = want.fullmatch(name)
                for rva, _, kind, _ in places if m else ():
                    if kind == "func" and rva not in done:
                        done.add(rva)
                        self._divert(rva, name, make(m))
        if not done:
            raise KeyError(pattern)

    def original(self, name):
        """The address that runs an ARK function whose calls are answered here: its first instructions, then the rest of it."""
        import capstone
        rva, first = self.first_bytes[name]
        at = MOVED + MOVED_EACH * len(self.moved)
        size, moved = 0, bytearray()
        reader = capstone.Cs(capstone.CS_ARCH_X86, capstone.CS_MODE_64)
        reader.detail = True
        for op in reader.disasm(first, BASE + rva):
            code = bytearray(op.bytes)
            # What is told by its distance from the instruction is as far from where that is now.
            far = op.disp_offset if "rip" in op.op_str else 1 if code[0] in (0xE8, 0xE9) else 2 if code[0] == 0x0F and code[1] >> 4 == 8 else 0
            if far:
                struct.pack_into("<i", code, far, struct.unpack_from("<i", code, far)[0] + BASE + rva - at)
            elif op.mnemonic[0] == "j":
                raise KeyError(f"{name} starts with an instruction that cannot be moved")
            moved += code
            size += op.size
            if size >= 5:
                break
        self.moved.append(name)
        self.uc.mem_write(at, bytes(moved) + b"\xff\x25\0\0\0\0" + struct.pack("<Q", BASE + rva + size))
        return at

    def hear(self, name, ask, heard):
        """Lets calls of an ARK function run as they are. `ask(ark)` reads what matters as one begins, and when it returns
        `heard(asked, number, word)` is told that and the answer, as a float and as a whole number."""
        waiting = []
        self.notes.append(waiting)

        def began(a):
            rsp = self.uc.reg_read(X.UC_X86_REG_RSP)
            waiting.append((self.u64(rsp), ask(a)))
            self.uc.mem_write(rsp, struct.pack("<Q", after))
            return GoOn(run)

        def ended(a):
            back, asked = waiting.pop()
            heard(asked, self.farg(0), self.uc.reg_read(X.UC_X86_REG_RAX))
            return GoOn(back)

        after = self._slot(f"{name} has answered")
        self.handlers[f"{name} has answered"] = ended
        self.answer(name, began)
        try:
            run = self.original(name)
        except KeyError:
            self.put_back(len(self.replaced) - 1)
            raise

    def put_back(self, since=0):
        """ARK's own functions again where calls have been answered here since `replaced` was that long."""
        while len(self.replaced) > since:
            name, rva, code, handler, known = self.replaced.pop()
            self.uc.mem_write(BASE + rva, code)
            if handler:
                self.handlers[name] = handler
            if not known:
                del self.first_bytes[name]

    def _divert(self, rva, name, handler):
        slot = self._slot(name)
        self.replaced.append((name, rva, self.read(BASE + rva, 5), self.handlers.get(name), name in self.first_bytes))
        self.first_bytes.setdefault(name, (rva, self.read(BASE + rva, 32)))
        self.handlers[name] = handler
        self.uc.mem_write(BASE + rva, b"\xe9" + struct.pack("<i", slot - (BASE + rva + 5)))

    def _finish(self, handler, name):
        try:
            value = handler(self)
        except Exception as e:  # noqa: BLE001 - carried out of the C callback and raised by `call`
            self._stop(e if isinstance(e, Unanswered) else Unanswered(f"{name}: {e!r} at {self.where()}"))
            return
        if isinstance(value, GoOn):
            self.uc.reg_write(X.UC_X86_REG_RIP, value.address)
        elif isinstance(value, float):
            self.uc.reg_write(XMM[0], struct.unpack("<I", struct.pack("<f", value))[0])
        elif isinstance(value, Double):
            self.uc.reg_write(XMM[0], struct.unpack("<Q", struct.pack("<d", value.v))[0])
        elif value is not None:
            self.uc.reg_write(X.UC_X86_REG_RAX, int(value) & (2**64 - 1))

    def _trap(self, uc, address, size, _):
        k = (address - TRAPS) // 16
        if k >= len(self.traps):
            uc.emu_stop()
            return
        label = self.traps[k]
        handler = self.handlers.get(label)
        if handler is None:
            self._stop(Unanswered(f"call of {label} by {self.where()}"))
            return
        self._finish(handler, label)

    def _stop(self, why):
        self.why = self.why or why
        self.uc.emu_stop()

    def _count_block(self, uc, address, size, _):
        if self.work_limit:
            self.work += 1
            if self.work >= self.work_limit:
                self._stop(OutOfTime("still going when its work was up"))

    # ---- arguments of a call being answered ----

    def arg(self, k):
        if k < 4:
            return self.uc.reg_read(INT_ARGS[k])
        return self.u64(self.uc.reg_read(X.UC_X86_REG_RSP) + 0x28 + 8 * (k - 4))

    def set_args(self, *values):
        for k, v in enumerate(values):
            self.uc.reg_write(INT_ARGS[k], v)

    def farg(self, k):
        return struct.unpack("<f", struct.pack("<I", self.uc.reg_read(XMM[k]) & 0xFFFFFFFF))[0]

    def darg(self, k):
        return struct.unpack("<d", struct.pack("<Q", self.uc.reg_read(XMM[k]) & (2**64 - 1)))[0]

    # ---- watching reads ----------------------------------------------------------------------------------------------

    def _watch_memory(self, kind, handler, begin, end):
        """What `hook_add` does, without the two calls it puts around each of ours: ARK touches this memory tens of millions
        of times, and those calls took most of the time."""
        uc, filled = self.uc, self.filled
        reads = kind == U.UC_HOOK_MEM_READ

        def touched(_, access, address, size, value, key):
            try:
                if self.work_limit:
                    self.work += 1
                    if self.work >= self.work_limit:
                        self._stop(OutOfTime("still going when its work was up"))
                        return
                if reads and filled[address - HEAP] and filled[address - HEAP + size - 1]:
                    return
                # Nothing was here when the call began, so there is nothing to note.
                if not reads and self.began <= address < self.kept_before:
                    filled[address - HEAP:address - HEAP + size] = b"\1" * size
                    return
                handler(uc, access, address, size, value, None)
            except BaseException as e:  # noqa: BLE001 - raised by `emu_start` once the emulator has stopped
                if uc._hook_exception is None:
                    uc._hook_exception = e
                uc.emu_stop()
        return self._hook(kind, touched, begin, end)

    def _hook(self, kind, touched, begin, end):
        import ctypes
        from unicorn.unicorn_py3 import unicorn as inside
        # The emulator keeps only the address of this, so it has to live as long as the emulator does.
        kept = inside.HOOK_MEM_ACCESS_CFUNC(touched)
        self.watchers.append(kept)
        hook = ctypes.c_size_t()
        status = inside.uclib.uc_hook_add(self.uc._uch, ctypes.byref(hook), kind, ctypes.cast(kept, ctypes.c_void_p), None, ctypes.c_uint64(begin), ctypes.c_uint64(end))
        if status != U.UC_ERR_OK:
            raise U.UcError(status)
        return hook.value

    def follow_scripts(self, stepped):
        """Tells `stepped(address)` of every read of a script's bytecode."""
        def touched(_, access, address, size, value, key):
            try:
                if self.work_limit:
                    self.work += 1
                    if self.work >= self.work_limit:
                        self._stop(OutOfTime("still going when its work was up"))
                        return
                stepped(address)
            except BaseException as e:  # noqa: BLE001 - raised by `call` once the emulator has stopped
                self._stop(e if isinstance(e, Unanswered) else Unanswered(f"following a script: {e!r}"))
        self._hook(U.UC_HOOK_MEM_READ, touched, SCRIPTS, SCRIPTS + SCRIPTS_SIZE - 1)

    def script_memory(self, code):
        at = self.scripts_end
        self.scripts_end += (len(code) + 0x1F) & ~0xF
        if self.scripts_end > SCRIPTS + SCRIPTS_SIZE:
            raise Unanswered("out of memory for scripts")
        self.uc.mem_write(at, bytes(code))
        return at

    def _read_global(self, uc, access, address, size, value, _):
        at = address - self.data_from
        if any(self.set_globals[at:at + size]):
            return
        name = self.name_of(address)
        self._stop(UnsetGlobal(address, uc.reg_read(X.UC_X86_REG_RIP), f"read of global {name}, which nothing set, by {self.where()}"))

    def _keep(self, address, size):
        """Notes what a call is about to overwrite, so that a call which must start over starts from the same memory."""
        # What a place held before the call is what counts: later writes there need no note, nor does memory given out since.
        if self.journal is not None and not self.began <= address < self.kept_before and (address, size) not in self.journal:
            flags, base = (self.filled, HEAP) if address < BASE else (self.set_globals, self.data_from)
            self.journal[address, size] = bytes(self.uc.mem_read(address, size)), flags, address - base, bytes(flags[address - base:address - base + size])

    def _start_over(self, mark, rolls, noted):
        for (address, _), (old, flags, at, was) in reversed(self.journal.items()):
            self.uc.mem_write(address, old)
            flags[at:at + len(was)] = was
        self.journal = None
        self.release(mark)
        self.rolls[:] = rolls
        for notes, n in zip(self.notes, noted):
            del notes[n:]

    def _write_global(self, uc, access, address, size, value, _):
        self._keep(address, size)
        at = address - self.data_from
        self.set_globals[at:at + size] = b"\1" * size

    def _read_heap(self, uc, access, address, size, value, _):
        at = address - HEAP
        if self.filled[at] and self.filled[at + size - 1]:
            return
        # What a class's objects start from is made when somebody first looks at it.
        if self.make_default and (cls := address - self.default_at) in self.class_names:
            self._stop(UnmadeDefault(cls, f"read of {self.label(address)} by {self.where()}"))
            return
        # So are the variables of a Blueprint's class.
        if self.make_members and (cls := address - self.members_at) in self.class_names and self.class_names[cls].startswith("/Game/"):
            self._stop(UnmadeDefault(cls, f"read of {self.label(address)} by {self.where()}", self.make_members))
            return
        if self.make_templates:
            for within in (0, 8):
                if self.class_names.get(cls := address - self.templates_at - within, "").startswith("/Game/"):
                    self._stop(UnmadeDefault(cls, f"read of {self.label(address)} by {self.where()}", self.make_templates))
                    return
        if self.make_construction:
            for offset in self.construction_offsets:
                if self.class_names.get(cls := address - offset, "").startswith("/Game/"):
                    self._stop(UnmadeDefault(cls, f"read of {self.label(address)} by {self.where()}", self.make_construction))
                    return
        label = self.label(address)
        if label.startswith("memory ARK allocated") and re.match(r"(?:.*::)?(\w+)::\1\+", self.name_of(uc.reg_read(X.UC_X86_REG_RIP))):
            return  # A constructor sets one bit of a number whose other bits it sets next.
        self._stop(Unfilled(address, size, f"read of {label}, which nothing filled, by {self.where()}"))

    def _write_heap(self, uc, access, address, size, value, _):
        self._keep(address, size)
        at = address - HEAP
        self.filled[at:at + size] = b"\1" * size

    def _unmapped(self, uc, access, address, size, value, _):
        self._stop(Unanswered(f"access of {address:#x} by {self.where()}"))
        return False

    def kind_of(self, address):
        """The C++ type of the lasting object that starts at an address."""
        return self.lasting_kinds.get(address)

    def label(self, address):
        for start, size, kind, note in reversed(self.lasting + self.objects):
            if start <= address < start + size:
                field = self.layouts.at(kind, address - start) if self.layouts.types.get(kind) else hex(address - start)
                return f"{note or kind or 'allocation'}.{field}"
        return hex(address)

    # ---- memory ------------------------------------------------------------------------------------------------------

    def alloc(self, size, kind="", note="", zero=True, keep=False):
        """Memory for one object. The engine clears an object's memory before its constructor runs, so it starts as
        zeros; with `zero=False` every read of a field that was not filled is an error instead."""
        room, keep = (size + 0x1F) & ~0xF, keep or self.keeping
        if keep:
            # What outlives the question that first needs it grows down from the end.
            self.kept -= room
            at = self.kept
        else:
            at = self.top
            self.top += room
        if self.top > self.kept:
            raise Unanswered("out of emulator memory")
        self.uc.mem_write(at, bytes(size))
        self.filled[at - HEAP:at - HEAP + room] = bytes(room)
        if zero:
            self.filled[at - HEAP:at - HEAP + size] = b"\1" * size
        (self.lasting if keep else self.objects).append((at, size, kind, note))
        self.noted[at] = note
        if keep:
            self.lasting_kinds[at] = kind
        return at

    def unfill(self, address, size):
        """From now on every read there is an error."""
        self.filled[address - HEAP:address - HEAP + size] = bytes(size)

    def keep(self, start):
        """All memory given out since `start` (an earlier `top`) as it is now, and a function that puts it back."""
        end = self.top
        memory, filled = self.read(start, end - start), bytes(self.filled[start - HEAP:end - HEAP])

        def again():
            self.uc.mem_write(start, memory)
            self.filled[start - HEAP:end - HEAP] = filled
        return again

    def mark(self):
        return self.top, len(self.objects), self.registered

    def release(self, mark):
        self.top, n, self.registered = mark
        del self.objects[n:]

    def between_questions(self, start, *also):
        """A function that makes everything as it is now: what was made since `start` gets its values back, what is made
        from here on is given up, and `also` are such functions for what is older. What ARK's code or a script changes
        while it answers one question must not be there for the next."""
        mark, again = self.mark(), self.keep(start)

        def back():
            for each in also:
                each()
            again()
            self.release(mark)
        return back

    def write(self, address, data):
        if self.work_limit and self.running and data:
            self.work += 1 + ((len(data) - 1) >> 6)
        if HEAP <= address < HEAP + HEAP_SIZE or self.data_from <= address < self.unset_to:
            self._keep(address, len(data))
        self.uc.mem_write(address, bytes(data))
        if HEAP <= address < HEAP + HEAP_SIZE:
            self.filled[address - HEAP:address - HEAP + len(data)] = b"\1" * len(data)
        elif self.data_from <= address < self.unset_to:
            at = address - self.data_from
            self.set_globals[at:at + len(data)] = b"\1" * len(data)

    # Service calls read through this method, outside Unicorn's CPU hooks.
    stack_probe = None

    def read(self, address, size):
        if self.work_limit and self.running and size:
            self.work += 1 + ((size - 1) >> 6)
        if self.stack_probe is not None and STACK <= address < STACK + STACK_SIZE:
            self.stack_probe.check_read(address, size)
        return bytes(self.uc.mem_read(address, size))

    def u64(self, address):
        return struct.unpack("<Q", self.read(address, 8))[0]

    def u32(self, address):
        return struct.unpack("<I", self.read(address, 4))[0]

    def i32(self, address):
        return struct.unpack("<i", self.read(address, 4))[0]

    def f32(self, address):
        return struct.unpack("<f", self.read(address, 4))[0]

    def text(self, address):
        """The bytes up to a zero one."""
        out = b""
        while b"\0" not in out:
            # Never past the page, as what follows it may not be there.
            at = address + len(out)
            out += self.read(at, min(64, 0x1000 - at % 0x1000))
        return out.split(b"\0")[0]

    def wide(self, address):
        out = bytearray()
        while True:
            # Read whole UTF-16 units up to the page boundary. With a stack
            # probe, even touching a byte beyond the terminator can reject a call.
            at = address + len(out)
            room = 4096 - at % 4096
            size = 2 if self.stack_probe is not None else max(2, min(256, room & ~1))
            block = self.read(at, size)
            end = block.find(b"\0\0")
            while end >= 0 and end % 2:
                end = block.find(b"\0\0", end + 1)
            if end >= 0:
                out.extend(block[:end])
                return out.decode("utf-16-le")
            out.extend(block)

    def set(self, obj, kind, field, value, index=0):
        """Writes one field of `obj`, a `kind`, whatever its type: number, flag bit, pointer or raw bytes."""
        at, size, bit, nbits, decl = self.layouts.field(kind, field)
        if nbits:
            word = self.u32(obj + at)
            mask = ((1 << nbits) - 1) << bit
            self.write(obj + at, struct.pack("<I", word & ~mask | int(value) << bit & mask))
            return
        count = re.search(r"\[(\d+)\]", decl)
        size //= int(count[1]) if count else 1
        at += size * index
        if isinstance(value, (bytes, bytearray)):
            data = value
        elif re.match(r"(const )?float\b", decl):
            data = struct.pack("<f", value)
        elif re.match(r"(const )?double\b", decl) and "*" not in decl:
            data = struct.pack("<d", value)
        else:
            data = (int(value) & ((1 << 8 * size) - 1)).to_bytes(size, "little")
        self.write(obj + at, data)

    def get(self, obj, kind, field, index=0):
        at, size, bit, nbits, decl = self.layouts.field(kind, field)
        if nbits:
            return self.u32(obj + at) >> bit & ((1 << nbits) - 1)
        count = re.search(r"\[(\d+)\]", decl)
        size //= int(count[1]) if count else 1
        raw = self.read(obj + at + size * index, size)
        if re.match(r"(const )?float\b", decl):
            return struct.unpack("<f", raw)[0]
        if re.match(r"(const )?double\b", decl) and "*" not in decl:
            return struct.unpack("<d", raw)[0]
        return int.from_bytes(raw, "little", signed=bool(re.match(r"(int|short|char|__int64)\b", decl)))

    def set_global(self, name, data):
        self.write(BASE + self.rva(name), data)

    # ---- calling -----------------------------------------------------------------------------------------------------

    def call(self, target, *args, returns="int", observe=None, fresh_stack=False, rewind=None):
        """Runs one ARK function. An int argument is a number or address, a float is a C++ float, a Double a double. A handler may call one
        too, while the function it answers waits: that one's registers, stack and record of changes stay its own.
        With observe, copy the result out of the successful attempt and undo that attempt exactly like a retry.
        Objects and globals the loader had to initialize before it stay loaded for the next case.
        A serializer can rewind its external input cursor before each attempt."""
        if fresh_stack and self.running:
            raise ValueError("cannot replace a caller's stack")
        stack = bytes(STACK_SIZE) if fresh_stack else None
        address = target if isinstance(target, int) else BASE + self.rva(target)
        for _ in range(200):
            if rewind is not None:
                rewind()
            # A new top-level request must not inherit locals from earlier attempts or questions.
            if stack is not None:
                self.uc.mem_write(STACK, stack)
            start = (self.mark(), list(self.rolls), [len(n) for n in self.notes])
            waiting, self.journal = (self.journal, self.began, self.kept_before), {}
            # New things come between the two: those that last grow down from the end, and the older ones are above.
            self.began, self.kept_before = self.top, self.kept
            try:
                result = self._call(address, args, returns)
            except UnsetGlobal as e:
                self._start_over(*start)
                self._initialise(e)
            except UnmadeDefault as e:
                self._start_over(*start)
                (e.maker or self.make_default)(e.cls)
            except Exception:
                # A failed constructor can leave a static guard set before the
                # guarded value exists. No later question may see that attempt.
                self._start_over(*start)
                raise
            else:
                if observe is None:
                    return result
                try:
                    return observe(result)
                finally:
                    self._start_over(*start)
            finally:
                inner, (self.journal, self.began, self.kept_before) = self.journal or {}, waiting
                if self.journal is not None:
                    for place, held in inner.items():
                        # What the waiting one has seen made is not there for it to put back.
                        if not self.began <= place[0] < self.kept_before:
                            self.journal.setdefault(place, held)
        raise Unanswered(f"{target}: its globals never settle")

    def stretch(self, name, begin, end, holds):
        """Runs the part of ARK function `name` from `begin` up to `end`, for one whose other parts need a whole world. `holds` is
        what its stack has there: place from the stack pointer to number. The part has to leave the stack as deep as it was."""
        at = BASE + self.rva(name)
        size = max(n for rva, n, *_ in self.by_name[name] if BASE + rva == at)
        if not at <= begin < end < at + size:
            raise Unanswered(f"{name} does not hold {begin:x} to {end:x}")
        if self.running:
            raise Unanswered(f"{name}: a part is asked from outside only")
        label = f"{name} up to {end:x}"
        if label not in self.handlers:
            # Whatever it called may have used the place a return address would be in.
            self._divert(end - BASE, label, lambda a: GoOn(TRAPS + TRAPS_SIZE - 16))
        for place, value in holds.items():
            self.uc.mem_write(STACK + STACK_SIZE - 0x10000 + place, struct.pack("<Q", value))
        self.call(begin)

    def _initialise(self, e):
        """Runs the start-up code that sets a global, once. A constant without any is the zeros the file gives it, and so
        is the flag that says whether a function's own static was set up yet."""
        import bisect
        rva = e.address - BASE
        start = self.sorted[bisect.bisect_right(self.sorted, rva) - 1]
        name = self.names[start]
        guard = name.endswith("`local static guard'")
        kind = next(((size, mangled) for r, size, k, mangled in self.by_name[name] if r == start and k == "data"), None)
        # The nearest preceding symbol may belong to a different global.
        # Only run its initializer if the read falls inside the PDB extent.
        candidates = [e.address]
        if kind and start < rva < start + kind[0]:
            candidates.append(BASE + start)
        for at in () if guard else candidates:
            waiting = [r for r in self.initialisers.get(at, []) if r not in self.initialised]
            if waiting:
                self.initialised.update(waiting)
                for r in waiting:
                    self.call(BASE + r)
                return
        if guard or self._is_guard(e.pc):
            self.write(e.address, bytes(4))
            return
        # The text library sets up all it keeps when it is first asked, so none of that has start-up code.
        if re.match(r"icu_53::|CReg::|\w+_53\b", self.name_of(e.pc)) and "::`vftable'" not in name:
            self.write(e.address, bytes(8 if rva % 8 == 0 else 4 if rva % 4 == 0 else 1))
            return
        if self.name_of(e.address) in STARTS_ZERO and rva % 8 == 0:
            self.write(e.address, bytes(8))
            return
        if self._sets_it_alone(e.pc, rva):
            self.write(e.address, bytes(4 if rva % 4 == 0 else 1))
            return
        if kind and rva < start + kind[0] and (name in STARTS_ZERO or kind[1].endswith("B") or re.fullmatch(r"\$S\d+", name)):
            self.write(BASE + start, bytes(kind[0]))
            return
        raise Unanswered(str(e))

    def _function_at(self, rva):
        import bisect
        if self.starts is None:
            self.starts = sorted({r for places in self.by_name.values() for r, size, k, _ in places if k == "func" and size})
        return self.starts[bisect.bisect_right(self.starts, rva) - 1]

    def _sets_it_alone(self, pc, rva):
        """Whether the function now reading a number is the only one of the whole program that ever sets it, or names it at
        all: then it is as the program was loaded, which is zero."""
        import bisect
        import capstone
        if self.references is None:
            self.references = cached("references", read_references)
        ends, places = self.references
        reader, md, sets = self._function_at(pc - BASE), capstone.Cs(capstone.CS_ARCH_X86, capstone.CS_MODE_64), False
        for left in (4, 5, 6, 8):
            i = bisect.bisect_left(ends, rva - left)
            while i < len(ends) and ends[i] == rva - left:
                at, i = places[i], i + 1
                for back in range(1, 8):
                    one = next(md.disasm(self.read(BASE + at - back, back + left), BASE + at - back), None)
                    if not one or one.size != back + left or "[rip" not in one.op_str:
                        continue
                    if self._function_at(at) != reader or one.mnemonic == "lea":
                        return False
                    sets = sets or one.op_str.split(",")[0].endswith("]") and one.mnemonic not in ("cmp", "test")
                    break
        return sets

    def trust_globals(self, addresses):
        """Stops watching the reads of globals of eight bytes that are set for good, such as each class's own: ARK reads some
        millions of times, and every watched read is a call into Python."""
        for hook in self.watching:
            self.uc.hook_del(hook)
        self.watching, at = [], self.unset_from
        for address in sorted({a for a in addresses if self.unset_from <= a < self.unset_to and all(self.set_globals[a - self.data_from:a - self.data_from + 8])}) + [self.unset_to]:
            if at < address:
                self.watching.append(self.uc.hook_add(U.UC_HOOK_MEM_READ, self._read_global, begin=at, end=address - 1))
            at = address + 8

    def trust_objects(self, mark=None, words=()):
        """Stops watching the reads of what was made since `mark` and is filled to its last byte, and of the eight bytes at each of
        `words`; with none, watches all."""
        from unicorn.unicorn_py3 import unicorn as inside
        # What fills an object up to the next one is nobody's, and a list's spare room is not read: it knows how long it is.
        spans = [(at, at + ((size + 0x1F) & ~0xF)) for at, size, _, note in (self.objects[mark[1]:] if mark else ()) if note == "memory ARK allocated" or self.filled.find(0, at - HEAP, at - HEAP + size) < 0]
        spans += [(at, at + 8) for at in words if self.filled.find(0, at - HEAP, at - HEAP + 8) < 0]
        for hook in self.heap_watch:
            inside.uclib.uc_hook_del(self.uc._uch, hook)
        self.heap_watch, start = [], HEAP
        for at, end in [*sorted(spans), (HEAP + HEAP_SIZE, 0)]:
            if start < at:
                self.heap_watch.append(self._watch_memory(U.UC_HOOK_MEM_READ, self._read_heap, start, at - 1))
            start = end

    def _is_guard(self, pc):
        """Whether the read at `pc` is of the flags a function keeps for its own statics: `if (!(flags & 1)) { flags |= 1`."""
        import capstone
        ops = list(capstone.Cs(capstone.CS_ARCH_X86, capstone.CS_MODE_64).disasm(self.read(pc, 64), pc))[:5]
        text = " ; ".join(f"{o.mnemonic} {o.op_str}" for o in ops)
        # The same with other work of the function in between: the flags are read, tested for a bit, and that bit is set in them.
        more = " ; ".join(f"{o.mnemonic} {o.op_str}" for o in list(capstone.Cs(capstone.CS_ARCH_X86, capstone.CS_MODE_64).disasm(self.read(pc, 512), pc))[:70])
        if re.match(r"mov eax, dword ptr \[rip [^;]*; (?:(?!\w+ [er]?a[xl]\b)[^;]* ; )*test al, (\w+) ; jne [^;]* ; or eax, \1 ;", more):
            return True
        # The constructor of such a static clearing its first flag bits: the rest are the zeros it was loaded with.
        if re.match(r"and dword ptr \[rip [^;]*, 0xfffffff[0-9a-e] ;", text):
            return True
        return bool(re.match(r"(mov (e\w+), dword ptr \[rip [^;]*; )?((?:mov|xorps|xor) [^;]*; )?(and e\w+, (\d|0x\d0) ; test e|test [^;]*, (1|2|4|8|0x\d0) ; jn?e )", text))

    def _call(self, address, args, returns, *, require_return=False):
        uc = self.uc
        self.calls += 1
        if self.work_limit:
            self.work += 1
            if self.work >= self.work_limit:
                raise OutOfTime("still going when its work was up")
        if self.running:
            before = uc.context_save()
            rsp = (uc.reg_read(X.UC_X86_REG_RSP) - 0x1000) & -16
        else:
            self.why = None
            rsp = STACK + STACK_SIZE - 0x10000
        for k, a in enumerate(args):
            if isinstance(a, (float, Double)):
                raw = bits(a) if isinstance(a, float) else struct.unpack("<Q", struct.pack("<d", a.v))[0]
                if k < 4:
                    uc.reg_write(XMM[k], raw)
            else:
                raw = int(a) & (2**64 - 1)
                if k < 4:
                    uc.reg_write(INT_ARGS[k], raw)
            if k >= 4:
                uc.mem_write(rsp + 0x28 + 8 * (k - 4), struct.pack("<Q", raw))
        end = TRAPS + TRAPS_SIZE - 16
        uc.mem_write(rsp, struct.pack("<Q", end))
        uc.reg_write(X.UC_X86_REG_RSP, rsp)
        uc.reg_write(X.UC_X86_REG_MXCSR, 0x1F80)
        self.running += 1
        try:
            uc.emu_start(address, end, timeout=0, count=0)
            if self.work_limit and self.work >= self.work_limit and not self.why:
                self.why = OutOfTime("still going when its work was up")
            # Some setup calls intentionally stop at a breakpoint. A completed
            # x64 question must instead have popped its actual return address.
            if require_return and not self.why and (uc.reg_read(X.UC_X86_REG_RIP) != end
                                                    or uc.reg_read(X.UC_X86_REG_RSP) != rsp+8):
                raise Unanswered("stopped before returning at " + self.where())
            single, value = uc.reg_read(XMM[0]) & 0xFFFFFFFF, uc.reg_read(X.UC_X86_REG_RAX)
        except U.UcError as e:
            self.why = self.why or Unanswered(f"{e} at {self.where()}")
        finally:
            self.running -= 1
            if self.running:
                uc.context_restore(before)
        if self.why:
            # Whoever waits for this one goes on after a handler that takes the error as an answer.
            why, self.why = self.why, None
            raise why
        if returns == "float":
            return struct.unpack("<f", struct.pack("<I", single))[0]
        if returns == "bool":
            return bool(value & 0xFF)
        if returns == "i32":
            return struct.unpack("<i", struct.pack("<I", value & 0xFFFFFFFF))[0]
        return value


class OutOfTime(Unanswered):
    """What was asked went on for longer than the work allowed for it."""


class Unfilled(Unanswered):
    """A read of memory nobody gave a value: `size` bytes at `address`."""

    def __init__(self, address, size, text):
        super().__init__(text)
        self.address, self.size = address, size


class UnmadeDefault(Unanswered):
    """A read of a class's default object, which `make_default(class)` then makes, or of what else `maker(class)` makes."""

    def __init__(self, cls, text, maker=None):
        super().__init__(text)
        self.cls, self.maker = cls, maker


class UnsetGlobal(Unanswered):
    def __init__(self, address, pc, text):
        super().__init__(text)
        self.pc = pc
        self.address = address


class GoOn:
    """As a handler's return value: let the call run this function of ARK's instead."""

    def __init__(self, address):
        self.address = address


class Double:
    """A C++ double, as a handler's return value or an argument."""

    def __init__(self, v):
        self.v = v


if __name__ == "__main__":
    print("run ask.py", file=sys.stderr)
