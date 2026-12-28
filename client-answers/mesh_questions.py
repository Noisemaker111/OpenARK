"""Asks ARK's own client what it reads from every mesh of the game: its levels, sections, size and links from the free server's
copy (`tools/mesh-files.sh`), and its points and triangles from the player's copies there are, packed in the Island's maps.

ARK's own `Serialize` runs as it is, on an archive that hands it the file's bytes."""
import mmap
import multiprocessing
import re
import struct
import zlib
from array import array
from concurrent.futures import ProcessPoolExecutor
from pathlib import Path

from ask import family

FILES = Path.home() / ".cache/openark/meshes"
# The maps as players have them (`tools/world-files.sh --whole`): those of the Island hold a copy of each mesh they place.
MAPS = Path("/var/tmp/openark-client-box/bundle/files")
LIST = Path(__file__).parent.parent / "ark-client-list/stock.tsv"
# The machine is shared: two at a time.
WORKERS = 2
STATIC, SHAPE = "UStaticMesh::Serialize", "FStaticMeshLODResources::Serialize"
# A sum over many numbers is written in two halves, which a float holds whole.
halved = lambda names: " ".join(f"{n}.high {n}.low" if n.endswith(".all") or n == "guid" else n for n in names.split()).split()
STATIC_SAYS = halved("""lods sections sections.all deviations.all body_setup nav_collision guid sockets sockets.all fields fields.all
bounds.x bounds.y bounds.z bounds.width bounds.depth bounds.height bounds.radius shares_lighting simplified factors.all factor screens.all wind left""")
SHAPE_SAYS = halved("vertices positions.all tangents.all uv_sets uvs.all coloured colours.all corners corners.all")
# What a tag of these types says behind its size.
LONGER = {"BoolProperty": 1, "ByteProperty": 8, "StructProperty": 8, "ArrayProperty": 8}


def small(name):
    """As ARK compares names: only the Latin letters lose their capitals."""
    return "".join(c.lower() if c.isascii() else c for c in name)


def file_of(package):
    return FILES / (re.sub("^/engine/", "engine/content/", re.sub("^/game/", "shootergame/content/", small(package))) + ".uasset")


class Package:
    """The tables at the head of a cooked file."""

    def __init__(self, data):
        self.data = data
        i32 = lambda at: struct.unpack_from("<i", data, at)[0]
        if data[:4] != b"\xc1\x83\x2a\x9e" or i32(4) != -4 and not -7 <= i32(4) <= -2:
            raise ValueError("not a package")
        at = 8 + 4 * (i32(4) != -4)
        self.version, self.licensee = struct.unpack_from("<ii", data, at)
        at += 8
        count = i32(at)
        at += 4
        for _ in range(count):
            at += 8 if i32(4) == -2 else 20
            if -5 <= i32(4) <= -3:
                at += 4 + i32(at)
        at += 4
        n = i32(at)
        at += 4 + (n if n >= 0 else -2 * n) + 4
        names, names_at, exports, exports_at, imports, imports_at, depends = struct.unpack_from("<7i", data, at)
        self.names, at = [], names_at
        for _ in range(names):
            n = i32(at)
            at += 4
            self.names.append(data[at:at + n - 1].decode("latin-1") if n >= 0 else data[at:at - 2 * n - 2].decode("utf-16-le"))
            at += n if n >= 0 else -2 * n
        self.imports = []
        for k in range(imports):
            _, _, _, _, outer, name, number = struct.unpack_from("<7i", data, imports_at + 28 * k)
            self.imports.append((self.name(name, number), outer))
        size = (depends - exports_at) // exports
        self.exports = []
        for k in range(exports):
            kind, _, outer, name, number, flags = struct.unpack_from("<5iI", data, exports_at + size * k)
            length, start = struct.unpack_from("<qq" if size >= 76 else "<ii", data, exports_at + size * k + 24)
            self.exports.append((self.imports[-kind - 1][0] if kind < 0 else "", outer, self.name(name, number), flags, start, length))

    def name(self, index, number):
        return self.names[index] + (f"_{number - 1}" if number else "")

    def top(self, link):
        """The package an object lies in, by the link to what holds it."""
        name = ""
        while link:
            name, link = (self.exports[link - 1][2], self.exports[link - 1][1]) if link > 0 else self.imports[-link - 1]
        return name.lower()

    def native(self, export):
        """Where what the class itself writes begins, behind the object's tagged values: `UObject::Serialize` ends there."""
        _, _, _, flags, at, _ = export
        while True:
            name = self.name(*struct.unpack_from("<ii", self.data, at))
            at += 8
            if name == "None":
                break
            kind = self.name(*struct.unpack_from("<ii", self.data, at))
            at += 16 + struct.unpack_from("<i", self.data, at + 8)[0] + LONGER.get(kind, 0)
        if not flags & 0x10:
            at += 20 if struct.unpack_from("<I", self.data, at)[0] else 4
        return at


class Archive:
    """An archive of ARK's that reads a file: `Serialize` gives the next bytes, and a link to an object is its number there."""

    def __init__(self, a):
        self.a, self.data, self.at, self.start, self.end = a, b"", 0, 0, 0
        a.archive = self
        table = a.alloc(0x180, note="the archive's functions", zero=False, keep=True)
        for at in range(0, 0x180, 8):
            a.write(table + at, struct.pack("<Q", a._slot(f"FArchive+{at:#x}")))
        a.handlers["FArchive+0x20"] = self.link
        a.handlers["FArchive+0x30"] = self.next
        # `CountBytes`: only an archive that measures memory does anything with it.
        a.handlers["FArchive+0x58"] = lambda a: None
        a.handlers["FArchive+0x70"] = lambda a: self.at
        self.obj = a.alloc(a.layouts.size("FArchive"), "FArchive", keep=True)
        a.write(self.obj, struct.pack("<Q", table))
        a.set(self.obj, "FArchive", "ArIsLoading", 1)
        a.set(self.obj, "FArchive", "ArIsPersistent", 1)

    def open(self, package, at, end):
        self.data, self.at, self.start, self.end = package.data, at, at, end
        self.a.set(self.obj, "FArchive", "ArUE4Ver", package.version)
        self.a.set(self.obj, "FArchive", "ArLicenseeUE4Ver", package.licensee)

    def begin(self):
        self.at = self.start

    def take(self, size):
        from ark_image import Unanswered
        if not 0 <= size <= self.end - self.at:
            raise Unanswered(f"ARK reads {size} bytes where {self.end - self.at} are left")
        self.at += size
        return self.data[self.at - size:self.at]

    def next(self, a):
        size = a.arg(2)
        size -= (size >> 63) << 64
        if size:
            a.write(a.arg(1), self.take(size))

    def link(self, a):
        a.write(a.arg(1), struct.pack("<q", struct.unpack("<i", self.take(4))[0]))
        return self.obj


def prepare(a):
    from engine_calls import construct
    # The first thing a class's reader does. The emulator starts a call over when it meets a global that was not made yet: so does the file.
    a.answer("UObject::Serialize", lambda a: a.archive.begin())
    # Half a million times the same call for one number each.
    a.answer_all(r"TArrayPrivateFriend::Serialize<FFloat16,TSizedDefaultAllocator<32>_?\s?>", lambda m: halves)
    for name in ("GIsSuperDetailMode", "GPreferMemory", "GIsServer", "GInteriorLightingMode"):
        try:
            a.set_global(name, b"\0")
        except KeyError:
            pass
    # Each switch is copied before the file's own value takes its place, and nobody has set it yet: here the memory starts as zeros.
    a.handlers["GMalloc->Malloc"] = lambda a: a.alloc(max(a.arg(1), 1), note="memory ARK allocated")
    a.answer("FMemory::Malloc", lambda a: a.alloc(max(a.arg(0), 1), note="memory ARK allocated"))
    a.set_global("GMaxRHIFeatureLevel", struct.pack("<i", 3))
    return Archive(a), construct


def halves(a):
    count, = struct.unpack("<i", a.archive.take(4))
    data = a.archive.take(2 * count)
    at = a.alloc(max(16, len(data)))
    a.write(at, data)
    a.write(a.arg(1), struct.pack("<Qii", at, count, count))
    return a.arg(0)


def crc(*parts):
    total = 0
    for p in parts:
        total = zlib.crc32(p, total)
    return total >> 16, total & 0xFFFF


def flat(values):
    """Those numbers, with the halves of each sum among them."""
    return [x for v in values for x in (v if isinstance(v, tuple) else (v,))]


def words(*values):
    return struct.pack(f"<{len(values)}i", *values)


def static_says(a, mesh):
    """What ARK holds of a mesh once it has read it."""
    L = a.layouts
    data = a.u64(mesh + L.field("UStaticMesh", "RenderData")[0])
    at = lambda obj, kind, name: obj + L.field(kind, name)[0]
    listed = lambda place: (a.u64(place), a.i32(place + 8))
    levels, count = listed(at(data, "FStaticMeshRenderData", "LODResources"))
    sections, deviations, fields, many, fielded = [], [], [], 0, 0
    for k in range(count):
        lod = a.u64(levels + 8 * k)
        first, n = listed(at(lod, "FStaticMeshLODResources", "Sections"))
        many += n
        sections.append(words(n))
        for s in range(n):
            place = first + s * L.size("FStaticMeshSection")
            sections.append(a.read(place, 20) + words(a.read(place + 20, 1)[0], a.read(place + 21, 1)[0]))
        deviations.append(a.read(at(lod, "FStaticMeshLODResources", "MaxDeviation"), 4))
        field = a.u64(at(lod, "FStaticMeshLODResources", "DistanceFieldData"))
        fields.append(words(int(field != 0)))
        if field:
            fielded += 1
            kind = "FDistanceFieldVolumeData"
            volume, n = listed(at(field, kind, "DistanceFieldVolume"))
            fields += [words(n), a.read(volume, 2 * n), a.read(at(field, kind, "Size"), 12), a.read(at(field, kind, "LocalBoundingBox"), 25)]
            fields.append(words(*(a.read(at(field, kind, f), 1)[0] for f in ("bMeshWasClosed", "bBuiltAsIfTwoSided", "bMeshWasPlane"))))
    sockets, n_sockets = listed(at(mesh, "UStaticMesh", "Sockets"))
    link = lambda place: a.i32(place)
    kind = "FStaticMeshRenderData"
    return flat([count, many, crc(*sections), crc(*deviations), link(at(mesh, "UStaticMesh", "BodySetup")), link(at(mesh, "UStaticMesh", "NavCollision")),
            crc(a.read(at(mesh, "UStaticMesh", "LightingGuid"), 16)), n_sockets, crc(*(a.read(sockets + 8 * k, 4) for k in range(n_sockets))), fielded, crc(*fields),
            *struct.unpack("<7f", a.read(at(data, kind, "Bounds"), 28)), a.read(at(data, kind, "bLODsShareStaticLighting"), 1)[0],
            a.read(at(data, kind, "bReducedBySimplygon"), 1)[0], crc(a.read(at(data, kind, "StreamingTextureFactors"), 32)),
            a.f32(at(data, kind, "MaxStreamingTextureFactor")), crc(a.read(at(data, kind, "ScreenSize"), 40)),
            int(a.u64(at(mesh, "UStaticMesh", "SpeedTreeWind")) != 0), a.archive.end - a.archive.at])


def static_shape(a, mesh):
    """The points and triangles of every level, as ARK keeps them for the graphics card."""
    L = a.layouts
    at = lambda obj, kind, *names: obj + sum(L.field(k, n)[0] for k, n in zip((kind, *names[1::2]), names[::2]))
    levels = a.u64(mesh + L.field("UStaticMesh", "RenderData")[0]) + L.field("FStaticMeshRenderData", "LODResources")[0]
    counts = [0, 0, 0, 0]
    positions, tangents, uvs, colours, corners = [], [], [], [], []
    for k in range(a.i32(levels + 8)):
        lod = a.u64(a.u64(levels) + 8 * k)
        points, worn, coloured, index = (at(lod, "FStaticMeshLODResources", n) for n in ("PositionVertexBuffer", "VertexBuffer", "ColorVertexBuffer", "IndexBuffer"))
        n = a.u32(at(points, "FPositionVertexBuffer", "NumVertices"))
        counts[0] += n
        positions += [words(n), a.read(a.u64(at(points, "FPositionVertexBuffer", "Data")), 12 * n)]
        kind = "FStaticMeshVertexBuffer"
        n, stride, sets = (a.u32(at(worn, kind, f)) for f in ("NumVertices", "Stride", "NumTexCoords"))
        counts[1] += sets
        data = a.read(a.u64(at(worn, kind, "Data")), n * stride)
        tangents.append(b"".join(data[i:i + 8] for i in range(0, n * stride, stride)))
        uvs += [words(sets, a.read(at(worn, kind, "bUseFullPrecisionUVs"), 1)[0]), *(data[i + 8:i + stride] for i in range(0, n * stride, stride))]
        n = a.u32(at(coloured, "FColorVertexBuffer", "NumVertices"))
        counts[2] += n
        colours += [words(n), a.read(a.u64(at(coloured, "FColorVertexBuffer", "Data")), 4 * n) if n else b""]
        # A table of functions, then the bytes.
        kept = at(index, "FRawStaticIndexBuffer", "IndexStorage") + 8
        held = array("I" if a.read(at(index, "FRawStaticIndexBuffer", "b32Bit"), 1)[0] else "H", a.read(a.u64(kept), a.i32(kept + 8)))
        counts[3] += len(held)
        corners += [words(len(held)), array("I", held).tobytes()]
    return flat([counts[0], crc(*positions), crc(*tangents), counts[1], crc(*uvs), counts[2], crc(*colours), counts[3], crc(*corners)])


def read_static(a, archive, construct, package, export, shape):
    mesh = construct(a, "UStaticMesh")
    archive.open(package, package.native(export), export[4] + export[5])
    a.call(STATIC, mesh, archive.obj)
    return static_says(a, mesh) + (static_shape(a, mesh) if shape else [])


def packed(packages):
    """Of each mesh a player's copy of which is packed in a map: which map, and which of its objects."""
    wanted, found = {p.lower(): p for p in packages}, {}
    for file in sorted(MAPS.rglob("*.umap")):
        with open(file, "rb") as f:
            package = Package(mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ))
        for k, (kind, outer, *_) in enumerate(package.exports):
            if kind == "StaticMesh":
                top = package.top(outer)
                if top in wanted:
                    found.setdefault(wanted[top], (str(file.relative_to(MAPS)), k))
    return found


def share(asked, part):
    """One processor's part of what is asked: a mesh from its own file, or as `(map, object)`."""
    from ark_image import Ark, Unanswered
    a = Ark()
    archive, construct = prepare(a)
    reached = {f: a.watch(f) for f in (STATIC, SHAPE)}
    out, maps = [], {}
    for package, place in asked[part::WORKERS]:
        mark = a.mark()
        try:
            if place:
                if place[0] not in maps:
                    with open(MAPS / place[0], "rb") as f:
                        maps[place[0]] = Package(mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ))
                read = maps[place[0]]
                export = read.exports[place[1]]
            else:
                read = Package(file_of(package).read_bytes())
                export = next(e for e in read.exports if e[0] == "StaticMesh")
            out.append((package, place, read_static(a, archive, construct, read, export, bool(place)), ""))
        except Unanswered as e:
            out.append((package, place, [], str(e).split(" < ")[0]))
        a.release(mark)
    return out, {f: sorted(r[0]) for f, r in reached.items()}


@family("meshes")
def meshes(a, sheet):
    if not FILES.exists():
        raise SystemExit("bash tools/mesh-files.sh fetches the meshes first")
    if not MAPS.exists():
        raise SystemExit("bash tools/world-files.sh --whole fetches the maps first")
    # Not those the list leaves out, which nothing in the game leads to.
    packages = sorted(m[1] for m in re.finditer(r"^mesh\t(/\S+) \(StaticMesh\b[^)]*\)\t\t", LIST.read_text(), re.M))
    asked = [(p, None) for p in packages] + sorted(packed(packages).items())
    sheet.function(STATIC, "copy", " ".join(STATIC_SAYS))
    sheet.function(SHAPE, "copy", " ".join(STATIC_SAYS + SHAPE_SAYS))
    with ProcessPoolExecutor(WORKERS, multiprocessing.get_context("fork")) as pool:
        for out, reached in pool.map(share, [asked] * WORKERS, range(WORKERS)):
            for f, places in reached.items():
                sheet.heads[f][2][0].update(places)
            for package, place, numbers, why in out:
                name, subject = (SHAPE, f"{package}@{place[0]}#{place[1]}") if place else (STATIC, package)
                if why:
                    sheet.missed.append(f"%! {subject}\t{why}")
                else:
                    sheet.add(name, subject, (0,), numbers)
                    sheet.proves(name, subject, [package])
    sheet.lines.sort()
    sheet.proofs.sort()
