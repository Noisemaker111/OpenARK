"""The three held Dino Books: modelled, textured and baked in Blender, from nothing but this file.

    python books.py <out-dir> [--tier metal|fab|tek] [--size 1024] [--render-only]

Writes per tier `<tier>.mesh` (skinned triangles for `cook.ts`), `<tier>_{albedo,normal,material,emissive}.png`,
`<tier>_icon.png` and `<tier>_{closed,open}.png` renders. Needs `bpy` 4.5 and `numpy`.

Model coordinates go to ARK unchanged: X away from the player, Y right, Z up, in centimetres. ARK is
left-handed and Blender is not, so every render is mirrored to show what the game shows. The closed
book's cover faces -X; `book_cover` swings it open about the spine.
"""
import math, os, struct, sys
import bpy, bmesh
import numpy as np
from mathutils import Matrix, Vector, noise

H, W, T = 24.0, 18.0, 6.0          # height, width, thickness
COVER = 0.9                        # board thickness
HINGE = Vector((0.0, -W / 2, 0.0))
BONES = ["d_compass_root_jnt", "book_cover", "book_page_a", "book_page_b", "book_spine"]
ROOT, LID, PAGE_A, PAGE_B, SPINE = range(5)


def srgb(h):
    """A `0xRRGGBB` design colour as linear RGBA."""
    c = [((h >> s) & 255) / 255 for s in (16, 8, 0)]
    return tuple(v / 12.92 if v <= 0.04045 else ((v + 0.055) / 1.055) ** 2.4 for v in c) + (1.0,)


# --------------------------------------------------------------------------- materials

class Mat:
    """One surface: what each baked map reads from it."""
    def __init__(self, name, dark, light, rough, metal=0.0, grain=2.5, bump=0.15, wear=None, emit=None, image=None, cells=False, lit=None):
        m = bpy.data.materials.new(name)
        m.use_nodes = True
        nt = m.node_tree
        nt.nodes.clear()
        n, link = nt.nodes.new, nt.links.new
        coord = n("ShaderNodeTexCoord")
        out = n("ShaderNodeOutputMaterial")
        bsdf = n("ShaderNodeBsdfPrincipled")
        if image is not None:
            tex = n("ShaderNodeTexImage")
            tex.image = image
            uv = n("ShaderNodeUVMap")
            uv.uv_map = "face"
            link(uv.outputs["UV"], tex.inputs["Vector"])
            color = tex.outputs["Color"]
        else:
            blot = n("ShaderNodeTexNoise")
            blot.inputs["Scale"].default_value = 0.22
            blot.inputs["Detail"].default_value = 8.0
            blot.inputs["Roughness"].default_value = 0.65
            link(coord.outputs["Object"], blot.inputs["Vector"])
            ramp = n("ShaderNodeValToRGB")
            ramp.color_ramp.elements[0].position, ramp.color_ramp.elements[0].color = 0.38, dark
            ramp.color_ramp.elements[1].position, ramp.color_ramp.elements[1].color = 0.66, light
            link(blot.outputs["Fac"], ramp.inputs["Fac"])
            color = ramp.outputs["Color"]
        if wear is not None:
            # Rubbed edges: where the bevelled normal leaves the flat one.
            geo, bev = n("ShaderNodeNewGeometry"), n("ShaderNodeBevel")
            bev.inputs["Radius"].default_value = 0.45
            bev.samples = 8
            dot = n("ShaderNodeVectorMath")
            dot.operation = "DOT_PRODUCT"
            link(geo.outputs["True Normal"], dot.inputs[0])
            link(bev.outputs["Normal"], dot.inputs[1])
            edge = n("ShaderNodeMapRange")
            edge.inputs["From Min"].default_value, edge.inputs["From Max"].default_value = 0.995, 0.86
            link(dot.outputs["Value"], edge.inputs["Value"])
            scuff = n("ShaderNodeTexNoise")
            scuff.inputs["Scale"].default_value = 2.2
            scuff.inputs["Detail"].default_value = 6.0
            link(coord.outputs["Object"], scuff.inputs["Vector"])
            mul = n("ShaderNodeMath")
            mul.operation = "MULTIPLY"
            link(edge.outputs["Result"], mul.inputs[0])
            link(scuff.outputs["Fac"], mul.inputs[1])
            gain = n("ShaderNodeMath")
            gain.operation = "MULTIPLY"
            gain.use_clamp = True
            gain.inputs[1].default_value = 1.8
            link(mul.outputs[0], gain.inputs[0])
            mix = n("ShaderNodeMix")
            mix.data_type = "RGBA"
            link(gain.outputs[0], mix.inputs["Factor"])
            link(color, mix.inputs["A"])
            mix.inputs["B"].default_value = wear
            color = mix.outputs["Result"]
        link(color, bsdf.inputs["Base Color"])
        fine = n("ShaderNodeTexVoronoi" if cells else "ShaderNodeTexNoise")
        fine.inputs["Scale"].default_value = grain
        link(coord.outputs["Object"], fine.inputs["Vector"])
        height = fine.outputs["Distance" if cells else "Fac"]
        bmp = n("ShaderNodeBump")
        bmp.inputs["Strength"].default_value = bump
        bmp.inputs["Distance"].default_value = 0.35
        link(height, bmp.inputs["Height"])
        link(bmp.outputs["Normal"], bsdf.inputs["Normal"])
        r = n("ShaderNodeMapRange")
        r.inputs["To Min"].default_value, r.inputs["To Max"].default_value = max(rough - 0.12, 0.02), min(rough + 0.12, 1.0)
        link(height, r.inputs["Value"])
        link(r.outputs["Result"], bsdf.inputs["Roughness"])
        bsdf.inputs["Metallic"].default_value = metal
        if lit is not None:
            glow = n("ShaderNodeTexImage")
            glow.image = lit
            face = n("ShaderNodeUVMap")
            face.uv_map = "face"
            link(face.outputs["UV"], glow.inputs["Vector"])
            link(glow.outputs["Color"], bsdf.inputs["Emission Color"])
            bsdf.inputs["Emission Strength"].default_value = 2.0
            emit = (glow.outputs["Color"], 2.0)
        elif emit is not None:
            bsdf.inputs["Emission Color"].default_value = emit[0]
            bsdf.inputs["Emission Strength"].default_value = emit[1]
        link(bsdf.outputs["BSDF"], out.inputs["Surface"])
        self.m, self.color, self.rough, self.metal, self.emit = m, color, r.outputs["Result"], metal, emit
        self.bsdf, self.out = bsdf, out


def page_image(tier, seed):
    """An open page: ruled script, a claw-print study and marginal marks, inked on parchment."""
    n = 512
    rng = np.random.default_rng(seed)
    y, x = np.mgrid[0:n, 0:n].astype(np.float32) / n
    # Parchment for the metal tome; dark glass lit by its own ink for the two powered books.
    paper, ink_hex, shine = {"metal": (0xD9C08E, 0x3A1C0C, 0.0), "fab": (0x0F2420, 0x3CFFB4, 0.75), "tek": (0x0A1026, 0x5CD2FF, 0.9)}[tier]
    base = np.array(srgb(paper)[:3]) ** (1 / 2.2)
    stain = np.zeros((n, n), np.float32)
    for k, a in ((5, 0.10), (13, 0.06), (41, 0.035)):
        g = rng.random((k + 2, k + 2)).astype(np.float32)
        xi, yi = (x * k).astype(int), (y * k).astype(int)
        fx, fy = x * k - xi, y * k - yi
        stain += a * ((g[yi, xi] * (1 - fx) + g[yi, xi + 1] * fx) * (1 - fy) + (g[yi + 1, xi] * (1 - fx) + g[yi + 1, xi + 1] * fx) * fy - 0.5)
    edge = np.clip(1 - np.minimum(np.minimum(x, 1 - x), np.minimum(y, 1 - y)) / 0.12, 0, 1)
    img = base[None, None, :] * (1 + stain[..., None] * 1.6) * (1 - 0.45 * edge[..., None] ** 2)
    ink = np.zeros((n, n), np.float32)

    def stroke(p0, p1, width):
        ax, ay, bx, by = *p0, *p1
        dx, dy = bx - ax, by - ay
        lo_x, hi_x = int(max(min(ax, bx) - width - 2, 0)), int(min(max(ax, bx) + width + 2, n))
        lo_y, hi_y = int(max(min(ay, by) - width - 2, 0)), int(min(max(ay, by) + width + 2, n))
        if hi_x <= lo_x or hi_y <= lo_y:
            return
        gy, gx = np.mgrid[lo_y:hi_y, lo_x:hi_x].astype(np.float32)
        t = np.clip(((gx - ax) * dx + (gy - ay) * dy) / max(dx * dx + dy * dy, 1e-3), 0, 1)
        d = np.hypot(gx - ax - dx * t, gy - ay - dy * t)
        ink[lo_y:hi_y, lo_x:hi_x] = np.maximum(ink[lo_y:hi_y, lo_x:hi_x], np.clip(width - d + 0.6, 0, 1))

    def glyph(cx, cy, s, width):
        pts = [(cx + s * (i % 3 - 1) * 0.5, cy + s * (i // 3 - 1) * 0.55) for i in range(9)]
        at = int(rng.integers(9))
        for _ in range(int(rng.integers(3, 6))):
            to = int(rng.integers(9))
            stroke(pts[at], pts[to], width)
            at = to

    for row in range(17):
        cy = 52 + row * 25
        cx = 46
        while cx < 466:
            if 4 <= row <= 11 and 150 < cx < 370:
                cx += 16
                continue
            glyph(cx, cy, 13, 1.15)
            cx += 15 if rng.random() > 0.16 else 30
    # The study: a three-toed track inside two ruled circles.
    cx, cy = 260, 232
    for r, w in ((96, 1.6), (86, 0.8)):
        for i in range(90):
            a, b = i / 90 * math.tau, (i + 1) / 90 * math.tau
            stroke((cx + r * math.cos(a), cy + r * math.sin(a)), (cx + r * math.cos(b), cy + r * math.sin(b)), w)
    for poly in claw_print():
        pts = [(cx + px * 66, cy - py * 66) for px, py in poly]
        for i in range(len(pts)):
            stroke(pts[i], pts[(i + 1) % len(pts)], 2.2)
        mx, my = np.mean(pts, axis=0)
        for i in range(len(pts)):
            stroke(pts[i], (mx, my), 0.7)
    for i in range(10):
        a = i / 10 * math.tau
        glyph(cx + 112 * math.cos(a), cy + 112 * math.sin(a), 12, 1.0)
    ink_col = np.array(srgb(ink_hex)[:3]) ** (1 / 2.2)
    img = img * (1 - 0.85 * ink[..., None]) + ink_col[None, None, :] * 0.85 * ink[..., None]

    def picture(name, rgb):
        rgba = np.ones((n, n, 4), np.float32)
        rgba[..., :3] = np.clip(rgb, 0, 1)[::-1]
        out = bpy.data.images.new(name, n, n, alpha=True)
        out.pixels.foreach_set(rgba.ravel())
        out.pack()
        return out

    glow = picture(f"glow{seed}", ink[..., None] * ink_col[None, None, :] * shine) if shine else None
    return picture(f"page{seed}", img), glow


# --------------------------------------------------------------------------- geometry

PARTS = []


def add(name, bm, mat, bone, smooth=False):
    me = bpy.data.meshes.new(name)
    bm.normal_update()
    bm.to_mesh(me)
    bm.free()
    ob = bpy.data.objects.new(name, me)
    bpy.context.collection.objects.link(ob)
    me.materials.append(mat.m)
    if smooth:
        me.shade_smooth()
    ob["bone"] = bone
    PARTS.append(ob)
    return ob


def bevelled(ob, width, segments=2):
    mod = ob.modifiers.new("bevel", "BEVEL")
    mod.width, mod.segments, mod.limit_method = width, segments, "ANGLE"
    mod.harden_normals = False
    ob.data.shade_smooth()
    ob.modifiers.new("wn", "WEIGHTED_NORMAL").keep_sharp = True
    return ob


def box(name, lo, hi, mat, bone, bevel=0.25, segments=3):
    bm = bmesh.new()
    bmesh.ops.create_cube(bm, size=1)
    for v in bm.verts:
        v.co = Vector([lo[i] if v.co[i] < 0 else hi[i] for i in range(3)])
    ob = add(name, bm, mat, bone)
    return bevelled(ob, bevel, segments) if bevel else ob


def prism(name, pts, x0, x1, mat, bone, bevel=0.2, segments=2):
    """A plate in the cover plane: `pts` as (y, z), extruded from x0 (nearer the player) to x1."""
    bm = bmesh.new()
    front = [bm.verts.new((x0, p[0], p[1])) for p in pts]
    back = [bm.verts.new((x1, p[0], p[1])) for p in pts]
    bm.faces.new(front)
    bm.faces.new(back[::-1])
    for i in range(len(pts)):
        j = (i + 1) % len(pts)
        bm.faces.new((front[i], back[i], back[j], front[j]))
    bmesh.ops.recalc_face_normals(bm, faces=bm.faces)
    ob = add(name, bm, mat, bone)
    return bevelled(ob, bevel, segments) if bevel else ob


def tube(name, pts, radius, mat, bone, closed=False, sides=6, taper=False):
    """A wire through `pts` (x, y, z)."""
    cu = bpy.data.curves.new(name, "CURVE")
    cu.dimensions, cu.bevel_depth, cu.bevel_resolution, cu.use_fill_caps = "3D", radius, 1, True
    sp = cu.splines.new("POLY")
    sp.points.add(len(pts) - 1)
    for i, p in enumerate(pts):
        sp.points[i].co = (*p, 1)
        if taper:
            sp.points[i].radius = 1.0 - 0.75 * i / max(len(pts) - 1, 1)
    sp.use_cyclic_u = closed
    tmp = bpy.data.objects.new(name, cu)
    bpy.context.collection.objects.link(tmp)
    dg = bpy.context.evaluated_depsgraph_get()
    me = bpy.data.meshes.new_from_object(tmp.evaluated_get(dg))
    bpy.data.objects.remove(tmp)
    bm = bmesh.new()
    bm.from_mesh(me)
    return add(name, bm, mat, bone, smooth=True)


def stud(name, at, r, mat, bone, flat=0.55):
    bm = bmesh.new()
    bmesh.ops.create_icosphere(bm, subdivisions=2, radius=r)
    for v in bm.verts:
        v.co = Vector((v.co.x * flat, v.co.y, v.co.z)) + Vector(at)
    return add(name, bm, mat, bone, smooth=True)


def claw_print():
    """A theropod track, unit-sized, as polygons of (y, z): three clawed toes over a heel pad."""
    heel = [(-0.30, -0.62), (-0.12, -0.90), (0.14, -0.88), (0.30, -0.60), (0.20, -0.28), (-0.02, -0.14), (-0.22, -0.30)]

    def toe(angle, length, width, root):
        d = (math.sin(angle), math.cos(angle))
        s = (d[1], -d[0])
        prof = [(0.0, 0.55), (0.22, 1.0), (0.45, 0.62), (0.66, 0.82), (0.80, 0.42), (1.0, 0.0)]
        side = lambda k: [(root[0] + d[0] * length * t + k * s[0] * width * w, root[1] + d[1] * length * t + k * s[1] * width * w) for t, w in prof]
        return side(-1) + side(1)[-2::-1]

    return [heel, toe(0.0, 1.05, 0.17, (0.0, -0.10)), toe(-0.66, 0.90, 0.15, (-0.19, -0.24)), toe(0.66, 0.90, 0.15, (0.19, -0.24))]


def cover_boards(mat, trim=None, chamfer=0.0):
    """Front and back boards, and the rounded spine between them."""
    y0, y1, z0, z1, c = -W / 2, W / 2 + 0.5, -H / 2 - 0.5, H / 2 + 0.5, chamfer
    outline = [(y0, z0), (y1 - c, z0), (y1, z0 + c), (y1, z1 - c), (y1 - c, z1), (y0, z1)] if c else [(y0, z0), (y1, z0), (y1, z1), (y0, z1)]
    prism("front", outline, -T / 2, -T / 2 + COVER, mat, LID, bevel=0.32, segments=3)
    prism("back", outline, T / 2 - COVER, T / 2, mat, ROOT, bevel=0.32, segments=3)
    bm = bmesh.new()
    n = 14
    rows = []
    for z in (z0, z1):
        ring = []
        for i in range(n + 1):
            a = -math.pi / 2 + math.pi * i / n
            ring.append(bm.verts.new((T / 2 * math.sin(a), y0 - 1.35 * math.cos(a), z)))
        rows.append(ring)
    for i in range(n):
        bm.faces.new((rows[0][i], rows[0][i + 1], rows[1][i + 1], rows[1][i]))
    bm.faces.new(rows[0][::-1])
    bm.faces.new(rows[1])
    bmesh.ops.recalc_face_normals(bm, faces=bm.faces)
    add("spine", bm, mat, SPINE, smooth=False)
    PARTS[-1].data.shade_smooth()
    for z in (-7.6, -3.4, 3.4, 7.6):
        pts = [((T / 2 + 0.05) * math.sin(a), y0 - 1.45 * math.cos(a), z) for a in np.linspace(-math.pi / 2, math.pi / 2, 16)]
        tube(f"band{z}", pts, 0.34, trim or mat, SPINE)


def page_block(tier, parchment, edge):
    """Both halves of the text block, the two inked spreads and the two loose leaves."""
    y0, y1, z0, z1 = -W / 2 + 0.05, W / 2 - 0.2, -H / 2 + 0.2, H / 2 - 0.2
    inner = T / 2 - COVER
    for bone, a, b in ((LID, -inner, -0.02), (ROOT, 0.02, inner)):
        box(f"block{bone}", (a, y0, z0), (b, y1, z1), edge, bone, bevel=0.18, segments=2)
        # Leaf lines around the three open edges.
        for k in range(1, 6):
            x = a + (b - a) * k / 6
            tube(f"leaf{bone}{k}", [(x, y0 + 0.3, z1 + 0.005), (x, y1 + 0.005, z1 + 0.005), (x, y1 + 0.005, z0 - 0.005), (x, y0 + 0.3, z0 - 0.005)], 0.045, edge, bone, sides=3)

    def leaf(name, x, seed, bone, mirror):
        image, glow = page_image(tier, seed)
        mat = Mat(f"ink{seed}", None, None, 0.9, grain=9, bump=0.05, image=image, lit=glow)
        bm = bmesh.new()
        uv = bm.loops.layers.uv.new("face")
        ny = 14
        verts = []
        for i in range(ny + 1):
            t = i / ny
            y = y0 + (y1 - 0.25 - y0) * t
            lift = -0.55 * math.sin(math.pi * min(t * 1.5, 1.0)) if bone in (ROOT, LID) else -0.02
            sag = lift if not mirror else -lift
            verts.append((bm.verts.new((x + sag, y, z0 + 0.12)), bm.verts.new((x + sag, y, z1 - 0.12)), t))
        for (a0, a1, ta), (b0, b1, tb) in zip(verts, verts[1:]):
            face = bm.faces.new((a0, a1, b1, b0) if not mirror else (a0, b0, b1, a1))
            for loop in face.loops:
                v = loop.vert
                t = ta if v in (a0, a1) else tb
                top = v in (a1, b1)
                loop[uv].uv = ((1 - t) if mirror else t, 1.0 if top else 0.0)
        add(name, bm, mat, bone, smooth=True)

    leaf("spread_r", -0.03, 3, ROOT, False)
    leaf("spread_l", 0.03, 5, LID, True)
    leaf("loose_a", -0.012, 7, PAGE_A, False)
    leaf("loose_b", -0.006, 9, PAGE_B, False)


def corner_plates(mat, rivet, x0, x1, bone, size=4.6):
    for sy in (-1, 1):
        for sz in (-1, 1):
            y, z = (W / 2 + 0.75) if sy > 0 else (-W / 2 + 0.2), sz * (H / 2 + 0.75)
            d = -sy
            pts = [(y, z), (y + d * size, z), (y + d * size * 0.78, z - sz * size * 0.22), (y + d * size * 0.34, z - sz * size * 0.34),
                   (y + d * size * 0.22, z - sz * size * 0.78), (y, z - sz * size)]
            prism(f"corner{sy}{sz}{bone}", pts if d * sz < 0 else pts[::-1], x0, x1, mat, bone, bevel=0.16)
            face = x0 if x0 < 0 else x1
            for k, l in ((0.16, 0.16), (0.56, 0.11), (0.11, 0.56)):
                stud(f"rivet{sy}{sz}{k}{bone}", (face, y + d * size * k, z - sz * size * l), 0.34, rivet, bone)


def emblem(mat, x0, x1, scale, bone=LID, cy=0.45, cz=0.0):
    for i, poly in enumerate(claw_print()):
        prism(f"claw{i}{x0}", [(cy + p[0] * scale, cz + p[1] * scale) for p in poly], x0, x1, mat, bone, bevel=0.14)


def ring(name, cy, cz, r, x, radius, mat, bone, n=64, sides=0):
    k = sides or n
    pts = [(x, cy + r * math.sin(i / k * math.tau), cz + r * math.cos(i / k * math.tau)) for i in range(k)]
    tube(name, pts, radius, mat, bone, closed=True)


def rune_marks(cy, cz, r, x, s, mat, bone, count, seed):
    rng = np.random.default_rng(seed)
    for i in range(count):
        a = (i + 0.5) / count * math.tau
        c = np.array((cy + r * math.sin(a), cz + r * math.cos(a)))
        up = np.array((math.sin(a), math.cos(a)))
        side = np.array((up[1], -up[0]))
        grid = [c + side * s * (k % 3 - 1) * 0.5 + up * s * (k // 3 - 1) * 0.5 for k in range(9)]
        at = int(rng.integers(9))
        pts = [grid[at]]
        for _ in range(3):
            at = int(rng.choice([k for k in range(9) if k != at]))
            pts.append(grid[at])
        tube(f"mark{i}{seed}{x}", [(x, p[0], p[1]) for p in pts], s * 0.085, mat, bone)


F = -T / 2                       # the front cover's face


def metal_book():
    """A field tome: oiled leather, forged iron, a bone track riveted to the front."""
    leather = Mat("leather", srgb(0x2A1108), srgb(0x6E3216), 0.55, grain=2.4, bump=0.55, wear=srgb(0xB57A45), cells=True)
    strap = Mat("strap", srgb(0x170A05), srgb(0x3A1C0E), 0.62, grain=3.6, bump=0.4, wear=srgb(0x8A5A34), cells=True)
    iron = Mat("iron", srgb(0x1C1B1A), srgb(0x57524B), 0.42, metal=1.0, grain=1.4, bump=0.6, wear=srgb(0xC9C0B0), cells=True)
    brass = Mat("brass", srgb(0x6B4512), srgb(0xC0872C), 0.34, metal=1.0, grain=3, bump=0.2, wear=srgb(0xFFE0A0))
    bone = Mat("bone", srgb(0xA8915F), srgb(0xEBDDB4), 0.48, grain=3.5, bump=0.35, wear=srgb(0xFFF6DA))
    gem = Mat("amber", srgb(0xB85408), srgb(0xFF9A1E), 0.08, grain=1.2, bump=0.1, emit=(srgb(0xFF8A14), 1.2))
    glow = Mat("ember", srgb(0x7A3405), srgb(0xC96A10), 0.5, emit=(srgb(0xFF9C28), 1.6))
    parchment = Mat("edge", srgb(0x8E7346), srgb(0xCFB57E), 0.9, grain=6, bump=0.3)
    cover_boards(leather, trim=strap)
    page_block("metal", parchment, parchment)
    for bone_ix, x0, x1 in ((LID, F - 0.55, F + 0.2), (ROOT, -F - 0.2, -F + 0.55)):
        corner_plates(iron, brass, x0, x1, bone_ix, size=5.4)
    prism("plate", [(0.45 + 6.3 * math.sin(a), 6.9 * math.cos(a)) for a in np.linspace(0, math.tau, 8, endpoint=False)], F - 0.35, F + 0.1, strap, LID, bevel=0.3)
    ring("iron_ring", 0.45, 0, 6.1, F - 0.45, 0.46, iron, LID)
    ring("brass_ring", 0.45, 0, 5.35, F - 0.42, 0.16, brass, LID)
    emblem(bone, F - 1.15, F - 0.2, 4.3, cz=-0.2)
    rune_marks(0.45, 0, 7.55, F - 0.06, 1.25, glow, LID, 16, 11)
    for i in range(4):
        a = i * math.pi / 2 + math.pi / 4
        stud(f"ring_rivet{i}", (F - 0.6, 0.45 + 6.1 * math.sin(a), 6.1 * math.cos(a)), 0.55, brass, LID)
    stud("gem", (F - 0.5, 0.45, -9.6), 1.15, gem, LID, flat=0.6)
    ring("gem_seat", 0.45, -9.6, 1.25, F - 0.3, 0.3, brass, LID, n=24)
    stud("gem_top", (F - 0.4, 0.45, 9.6), 0.75, gem, LID, flat=0.6)
    ring("gem_top_seat", 0.45, 9.6, 0.85, F - 0.25, 0.24, brass, LID, n=20)
    # The clasp strap, buckled over the fore edge.
    for z in (-5.2, 5.2):
        box(f"strap_f{z}", (F - 0.5, W / 2 - 3.2, z - 0.9), (F + 0.05, W / 2 + 1.05, z + 0.9), strap, LID, bevel=0.2)
        box(f"strap_e{z}", (F - 0.45, W / 2 + 0.6, z - 0.9), (-F + 0.45, W / 2 + 1.05, z + 0.9), strap, ROOT, bevel=0.2)
        box(f"buckle{z}", (F - 0.95, W / 2 - 2.9, z - 1.15), (F - 0.4, W / 2 - 1.2, z + 1.15), brass, LID, bevel=0.22)
        stud(f"pin{z}", (F - 1.0, W / 2 - 2.05, z), 0.42, iron, LID)


def fab_book():
    """The fabricator's codex: gunmetal boards, brushed steel rails, live green circuitry."""
    shell = Mat("gunmetal", srgb(0x18242A), srgb(0x33474E), 0.38, metal=0.85, grain=7, bump=0.12, wear=srgb(0x9FC0C4))
    steel = Mat("steel", srgb(0x6C777C), srgb(0xB9C4C8), 0.28, metal=1.0, grain=11, bump=0.14, wear=srgb(0xF4FBFF))
    rubber = Mat("rubber", srgb(0x0A0E10), srgb(0x161C1F), 0.72, grain=4, bump=0.3)
    hazard = Mat("amberpaint", srgb(0x9A5A06), srgb(0xD98A0E), 0.45, grain=3, bump=0.2, wear=srgb(0x55605F))
    trace = Mat("trace", srgb(0x0C6B47), srgb(0x17B678), 0.3, emit=(srgb(0x2BFFA8), 3.0))
    core = Mat("core", srgb(0x0E7A55), srgb(0x3CE8AE), 0.12, grain=1.0, emit=(srgb(0x55FFC0), 3.6))
    parchment = Mat("edge", srgb(0x7E8A84), srgb(0xBFC9BF), 0.85, grain=6, bump=0.2)
    cover_boards(shell, trim=steel, chamfer=3.0)
    page_block("fab", parchment, parchment)
    for bone_ix, x0, x1 in ((LID, F - 0.45, F + 0.15), (ROOT, -F - 0.15, -F + 0.45)):
        prism(f"rail_top{bone_ix}", [(-W / 2 + 0.3, H / 2 + 0.9), (W / 2 - 2.4, H / 2 + 0.9), (W / 2 + 0.9, H / 2 - 2.6), (W / 2 + 0.9, H / 2 - 4.6), (W / 2 - 3.2, H / 2 - 1.1), (-W / 2 + 0.3, H / 2 - 1.1)], x0, x1, steel, bone_ix, bevel=0.14)
        prism(f"rail_low{bone_ix}", [(-W / 2 + 0.3, -H / 2 + 1.1), (W / 2 - 3.2, -H / 2 + 1.1), (W / 2 + 0.9, -H / 2 + 4.6), (W / 2 + 0.9, -H / 2 + 2.6), (W / 2 - 2.4, -H / 2 - 0.9), (-W / 2 + 0.3, -H / 2 - 0.9)], x0, x1, steel, bone_ix, bevel=0.14)
        face = x0 if bone_ix == LID else x1
        for y in (-7.6, -3.0, 1.6, 5.4):
            for z in (-H / 2 + 0.1, H / 2 - 0.1):
                stud(f"screw{y}{z}{bone_ix}", (face, y, z), 0.3, rubber, bone_ix)
    box("grip", (F - 0.4, -W / 2 + 0.5, -H / 2 + 1.8), (F + 0.1, -W / 2 + 3.0, H / 2 - 1.8), rubber, LID, bevel=0.2)
    for k in range(9):
        box(f"rib{k}", (F - 0.55, -W / 2 + 0.7, -7.6 + k * 1.8), (F - 0.3, -W / 2 + 2.8, -6.8 + k * 1.8), rubber, LID, bevel=0.1)
    cy = 1.0
    hexagon = [(cy + 5.6 * math.sin(i / 6 * math.tau), 5.6 * math.cos(i / 6 * math.tau)) for i in range(6)]
    prism("hex", hexagon, F - 0.7, F + 0.1, steel, LID, bevel=0.3)
    prism("hex_well", [((p[0] - cy) * 0.82 + cy, p[1] * 0.82) for p in hexagon], F - 0.8, F - 0.6, rubber, LID, bevel=0.1)
    ring("hex_glow", cy, 0, 4.85, F - 0.82, 0.17, trace, LID, sides=6)
    emblem(core, F - 1.2, F - 0.75, 2.9, cy=cy, cz=-0.1)
    # Board traces: right angles and 45s running out from the core, each ending in a pad.
    paths = [[(5.9, 0), (8.2, 0)], [(3.6, 4.3), (4.9, 5.6), (4.9, 8.2), (6.8, 8.2)], [(3.6, -4.3), (4.9, -5.6), (4.9, -7.4), (7.6, -7.4)],
             [(-1.9, 4.3), (-3.2, 5.6), (-3.2, 8.6)], [(-1.9, -4.3), (-3.2, -5.6), (-3.2, -8.0), (-1.2, -9.6)], [(1.0, 5.9), (1.0, 9.6), (3.0, 9.6)],
             [(1.0, -5.9), (1.0, -8.6), (3.4, -8.6)], [(5.9, 2.0), (7.0, 2.0), (8.0, 3.0), (8.0, 5.6)], [(5.9, -2.0), (7.0, -2.0), (8.0, -3.0), (8.0, -5.0)]]
    for i, path in enumerate(paths):
        tube(f"circuit{i}", [(F - 0.06, y, z) for y, z in path], 0.15, trace, LID)
        stud(f"pad{i}", (F - 0.1, path[-1][0], path[-1][1]), 0.36, trace, LID)
    for i in range(3):
        box(f"cell{i}", (F - 0.45, -3.9 + i * 1.5, -10.4), (F - 0.1, -2.9 + i * 1.5, -9.4), core if i < 2 else rubber, LID, bevel=0.12)
    box("latch_base", (F - 0.65, W / 2 - 2.0, -3.2), (F + 0.05, W / 2 + 1.2, 3.2), steel, LID, bevel=0.3)
    box("latch_edge", (F - 0.55, W / 2 + 0.55, -2.6), (-F + 0.55, W / 2 + 1.35, 2.6), steel, ROOT, bevel=0.3)
    for k in range(3):
        box(f"latch_mark{k}", (F - 0.72, W / 2 - 1.3, -2.1 + k * 1.6), (F - 0.6, W / 2 + 0.6, -1.2 + k * 1.6), hazard, LID, bevel=0.05)


def tek_book():
    """The Tek grimoire: black glass and gold, a floating blue core, horns at the corners."""
    obsidian = Mat("obsidian", srgb(0x05060A), srgb(0x161A28), 0.16, metal=0.3, grain=0.7, bump=0.25, wear=srgb(0x4A5578), cells=True)
    gold = Mat("gold", srgb(0x9A6A14), srgb(0xF0C14C), 0.24, metal=1.0, grain=5, bump=0.12, wear=srgb(0xFFF2C0))
    lines = Mat("tekline", srgb(0x0B4A8C), srgb(0x1590E0), 0.25, emit=(srgb(0x1FB6FF), 3.4))
    crystal = Mat("crystal", srgb(0x1466B8), srgb(0x8FE6FF), 0.05, grain=1.0, emit=(srgb(0x6ADCFF), 3.0))
    parchment = Mat("edge", srgb(0x8C94AE), srgb(0xD5D9E8), 0.6, grain=6, bump=0.2)
    gilt = Mat("gilt", srgb(0xB0822A), srgb(0xF4D27A), 0.3, metal=1.0, grain=9, bump=0.2)
    cover_boards(obsidian, trim=gold, chamfer=1.6)
    page_block("tek", parchment, gilt)
    # Horned corners that break the rectangle, so the book reads apart even as a tiny icon.
    for bone_ix, x0, x1 in ((LID, F - 0.6, F + 0.15), (ROOT, -F - 0.15, -F + 0.6)):
        for sy in (-1, 1):
            for sz in (-1, 1):
                y, z = (W / 2 + 0.3) if sy > 0 else (-W / 2 + 0.3), sz * (H / 2 + 0.3)
                pts = [(y + sy * 1.7, z + sz * 1.9), (y - sy * 1.2, z + sz * 0.5), (y - sy * 5.4, z + sz * 0.3), (y - sy * 2.6, z - sz * 1.2),
                       (y - sy * 1.1, z - sz * 2.8), (y - sy * 0.1, z - sz * 6.2), (y + sy * 0.6, z - sz * 1.3)]
                prism(f"horn{sy}{sz}{bone_ix}", pts if sy * sz > 0 else pts[::-1], x0, x1, gold, bone_ix, bevel=0.2)
                stud(f"horn_gem{sy}{sz}{bone_ix}", (x0 if bone_ix == LID else x1, y - sy * 0.9, z - sz * 0.9), 0.55, lines, bone_ix)
    cy = 0.45
    ring("halo", cy, 0, 5.9, F - 0.45, 0.42, gold, LID)
    ring("halo_in", cy, 0, 4.7, F - 0.3, 0.14, lines, LID)
    ring("halo_out", cy, 0, 7.1, F - 0.12, 0.12, gold, LID)
    rune_marks(cy, 0, 6.5, F - 0.1, 0.85, lines, LID, 18, 23)
    for i in range(8):
        a = i / 8 * math.tau
        r1 = 9.6 if i % 2 == 0 else 8.2
        if i in (2, 6):
            r1 = 7.6
        d = (math.sin(a), math.cos(a))
        s = (d[1], -d[0])
        pts = [(cy + d[0] * 6.2 + s[0] * 0.55, d[1] * 6.2 + s[1] * 0.55), (cy + d[0] * r1, d[1] * r1), (cy + d[0] * 6.2 - s[0] * 0.55, d[1] * 6.2 - s[1] * 0.55)]
        prism(f"ray{i}", pts, F - 0.35, F + 0.05, gold, LID, bevel=0.08)
    emblem(crystal, F - 1.0, F - 0.3, 2.6, cy=cy, cz=-0.1)
    # The core above the track: a cut stone held clear of the cover.
    bm = bmesh.new()
    top, bot = bm.verts.new((F - 0.9, cy, 10.9)), bm.verts.new((F - 0.9, cy, 7.9))
    mid = [bm.verts.new((F - 0.9 + 0.75 * math.cos(i / 6 * math.tau), cy + 1.05 * math.sin(i / 6 * math.tau), 9.4)) for i in range(6)]
    for i in range(6):
        bm.faces.new((top, mid[i], mid[(i + 1) % 6]))
        bm.faces.new((bot, mid[(i + 1) % 6], mid[i]))
    bmesh.ops.recalc_face_normals(bm, faces=bm.faces)
    add("core", bm, crystal, LID)
    stud("core_low", (F - 0.45, cy, -9.5), 0.95, crystal, LID)
    ring("core_low_seat", cy, -9.5, 1.1, F - 0.25, 0.28, gold, LID, n=6)
    for sy in (-1, 1):
        base = cy + sy * 1.0
        tube(f"flow_top{sy}", [(F - 0.05, base + sy * 0.6, 9.4), (F - 0.05, base + sy * 3.4, 9.4), (F - 0.05, base + sy * 5.6, 7.2), (F - 0.05, base + sy * 5.6, 5.4)], 0.13, lines, LID)
        tube(f"flow_low{sy}", [(F - 0.05, base + sy * 0.6, -9.5), (F - 0.05, base + sy * 3.4, -9.5), (F - 0.05, base + sy * 5.6, -7.3), (F - 0.05, base + sy * 5.6, -5.4)], 0.13, lines, LID)
        for k in range(3):
            tube(f"edge_line{sy}{k}", [(F - 0.05, cy + sy * (7.7 - k * 0.45), -2.6 + k), (F - 0.05, cy + sy * (7.7 - k * 0.45), 2.6 - k)], 0.09, lines, LID)
    box("seal", (F - 0.55, W / 2 - 1.2, -1.9), (F + 0.05, W / 2 + 1.25, 1.9), gold, LID, bevel=0.45)
    box("seal_edge", (F - 0.45, W / 2 + 0.6, -1.5), (-F + 0.45, W / 2 + 1.3, 1.5), gold, ROOT, bevel=0.35)
    stud("seal_gem", (F - 0.62, W / 2 + 0.1, 0.0), 0.7, lines, LID)


TIERS = {"metal": metal_book, "fab": fab_book, "tek": tek_book}


# --------------------------------------------------------------------------- unwrap, bake, export

def merge():
    """One object, modifiers applied, with each vertex's bone kept."""
    dg = bpy.context.evaluated_depsgraph_get()
    mats, bm = [], bmesh.new()
    bone_l = bm.verts.layers.int.new("bone")
    face_uv = bm.loops.layers.uv.new("face")
    for ob in PARTS:
        me = bpy.data.meshes.new_from_object(ob.evaluated_get(dg), preserve_all_data_layers=True, depsgraph=dg)
        start_v, start_f = len(bm.verts), len(bm.faces)
        mat = me.materials[0]
        if mat not in mats:
            mats.append(mat)
        if "face" not in me.uv_layers:
            me.uv_layers.new(name="face")
        bm.from_mesh(me)
        bm.verts.ensure_lookup_table()
        bm.faces.ensure_lookup_table()
        for v in bm.verts[start_v:]:
            v[bone_l] = ob["bone"]
        for f in bm.faces[start_f:]:
            f.material_index = mats.index(mat)
        bpy.data.meshes.remove(me)
    for ob in PARTS:
        bpy.data.objects.remove(ob)
    PARTS.clear()
    bmesh.ops.triangulate(bm, faces=bm.faces)
    me = bpy.data.meshes.new("book")
    bm.to_mesh(me)
    bm.free()
    for m in mats:
        me.materials.append(m)
    ob = bpy.data.objects.new("book", me)
    bpy.context.collection.objects.link(ob)
    bpy.context.view_layer.objects.active = ob
    ob.select_set(True)
    return ob


def unwrap(ob):
    me = ob.data
    atlas = me.uv_layers.new(name="atlas")
    me.uv_layers.active = atlas
    bpy.ops.object.mode_set(mode="EDIT")
    bpy.ops.mesh.select_all(action="SELECT")
    bpy.ops.uv.smart_project(angle_limit=math.radians(62), island_margin=0.0, area_weight=0.0)
    bpy.ops.uv.average_islands_scale()
    bpy.ops.object.mode_set(mode="OBJECT")
    # The front cover and the spreads are what the player sees, so their islands get more texels.
    uv = me.uv_layers["atlas"].data
    for poly in me.polygons:
        name = me.materials[poly.material_index].name
        big = name.startswith("ink") or (poly.normal.x < -0.5 and poly.center.x < -T / 2 + 0.2)
        if big:
            for li in poly.loop_indices:
                uv[li].uv *= 1.7
    bpy.ops.object.mode_set(mode="EDIT")
    bpy.ops.mesh.select_all(action="SELECT")
    bpy.ops.uv.select_all(action="SELECT")
    bpy.ops.uv.pack_islands(margin=0.003, rotate=True)
    bpy.ops.object.mode_set(mode="OBJECT")


def bake(ob, out, tier, size):
    scene = bpy.context.scene
    scene.render.engine = "CYCLES"
    scene.cycles.device = "CPU"
    mats = [m for m in ob.data.materials]
    infos = {m.name: MATS[m.name] for m in mats}

    def target(name, noncolor):
        img = bpy.data.images.new(name, size, size, alpha=True, float_buffer=False)
        if noncolor:
            img.colorspace_settings.name = "Non-Color"
        for info in infos.values():
            nodes = info.m.node_tree.nodes
            node = nodes.get("bake") or nodes.new("ShaderNodeTexImage")
            node.name = "bake"
            node.image = img
            nodes.active = node
        return img

    def emit_from(pick):
        """Points each material's surface at an emission of `pick(info)` for one flat pass."""
        for info in infos.values():
            nt = info.m.node_tree
            em = nt.nodes.get("flat") or nt.nodes.new("ShaderNodeEmission")
            em.name = "flat"
            for l in list(em.inputs["Color"].links):
                nt.links.remove(l)
            value = pick(info)
            if isinstance(value, bpy.types.NodeSocket):
                nt.links.new(value, em.inputs["Color"])
            else:
                em.inputs["Color"].default_value = value
            nt.links.new(em.outputs["Emission"], info.out.inputs["Surface"])

    def restore():
        for info in infos.values():
            info.m.node_tree.links.new(info.bsdf.outputs["BSDF"], info.out.inputs["Surface"])

    def run(kind, samples, **kw):
        scene.cycles.samples = samples
        bpy.ops.object.bake(type=kind, margin=6, use_clear=True, uv_layer="atlas", **kw)

    def pixels(img):
        a = np.empty(size * size * 4, np.float32)
        img.pixels.foreach_get(a)
        return a.reshape(size, size, 4)[::-1, :, :3].copy()

    albedo = target("albedo", False)
    emit_from(lambda i: i.color)
    run("EMIT", 16)
    albedo_px = pixels(albedo)
    rough = target("rough", True)
    emit_from(lambda i: i.rough)
    run("EMIT", 4)
    rough_px = pixels(rough)
    metal = target("metal", True)
    emit_from(lambda i: (i.metal, i.metal, i.metal, 1))
    run("EMIT", 1)
    metal_px = pixels(metal)
    emis = target("emis", False)
    def glow_of(i):
        if not i.emit:
            return (0, 0, 0, 1)
        if isinstance(i.emit[0], bpy.types.NodeSocket):
            return i.emit[0]
        return tuple(c * min(i.emit[1] / 3.6, 1.0) for c in i.emit[0][:3]) + (1,)

    emit_from(glow_of)
    run("EMIT", 1)
    emis_px = pixels(emis)
    restore()
    normal = target("normal", True)
    run("NORMAL", 12, normal_space="TANGENT", normal_g="NEG_Y")
    normal_px = pixels(normal)
    ao = target("ao", True)
    scene.world.light_settings.distance = 2.5
    run("AO", 48)
    ao_px = pixels(ao)

    from PIL import Image

    def save(name, a, s=size):
        im = Image.fromarray((np.clip(a, 0, 1) * 255 + 0.5).astype(np.uint8), "RGB")
        if s != size:
            im = im.resize((s, s), Image.LANCZOS)
        im.save(os.path.join(out, f"{tier}_{name}.png"), optimize=True)

    occl = 0.35 + 0.65 * ao_px[..., :1]
    save("albedo", albedo_px * occl)
    save("normal", normal_px)
    save("material", np.stack([metal_px[..., 0], rough_px[..., 0], ao_px[..., 0]], axis=-1), size // 2)
    save("emissive", emis_px, size // 2)


def export(ob, path):
    """`BOOK` v1: bones (name, pivot), then de-duplicated vertices and triangles."""
    me = ob.data
    me.calc_tangents(uvmap="atlas")
    uv = me.uv_layers["atlas"].data
    bones = me.attributes["bone"].data
    verts, index, tris = [], {}, []
    for poly in me.polygons:
        for li in poly.loop_indices:
            loop = me.loops[li]
            co = me.vertices[loop.vertex_index].co
            u, v = uv[li].uv
            rec = struct.pack("<3f3f3ffff B", co.x, co.y, co.z, *loop.normal, *loop.tangent, loop.bitangent_sign, u, 1.0 - v, bones[loop.vertex_index].value)
            at = index.get(rec)
            if at is None:
                at = index[rec] = len(verts)
                verts.append(rec)
            tris.append(at)
    assert len(verts) < 65536, f"{len(verts)} vertices need a 32-bit index buffer"
    with open(path, "wb") as f:
        f.write(b"BOOK" + struct.pack("<II", 1, len(BONES)))
        for i, name in enumerate(BONES):
            pivot = (0.0, 0.0, 0.0) if i == ROOT else tuple(HINGE)
            f.write(struct.pack("<B", len(name)) + name.encode() + struct.pack("<3f", *pivot))
        f.write(struct.pack("<I", len(verts)) + b"".join(verts))
        f.write(struct.pack("<I", len(tris)) + struct.pack(f"<{len(tris)}H", *tris))
    print(f"{path}: {len(verts)} vertices, {len(tris) // 3} triangles")


# --------------------------------------------------------------------------- renders

def pose(ob, opened, flip=0.0):
    """Moves the merged mesh into an open pose, the same hinge turns the client writes to the bones."""
    me = ob.data
    bones = me.attributes["bone"].data
    base = [v.co.copy() for v in me.vertices]
    turns = {LID: opened, PAGE_A: opened * min(max(flip * 1.4, 0.0), 1.0), PAGE_B: opened * min(max(flip * 1.4 - 0.4, 0.0), 1.0), SPINE: -opened * 0.5}
    for i, v in enumerate(me.vertices):
        a = turns.get(bones[i].value)
        if a:
            rot = Matrix.Rotation(-a * math.pi * 0.985, 3, "Z")
            v.co = rot @ (base[i] - HINGE) + HINGE
    return base


def unpose(ob, base):
    for v, co in zip(ob.data.vertices, base):
        v.co = co


def studio():
    scene = bpy.context.scene
    world = scene.world
    world.use_nodes = True
    bg = world.node_tree.nodes["Background"]
    bg.inputs["Color"].default_value = (0.16, 0.19, 0.27, 1)
    bg.inputs["Strength"].default_value = 0.9
    for name, rot, energy, color in (("key", (58, 0, -128), 3.6, (1.0, 0.86, 0.66)), ("fill", (70, 0, -52), 1.0, (0.6, 0.72, 1.0)), ("rim", (30, 0, 110), 3.0, (0.55, 0.7, 1.0))):
        light = bpy.data.lights.new(name, "SUN")
        light.energy, light.color, light.angle = energy, color, 0.3
        o = bpy.data.objects.new(name, light)
        o.rotation_euler = [math.radians(a) for a in rot]
        bpy.context.collection.objects.link(o)


def shoot(path, at, look, size, lens=85, samples=48):
    scene = bpy.context.scene
    cam = bpy.data.cameras.new("cam")
    cam.lens = lens
    o = bpy.data.objects.new("cam", cam)
    o.location = at
    o.rotation_euler = (Vector(look) - Vector(at)).to_track_quat("-Z", "Y").to_euler()
    bpy.context.collection.objects.link(o)
    scene.camera = o
    scene.cycles.samples = samples
    scene.cycles.use_denoising = True
    scene.render.film_transparent = True
    scene.render.resolution_x, scene.render.resolution_y = size
    scene.view_settings.view_transform = "Standard"
    scene.render.filepath = path
    bpy.ops.render.render(write_still=True)
    bpy.data.objects.remove(o)
    from PIL import Image, ImageOps
    ImageOps.mirror(Image.open(path)).save(path)


def icon(out, tier, ob):
    """The inventory picture: the closed book at a three-quarter turn, filling the square, on a tier glow."""
    from PIL import Image, ImageFilter
    path = os.path.join(out, f"{tier}_icon_raw.png")
    ob.rotation_euler = (0, math.radians(-12), math.radians(-24))
    reach = {"metal": 122, "fab": 122, "tek": 130}[tier]
    sky = bpy.context.scene.world.node_tree.nodes["Background"].inputs["Strength"]
    sky.default_value, before = 2.4, sky.default_value
    shoot(path, (-reach, 0, 0), (0, 0, 0), (512, 512), lens=150, samples=96)
    ob.rotation_euler = (0, 0, 0)
    sky.default_value = before
    book = Image.open(path).convert("RGBA")
    a = book.getchannel("A")
    halo_col = {"metal": (255, 150, 40), "fab": (40, 255, 165), "tek": (50, 165, 255)}[tier]
    halo = Image.new("RGBA", book.size, halo_col + (0,))
    halo.putalpha(a.filter(ImageFilter.MaxFilter(9)).filter(ImageFilter.GaussianBlur(16)).point(lambda v: int(v * 0.85)))
    edge = Image.new("RGBA", book.size, (6, 8, 12, 0))
    edge.putalpha(a.filter(ImageFilter.MaxFilter(7)))
    full = Image.alpha_composite(Image.alpha_composite(halo, edge), book)
    full.resize((256, 256), Image.LANCZOS).save(os.path.join(out, f"{tier}_icon.png"), optimize=True)
    os.remove(path)


MATS = {}
_init = Mat.__init__


def _tracked(self, name, *a, **kw):
    _init(self, name, *a, **kw)
    MATS[self.m.name] = self


Mat.__init__ = _tracked


def main():
    args = sys.argv[1:]
    out = args[0]
    os.makedirs(out, exist_ok=True)
    size = int(args[args.index("--size") + 1]) if "--size" in args else 1024
    tiers = [args[args.index("--tier") + 1]] if "--tier" in args else list(TIERS)
    for tier in tiers:
        bpy.ops.wm.read_factory_settings(use_empty=True)
        bpy.context.scene.world = bpy.data.worlds.new("w")
        MATS.clear()
        PARTS.clear()
        TIERS[tier]()
        ob = merge()
        unwrap(ob)
        if "--render-only" not in args:
            bake(ob, out, tier, size)
            export(ob, os.path.join(out, f"{tier}.mesh"))
        studio()
        icon(out, tier, ob)
        shoot(os.path.join(out, f"{tier}_closed.png"), (-112, 26, 20), (0, 0, 0), (640, 720))
        base = pose(ob, 1.0, 0.45)
        shoot(os.path.join(out, f"{tier}_open.png"), (-128, -W / 2, 24), (0, -W / 2, 0), (960, 640), lens=80)
        unpose(ob, base)
        print("done", tier, flush=True)


main()
