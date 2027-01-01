"""Every call ARK's functions make that this program answers itself, by name. Anything not here stops the call."""
import ctypes
import itertools
import math
import os
import re
import struct
from decimal import ROUND_HALF_UP, Context, Decimal

from unicorn import x86_const as X

from ark_image import BASE, HEAP, Double, GoOn, Unanswered, UnsetGlobal

M = ctypes.CDLL("ucrtbase") if os.name == "nt" else ctypes.CDLL("libm.so.6")
# FMalloc's virtual functions, from the jumps of FMemory::Malloc, Realloc and Free.
MALLOC_AT, REALLOC_AT, FREE_AT = 0x18, 0x20, 0x28


# The flag FName::Init reads before it calls FName::StaticInit.
NAMES_READY = 0x498A1B9
# The flag every trace and overlap of a script reads before it calls UCollisionProfile::LoadProfileConfig.
PROFILES_READY = 0x498E96D
OBJECT_SLOTS = 32768

# The offline counter used during construction. A question can observe
# this one reading, never a made-up progression of samples.
COUNTER_SAMPLE = struct.pack("<Q", 10**10)


def performance_counter(a):
    a.write(a.arg(0), COUNTER_SAMPLE)
    return 1


def use_client():
    """Client addresses of the startup flags read by FName::Init and UCollisionProfile::Get."""
    global NAMES_READY, PROFILES_READY
    NAMES_READY, PROFILES_READY = 0x4BF2DB9, 0x4BF76C6


def _float(name, n=1):
    f = getattr(M, name)
    f.restype = ctypes.c_float
    f.argtypes = [ctypes.c_float] * n
    return (lambda a: f(a.farg(0))) if n == 1 else (lambda a: f(a.farg(0), a.farg(1)))


def _double(name, n=1):
    f = getattr(M, name)
    f.restype = ctypes.c_double
    f.argtypes = [ctypes.c_double] * n
    return (lambda a: Double(f(a.darg(0)))) if n == 1 else (lambda a: Double(f(a.darg(0), a.darg(1))))


def _memcpy(a):
    to, source, n = a.arg(0), a.arg(1), a.arg(2)
    if n:
        a.write(to, a.read(source, n))
    return to


def _memset(a):
    a.write(a.arg(0), bytes([a.arg(1) & 0xFF]) * a.arg(2))
    return a.arg(0)


def _memcmp(a):
    x, y = a.read(a.arg(0), a.arg(2)), a.read(a.arg(1), a.arg(2))
    return (x > y) - (x < y)


def _wcsnicmp(a):
    lower = lambda t: "".join(chr(ord(c) + 32) if "A" <= c <= "Z" else c for c in t[:a.arg(2)])
    x, y = lower(a.wide(a.arg(0))), lower(a.wide(a.arg(1)))
    return (x > y) - (x < y)


def _strncpy(a):
    to, source, n = a.arg(0), a.arg(1), a.arg(2)
    a.write(to, a.text(source)[:n].ljust(n, b"\0"))
    return to


def _wcsncpy(a):
    to, source, n = a.arg(0), a.arg(1), a.arg(2)
    a.write(to, a.wide(source).encode("utf-16-le")[:2 * n].ljust(2 * n, b"\0"))
    return to


def _digits(text, base):
    """The number at the start of a text as the C library reads it, and where it ends: nothing of one is zero, and ends where it began."""
    base = base or (16 if re.match(r"\s*[+-]?0[xX][0-9a-fA-F]", text) else 8 if re.match(r"\s*[+-]?0", text) else 10)
    digits = "0123456789abcdefghijklmnopqrstuvwxyz"[:base]
    m = re.match(rf"\s*([+-]?)({'(?:0[xX])?' if base == 16 else ''}[{digits}]+)", text, re.I)
    return (int(m[1] + m[2], base), m.end()) if m else (0, 0)


def _whole(text, base, bits):
    return max(-(1 << bits), min((1 << bits) - 1, _digits(text, base)[0])) & (2**64 - 1)


def _whole_and_rest(a, bits):
    text, rest, base = a.wide(a.arg(0)), a.arg(1), a.arg(2) & 0xFFFFFFFF
    if rest:
        a.write(rest, struct.pack("<Q", a.arg(0) + 2 * _digits(text, base)[1]))
    return _whole(text, base, bits) if bits < 64 else min(2**64 - 1, _digits(text, base)[0]) & (2**64 - 1)


def _malloc(a, first=0):
    return a.alloc(max(a.arg(first), 1), note="memory ARK allocated", zero=False)


def _realloc(a, first=0, fill=None):
    old, size = a.arg(first), a.arg(first + 1)
    if not size:
        return 0
    new = a.alloc(size, note="memory ARK allocated", zero=False)
    if fill is not None:
        # Startup can repeat under different initial heap contents. The
        # copied prefix retains its previous contents and initialization map.
        a.write(new, bytes([fill])*size)
    if old:
        had = next((s for held in (a.objects, a.lasting) for start, s, *_ in reversed(held) if start == old), 0)
        n = min(had, size)
        a.uc.mem_write(new, a.read(old, n))
        h = 0x20000000
        a.filled[new - h:new - h + n] = a.filled[old - h:old - h + n]
    return new


def name_index(a, text):
    """Tagged properties branch on their EName numbers. Other names occupy the local table."""
    if not hasattr(a, "name_table"):
        a.name_table, a.name_of_index = {"none": 0}, {0: "None"}
        for label, index in a.layouts.enum("EName").items():
            if label.startswith("NAME_") and label.endswith("Property"):
                word = label.removeprefix("NAME_")
                a.name_table[word.lower()] = index
                a.name_of_index[index] = word
    key = text.lower()
    if key not in a.name_table:
        a.name_table[key] = 100000 + len(a.name_table)
        a.name_of_index[a.name_table[key]] = text
        if hasattr(a, "name_pool"):
            a.name_pool.add(a.name_table[key], text)
    return a.name_table[key]


def name_bytes(a, text, number=0, split=True):
    """`FName`: the index of the text, and one more than the number after its last underscore."""
    head, _, tail = text.rpartition("_")
    if split and not number and head and tail.isdigit() and (tail == "0" or tail[0] != "0"):
        text, number = head, int(tail) + 1
    return struct.pack("<ii", name_index(a, text), number)


def _name(wide):
    """`FName::InitInternal_FindOrAddNameEntry(Name, FindType, Case, OutIndex)`"""
    def make(a):
        text = a.wide(a.arg(0)) if wide else a.read(a.arg(0), 256).split(b"\0")[0].decode()
        a.write(a.arg(3), struct.pack("<i", name_index(a, text)))
        return 1
    return make


def name_said(a, at):
    """The text of the `FName` at `at`."""
    index, number = struct.unpack("<ii", a.read(at, 8))
    return a.name_of_index[index] + (f"_{number - 1}" if number else "")


def _name_text(add):
    """`FName::ToString(FString&)`, or added to what the string holds."""
    def make(a):
        text = name_said(a, a.arg(0))
        if add and a.i32(a.arg(1) + 8):
            text = a.wide(a.u64(a.arg(1))) + text
        raw = text.encode("utf-16-le") + b"\0\0"
        chars = a.alloc(len(raw), note="text")
        a.write(chars, raw)
        a.write(a.arg(1), struct.pack("<Qii", chars, len(raw) // 2, len(raw) // 2))
    return make


def _new_object(a):
    """`StaticConstructObject(Class, Outer, ...)`: the object as its constructor leaves it, then its own
    PostInitProperties as the engine calls it."""
    made = a.make_new(a.arg(0))
    a.set(made, "UObject", "Outer", a.arg(1))
    a.call(a.u64(a.u64(made) + 0x40), made)
    return made


def _bounds(a, kind, field):
    """`CalcBounds(LocalToWorld)`: how large a thing is comes from its mesh, whose file is not here."""
    def answer(a):
        mesh = a.get(a.arg(0), kind, field)
        if not a.noted.get(mesh, "").startswith("asset "):
            return GoOn(own)
        a.sizeless.add(a.arg(0))
        a.write(a.arg(1), bytes(a.layouts.size("FBoxSphereBounds")))
        return a.arg(1)
    a.answer(f"{kind}::CalcBounds", answer)
    own = a.original(f"{kind}::CalcBounds")


def _measured(a):
    thing = a.arg(0)
    a.sizeless.discard(thing)
    # The size it had, which this replaces, may be one nobody knows.
    at, size = thing + a.layouts.field("USceneComponent", "Bounds")[0], a.layouts.size("FBoxSphereBounds")
    if 0 in a.filled[at - HEAP:at - HEAP + size]:
        a.write(at, bytes(size))
    return thing


def _unknown_size(a):
    """Whoever asks how large that thing is asks what nobody here knows."""
    def heard(thing, *_):
        if thing in a.sizeless:
            a.unfill(thing + a.layouts.field("USceneComponent", "Bounds")[0], a.layouts.size("FBoxSphereBounds"))
    return heard


def _mesh_registers(a):
    """`UStaticMeshComponent::OnRegister`: before what every part does, it only trims colours painted on a mesh's levels of
    detail and lists itself with its mesh for the editor. No script sees either."""
    mesh = a.get(a.arg(0), "UStaticMeshComponent", "StaticMesh")
    if not a.noted.get(mesh, "").startswith("asset "):
        return GoOn(a.mesh_registers)
    a.call("UPrimitiveComponent::OnRegister", a.arg(0))
    return 0


def _objects_with_outer(a):
    """`GetObjectsWithOuter(Outer, Results, bIncludeNested, ExclusionFlags)`: every loaded object whose outer is
    there, from the object list the engine keeps."""
    outer, results, nested, exclusion = a.arg(0), a.arg(1), a.arg(2) & 0xFF, a.arg(3)
    flags = a.layouts.enum("EObjectFlags")
    exclusion |= flags.get("RF_Unreachable", 0)
    try:
        loading = a.read(BASE + a.rva("GIsAsyncLoading"), 4) != bytes(4)
    except Exception:
        loading = False
    if not loading:
        exclusion |= flags.get("RF_AsyncLoading", 0)
    seen, objects = set(), []
    for group in (a.objects, a.lasting):
        for start, size, _kind, _note in group:
            if start in seen or size < 0x28:
                continue
            seen.add(start)
            cls = a.u64(start + 0x10)
            if cls not in a.class_names:
                continue
            objects.append((a.i32(start + 0xC), start, a.u32(start + 8), a.u64(start + 0x20)))
    objects.sort(key=lambda item: item[0])
    by_outer = {}
    for _, start, object_flags, parent in objects:
        by_outer.setdefault(parent, []).append((start, object_flags))
    out = []

    def walk(key):
        for obj, object_flags in by_outer.get(key, ()):
            if not object_flags & exclusion:
                out.append(obj)
            if nested:
                walk(obj)
    walk(outer)
    ptr, count, maximum = struct.unpack("<Qii", a.read(results, 16))
    kept = [a.u64(ptr + 8 * k) for k in range(count)] if ptr and count else []
    items = kept + out
    if items:
        room = a.alloc(8 * len(items), note="objects with their outer")
        a.write(room, struct.pack(f"<{len(items)}Q", *items))
        a.write(results, struct.pack("<Qii", room, len(items), len(items)))
    else:
        a.write(results, bytes(16))


def _copy_of_template(a):
    """`StaticDuplicateObject(Source, Outer, Ticket, ...)` of a part a Blueprint's file describes: what its constructor and
    the file make of it."""
    if a.arg(0) in a.templates:
        return a.make_copy(a.arg(0), a.arg(1))
    copier = getattr(a, "copy_cooked_part", None)
    if copier:
        return copier(a.arg(0), a.arg(1), a.arg(2))
    raise Unanswered(f"a copy of {a.label(a.arg(0))}")


def _dice(a):
    """`rand() * (1/32767)` style rolls: the asker lists the results it wants, and both sides are given the same."""
    if a.building:
        return 0
    if not a.rolls:
        raise Unanswered(f"an unplanned random roll by {a.where()}")
    return a.rolls.pop(0)


def class_of(a, name, parent=None):
    """The one `UClass` of a class, a C++ name or a Blueprint's package. Only what was set on it can be read: its parent,
    from the symbol file or the Blueprint, and the default object when the asker made one."""
    if name not in a.classes:
        kind = "UBlueprintGeneratedClass" if "/" in name else "UClass"
        at = a.classes[name] = a.alloc(a.layouts.size(kind), kind, f"class {name}", zero=False, keep=True)
        a.class_names[at] = name
        # Classes stay for good, so they take their places from the list's end and objects from its start.
        _list_object(a, at, OBJECT_SLOTS - len(a.classes))
        # A loaded class: none of the marks of one being destroyed.
        a.set(at, "UClass", "ObjectFlags", 0)
        a.set(at, "UClass", "Name", name_bytes(a, name.rsplit("/", 1)[-1] + "_C" if "/" in name else name[1:]))
        a.set(at, "UClass", "Outer", 0)
        own = "UClass" if "/" not in name else "UBlueprintGeneratedClass"
        a.write(at, struct.pack("<Q", BASE + a.by_mangled[f"??_7{own}@@6B@"]))
        # How many objects were named after it.
        a.set(at, "UClass", "ClassUnique", 0)
        a.set(at, "UClass", "MinAlignment", 8)
        a.set(at, "UClass", "PropertiesSize", 0)
        for link in ("Children", "PropertyLink", "PostConstructLink", "DestructorLink", "RefLink"):
            a.set(at, "UClass", link, 0)
        a.set(at, "UClass", "Class", at if name == "UClass" else class_of(a, "UBlueprintGeneratedClass" if "/" in name else "UClass"))
        if name in a.class_flags:
            a.set(at, "UClass", "ClassFlags", a.class_flags[name][0])
        if name[0] in "UA" and "/" not in name:
            if a.layouts.known(name):
                a.set(at, "UClass", "PropertiesSize", a.layouts.size(name))
            # C++ helpers between two classes are no classes of the engine's: a class is what the program keeps a `UClass` for.
            parent = name
            while parent := next((b for offset, b in a.layouts.of(parent)[2] if offset == 0), None):
                if parent in a.class_flags or parent in a.class_pointers:
                    break
            above = class_of(a, parent) if parent else 0
            a.set(at, "UClass", "SuperStruct", above)
            own = a.class_flags[name][1] if name in a.class_flags else a.layouts.enum("EClassCastFlags").get(f"CASTCLASS_{name}")
            if own is not None or above:
                a.set(at, "UClass", "ClassCastFlags", (own or 0) | (a.get(above, "UClass", "ClassCastFlags") if above else 0))
            has_interfaces(a, at, [(class_of(a, "U" + b[1:]), offset, 0) for offset, b in a.layouts.of(name)[2] if offset and re.match("I[A-Z]", b) and a.layouts.known("U" + b[1:])])
    if parent and "/" in name:
        a.set(a.classes[name], "UClass", "SuperStruct", class_of(a, parent))
    return a.classes[name]


def has_interfaces(a, cls, listed):
    """Which interfaces a class has: each one's class, where in an object it starts, and whether a Blueprint gave it."""
    memory = a.alloc(16 * len(listed), note="interfaces", keep=True) if listed else 0
    for k, each in enumerate(listed):
        a.write(memory + 16 * k, struct.pack("<Qii", *each))
    a.set(cls, "UClass", "Interfaces", struct.pack("<Qii", memory, len(listed), len(listed)))


def _static_class(m):
    def make(a):
        # Classes of the same shape share one body, and then the place to fill says which it is.
        # The class's own `StaticClass` says so too, and hands over no place to fill where the compiler left that out.
        asks = re.fullmatch(r"(\w+)::StaticClass\+0x\w+", a.name_of(a.u64(a.uc.reg_read(X.UC_X86_REG_RSP))))
        kind = asks[1] if asks else a.class_kept_at.get(a.arg(2), m[1])
        places = a.class_pointers.get(kind, ())
        if len(places) != 1:
            raise Unanswered(f"class {kind} is kept in {len(places)} globals")
        for rva in places:
            a.write(BASE + rva, struct.pack("<Q", class_of(a, kind)))
    return make


def _interface(a):
    """`GetInterfaceAddress(Object, U<Name>)`: the part of the object whose functions are its class's own of `I<Name>`."""
    obj, wanted = a.arg(0), a.class_names[a.arg(1)]
    cls = a.u64(obj + 0x10)
    while cls:
        kind = a.class_names[cls]
        table = a.by_mangled.get(f"??_7{kind}@@6BI{wanted[1:]}@@@")
        if table:
            pointer = struct.pack("<Q", BASE + (table if isinstance(table, int) else table[0]))
            body = bytes(a.uc.mem_read(obj, a.layouts.size(kind)))
            at = next((k for k in range(0, len(body), 8) if body[k:k + 8] == pointer), None)
            if at is None:
                raise Unanswered(f"no {wanted} in this {kind}")
            return obj + at
        cls = a.get(cls, "UClass", "SuperStruct")
    return 0


def _profiles(a):
    """The collision profiles of a server without settings files. What a trace looks for goes to the physics scene alone, and
    the made-up world has none, so which channel a number means changes no answer."""
    at = a.alloc(0x400, note="the collision profiles", zero=False)
    for field in ("ObjectTypeMapping", "TraceTypeMapping"):
        a.set(at, "UCollisionProfile", field, bytes(16))
    return at


def constructor(name):
    return f"??0{name}@@QEAA@AEBVFPostConstructInitializeProperties@@@Z"


# Every default subobject is built by its own constructor, as the engine does: construction, registration and
# initialization read them all.
BUILT_PARTS = re.compile(r"U\w+")


def _subobject(m):
    """`CreateDefaultSubobject<Return, Class>(Outer, Name, ...)`: clear memory, then the class's own constructor."""
    def make(a):
        kind = a.subobject_classes.get(a.arg(2) & 0xFFFFFFFF, m[2])
        obj = a.alloc(a.layouts.size(kind), kind)
        a.set(obj, kind, "Outer", a.arg(1))
        a.set(obj, kind, "Name", struct.pack("<Q", a.arg(2)))
        a.set(obj, kind, "Class", class_of(a, kind))
        register(a, obj)
        if not a.built_parts.fullmatch(kind):
            a.write(obj, struct.pack("<Q", a.parts))
            a.sealed.append((obj, a.layouts.size(kind)))
            return obj
        # The outer object's initializer already belongs to that object. UActorComponent
        # checks this before it claims the initializer for the new subobject.
        given = a.alloc(a.layouts.size("FPostConstructInitializeProperties"), "FPostConstructInitializeProperties")
        if constructor(kind) in a.by_mangled:
            a.set_args(obj, given)
            return GoOn(BASE + a.rva(constructor(kind)))
        # The compiler put this constructor inside the function the engine makes such objects with.
        a.set(given, "FPostConstructInitializeProperties", "Obj", obj)
        a.call(f"InternalConstructor<{kind}>", given)
        return obj
    return make


def _subobject_class(m):
    """`SetDefaultSubobjectClass<Class>(Name)`: the most derived class, which asks first, wins."""
    def make(a):
        a.subobject_classes.setdefault(a.arg(1) & 0xFFFFFFFF, m[1])
        return a.arg(0)
    return make


def register(a, obj):
    """Gives an object its place in the engine's list of all objects, which is how weak pointers find it."""
    index = a.registered = a.registered + 1
    if index >= OBJECT_SLOTS - len(a.classes):
        raise Unanswered("too many objects")
    _list_object(a, obj, index)


# What only a word on the command line, or saving and loading a file, turns on. The program starts with all of them off.
SWITCHES_OFF = ("GNoTreebuilding", "UVictoryCore::bForceReturnIsPS4BuildOnPC", "bForceDroppedItemCollisionTrace", "GIsSaveData", "GIsSavingPackage", "GUseItemDupeCheck", "GIsGameInStereoScopic",
                "GStructureMemOpts", "GIsUnloadingWorld", "GIsGenesis2Map", "bDoDrawDebug", "GIsRequestingExit", "bNoDescriptiveLevel")


# Lists and pointers of the program's that hold nothing until something here fills them.
EMPTY_AT_FIRST = {"WorldSerializedObject::SerializedObjectsStack": 16, "WorldSerializedObject::SerializedObjectsMapStack": 16, "`TThreadSingleton<FThreadIdleStats>::GetTlsSlot'::`2'::TlsSlot": 16, "FSlateApplication::CurrentApplication": 16,
                  "FUObjectToken::DefaultGetObjectDisplayName": 16, "FUObjectToken::DefaultMessageTokenActivated": 16,
                  "FMessageLog::GetLog": 16, "FGCObject::GGCObjectReferencer": 8, "UPrimalItem::RawStat_CurrentAccumlated_AddItems": 8, "ThisFramePawnSpawns": 16, "GIsCriticalError": 1, "GExitPurge": 1}


def engine_settings(a):
    """The engine's own settings (`CVar…`), each as ARK's start-up code makes it: its console manager runs here as in a server."""
    keeping, a.keeping = a.keeping, True
    try:
        for name in [n for n in a.by_name if n.startswith("`dynamic initializer for 'CVar")]:
            for _ in range(2):
                try:
                    a.call(BASE + a.by_name[name][0][0])
                except UnsetGlobal as e:
                    a.write(e.address, bytes(4))  # the number it stands for is nought until the setting says otherwise
                    continue
                except Unanswered:
                    pass  # a read of this one is then the error
                break
    finally:
        a.keeping = keeping


def weak(a, obj):
    """A `TWeakObjectPtr` to a registered object: its place in the list and its serial number, which is the same here."""
    index = a.u32(obj + 0xC)
    return struct.pack("<ii", index, index)


def _list_object(a, obj, index):
    a.write(obj + 0xC, struct.pack("<i", index))
    a.write(a.object_slots + 16 * index, struct.pack("<Qii", obj, index, 0))


def _object_list(a):
    # One full 64K chunk: 0..OBJECT_SLOTS-1 for our objects/classes, OBJECT_SLOTS..65535 for StaticAllocateObject.
    a.object_slots = a.alloc(16 * 65536, note="the list of all objects", keep=True)
    chunks = a.alloc(8, note="the list of all objects")
    a.write(chunks, struct.pack("<Q", a.object_slots))
    base = a.rva("GUObjectArray") + BASE
    a.write(base, bytes(a.layouts.size("FUObjectArray")))
    at = base + a.layouts.field("FUObjectArray", "ObjObjects")[0]
    kind = "FChunkedFixedUObjectArray"
    a.set(at, kind, "Objects", chunks)
    # The single chunk above holds every slot. Weak references check the chunk count.
    for count in ("NumChunks", "MaxChunks"):
        a.set(at, kind, count, 1)
    a.set(at, kind, "NumElements", OBJECT_SLOTS)
    a.set(at, kind, "MaxElements", 65536)
    # What nobody pointed at weakly so far gets the next number, far from those given here.
    a.set(base, "FUObjectArray", "MasterSerialNumber", 1 << 20)


def construct(a, kind, more=0, before=None):
    """A new object of a native class, as its own C++ constructor leaves it, with room behind it for `more` bytes of
    Blueprint variables. `before` is told where it is before the constructor runs."""
    return construct_at(a, kind, a.alloc(a.layouts.size(kind) + more, kind), before)


def construct_at(a, kind, obj, before=None):
    """Construct in fresh storage reserved before the object's dependencies were connected."""
    # One constructor may make an object of its own.
    outer = a.building, a.subobject_classes, a.sealed
    a.subobject_classes, a.sealed = {}, []
    a.set(obj, kind, "Class", class_of(a, kind))
    register(a, obj)
    if before:
        before(obj)
    # What the engine hands a constructor: the object it is for, and lists it keeps for afterwards.
    given = a.alloc(a.layouts.size("FPostConstructInitializeProperties"), "FPostConstructInitializeProperties")
    a.building = True
    a.set_global("GIsInConstructor", struct.pack("<I", 1))
    try:
        if constructor(kind) in a.by_mangled:
            a.call(constructor(kind), obj, given)
        else:
            # The compiler put this constructor inside the function the engine makes such objects with.
            a.set(given, "FPostConstructInitializeProperties", "Obj", obj)
            a.call(f"InternalConstructor<{kind}>", given)
        for at, size in a.sealed:
            a.unfill(at + 8, size - 8)
    finally:
        a.building, a.subobject_classes, a.sealed = outer
    return obj


def _allocator(a):
    """`GMalloc`: an object whose virtual functions are the four below. `FMallocBinned` gives a size back as it is asked for."""
    table = a.alloc(8 * 16, note="FMalloc's functions", zero=False)
    for at, name, handler in ((0x10, "QuantizeSize", lambda a: a.arg(1)), (MALLOC_AT, "Malloc", lambda a: _malloc(a, 1)), (REALLOC_AT, "Realloc", lambda a: _realloc(a, 1)), (FREE_AT, "Free", lambda a: None)):
        a.handlers[f"GMalloc->{name}"] = handler
        a.write(table + at, struct.pack("<Q", a._slot(f"GMalloc->{name}")))
    obj = a.alloc(16, note="GMalloc", zero=False)
    a.write(obj, struct.pack("<Q", table))
    a.set_global("GMalloc", struct.pack("<Q", obj))


def _text(a):
    """A line of the program's translated text: only its own key, as text is never compared."""
    key = a.wide(a.arg(0)).encode("utf-16-le") + b"\0\0"
    chars = a.alloc(len(key), note="text")
    a.write(chars, key)
    out = a.alloc(16, "FString", "text")
    a.write(out, struct.pack("<Qii", chars, len(key) // 2, len(key) // 2))
    return out


def _part_function(a):
    """A constructor sets its meshes and shapes up through their virtual functions. After that nobody may."""
    if not a.building:
        raise Unanswered(f"a virtual function of an engine part called by {a.where()}")
    return 0


def _asset(m):
    """An asset a constructor names: something to point at. A Blueprint has no class yet, which a constructor looks for."""
    # A constructor looks an asset up once and keeps it in a static for every object after.
    def found(a):
        at = a.alloc(0x400, note=f"asset {m[1]}", zero=m[1] == "UBlueprint", keep=True)
        a.set(at, "UObject", "ObjectFlags", 0)
        if m[1] != "UBlueprint" and (table := a.table_of(m[1])):
            a.write(at, struct.pack("<Q", BASE + table))
        return at
    return found


def _finder(m):
    """What a constructor names is the package an asset lies in: the finder keeps it and gives itself."""
    find = _asset(m)

    def keep(a):
        a.write(a.arg(0), struct.pack("<Q", find(a)))
        return a.arg(0)
    return keep


def _find_function(of_class):
    """`FindFunctionByName(Name)` of a class and `FindFunctionChecked(Name)` of an object: the Blueprint's own function or
    ARK's (`blueprints.py`). A name neither has code for is something to hand to `_event`, which then does nothing."""
    def find(a):
        kind = a.arg(0) if of_class else a.u64(a.arg(0) + 0x10)
        index, number = struct.unpack("<iI", struct.pack("<Q", a.arg(1)))
        name = a.name_of_index[index] + (f"_{number - 1}" if number else "")
        found = a.find_function(kind, name)
        if found:
            return found
        if name not in a.functions:
            fn = a.functions[name] = a.alloc(max(0x100, a.layouts.size("UFunction")), note=f"function {name}", zero=False, keep=True)
            a.no_code.add(fn)
            a.write(fn, struct.pack("<Q", BASE + a.by_mangled["??_7UFunction@@6B@"]))
            a.set(fn, "UFunction", "Class", class_of(a, "UFunction"))
            a.set(fn, "UFunction", "Name", name_bytes(a, name))
            a.set(fn, "UFunction", "Outer", kind)
            a.set(fn, "UFunction", "FunctionFlags", 0)
            a.set(fn, "UFunction", "PropertiesSize", 0)
            a.set(fn, "UFunction", "Children", 0)
            a.set(fn, "UFunction", "FirstPropertyToInit", 0)
            a.set(fn, "UFunction", "Script", bytes(16))
            a.set(fn, "UFunction", "NumParms", 0)
            a.set(fn, "UFunction", "ReturnValueOffset", 0xFFFF)
            a.set(fn, "UFunction", "Func", BASE + a.rva("UObject::ProcessInternal"))
            if not any(n.endswith(f"_event{name}_Parms") for n in a.layouts.places):
                # A class without such a function is asked for it by name too: like one that takes nothing, it stops nobody.
                a.set(fn, "UFunction", "ParmsSize", 0)
        return a.functions[name]
    return find


def _event(a):
    """`ProcessEvent(Function, Parameters)`: ARK's own, which runs a Blueprint's script with ARK's own interpreter. An event
    nobody has code for does nothing."""
    if a.arg(1) in a.no_code:
        return None
    return GoOn(a.process_event)


def _no_text(a):
    # Initialize a real FText (DisplayString TSharedRef<FString> must never be null).
    out = a.arg(0)
    lit = a.arg(1)
    said = a.alloc(16, "FString", "a text")
    if lit:
        text = a.wide(lit)
        raw = (text + "\0").encode("utf-16-le")
        buf = a.alloc(len(raw), note="text literal")
        a.write(buf, raw)
        a.write(said, struct.pack("<Qii", buf, len(text) + 1, len(text) + 1))
    else:
        a.write(said, bytes(16))
    a.call("FText::FromString", out, said)
    return out


def _co_create_guid(a):
    """`ole32!CoCreateGuid`: deterministic non-zero GUID."""
    n = getattr(a, "_guid_seq", 0) + 1
    a._guid_seq = n
    a.write(a.arg(0), struct.pack("<4I", n, 0x4B52414F, 0x40000000, 0x80000000))
    return 0


def _no_string(a):
    a.write(a.arg(0), bytes(16))
    return a.arg(0)


def _new_year(a):
    """`GetSystemTime`: Thursday 1 January 2026, midnight."""
    a.write(a.arg(0), struct.pack("<8H", 2026, 1, 4, 1, 0, 0, 0, 0))


def _printf(a):
    """`_vsnwprintf(Buffer, Count, Format, Arguments)`."""
    to, room, form, at = a.arg(0), a.arg(1), a.wide(a.arg(2)), a.arg(3)

    def one(m):
        nonlocal at
        if m[4] == "%":
            return "%"
        if "*" in m[0]:
            raise Unanswered(f"a width from the arguments in {form!r}")
        raw, at = a.u64(at), at + 8
        flags = "%" + m[1] + m[2]
        if m[4] in "fFgGeE":
            x = struct.unpack("<d", struct.pack("<Q", raw))[0]
            if m[4] in "fF" and math.isfinite(x) and not m[1]:  # Microsoft's rounds a half away from nothing
                wide, _, after = m[2].partition(".")
                exact = Decimal(x).quantize(Decimal(1).scaleb(-int(after or 6)), ROUND_HALF_UP, Context(prec=400))
                return f"{exact:f}".rjust(int(wide or 0))
            return (flags + m[4]) % x
        if m[4] in "di":
            bits = 64 if m[3] in ("ll", "I64") else 32
            raw &= (1 << bits) - 1
            return (flags + "d") % (raw - (1 << bits) if raw >> bits - 1 else raw)
        if m[4] in "uxX":
            return (flags + m[4].replace("u", "d")) % (raw if m[3] in ("ll", "I64") else raw & 0xFFFFFFFF)
        if m[4] == "c":
            return chr(raw & 0xFFFF)
        if m[4] == "s":
            return (flags + "s") % (a.wide(raw) if raw else "(null)")
        raise Unanswered(f"printing {m[0]}")
    text = re.sub(r"%([-+ 0#]*)([\d*]*(?:\.[\d*]+)?)(ll|I64|l|h)?(\w|%)", one, form)
    a.write(to, (text[:room].encode("utf-16-le") + bytes(2))[:2 * room])
    return len(text) if len(text) <= room else -1


def install(a):
    # Names of the channels a part answers to, for the editor and for saving: the game reads the answers themselves.
    a.answer("FCollisionResponse::UpdateArrayFromResponseContainer", lambda a: None)
    a.built_parts = BUILT_PARTS
    a.classes, a.class_names, a.subobject_classes = {}, {}, {}
    a.functions, a.no_code = {}, set()
    a.find_function = lambda kind, name: 0
    a.blueprint_class = lambda package: class_of(a, package)
    a.answer("UObject::FindFunctionChecked", _find_function(False))
    a.answer("UClass::FindFunctionByName", _find_function(True))
    a.answer("UObject::ProcessEvent", _event)
    a.process_event = a.original("UObject::ProcessEvent")
    a.answer("AActor::ProcessEvent", _event)
    a.answer_all(r"GetPrivateStaticClassBody<(\w+)>", _static_class)
    a.answer("UObjectBaseUtility::GetInterfaceAddress", _interface)
    a.answer("FPostConstructInitializeProperties::AssertIfSubobjectSetupIsNotAllowed", lambda a: None)
    a.answer_all(r"FPostConstructInitializeProperties::CreateDefaultSubobject<(\w+),(\w+)>", _subobject)
    a.answer_all(r"FPostConstructInitializeProperties::SetDefaultSubobjectClass<(\w+)>", _subobject_class)
    a.answer_all(r"ConstructorHelpersInternal::FindOrLoadObject<(\w+)>", _asset)
    a.answer_all(r"ConstructorHelpers::FObjectFinder<(UPackage)>::FObjectFinder<UPackage>", _finder)
    _allocator(a)
    _object_list(a)
    for rva, *_ in a.by_name["LoadStringCacheProperty"]:
        a._divert(rva, "LoadStringCacheProperty", _text)
    a.answer("FInternationalization::ForUseOnlyByLocMacroAndGraphNodeTextLiterals_CreateText", _no_text)
    a.handlers["KERNEL32!GetSystemTime"] = _new_year
    a.handlers["ole32!CoCreateGuid"] = _co_create_guid
    a.handlers["KERNEL32!IsDebuggerPresent"] = lambda a: 0
    # Collision profiles come from an ini file and decide nothing a number is made of.
    a.answer("FBodyInstance::LoadProfileData", lambda a: None)
    # Numbers every material shares: only drawing reads them.
    a.answer("UMaterialParameterCollectionInstance::SetScalarParameterValue", lambda a: 1)
    a.answer("UMaterialParameterCollectionInstance::SetVectorParameterValue", lambda a: 1)
    a.answer("?ToString@FName@@QEBAXAEAVFString@@@Z", _name_text(False))
    a.answer("?AppendString@FName@@QEBAXAEAVFString@@@Z", _name_text(True))
    a.answer("StaticConstructObject", _new_object)
    a.templates, a.sizeless = {}, set()
    for kind, field in (("UStaticMeshComponent", "StaticMesh"), ("USplineMeshComponent", "StaticMesh"), ("USkeletalMeshComponent", "SkeletalMesh"), ("UBillboardComponent", "Sprite"), ("UTextRenderComponent", "Font")):
        _bounds(a, kind, field)
    a.hear("USceneComponent::UpdateBounds", _measured, _unknown_size(a))
    a.answer("StaticDuplicateObject", _copy_of_template)
    a.answer("GetObjectsWithOuter", _objects_with_outer)
    a.answer("UStaticMeshComponent::OnRegister", _mesh_registers)
    a.mesh_registers = a.original("UStaticMeshComponent::OnRegister")

    def ticks(a):
        """What moves on by itself is on the level's list, which the game walks between scripts."""
        if a.get(a.arg(0), "FTickFunction", "bAllowTickOnDedicatedServer"):
            a.set(a.arg(0), "FTickFunction", "bRegistered", 1)
        return 0
    a.answer("FTickFunction::RegisterTickFunction", ticks)
    for change in ("AddTickFunction", "RemoveTickFunction"):
        a.answer(f"FTickTaskLevel::{change}", lambda a: 0)
    # The server was started, with none of the switches that ARK's own makers have.
    a.set_global("FCommandLine::bIsInitialized", b"\1")
    a.set_global("FCommandLine::CmdLine", bytes(2))
    for switch in SWITCHES_OFF:
        if a.rva(switch):
            a.set_global(switch, bytes(4))
    for name, size in EMPTY_AT_FIRST.items():
        a.set_global(name, bytes(size))
    a.set_global("FGenericPlatformTime::SecondsPerCycle", struct.pack("<d", 1e-7))

    def depends(a):
        """A material somebody cooked was there first: it is made from nothing a script makes."""
        return 0 if a.noted.get(a.arg(0), "").startswith("asset ") and a.arg(0) != a.arg(1) else GoOn(of_its_parent)
    a.answer("UMaterialInstance::IsDependent", depends)
    of_its_parent = a.original("UMaterialInstance::IsDependent")
    # What loads pictures and sounds as they come near: a server shows none, so whatever it is told it does nothing.
    a.handlers["the streaming of pictures"] = lambda a: 0
    still = a.alloc(8 * 64, note="the streaming manager's functions", keep=True)
    a.write(still, struct.pack("<Q", a._slot("the streaming of pictures")) * 64)
    streaming = a.alloc(0x100, note="the streaming manager", keep=True)
    a.write(streaming, struct.pack("<Q", still))
    a.set_global("StreamingManagerCollection", struct.pack("<Q", streaming))
    # The sky is drawn by a program of its own, which a server does not start.
    a.answer("ATrueSkySequenceActor::SetTime", lambda a: None)
    # A dedicated server has no loaded font pages; UFont::GetMaxCharHeight returns 1.0f when MaxCharHeight is empty.
    a.answer("UFont::GetMaxCharHeight", lambda a: 1.0)
    # The server is started without options here.
    a.answer("FCommandLine::Get", lambda a: a.empty_text)
    a.empty_text = a.alloc(2, note="no options", keep=True)
    # Undo and saving are the editor's.
    a.answer("UObject::Modify", lambda a: 0)
    a.answer("UObjectBaseUtility::MarkPackageDirty", lambda a: None)
    a.answer("FBodyInstance::SetCollisionProfileName", lambda a: None)
    a.answer_all(r"FCollisionResponse::(\w+Array|SetCollisionResponseContainer)", lambda m: lambda a: 1)
    a.answer("UCollisionProfile::Get", _profiles)
    a.answer_all(r"FPaths::(Game\w*Dir|EngineDir)", lambda m: _no_string)
    # A fresh server's folders are empty.
    a.answer_all(r"FFileHelper::LoadFileTo\w+", lambda m: lambda a: 0)
    a.answer("atexit", lambda a: 0)
    a.building, a.sealed = False, []
    a.assets, a.unreadable = {}, {}
    c = "MSVCR120"
    a.scalar_services = {}

    def scalar(name, types, handler):
        label = f"{c}!{name}"
        a.handlers[label] = handler
        a.scalar_services[label] = (types, handler)

    for n in ("sinf", "cosf", "tanf", "asinf", "acosf", "atanf", "sqrtf", "floorf", "expf", "logf", "log10f"):
        scalar(n, ("float",), _float(n))
    for n in ("powf", "atan2f", "fmodf"):
        scalar(n, ("float", "float"), _float(n, 2))
    for n in ("sin", "cos", "tan", "asin", "acos", "atan", "sqrt", "floor", "ceil", "exp", "log", "log10", "fabs"):
        scalar(n, ("double",), _double(n))
    for n in ("pow", "atan2", "fmod"):
        scalar(n, ("double", "double"), _double(n, 2))
    # The program never leaves the C locale, where only these letters have two cases.
    scalar("toupper", ("int",), lambda a: (a.arg(0) & 0xFFFFFFFF) - (32 if 97 <= a.arg(0) & 0xFFFFFFFF <= 122 else 0))
    scalar("tolower", ("int",), lambda a: (a.arg(0) & 0xFFFFFFFF) + (32 if 65 <= a.arg(0) & 0xFFFFFFFF <= 90 else 0))
    scalar("iswdigit", ("wchar_t",), lambda a: int(48 <= a.arg(0) & 0xFFFF <= 57))
    scalar("towupper", ("wchar_t",), lambda a: (a.arg(0) & 0xFFFF) - (32 if 97 <= a.arg(0) & 0xFFFF <= 122 else 0))
    scalar("towlower", ("wchar_t",), lambda a: (a.arg(0) & 0xFFFF) + (32 if 65 <= a.arg(0) & 0xFFFF <= 90 else 0))
    a.handlers[f"{c}!_wtoi"] = lambda a: _whole(a.wide(a.arg(0)), 10, 31)
    a.handlers[f"{c}!_wtof"] = lambda a: Double(float((re.match(r"\s*([+-]?(?:\d+\.?\d*|\.\d+)(?:[eE][+-]?\d+)?)", a.wide(a.arg(0))) or [0, 0])[1]))
    a.handlers[f"{c}!free"] = lambda a: None
    # Who listens to a program's own notes, and how long something took: nobody here asks for either.
    a.handlers["KERNEL32!OutputDebugStringW"] = lambda a: None
    a.handlers["KERNEL32!QueryPerformanceCounter"] = performance_counter
    a.handlers[f"{c}!_wcstoi64"] = lambda a: _whole_and_rest(a, 63)
    a.handlers[f"{c}!_wcstoui64"] = lambda a: _whole_and_rest(a, 64)
    a.handlers[f"{c}!wcsstr"] = lambda a: a.arg(0) + 2 * at if (at := a.wide(a.arg(0)).find(a.wide(a.arg(1)))) >= 0 else 0
    a.handlers[f"{c}!_wcsnicmp"] = _wcsnicmp
    a.handlers[f"{c}!memcpy"] = a.handlers[f"{c}!memmove"] = _memcpy
    a.handlers[f"{c}!strncpy"] = _strncpy
    a.handlers[f"{c}!wcsncpy"] = _wcsncpy
    a.handlers[f"{c}!strlen"] = lambda a: len(a.text(a.arg(0)))
    a.handlers[f"{c}!wcslen"] = lambda a: len(a.wide(a.arg(0)))
    a.handlers[f"{c}!memset"] = _memset
    a.handlers[f"{c}!_vsnwprintf"] = _printf
    a.handlers[f"{c}!memcmp"] = _memcmp
    a.handlers[f"{c}!rand"] = _dice
    scalar("_isnan", ("double",), lambda a: int(math.isnan(a.darg(0))))
    scalar("_finite", ("double",), lambda a: int(math.isfinite(a.darg(0))))
    a.handlers["KERNEL32!GetCurrentThreadId"] = lambda a: 1
    # What the one thread keeps for itself. What is kept there may be gone with a question: whoever starts one empties it.
    a.kept_by_thread, a.thread_slots = {}, itertools.count(1)
    a.handlers["KERNEL32!TlsAlloc"] = lambda a: next(a.thread_slots)
    a.handlers["KERNEL32!TlsGetValue"] = lambda a: a.kept_by_thread.get(a.arg(0) & 0xFFFFFFFF, 0)
    a.handlers["KERNEL32!TlsSetValue"] = lambda a: a.kept_by_thread.update({a.arg(0) & 0xFFFFFFFF: a.arg(1)}) or 1
    scalar("iswspace", ("wchar_t",), lambda a: int(chr(a.arg(0) & 0xFFFF) in " \t\n\v\f\r"))
    # Everything here runs on the game's own thread, as in a server.
    a.set_global("GGameThreadId", struct.pack("<I", 1))
    a.set_global("GIsGameThreadIdInitialized", b"\1")
    a.initialized_locks = set()
    a.handlers["KERNEL32!InitializeCriticalSection"] = lambda a: a.initialized_locks.add(a.arg(0))
    a.handlers["KERNEL32!InitializeCriticalSectionAndSpinCount"] = lambda a: a.initialized_locks.add(a.arg(0)) or 1
    a.handlers["KERNEL32!DeleteCriticalSection"] = lambda a: a.initialized_locks.discard(a.arg(0))
    for n in ("SetCriticalSectionSpinCount", "EnterCriticalSection", "LeaveCriticalSection"):
        a.handlers[f"KERNEL32!{n}"] = lambda a: None
    a.handlers["KERNEL32!TryEnterCriticalSection"] = lambda a: 1
    a.handlers[f"{c}!_onexit"] = lambda a: a.arg(0)
    a.answer("FMemory::Malloc", _malloc)
    a.answer("FMemory::Realloc", _realloc)
    a.answer("FMemory::Free", lambda a: None)
    a.answer("FName::InitInternal_FindOrAddNameEntry<wchar_t>", _name(True))
    a.answer("FName::InitInternal_FindOrAddNameEntry<char>", _name(False))
    a.write(BASE + NAMES_READY, b"\1")
    a.write(BASE + PROFILES_READY, b"\1")
    a.parts = a.alloc(8 * 512, note="an engine part's functions")
    a.write(a.parts, struct.pack("<Q", a._slot("a virtual function of an engine part")) * 512)
    a.handlers["a virtual function of an engine part"] = _part_function
    a.set(class_of(a, "UCollisionProfile"), "UClass", "ClassDefaultObject", _profiles(a))
    a.set(class_of(a, "UPhysicsSettings"), "UClass", "ClassDefaultObject", construct(a, "UPhysicsSettings"))
