"""Asks ARK's own client what it reads from every skinned and every breakable mesh whose player's file is here: its size, slots, bones, and of
each level the sections, bone lists, points, weights, texture places, colours and corners.

ARK's own `USkeletalMesh::Serialize` runs as it is (a breakable mesh begins with it), on an archive that hands it the file's bytes. The free
server's copies lack every level's points, so only a player's file can be asked: the same places as the static meshes (`mesh_questions.py`)."""
import struct
from array import array

from ark_image import HEAP
from ask import family
from mesh_questions import COPY, MAPS, ask_all, crc, flat, halved, listed, packed, words

SKINNED = "USkeletalMesh::Serialize"
SAYS = halved("""bounds.x bounds.y bounds.z bounds.width bounds.depth bounds.height bounds.radius slots slots.all bones bones.all rest.all
levels sections sections.all lists lists.all chunks chunks.all points positions.all tangents.all weights.all uv_sets uvs.all coloured colours.all
corners corners.all origins.all cloth cloth.all factors factors.all left""")


def skinned_says(a, mesh, package):
    """What ARK holds of a skinned mesh once it has read it."""
    L = a.layouts
    at = lambda obj, kind, *names: obj + sum(L.field(k, n)[0] for k, n in zip((kind, *names[1::2]), names[::2]))
    several = lambda place: (a.u64(place), a.i32(place + 8))

    def held(place, size):
        first, n = several(place)
        return n, a.read(first, n * size) if n else b""
    slots, n_slots = several(at(mesh, "USkeletalMesh", "Materials"))
    size = L.size("FSkeletalMaterial")
    slot_words = [words(a.i32(slots + size * k), a.read(slots + size * k + 8, 1)[0]) for k in range(n_slots)]
    skeleton = at(mesh, "USkeletalMesh", "RefSkeleton")
    bones, n_bones = several(at(skeleton, "FReferenceSkeleton", "RefBoneInfo"))
    named = []
    for k in range(n_bones):
        name, number, parent = struct.unpack("<3i", a.read(bones + 12 * k, 12))
        named += [package.name(name, number).encode() + b"\0", words(parent)]
    poses, n_poses = several(at(skeleton, "FReferenceSkeleton", "RefBonePose"))
    turns = []
    for k in range(n_poses):
        # A transform keeps four numbers to a row; the fourth of a place and of a size is nobody's.
        row = a.read(poses + 48 * k, 48)
        turns += [row[:28], row[32:44]]
    levels, n_levels = several(at(a.u64(at(mesh, "USkeletalMesh", "ImportedResource")), "FSkeletalMeshResource", "LODModels"))
    count = dict.fromkeys(("sections", "lists", "chunks", "points", "uv_sets", "coloured", "corners", "cloth"), 0)
    parts = {k: [] for k in ("sections", "lists", "chunks", "positions", "tangents", "weights", "uvs", "colours", "corners", "origins", "cloth")}
    for k in range(n_levels):
        lod = a.u64(levels + 8 * k)
        of = lambda *names: at(lod, "FStaticLODModel", *names)
        first, n = several(of("Sections"))
        count["sections"] += n
        parts["sections"].append(words(n))
        for s in range(n):
            place = first + s * L.size("FSkelMeshSection")
            parts["sections"] += [a.read(place, 13), a.read(place + 14, 1), a.read(place + 16, 2)]
        for name in ("ActiveBoneIndices", "RequiredBones"):
            n, data = held(of(name), 2)
            count["lists"] += n
            parts["lists"] += [words(n), data]
        first, n = several(of("Chunks"))
        count["chunks"] += n
        parts["chunks"].append(words(n))
        for c in range(n):
            place = first + c * L.size("FSkelMeshChunk")
            parts["chunks"].append(a.read(place, 4))
            for name, size in (("BoneMap", 2), ("ApexClothMappingData", 64), ("PhysicalMeshVertices", 12), ("PhysicalMeshNormals", 12)):
                n, data = held(at(place, "FSkelMeshChunk", name), size)
                if name == "ApexClothMappingData":
                    # Its last eight bytes only fill the place.
                    data = b"".join(data[i:i + 56] for i in range(0, len(data), 64))
                parts["chunks"] += [words(n), data]
            parts["chunks"].append(a.read(at(place, "FSkelMeshChunk", "NumRigidVertices"), 16))
        kind = "FSkeletalMeshVertexBuffer"
        gpu = of("VertexBufferGPUSkin")
        n, stride, sets = (a.u32(at(gpu, kind, f)) for f in ("NumVertices", "Stride", "NumTexCoords"))
        full, more = (a.read(at(gpu, kind, f), 1)[0] for f in ("bUseFullPrecisionUVs", "bExtraBoneInfluences"))
        data = a.read(a.u64(at(gpu, kind, "Data")), n * stride) if n else b""
        weights = 16 if more else 8
        rows = range(0, n * stride, stride or 1)
        count["points"] += n
        count["uv_sets"] += sets
        parts["tangents"].append(b"".join(data[i:i + 8] for i in rows))
        parts["weights"] += [words(more), b"".join(data[i + 8:i + 8 + weights] for i in rows)]
        parts["positions"] += [words(n), b"".join(data[i + 8 + weights:i + 20 + weights] for i in rows), a.read(at(gpu, kind, "MeshOrigin"), 24)]
        parts["uvs"] += [words(sets, full), b"".join(data[i + 20 + weights:i + stride] for i in rows)]
        for name, kind, size, sums in (("ColorVertexBuffer", "FSkeletalMeshVertexColorBuffer", 4, "colours"), ("APEXClothVertexBuffer", "FSkeletalMeshVertexAPEXClothBuffer", 64, "cloth")):
            n = a.u32(at(of(name), kind, "NumVertices"))
            count["coloured" if sums == "colours" else "cloth"] += n
            data = a.read(a.u64(at(of(name), kind, "Data")), size * n) if n else b""
            parts[sums] += [words(n), data]
        index = of("MultiSizeIndexContainer")
        wide = a.read(index, 1)[0] == 4
        # The buffer behind the container keeps a table of functions and what the graphics card needs before its list.
        corners = array("I" if wide else "H", index_bytes(a, a.u64(index + 8), wide))
        count["corners"] += len(corners)
        parts["corners"] += [words(len(corners)), array("I", corners).tobytes()]
        n, data = held(of("MeshToImportVertexMap"), 4)
        parts["origins"] += [words(n), data, a.read(of("MaxImportVertex"), 4), a.read(of("Size"), 12)]
    n_factors, factors = held(at(mesh, "USkeletalMesh", "CachedStreamingTextureFactors"), 4)
    c, p = count, {k: crc(*v) for k, v in parts.items()}
    return flat([*struct.unpack("<7f", a.read(at(mesh, "USkeletalMesh", "Bounds"), 28)), n_slots, crc(*slot_words), n_bones, crc(*named), crc(*turns),
                 n_levels, c["sections"], p["sections"], c["lists"], p["lists"], c["chunks"], p["chunks"], c["points"], p["positions"], p["tangents"], p["weights"],
                 c["uv_sets"], p["uvs"], c["coloured"], p["colours"], c["corners"], p["corners"], p["origins"], c["cloth"], p["cloth"], n_factors, crc(factors),
                 a.archive.end - a.archive.at])


def index_bytes(a, buffer, wide):
    """The numbers of an index buffer: its list has a table of functions before its place and its count."""
    kind = f"FRawStaticIndexBuffer16or32<unsigned {'int' if wide else 'short'}>"
    place = buffer + a.layouts.field(kind, "Indices")[0] + 8
    n = a.i32(place + 8)
    return a.read(a.u64(place), n * (4 if wide else 2)) if n else b""


def name_there(a):
    """A name is its number in the file's own table."""
    a.write(a.arg(1), a.archive.take(8))
    return a.archive.obj


def grown(a):
    """A list that grows starts as zeros too: the constructor of a section sets one bit of a byte by reading the byte."""
    for name, slot in (("GMalloc->Realloc", 1), ("FMemory::Realloc", 0)):
        def handler(a, slot=slot, real=a.handlers[name]):
            size, place = a.arg(slot + 1), real(a)
            if place and size:
                a.filled[place - HEAP:place - HEAP + size] = b"\1" * size
            return place
        a.handlers[name] = handler


def read_skinned(a, archive, construct, package, export):
    if a.handlers.get("FArchive+0x28") is not name_there:
        a.handlers["FArchive+0x28"] = name_there
        grown(a)
    mesh = construct(a, "USkeletalMesh")
    # Whether anybody asked for freeing the buffers once the card has them: nobody did.
    a.write(0x144C15A00, struct.pack("<I", 1))
    tags = {}
    archive.open(package, package.native(export, tags), export[4] + export[5])
    # What ARK took from the tagged values before: whether the points are coloured.
    a.set(mesh, "USkeletalMesh", "bHasVertexColors", int("bHasVertexColors" in tags and package.data[tags["bHasVertexColors"] - 1] != 0))
    if "ClothingAssets" in tags and struct.unpack_from("<i", package.data, tags["ClothingAssets"])[0]:
        from ark_image import Unanswered
        raise Unanswered("its cloth is read by NVIDIA's library")
    a.call(SKINNED, mesh, archive.obj)
    return skinned_says(a, mesh, package)


@family("skinned_meshes")
def skinned_meshes(a, sheet):
    files = sorted(f"player:{f.relative_to(COPY)}" for f in COPY.rglob("*") if f.suffix.lower() in (".uasset", ".umap"))
    files += sorted(str(f.relative_to(MAPS)) for f in MAPS.rglob("*.umap"))
    if not files:
        raise SystemExit("bash tools/player-files.sh fetches the player's copy first")
    sheet.function(SKINNED, "copy", " ".join(SAYS))
    kinds = ("SkeletalMesh", "DestructibleMesh")
    asked = sorted(packed([p for k in kinds for p in listed(k)], files, kinds).items())
    ask_all(sheet, asked, SKINNED, read_skinned, (SKINNED,))
