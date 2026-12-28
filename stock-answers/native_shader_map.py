"""Construct the global shader map from the client's private cache using ARK's own loader."""
from pathlib import Path
import struct

from ark_image import BASE, Unanswered
from engine_calls import name_bytes
from stock_archive import Archive, clear_allocations


class ShaderArchive(Archive):
    def __init__(self, a, data):
        super().__init__(a)
        if data[:4] != b"BMSG":
            raise Unanswered("invalid global shader cache header")
        self.data, self.start, self.end = data, 4, len(data)
        a.set(self.obj, "FArchive", "ArUE4Ver", a.u32(BASE + a.rva("GPackageFileUE4Version")))
        a.handlers["FArchive+0x28"] = self.name
        a.handlers["FArchive+0x88"] = self.seek

    def name(self, a):
        n, = struct.unpack("<i", self.take(4))
        text = self.take(abs(n)*(2 if n < 0 else 1)).decode("utf-16-le" if n < 0 else "ascii")
        a.write(a.arg(1), name_bytes(a, text.rstrip("\0") or "None"))
        return self.obj

    def seek(self, a):
        to = a.arg(1)
        if not self.start <= to <= self.end:
            raise Unanswered("seek outside global shader cache")
        self.at = to


def member(a, root, kind, *path):
    """Address and PDB type of a field nested inside another structure."""
    for name in path:
        offset, _, _, _, decl = a.layouts.field(kind, name)
        root += offset
        kind = decl.removesuffix(name).strip()
    return root, kind


class GlobalShaders:
    kind = "TShaderMap<FGlobalShaderType>"
    cache = Path.home() / ".cache/openark/globalshadercache-pcd3d_sm5.bin"

    def __init__(self, a):
        if not self.cache.is_file():
            raise Unanswered("missing private cache " + self.cache.name)
        archive = ShaderArchive(a, self.cache.read_bytes())
        # Initial registration precedes serialization history. A global shader
        # archive has no current material. The cache itself names the platform.
        a.set_global("FShaderType::bInitializedSerializationHistory", bytes(1))
        a.set_global("GCurrentFMaterialSerialize", bytes(8))
        platform = a.layouts.enum("EShaderPlatform")["SP_PCD3D_SM5"]
        a.set_global("GMaxRHIShaderPlatform", struct.pack("<I", platform))
        initializers = set()
        for name, places in a.by_name.items():
            if name.endswith("::StaticType"):
                for r, _, k, mangled in places:
                    if k == "data" and "FGlobalShaderType@@" in mangled:
                        initializers.update(a.initialisers.get(BASE+r, ()))
        for r in sorted(initializers - a.initialised):
            if "StaticType" in a.name_of(BASE+r):
                a.call(BASE+r)
                a.initialised.add(r)
        self.obj = a.alloc(a.layouts.size(self.kind), self.kind)
        # As in the mesh loader, storage for bitfields is clear before the
        # deserializer writes individual bits. Scope this to loading the cache.
        malloc = clear_allocations(a)
        try:
            a.call(self.kind+"::SerializeInline", self.obj, archive.obj, 0, 0, rewind=archive.begin)
        finally:
            a.handlers.update(malloc)
        if archive.at != archive.end:
            raise Unanswered("unconsumed global shader records")
        self.index(a)

    def index(self, a):
        """Identify only live map entries. The reader may skip unavailable types."""
        pairs, kind = member(a, self.obj, self.kind, "Shaders", "Pairs")
        slots, array = member(a, pairs, kind, "Elements", "Data")
        count = a.get(slots, array, "ArrayNum")
        if not count or a.get(*member(a, pairs, kind, "Elements"), "NumFreeIndices"):
            raise Unanswered("empty or sparse global shader map")
        first = a.u64(member(a, slots, array, "AllocatorInstance", "Data")[0])
        hashes = a.u64(member(a, pairs, kind, "Hash", "SecondaryData")[0])
        element = "TSetElement<TPair<FShaderType *,TRefCountPtr<FShader> > >"
        stride = a.layouts.size(element)
        self.ranges = [(self.obj, a.layouts.size(self.kind)), (first, count*stride),
                       (hashes, a.get(pairs, kind, "HashSize")*a.layouts.size("FSetElementId"))]
        self.names, self.canaries = {}, set()
        offset, size, *_ = a.layouts.field("FShader", "Canary")
        for i in range(count):
            pair, pair_type = member(a, first+i*stride, element, "Value")
            key = a.get(pair, pair_type, "Key")
            shader = a.u64(member(a, pair, pair_type, "Value", "Reference")[0])
            if not shader or a.get(shader, "FShader", "Type") != key:
                raise Unanswered("shader type disagrees with its map key")
            self.names[shader] = a.wide(a.get(key, "FShaderType", "Name"))
            self.canaries.add((shader+offset, size))

    def contains(self, address, size):
        return (address, size) in self.canaries or any(p <= address and address+size <= p+n for p, n in self.ranges)
