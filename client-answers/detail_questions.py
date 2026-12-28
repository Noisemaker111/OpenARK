"""How finely ARK draws the world: what its functions are asked about levels of detail."""
import math
import struct

from ark_image import BASE
from ask import array, family, floats

# Meshes of The Island: how large each is (cm), and how much of the screen it covers when it goes to its next level of detail.
MESHES = [
    ("SM_Pinecone02_Clutter", 6.760766, (1.0, 0.0049594627)),
    ("SM_SeaShell01", 32.0668, (1.0, 0.01102256)),
    ("MGrass_01_Snow_SM", 111.8246, (1.0, 0.025)),
    ("Ruins_ValleyVineCornerInt", 190.4988, (1.0, 0.016401216)),
    ("SM_MediumRock_02_Moss-NoWetness", 250.3513, (1.0, 0.25)),
    ("Ruins_RubblePileB", 345.8239, (1.0, 0.013826813)),
    ("Cave_6_LandscapeStaticMesh_Entrance", 816.8658, (1.0, 0.18742721)),
    ("SM_CaveRock_05", 1645.999, (1.0, 0.042742196)),
    ("SM_FrozenCorpse01", 79.34337, (1.0, 0.069585964, 0.026028704)),
    ("oilRock_Interior_sidePivot_Snow", 134.5215, (1.0, 0.15231109, 0.024896761)),
    ("BriarBerry_Clutter", 185.4964, (1.0, 0.025, 0.005)),
    ("UltimateRock_04_LargeRock", 333.4733, (1.0, 0.01, 0.0099)),
    ("SM_LargeCrystalChunk_Cheaper", 707.3929, (1.0, 0.25, 0.05)),
    ("SM_CaveWall_01", 1325.549, (1.0, 0.034041733)),
    ("SM_LakeIce_02", 2269.834, (1.0, 0.35637793, 0.08366683)),
    ("TEK_Advanced_PlatformSupportA", 8633.241, (1.0, 0.07785654)),
    ("SM_SoilPile", 94.2175, (1.0, 0.05, 0.01)),
    ("SM_RootWall_04", 361.637, (1.0, 0.10594601, 0.057188153, 0.030337699)),
    ("HammockOak02_SM", 1274.698, (1.0, 0.35, 0.01, 0.005)),
    ("UmbrellaTree_SM", 3003.104, (1.0, 0.6, 0.2, 0.02)),
    ("SM_IceCliff_03", 6441.549, (1.0, 0.2984956, 0.15200588, 0.0509264)),
    ("SM_IceCave", 1849.416, (1.0, 0.38664433, 0.20276123, 0.09498316)),
]


@family("detail")
def detail(a, s):
    """How finely the world is drawn: how much of the screen a thing covers, the level of detail a rock, tree or wall is drawn
    at for that, and the one a patch of land is drawn at."""
    covers, level, moving, land = "ComputeBoundsScreenSize", "ComputeLODForMeshes", "FStaticMeshSceneProxy::GetLOD", "FLandscapeComponentSceneProxy::CalcLODForSubsectionNoForced"
    s.function(covers, "ahead aside radius fov width height", "part")
    # `epic`: ARK's "super detail", which it turns on by itself when the graphics settings are all at Epic.
    for name in (level, moving):
        s.function(name, "epic ahead aside radius fov width height levels " + " ".join(f"size{k}" for k in range(10)), "level")
    s.function(land, "x y quads falloff factor deepest", "level")
    view, flags = "FSceneView", "FEngineShowFlags"

    def seen(across, wide, high):
        family = a.alloc(a.layouts.size("FSceneViewFamily"), "FSceneViewFamily")
        a.write(family + a.layouts.field("FSceneViewFamily", "EngineShowFlags")[0], bytes(a.layouts.size(flags)))
        a.set(family + a.layouts.field("FSceneViewFamily", "EngineShowFlags")[0], flags, "LOD", 1)
        at = a.alloc(a.layouts.size(view), view)
        a.set(at, view, "Family", family)
        a.set(at, view, "ViewRect", struct.pack("<4i", 0, 0, wide, high))
        sx = 1 / math.tan(math.radians(across) / 2)
        matrices = at + a.layouts.field(view, "ViewMatrices")[0]
        # Looking along X: right is Y, up is Z. Depth is 1 at 10 cm and 0 far away.
        for field, m in (("ProjMatrix", [sx, 0, 0, 0, 0, sx * wide / high, 0, 0, 0, 0, 0, 1, 0, 0, 10, 0]), ("ViewMatrix", [0, 0, 1, 0, 1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 1])):
            a.set(matrices, "FViewMatrices", field, struct.pack("<16f", *m))
        a.set(matrices, "FViewMatrices", "ViewOrigin", bytes(12))
        return at

    def mesh(q):
        (name, radius, sizes), (across, wide, high) = q
        at = seen(across, wide, high)
        data = a.alloc(a.layouts.size("FStaticMeshRenderData"), "FStaticMeshRenderData")
        a.set(data, "FStaticMeshRenderData", "ScreenSize", struct.pack("<10f", *sizes, *[0.0] * (10 - len(sizes))))
        proxy = a.alloc(a.layouts.size("FStaticMeshSceneProxy"), "FStaticMeshSceneProxy")
        a.set(proxy, "FStaticMeshSceneProxy", "ForcedLodModel", 0)
        a.set(proxy, "FStaticMeshSceneProxy", "RenderData", data)
        drawn = []
        for k, size in enumerate(sizes):
            one = a.alloc(a.layouts.size("FStaticMesh"), "FStaticMesh")
            a.set(one, "FStaticMesh", "LODIndex", k)
            a.set(one, "FStaticMesh", "ScreenSize", size)
            drawn.append(one)
        meshes = array(a, struct.pack(f"<{len(drawn)}Q", *drawn), len(drawn))
        # A little either side of how far away each change of level is.
        sx = wide * 0.5 / math.tan(math.radians(across) / 2)
        changes = [sx * radius * math.sqrt(math.pi / (size * wide * high)) for size in sizes[1:]]
        for ahead in sorted({150.0, 2500.0, 20000.0, 90000.0, *(round(c * k, 1) for c in changes for k in (0.98, 1.02, 1.47, 1.51))}):
            for aside in (0.0, ahead * 0.6):
                a.write(proxy + a.layouts.field("FStaticMeshSceneProxy", "Bounds")[0], struct.pack("<7f", ahead, aside, 0.0, radius, radius, radius, radius))
                asked = [ahead, aside, radius, across, float(wide), float(high)]
                s.add(covers, name, asked, [a.call(covers, floats(a, ahead, aside, 0.0, 1.0), radius, at, returns="float")])
                for epic in (0, 1):
                    a.write(BASE + a.rva("GIsSuperDetailMode"), bytes([epic]))
                    shown = [float(epic), *asked, float(len(sizes)), *sizes, *[0.0] * (10 - len(sizes))]
                    s.add(level, name, shown, [a.call(level, meshes, at, floats(a, ahead, aside, 0.0, 1.0), radius, -1, 1.0, returns="i32") & 0xFF])
                    s.add(moving, name, shown, [a.call(moving, proxy, at, returns="i32")])
    screens = ((90.0, 1920, 1080), (70.0, 2560, 1440), (110.0, 3440, 1440))
    s.each([(m, screens[k % 3]) for k, m in enumerate(MESHES)], mesh)

    def patch(q):
        quads, falloff, factor, deepest = q
        kind = "FLandscapeComponentSceneProxy"
        at, proxy = seen(90.0, 1920, 1080), a.alloc(a.layouts.size(kind), kind)
        # As its constructor makes it from the map's settings.
        far = min(factor * 1.5, 10.0) ** 2 if falloff == "SquareRoot" else factor
        for field, value in (("HeightmapTexture", 0), ("SubsectionSizeQuads", quads), ("SubsectionSizeVerts", quads + 1), ("NumSubsections", 2), ("ForcedLOD", -1), ("LODBias", 0),
                             ("MaxLOD", min(deepest, (quads + 1).bit_length() - 2)), ("LODDistance", math.sqrt(2.0 * quads * quads) * 2.0 / far), ("DistDiff", -math.sqrt(quads * quads / 2.0)),
                             ("LODFalloff", a.layouts.enum("ELandscapeLODFalloff::Type")[falloff])):
            a.set(proxy, kind, field, value)
        middle = quads / 2
        for away in (0.0, 60.0, 150.0, 230.0, 240.0, 400.0, 448.0, 450.0, 520.0, 800.0, 807.0, 810.0, 1000.0, 1166.0, 1169.0, 1400.0, 1600.0, 6000.0):
            for x, y in ((away, 0.0), (away * -0.6, away * 0.8)):
                eye = [middle + x, middle + y]
                s.add(land, "patch", eye + [float(quads), 0.0 if falloff == "Linear" else 1.0, factor, float(deepest)],
                      [a.call(land, proxy, at, 0, 0, floats(a, *eye), returns="i32")])
    # The Island's own (127, linear, 1, 4) first; then the other sizes, falloff and factors a map can have.
    s.each([(127, "Linear", 1.0, 4), (127, "Linear", 1.0, 6), (63, "Linear", 1.0, 5), (127, "SquareRoot", 1.0, 6), (63, "Linear", 2.0, 5), (127, "Linear", 0.5, 4)], patch)
