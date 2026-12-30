"""Runs ARK's compiled shaders and ours of them on the same made-up inputs, on a graphics card made of software, and compares
every number that comes out.

What ARK's bytecode does is told by `shader_reference.py`. Both are given the same constants, textures, buffers and corners. `shader_answers.py` hands out the work; this is one worker, which can
be stopped when a program never ends."""
import json
import re
import struct
import sys
import time
from pathlib import Path

import numpy as np
import wgpu

U, T, B, S = wgpu.ShaderStage, wgpu.TextureUsage, wgpu.BufferUsage, wgpu.TextureSampleType
SIDE = 8  # pixels each way
ROUNDS = 3  # different inputs each shader is asked with
MOST = 400  # and how many at most, for one that writes little on those
SPOKEN = 3  # in how many of them each thing it gives is to say something before no more are asked
PATIENCE = 30  # seconds after which no further round is begun
VERTICES = 24
CLEAR = -77.25
ENTRIES = 8192
GROUPS = 2, 2, 1
CALM = "--calm" in sys.argv  # only small whole numbers, for programs that count up to them again and again
TARGETS = 7
# How far two numbers may be apart and count as one but for rounding: the two take their sums in another order.
NEAR = 2e-3


class Odd(Exception):
    """Why a shader cannot be asked this way."""


# ---- what each of the two takes and gives ----

def reference(text):
    """The interface of the reference, from its SPIR-V."""
    names = {i: n for i, n in re.findall(r'OpName (%\d+) "(\w+)"', text)}
    binding = {i: int(b) for i, b in re.findall(r"OpDecorate (%\d+) Binding (\d+)", text)}
    place = {i: int(b) for i, b in re.findall(r"OpDecorate (%\d+) Location (\d+)", text)}
    built = dict(re.findall(r"OpDecorate (%\d+) BuiltIn (\w+)", text))
    flat = set(re.findall(r"OpDecorate (%\d+) Flat", text))
    straight = set(re.findall(r"OpDecorate (%\d+) NoPerspective", text))
    kinds = {i: rest.split() for i, rest in re.findall(r"(%\d+) = OpType(.*)", text)}
    whole = {i: int(v) for i, v in re.findall(r"(%\d+) = OpConstant %\d+ (\d+)$", text, re.M)}
    variables = {i: (kinds[p][2], where) for i, p, where in re.findall(r"(%\d+) = OpVariable (%\d+) (\w+)", text)}
    against, listed = set(), dict(re.findall(r"^; list (\w+) (\w+)", text, re.M))
    loaded = dict(re.findall(r"(%\d+) = OpLoad %\d+ (%\d+)", text))
    joined = {i: (loaded.get(a), loaded.get(b)) for i, a, b in re.findall(r"(%\d+) = OpSampledImage %\d+ (%\d+) (%\d+)", text)}
    for j in re.findall(r"Op(?:ImageSampleDref\w+|ImageDrefGather) %\d+ (%\d+)", text):
        against.update(joined[j])
    out = {"cb": {}, "s": {}, "t": {}, "u": {}, "in": [], "out": [], "ids": names}
    for v, (kind, where) in variables.items():
        k = kinds[kind]
        n = names.get(v, "")
        if n in listed:
            out[n[0]][int(n[1:])] = (binding[v], "Buffer", {"Float": "Float", "Int0": "Uint", "Int1": "Int"}[listed[n]], False, False, "")
        elif where == "Uniform" and v in binding and n.startswith("cb"):
            array = kinds[k[1]]
            out["cb"][int(re.match(r"cb(\d+)", n)[1])] = (binding[v], whole[array[2]])
        elif where == "UniformConstant" and k[0] == "Sampler":
            out["s"][int(n[1:])] = (binding[v], v in against)
        elif where == "UniformConstant" and k[0] == "Image":
            of = kinds[k[1]]
            sampled = of[0] if of[0] == "Float" else "Int" if of[2] == "1" else "Uint"
            out["u" if k[6] == "2" else "t"][int(re.match(r"[tu](\d+)", n)[1])] = (binding[v], k[2] + ("Array" if k[4] == "1" else ""), sampled, k[5] == "1", v in against, k[7])
        elif where in ("Input", "Output"):
            wide, base = (int(k[2]), kinds[k[1]]) if k[0] == "Vector" else (1, k)
            if base[0] not in ("Float", "Int"):
                base = ["Bool"]
            kind = base[0] if base[0] != "Int" else "Int" if base[2] == "1" else "Uint"
            out["in" if where == "Input" else "out"].append((place.get(v), built.get(v), kind, wide, v in flat, v in straight, v))
    return out


def ours(text):
    """The interface of ours, from its WGSL."""
    out = {"cb": {}, "s": {}, "t": {}, "u": {}, "in": [], "out": []}
    for binding, name, kind in re.findall(r"@binding\((\d+)\) var(?:<[\w, ]+>)? (\w+): ([^;]+);", text):
        m = re.fullmatch(r"(cb|s|t|u)(\d+)", name)
        if not m:
            raise Odd(f"ours binds {name}")
        out[m[1]][int(m[2])] = (int(binding), kind)
    for part, name in (("in", "DxbcIn"), ("out", "DxbcOut")):
        m = re.search(r"struct " + name + r" \{(.*?)\};", text, re.S)
        for where, field, kind in re.findall(r"(@[\w()]+(?: @[\w()]+)*) (\w+): ([^,]+),", m[1] if m else ""):
            out[part].append((where, field, kind))
    return out


# ---- the inputs ----

def whole_places(text):
    """What ARK reads as whole numbers though it is held as a fraction: constants as (buffer, rows, lane), lists by their name. Every
    number is followed through the program's registers, in the order of its text, to where its bits are taken as a whole one."""
    names = dict(re.findall(r'OpName (%\d+) "((?:cb\d+_|[tu])\d+)"', text))
    kinds = {i: rest.split() for i, rest in re.findall(r"(%\d+) = OpType(.*)", text)}
    number = {i: int(v) for i, v in re.findall(r"(%\d+) = OpConstant %\d+ (\d+)$", text, re.M)}
    whole_kinds = {i for i, k in kinds.items() if k[0] == "Int" or k[0] == "Vector" and kinds[k[1]][0] == "Int"}
    # A row counted from a fixed one is taken for the few from there on.
    added = {i: (a, b) for i, a, b in re.findall(r"(%\d+) = OpIAdd %\d+ (%\d+) (%\d+)", text)}
    same = dict(re.findall(r"(%\d+) = OpBitcast %\d+ (%\d+)", text))
    held, spot, memory, out = {}, {}, {}, set()
    for line in text.splitlines():
        w = line.split()
        if w[:1] == ["OpStore"] and w[1] in spot:
            var, lane = spot[w[1]]
            if not isinstance(var, tuple) and lane is not None:
                memory[var, lane] = held.get(w[2], [None])[0]
        elif w[:1] == ["OpStore"]:
            for k, one in enumerate(held.get(w[2], [None] * 4)):
                memory[w[1], k] = one
        if len(w) < 5 or w[1] != "=":
            continue
        me, op, args = w[0], w[2], w[4:]
        if op in ("OpAccessChain", "OpInBoundsAccessChain"):
            name, at = names.get(args[0], ""), [number.get(x) for x in args[1:]]
            if name.startswith("cb"):
                rows = (at[1],) if len(at) > 1 and at[1] is not None else ()
                if len(at) > 1 and not rows:
                    parts = [number.get(same.get(x, x)) for x in added.get(args[2], ())]
                    rows = next((tuple(range(x, x + 4)) for x in parts if x is not None), ())
                if rows:
                    spot[me] = ("constant", int(re.match(r"cb(\d+)", name)[1]), rows), at[2] if len(at) > 2 else None
            elif name:
                spot[me] = ("list", name), None
            elif args[0] in spot and isinstance(spot[args[0]][0], tuple):
                spot[me] = spot[args[0]][0], at[0]
            elif len(at) == 1:
                spot[me] = args[0], at[0]
        elif op == "OpLoad" and args[0] in spot:
            var, lane = spot[args[0]]
            if not isinstance(var, tuple):
                held[me] = [memory.get((var, lane))]
            elif var[0] == "list":
                held[me] = [var[1]]
            else:
                held[me] = [(*var[1:], k) for k in ([lane] if lane is not None else range(4))]
        elif op == "OpLoad":
            held[me] = [memory.get((args[0], k)) for k in range(4)]
        elif op == "OpCompositeConstruct":
            held[me] = [x for a in args for x in held.get(a, [None])]
        elif op == "OpVectorShuffle":
            both = held.get(args[0], [None] * 4) + held.get(args[1], [None] * 4)
            held[me] = [both[int(k)] if int(k) < len(both) else None for k in args[2:]]
        elif op == "OpCompositeExtract" and args[0] in held:
            held[me] = [held[args[0]][int(args[1])]] if int(args[1]) < len(held[args[0]]) else [None]
        elif op == "OpSelect":
            held[me] = [x or y for x, y in zip(held.get(args[1], [None] * 4), held.get(args[2], [None] * 4))]
        elif op == "OpBitcast" and args[0] in held:
            if w[3] in whole_kinds:
                out.update(x for x in held[args[0]] if x)
            else:
                held[me] = held[args[0]]
    return out


class Inputs:
    """One round's inputs, the same for both."""

    def __init__(self, dv, theirs, whole, round_):
        self.dv, self.rng, self.whole, self.round = dv, np.random.default_rng([7, round_]), whole, round_
        self.kept = {}

    def numbers(self, *shape):
        """The first round has what most of a picture is made of, the others also what is below nought and large."""
        x = self.rng.random(shape, dtype=np.float32)
        if CALM:
            # Ordered small non-negative numbers so unsigned range differences (e.g. total - lod0) do not underflow into huge loops.
            size = np.float32([3.0, 4.0, 2.0][self.round]) if self.round < ROUNDS else self.rng.choice(np.float32([0, 0.5, 1, 2, 4]), (*shape[:-1], 1))
            return np.sort(size * x, axis=-1)
        if self.round >= ROUNDS:
            if self.round % 2 == 1:
                # Per-lane positive scales so constant rows packing small counts beside world-scale distances open together.
                size = self.rng.choice(np.float32([1, 1, 2, 1000, 100000]), shape)
                return size * x
            # Then each line of numbers is of a size of its own, with one sign or both, so that what is gated by them opens.
            size = self.rng.choice(np.float32([0, 0.01, 1, 1, 10, 1000, 100000]), (*shape[:-1], 1))
            return size * (x * 2 - self.rng.integers(0, 3, (*shape[:-1], 1)).astype(np.float32))
        return x if self.round == 0 else x * 3 - 1 if self.round == 1 else np.float32(np.exp(x * 8 - 4))

    def constants(self, k):
        if k not in self.kept:
            x = self.numbers(4096, 4).copy()
            bits = x.view(np.uint32)
            for b, rows, c in sorted(x for x in self.whole if isinstance(x, tuple)):
                for row in rows if b == k else ():
                    if self.round < ROUNDS:
                        bits[row, c] = self.rng.integers(0, 4)
                    elif self.round % 2 == 1 and not CALM:
                        bits[row, c] = self.rng.choice([0, 0, 1, 2])
                    else:
                        bits[row, c] = self.rng.choice([0, 1, 2, 4] if CALM else [0, 1, 2, 4, 16, 64])
            buf = self.dv.create_buffer_with_data(data=x.tobytes(), usage=B.UNIFORM)
            self.kept[k] = buf
        return self.kept[k]

    def texture(self, k, dim, sampled, many, depth):
        key = "t", k, dim, sampled, many, depth
        if key in self.kept:
            return self.kept[key]
        cube, layers = dim.startswith("Cube"), 6 if dim == "Cube" else 12 if dim == "CubeArray" else 4 if dim in ("2DArray", "3D") else 1
        # Later ones are as wide as what is looked up by whole places in ARK's own: its pieces of land.
        edge = 256 if dim == "2D" and self.round >= ROUNDS and not depth else 16
        size = (edge, edge, layers if dim != "3D" else 16)
        form = "depth32float" if depth else {"Float": "rgba32float", "Uint": "rgba32uint", "Int": "rgba32sint"}[sampled]
        if many:
            self.kept[key] = self.samples(sampled)
            return self.kept[key]
        levels = 1 if depth else 3
        t = self.dv.create_texture(size=size, format=form, dimension="3d" if dim == "3D" else "2d", mip_level_count=levels,
                                   usage=T.TEXTURE_BINDING | T.COPY_DST | (T.RENDER_ATTACHMENT if depth else 0))
        if depth:
            enc = self.dv.create_command_encoder()
            for layer in range(size[2]):
                view = t.create_view(dimension="2d", base_array_layer=layer, array_layer_count=1)
                enc.begin_render_pass(color_attachments=[], depth_stencil_attachment={"view": view, "depth_clear_value": 0.3 + 0.05 * layer, "depth_load_op": "clear", "depth_store_op": "store"}).end()
            self.dv.queue.submit([enc.finish()])
        else:
            for level in range(levels):
                w, d = edge >> level, size[2] >> level if dim == "3D" else size[2]
                # Most pictures hold what lies between nought and one.
                plain = self.round >= ROUNDS and (self.round % 2 == 1 and not CALM or self.rng.random() < 0.5)
                data = self.rng.random((d, w, w, 4), dtype=np.float32) if plain and sampled == "Float" else self.numbers(d, w, w, 4) if sampled == "Float" else self.rng.integers(0, 4, (d, w, w, 4), dtype=np.uint32)
                self.dv.queue.write_texture({"texture": t, "mip_level": level}, data.tobytes(), {"bytes_per_row": 16 * w, "rows_per_image": w}, (w, w, d))
        self.kept[key] = t.create_view(dimension={"2D": "2d", "2DArray": "2d-array", "3D": "3d", "Cube": "cube", "CubeArray": "cube-array", "1D": "1d"}[dim])
        return self.kept[key]

    def samples(self, sampled):
        """A picture of four samples a pixel, each painted with numbers of its own."""
        form, kind = ("rgba16float", "f32") if sampled == "Float" else ("rgba16uint", "u32")
        t = self.dv.create_texture(size=(16, 16, 1), format=form, sample_count=4, usage=T.TEXTURE_BINDING | T.RENDER_ATTACHMENT)
        code = f"""@vertex fn v(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {{ return vec4<f32>(array(-1.0, 3.0, -1.0)[i], array(-1.0, -1.0, 3.0)[i], 0.5, 1.0); }}
        @fragment fn f(@builtin(position) p: vec4<f32>, @builtin(sample_index) s: u32) -> @location(0) vec4<{kind}> {{
          let n = vec4<f32>(dot(floor(p.xy), vec2(3.7, 11.3)) + f32(s) * 5.1 + {self.round}.0) * vec4(1.3, 2.9, 4.3, 7.7);
          return {'fract(sin(n) * 43.75)' if kind == 'f32' else 'vec4<u32>(fract(sin(n) * 43.75) * 4.0)'}; }}"""
        m = self.dv.create_shader_module(code=code)
        p = self.dv.create_render_pipeline(layout="auto", vertex={"module": m, "entry_point": "v"}, primitive={"topology": "triangle-list"}, multisample={"count": 4}, fragment={"module": m, "entry_point": "f", "targets": [{"format": form}]})
        enc = self.dv.create_command_encoder()
        r = enc.begin_render_pass(color_attachments=[{"view": t.create_view(), "load_op": "clear", "store_op": "store", "clear_value": (0,) * 4}])
        r.set_pipeline(p)
        r.draw(3)
        r.end()
        self.dv.queue.submit([enc.finish()])
        return t.create_view()

    def entries(self, k, sampled):
        """A list's numbers, four an entry."""
        key = "l", k, sampled
        if key not in self.kept:
            # A list may hold both kinds side by side, so later it is now one and now the other.
            seen = (k if isinstance(k, str) else f"t{k}") in self.whole
            whole = sampled != "Float" or (seen if self.round < ROUNDS or seen and CALM else self.rng.random() < (0.5 if seen else 0.2))
            most = 4 if self.round < ROUNDS or CALM else int(self.rng.choice([2, 4, 16, 64]))
            x = self.rng.integers(0, most, (ENTRIES, 4), dtype=np.uint32) if whole else self.numbers(ENTRIES, 4)
            self.kept[key] = x.tobytes()
        return self.kept[key]

    def written(self, k, dim, sampled):
        """Something a program may write to, and how to read it back; one of its own for each of the two."""
        if dim == "Buffer":
            b = self.dv.create_buffer_with_data(data=self.entries(f"u{k}", sampled), usage=B.STORAGE | B.COPY_SRC)
            return {"buffer": b}, (np.frombuffer(self.entries(f"u{k}", sampled), np.uint32), lambda: np.frombuffer(self.dv.queue.read_buffer(b), np.uint32))
        if dim not in ("2D", "3D"):
            raise Odd(f"it writes to a picture of kind {dim}")
        size, cell = (64, 64, 16 if dim == "3D" else 1), np.float32 if sampled == "Float" else np.uint32
        t = self.dv.create_texture(size=size, dimension=dim.lower(), format=FORMS[sampled], usage=T.STORAGE_BINDING | T.COPY_SRC | T.COPY_DST | T.TEXTURE_BINDING)
        first = np.full((size[2], 64, 64, 4), 77, cell)
        self.dv.queue.write_texture({"texture": t}, first.tobytes(), {"bytes_per_row": 1024, "rows_per_image": 64}, size)
        return t.create_view(), (first.view(np.uint32), lambda: np.frombuffer(self.dv.queue.read_texture({"texture": t}, {"bytes_per_row": 1024, "rows_per_image": 64}, size), np.uint32))

    def sampler(self, against):
        if ("s", against) not in self.kept:
            self.kept["s", against] = self.dv.create_sampler(address_mode_u="repeat", address_mode_v="repeat", address_mode_w="repeat", mag_filter="linear", min_filter="linear", mipmap_filter="linear",
                                                             **({"compare": "less-equal"} if against else {}))
        return self.kept["s", against]


def bound(inputs, theirs, mine):
    """What each binding of one of the two is given: ours is told apart from the reference by `mine`."""
    out = []
    for k, (binding, *_) in (mine or theirs)["cb"].items():
        out.append((binding, {"buffer": inputs.constants(k)}))
    for k, (binding, *_) in (mine or theirs)["s"].items():
        out.append((binding, inputs.sampler(theirs["s"][k][1] if k in theirs["s"] else False)))
    for k, (binding, *kind) in (mine or theirs)["t"].items():
        if k not in theirs["t"]:
            raise Odd(f"ours reads a texture t{k} the reference does not")
        _, dim, sampled, many, depth, _ = theirs["t"][k]
        if dim == "Buffer":
            if ("b", k) not in inputs.kept:
                inputs.kept["b", k] = inputs.dv.create_buffer_with_data(data=inputs.entries(k, sampled), usage=B.STORAGE)
            out.append((binding, {"buffer": inputs.kept["b", k]}))
            continue
        # The same picture, given as a depth or as plain numbers: ours may read either way.
        out.append((binding, inputs.texture(k, dim, sampled, many, depth)))
    back = {}
    for k, (binding, *_) in (mine or theirs)["u"].items():
        _, dim, sampled, *_ = theirs["u"][k]
        thing, back[f"u{k}"] = inputs.written(k, dim, sampled)
        out.append((binding, thing))
    return out, {k: (*v, theirs["u"][int(k[1:])][2]) for k, v in back.items()}


def changed(back):
    """What was written: each list's or picture's numbers as they are now, and which are no longer what they were."""
    out = {}
    for k, (first, read, sampled) in back.items():
        now = read().reshape(-1, 4)
        out[k] = now.view(np.float32) if sampled == "Float" else now, now != first.reshape(-1, 4)
    return out


def group(dv, pipeline, entries):
    return dv.create_bind_group(layout=pipeline.get_bind_group_layout(0), entries=[{"binding": b, "resource": r} for b, r in entries]) if entries else None


TYPES = {("Float", 1): "f32", ("Uint", 1): "u32", ("Int", 1): "i32"} | {(k, n): f"vec{n}<{t}>" for k, t in (("Float", "f32"), ("Uint", "u32"), ("Int", "i32")) for n in (2, 3, 4)}


def corners(theirs, mine, rng, round_):
    """The program that gives the corners of the one triangle: every number that is not steady goes evenly over the picture."""
    fields, sets, given = [], [], {}
    for place, built, kind, wide, flat, straight, _ in theirs["in"]:
        if place is None:
            continue
        a = rng.random((3, 4)) * (1 if round_ == 0 else 3) - (0 if round_ == 0 else 1)
        if flat or kind != "Float":
            a[1] = a[2] = a[0]
        if kind != "Float":
            a = np.floor(np.abs(a) * 3)
        given[place] = kind, wide, flat, straight, a
    if mine is None:
        for place, (kind, wide, flat, straight, a) in given.items():
            how = " @interpolate(flat)" if flat or kind != "Float" else " @interpolate(linear)" if straight else ""
            fields.append(f"@location({place}){how} v{place}: {TYPES[kind, wide]},")
            cells = ", ".join(f"{TYPES[kind, 4]}({', '.join(repr(float(x)) if kind == 'Float' else str(int(x)) + ('u' if kind == 'Uint' else 'i') for x in row)})" for row in a)
            sets.append(f"var a{place} = array({cells}); o.v{place} = a{place}[i]{'.' + 'xyzw'[:wide] if wide < 4 else ''};")
    else:
        for where, field, kind in mine["in"]:
            m = re.search(r"@location\((\d+)\)", where)
            if not m:
                continue
            place = int(m[1])
            how = "".join(re.findall(r" @interpolate\([^)]*\)", where))
            fields.append(f"@location({place}){how} v{place}: {kind},")
            of, _, _, _, a = given.get(place, ("Float", 4, False, False, np.zeros((3, 4))))
            if "vec4<f32>" not in kind:
                raise Odd(f"ours takes {kind}")
            cell = (lambda x: repr(float(x))) if of == "Float" else (lambda x: f"bitcast<f32>({int(x)}{'u' if of == 'Uint' else 'i'})")
            sets.append(f"var a{place} = array({', '.join('vec4<f32>(' + ', '.join(map(cell, row)) + ')' for row in a)}); o.v{place} = a{place}[i];")
    return ("struct O { @builtin(position) p: vec4<f32>, " + " ".join(fields) + " }\n@vertex fn main(@builtin(vertex_index) i: u32) -> O { var o: O; "
            "o.p = vec4<f32>(array(-1.0, 3.0, -1.0)[i], array(-1.0, -1.0, 3.0)[i], 0.5, 1.0); " + " ".join(sets) + " return o; }")


def widened(text):
    """The reference with every painted number of three made one of four: no picture here holds three."""
    kinds = {i: rest for i, rest in re.findall(r"(%\d+) = OpType(.*)", text)}
    n = 700000
    for v, p in re.findall(r"(%\d+) = OpVariable (%\d+) Output", text):
        m = re.fullmatch(r"Vector (%\d+) 3", kinds[kinds[p].split()[2] if len(kinds[p].split()) > 2 else kinds[p].split()[1]])
        if not m:
            continue
        three = kinds[p].split()[-1]
        four = next((i for i, k in kinds.items() if k == f"Vector {m[1]} 4"), None)
        add = [f"%{n} = OpTypePointer Private {three}", f"{v} = OpVariable %{n} Private", f"%{n + 2} = OpConstant {m[1]} 0"]
        if not four:
            four = f"%{n + 5}"
            add.append(f"{four} = OpTypeVector {m[1]} 4")
        made = next((i for i, k in kinds.items() if k == f"Pointer Output {four}"), f"%{n + 1}")
        if made == f"%{n + 1}":
            add.append(f"{made} = OpTypePointer Output {four}")
        add.append(f"%{n + 3} = OpVariable {made} Output")
        for part in re.findall(r"(%\d+) = OpTypePointer Output " + m[1] + r"\b", text):
            # Where one number of it is set, by a pointer into what is now the program's own.
            add.append(f"%{n + 4} = OpTypePointer Private {m[1]}")
            text = re.sub(r"(Op(?:InBounds)?AccessChain) " + part + " " + v + r"\b", rf"\1 %{n + 4} {v}", text)
        text = re.sub(r"(OpEntryPoint[^\n]*) " + v + r"\b", rf"\1 %{n + 3}", text)
        text = re.sub(r"(OpDecorate) " + v + " ", rf"\1 %{n + 3} ", text)
        text = re.sub(r".*" + v + r" = OpVariable (%\d+) Output.*\n", "", text)
        text = re.sub(r"(\n[^\n]*= OpFunction )", "\n" + "\n".join(add) + r"\1", text, count=1)
        text = re.sub(r"\n\s*OpReturn\n", f"\n%{n + 8} = OpLoad {three} {v}\n%{n + 9} = OpCompositeConstruct {four} %{n + 8} %{n + 2}\nOpStore %{n + 3} %{n + 9}\nOpReturn\n", text, count=1)
        n += 10
    return text


FORMS = {"Float": "rgba32float", "Uint": "rgba32uint", "Int": "rgba32sint"}


def picture(dv, module, entry, vertex, entries, outs, depth, wide):
    """What a pixel shader paints: every number of every target, and the depth if it gives one."""
    entries, back = entries
    count = max(outs) + 1 if outs else 0
    # A picture has as many numbers a pixel as the shader gives.
    cells = {k: {1: 1, 2: 2}.get(wide[f"o{k}"], 4) for k in outs}
    targets = [{"format": FORMS[outs[k]].replace("rgba", "rgba"[:cells[k]])} if k in outs else None for k in range(count)]
    pipeline = dv.create_render_pipeline(layout="auto", vertex={"module": dv.create_shader_module(code=vertex), "entry_point": "main"}, primitive={"topology": "triangle-list"},
                                         depth_stencil={"format": "depth32float", "depth_write_enabled": True, "depth_compare": "always"} if depth else None,
                                         fragment={"module": module, "entry_point": entry, "targets": targets})
    make = lambda form: dv.create_texture(size=(SIDE, SIDE, 1), format=form, usage=T.RENDER_ATTACHMENT | T.COPY_SRC)
    pictures = [make(t["format"]) if t else None for t in targets]
    deep = make("depth32float") if depth else None
    enc = dv.create_command_encoder()
    clear = lambda k: (CLEAR,) * 4 if outs[k] == "Float" else (77,) * 4
    p = enc.begin_render_pass(color_attachments=[{"view": t.create_view(), "load_op": "clear", "store_op": "store", "clear_value": clear(k)} if t else None for k, t in enumerate(pictures)],
                              depth_stencil_attachment={"view": deep.create_view(), "depth_clear_value": 0.123, "depth_load_op": "clear", "depth_store_op": "store"} if depth else None)
    p.set_pipeline(pipeline)
    if g := group(dv, pipeline, entries):
        p.set_bind_group(0, g)
    p.draw(3)
    p.end()
    dv.queue.submit([enc.finish()])
    read = lambda t, size, kind: np.frombuffer(dv.queue.read_texture({"texture": t}, {"bytes_per_row": SIDE * size, "rows_per_image": SIDE}, (SIDE, SIDE, 1)), kind)
    out = {f"o{k}": read(t, 4 * cells[k], np.float32 if outs[k] == "Float" else np.uint32).reshape(-1, cells[k]) for k, t in enumerate(pictures) if t}
    if depth:
        out["depth"] = read(deep, 4, np.float32).reshape(-1, 1)
    return {k: (x, x != np.float32(CLEAR) if x.dtype == np.float32 else x != 77) for k, x in out.items()} | changed(back)


def ask_pixels(dv, spirv, text, wgsl):
    theirs, mine = reference(text), ours(wgsl)
    whole = whole_places(text)
    outs = {o[0]: o[2] for o in theirs["out"] if o[0] is not None}
    depth = any(o[1] == "FragDepth" for o in theirs["out"])
    painted = {int(m[1]) for where, *_ in mine["out"] if (m := re.search(r"@location\((\d+)\)", where))}
    if painted != set(outs):
        return {"why": f"ours paints targets {sorted(painted)}, ARK's {sorted(outs)}"}
    if depth and not any("frag_depth" in where for where, *_ in mine["out"]):
        return {"why": "ours leaves out the depth ARK's gives"}
    module = [dv.create_shader_module(code=spirv), dv.create_shader_module(code=wgsl)]
    sheet = Sheet()
    for r in range(MOST):
        if r >= ROUNDS and sheet.speaks():
            break
        inputs = Inputs(dv, theirs, whole, r)
        seed = lambda: np.random.default_rng([9, r])
        wide = {f"o{o[0]}": o[3] for o in theirs["out"] if o[0] is not None}
        a = picture(dv, module[0], "main", corners(theirs, None, seed(), r), bound(inputs, theirs, None), outs, depth, wide)
        b = picture(dv, module[1], "dxbc_main", corners(theirs, mine, seed(), r), bound(inputs, theirs, mine), outs, depth, wide)
        sheet.compare(a, b, wide)
    return sheet.said()


# ---- vertex shaders ----

def told(text, wgsl, theirs):
    """Both programs with the corner's place handed on like any other number, and a place of our own in its stead."""
    spot = next((o for o in theirs["out"] if o[1] == "Position"), None)
    free = max([o[0] for o in theirs["out"] if o[0] is not None] + [-1]) + 1
    if spot:
        v = spot[6]
        kinds = {i: rest for i, rest in re.findall(r"(%\d+) = OpType(.*)", text)}
        four = next(i for i, k in kinds.items() if re.fullmatch(r"Vector %\d+ 4", k) and kinds[k.split()[1]] == "Float 32")
        one = kinds[four].split()[1]
        out = re.search(re.escape(v) + r" = OpVariable (%\d+)", text)[1]
        text = text.replace(f"OpDecorate {v} BuiltIn Position", f"OpDecorate {v} Location {free}\n OpDecorate %90001 BuiltIn Position")
        text = re.sub(r"(OpEntryPoint Vertex [^\n]*)", r"\1 %90001", text)
        text = re.sub(r"(\n[^\n]*= OpFunction )", f"\n%90002 = OpConstant {one} 0\n%90003 = OpConstant {one} 1\n%90004 = OpConstantComposite {four} %90002 %90002 %90002 %90003\n%90001 = OpVariable {out} Output" + r"\1", text, count=1)
        text = re.sub(r"\n(\s*OpReturn\n)", r"\nOpStore %90001 %90004\n\1", text)
    m = re.search(r"@builtin\(position\) (\w+)", wgsl)
    if bool(m) != bool(spot):
        raise Odd("only one of the two gives a place")
    if m:
        wgsl = wgsl.replace(m[0], f"@location({free}) {m[1]}").replace("struct DxbcOut {", "struct DxbcOut {\n  @builtin(position) own_place: vec4<f32>,")
        wgsl = re.sub(r"(\n\s*return dx_out;)", r"\n  dx_out.own_place = vec4<f32>(0.0, 0.0, 0.0, 1.0);\1", wgsl)
    return text, wgsl, free if spot else None


def handed(dv, module, entry, buffers, entries, outs):
    """What a vertex shader hands on for each corner, one corner a pixel of its own."""
    out = {}
    entries, back = entries
    if back:
        raise Odd("a corner's program writes to a list")
    places = sorted(outs)
    for first in range(0, len(places), TARGETS):
        some = places[first:first + TARGETS]
        full = lambda k: TYPES[outs[k][0], 4]
        spread = lambda k: f"i.v{k}" if outs[k][1] == 4 else f"{full(k)}(i.v{k}{', 0' * (4 - outs[k][1])})"
        painter = ("struct I { " + " ".join(f"@location({k}) {'@interpolate(flat) ' if outs[k][2] else '@interpolate(linear) ' if outs[k][3] else ''}v{k}: {TYPES[outs[k][:2]]}," for k in some) + " }\nstruct O { "
                   + " ".join(f"@location({n}) o{n}: {full(k)}," for n, k in enumerate(some)) + " }\n@fragment fn main(i: I) -> O { var o: O; " + " ".join(f"o.o{n} = {spread(k)};" for n, k in enumerate(some)) + " return o; }")
        pipeline = dv.create_render_pipeline(layout="auto", primitive={"topology": "point-list"},
                                             vertex={"module": module, "entry_point": entry, "buffers": [{"array_stride": 16, "step_mode": "vertex", "attributes": [{"format": form, "offset": 0, "shader_location": k}]} for k, form, _ in buffers]},
                                             fragment={"module": dv.create_shader_module(code=painter), "entry_point": "main", "targets": [{"format": FORMS[outs[k][0]]} for k in some]})
        pictures = [dv.create_texture(size=(1, 1, VERTICES), format=FORMS[outs[k][0]], usage=T.RENDER_ATTACHMENT | T.COPY_SRC) for k in some]
        g = group(dv, pipeline, entries)
        enc = dv.create_command_encoder()
        for i in range(VERTICES):
            p = enc.begin_render_pass(color_attachments=[{"view": t.create_view(dimension="2d", base_array_layer=i, array_layer_count=1), "load_op": "clear", "store_op": "store", "clear_value": (CLEAR,) * 4 if outs[k][0] == "Float" else (77,) * 4} for k, t in zip(some, pictures)])
            p.set_pipeline(pipeline)
            if g:
                p.set_bind_group(0, g)
            for n, (_, _, buf) in enumerate(buffers):
                p.set_vertex_buffer(n, buf)
            p.draw(1, 1, i, i % 5)
            p.end()
        dv.queue.submit([enc.finish()])
        for k, t in zip(some, pictures):
            out[f"o{k}"] = np.frombuffer(dv.queue.read_texture({"texture": t}, {"bytes_per_row": 16, "rows_per_image": 1}, (1, 1, VERTICES)), np.float32 if outs[k][0] == "Float" else np.uint32).reshape(-1, 4)
    return out


def ask_corners(dv, text, wgsl, assemble):
    theirs, mine = reference(text), ours(wgsl)
    whole = whole_places(text)
    text, wgsl, spot = told(text, wgsl, theirs)
    outs = {o[0]: (o[2], o[3], o[4], "linear" if o[5] else "") for o in theirs["out"] if o[0] is not None}
    if odd := [o[1] for o in theirs["out"] if o[0] is None and o[1] not in ("Position", "PointSize")]:
        raise Odd(f"it gives {odd[0]}, which only the graphics card takes")
    if spot is not None:
        outs[spot] = "Float", 4, False, ""
    given = {int(m[1]) for where, *_ in ours(wgsl)["out"] if (m := re.search(r"@location\((\d+)\)", where))}
    if given != set(outs):
        return {"why": f"ours hands on {sorted(given)}, ARK's {sorted(outs)}"}
    steady = {int(m[1]) for where, *_ in mine["out"] if "flat" in where and (m := re.search(r"@location\((\d+)\)", where))}
    own = {k: ("Float", 4, k in steady, "") for k in outs}
    module = [dv.create_shader_module(code=assemble(text)), dv.create_shader_module(code=wgsl)]
    sheet = Sheet()
    for r in range(MOST):
        if r >= ROUNDS and sheet.speaks():
            break
        inputs = Inputs(dv, theirs, whole, r)
        taken = {}
        for place, built, kind, wide, *_ in theirs["in"]:
            if place is not None:
                x = inputs.numbers(VERTICES, 4) if kind == "Float" else inputs.rng.integers(0, 4, (VERTICES, 4), dtype=np.uint32)
                taken[place] = dv.create_buffer_with_data(data=x.tobytes(), usage=B.VERTEX), kind, wide
        form = lambda kind, wide: {"Float": "float32", "Uint": "uint32", "Int": "sint32"}[kind] + (f"x{wide}" if wide > 1 else "")
        first = [(k, form(kind, wide), buf) for k, (buf, kind, wide) in taken.items()]
        # What ARK's names and never reads, ours takes: it gets something, and must not show it.
        spare = dv.create_buffer_with_data(data=inputs.numbers(VERTICES, 4).tobytes(), usage=B.VERTEX)
        second = [(int(m[1]), "float32x4", taken[int(m[1])][0] if int(m[1]) in taken else spare) for where, *_ in mine["in"] if (m := re.search(r"@location\((\d+)\)", where))]
        a = handed(dv, module[0], "main", first, bound(inputs, theirs, None), outs)
        b = handed(dv, module[1], "dxbc_main", second, bound(inputs, theirs, mine), own)
        for k, (kind, *_) in outs.items():
            if kind != "Float":
                b[f"o{k}"] = b[f"o{k}"].view(np.uint32)
        sheet.compare({k: (x, np.ones_like(x, bool)) for k, x in a.items()}, {k: (x, None) for k, x in b.items()}, {f"o{k}": o[1] for k, o in outs.items()})
    return sheet.said()


# ---- programs that only write to lists and pictures ----

def ask_work(dv, spirv, text, wgsl):
    theirs, mine = reference(text), ours(wgsl)
    whole = whole_places(text)
    module = [dv.create_shader_module(code=spirv), dv.create_shader_module(code=wgsl)]
    pipelines = [dv.create_compute_pipeline(layout="auto", compute={"module": m, "entry_point": e}) for m, e in zip(module, ("main", "dxbc_main"))]
    sheet = Sheet()
    for r in range(MOST):
        if r >= ROUNDS and sheet.speaks():
            break
        inputs, two = Inputs(dv, theirs, whole, r), []
        for pipeline, side in zip(pipelines, (None, mine)):
            entries, back = bound(inputs, theirs, side)
            enc = dv.create_command_encoder()
            p = enc.begin_compute_pass()
            p.set_pipeline(pipeline)
            p.set_bind_group(0, group(dv, pipeline, entries))
            p.dispatch_workgroups(*GROUPS)
            p.end()
            dv.queue.submit([enc.finish()])
            two.append(changed(back))
        sheet.compare(*two, {})
    return sheet.said()


# ---- the judgement ----

class Sheet:
    """Each output's numbers: how many are the same to the bit, the same but for rounding, and not; and in how many rounds it said anything."""

    def __init__(self):
        self.out, self.worst, self.rounds, self.begun = {}, [], 0, time.monotonic()

    def speaks(self):
        """Whether all has been said, or it takes too long."""
        return bool(self.out) and all(s[3] >= SPOKEN for s in self.out.values()) or time.monotonic() - self.begun > PATIENCE

    def compare(self, a, b, wide):
        for k in a:
            n = wide.get(k, 4)
            x, y, new = a[k][0][:, :n], b[k][0][:, :n], a[k][1][:, :n]
            same = x.view(np.uint32) == y.view(np.uint32)
            if x.dtype == np.float32:
                with np.errstate(all="ignore"):
                    same |= np.isnan(x) & np.isnan(y) | (x == y)
                    near = np.abs(x.astype(np.float64) - y) <= NEAR * np.maximum(1e-3, np.maximum(np.abs(x), np.abs(y)).astype(np.float64))
                said = np.isfinite(x) & new
            else:
                near, said = same, new
            s = self.out.setdefault(k, [0, 0, 0, 0])
            for i, those in enumerate((same, near & ~same, ~near & ~same)):
                s[i] += int(those.sum())
            s[3] += bool(said.any())
            if (~near & ~same).any() and len(self.worst) < 3:
                i, c = np.argwhere(~near & ~same)[0]
                self.worst.append(f"round {self.rounds}, {k}.{'xyzw'[c]} at {i}: ARK {x[i, c]!s}, ours {y[i, c]!s}")
        self.rounds += 1

    def said(self):
        return {"outputs": self.out, "worst": self.worst, "rounds": self.rounds}


def device():
    a = wgpu.gpu.request_adapter_sync()
    if "llvmpipe" not in a.info["device"]:
        raise SystemExit(f"this is to run on the graphics card made of software, not on {a.info['device']}")
    limits = "max-sampled-textures-per-shader-stage max-samplers-per-shader-stage max-storage-buffers-per-shader-stage max-uniform-buffers-per-shader-stage max-storage-textures-per-shader-stage max-color-attachment-bytes-per-sample max-inter-stage-shader-variables max-bindings-per-bind-group max-vertex-attributes max-vertex-buffers".split()
    return a.request_device_sync(required_features=["float32-filterable", "texture-adapter-specific-format-features"], required_limits={k: a.limits[k] for k in limits if k in a.limits})


def main():
    """`shader_run.py <folder>`: takes `<number> <stage>` lines and answers each with a line of JSON."""
    import subprocess
    folder = Path(sys.argv[1])
    dv = device()

    def assemble(text):
        done = subprocess.run(["spirv-as", "--preserve-numeric-ids", "--target-env", "spv1.0", "-o", "-", "-"], input=text.encode(), capture_output=True)
        if done.returncode:
            raise Odd(f"the reference is not put together: {done.stderr.decode()[:200]}")
        return done.stdout

    for line in sys.stdin:
        k, stage = line.split()
        try:
            text, wgsl = (folder / f"{k}.spvasm").read_text(), folder / f"{k}.wgsl"
            # What a picture is made of is its owner's to say; here every number is held whole.
            mine = wgsl.read_text().replace("rgba16float", "rgba32float") if wgsl.exists() else ""
            if not mine:
                said = {"why": "ours does not read it"}
            elif stage == "PS":
                said = ask_pixels(dv, assemble(widened(text)), text, mine)
            elif stage == "VS":
                said = ask_corners(dv, text, mine, assemble)
            elif stage == "CS":
                said = ask_work(dv, assemble(text), text, mine)
            else:
                said = {"why": f"no way to ask a {stage}: WGSL knows no program for whole triangles"}
        except Odd as e:
            said = {"why": str(e)}
        except (wgpu.GPUError, ValueError, KeyError, TypeError, StopIteration) as e:
            said = {"why": f"{type(e).__name__}: " + re.sub(r"\s+", " ", str(e))[:600]}
        print(json.dumps(said), flush=True)


if __name__ == "__main__":
    main()
