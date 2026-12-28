"""The graphics card of the particles it moves, without one: ARK's own compiled shader (`shader.py`) run on what ARK itself hands
over, tick by tick, in the order `FFXSystem::SimulateGPUParticles` has. A spot of the card's memory is a particle, sixteen to a tile."""
import re
import struct
from pathlib import Path

import numpy as np

from particle_objects import GPU, read_effects, words
from shader import FLOAT, Shader, shaders, smooth

# The game's own shader file, 2.9 MB, as `tools/world-files.sh` or a player's install has it.
CACHE = Path.home() / ".cache/openark/globalshadercache-pcd3d_sm5.bin"
FIELDS = Path.home() / ".cache/openark/effect-fields"
ROOM, WIDE = 16, 256
HANDED = "FGPUSpriteDynamicEmitterData"


def floats(bits):
    return np.array(bits, np.uint32).view(FLOAT)


def halved(x):
    """As Direct3D writes a number into a picture of half floats: what does not fit is cut off, not rounded."""
    near = x.astype(np.float16)
    return np.where(np.abs(near.astype(FLOAT)) > np.abs(x), np.nextafter(near, np.float16(0)), near)


def field(reference):
    """What a field of forces says of itself, and its arrows: `[high, deep, across, 4]`."""
    path = FIELDS / (re.sub("^/Game/", "ShooterGame/Content/", reference.split("'")[1].split(".")[0]) + ".uasset")
    said = {p["name"]: p["value"] for e in next(iter(read_effects([path])))["exports"] for p in e["props"]}
    x, y, z = said["SizeX"], said["SizeY"], said["SizeZ"]
    data = path.read_bytes()
    # The arrows are the last of the file, before its closing mark.
    arrows = np.frombuffer(data[len(data) - 4 - 8 * x * y * z:-4], np.float16).reshape(z, y, x, 4).astype(FLOAT)
    return said, arrows


class Handed:
    """All an effect hands the card, tick by tick, as numbers: `ticks` has for each a list of `(emitter, step, forces, tiles)`,
    the tiles to wipe and the particles born."""

    def __init__(self, a, fields):
        self.a, self.fields = a, fields
        self.rows, self.sheets, self.field_of, self.ticks = [], {}, {}, []
        # The curves a new emitter brings go in a row of their own each.
        a.answer("FParticleCurveTexture::AddCurve", self._curve)

    def _curve(self, a):
        to, samples = a.arg(1), a.arg(2)
        count = a.i32(samples + 8)
        a.write(to, struct.pack("<3H", 0, len(self.rows), count))
        if count:
            row = np.zeros((WIDE, 4), np.int64)
            row[:count] = np.frombuffer(a.read(a.u64(samples), 4 * count), np.uint8).reshape(-1, 4)[:, [2, 1, 0, 3]]
            self.rows.append(row)
        return to

    def _sheet(self, emitter):
        """The numbers ARK gives the shader once for an emitter."""
        a = self.a
        module = a.get(emitter, GPU, "EmitterInfo") - a.layouts.field("UParticleModuleTypeDataGpu", "EmitterInfo")[0]
        mine = a.alloc(a.layouts.size("FGPUSpriteResources"), "FGPUSpriteResources")
        a.call("SetGPUSpriteResourceData", mine, module + a.layouts.field("UParticleModuleTypeDataGpu", "ResourceData")[0])
        return self._four("FParticleSimulationParameters", mine + a.layouts.field("FGPUSpriteResources", "SimulationParameters")[0])

    def _four(self, kind, at):
        return floats(words(self.a, at, self.a.layouts.size(kind))).reshape(-1, 4).copy()

    def _forces(self, emitter, d):
        """The field of forces that goes with the emitter, as ARK's own code tells the shader of it."""
        a, kind = self.a, "FVectorFieldUniformParameters"
        info = a.get(emitter, GPU, "EmitterInfo") + a.layouts.field("FGPUSpriteEmitterInfo", "LocalVectorField")[0]
        at = a.get(info, "FGPUSpriteLocalVectorFieldInfo", "Field")
        if not at:
            return None
        name = next(n for n, where in a.assets.items() if where == at)
        if name not in self.fields:
            self.fields[name] = field(name)
        said = self.fields[name][0]
        strength = said.get("Intensity", 1.0)
        if a.get(d, HANDED, "LocalVectorFieldIntensity") * strength == 0:
            return None
        self.field_of[emitter] = name
        mark = a.mark()
        resource, instance, told = (a.alloc(a.layouts.size(k), k) for k in ("FVectorFieldResource", "FVectorFieldInstance", kind))
        for n in "XYZ":
            a.set(resource, "FVectorFieldResource", f"Size{n}", said[f"Size{n}"])
        a.set(resource, "FVectorFieldResource", "Intensity", strength)
        a.write(resource + a.layouts.field("FVectorFieldResource", "LocalBounds")[0], struct.pack("<6f", *(float(said["Bounds"][e][n]) for e in ("Min", "Max") for n in "XYZ")))
        a.set(instance, "FVectorFieldInstance", "Resource", resource)
        for to, frm in (("Intensity", "LocalVectorFieldIntensity"), ("Tightness", "LocalVectorFieldTightness"), ("bTileX", "bLocalVectorFieldTileX"), ("bTileY", "bLocalVectorFieldTileY"), ("bTileZ", "bLocalVectorFieldTileZ")):
            a.set(instance, "FVectorFieldInstance", to, a.get(d, HANDED, frm))
        a.call("FVectorFieldInstance::UpdateTransforms", instance, d + a.layouts.field(HANDED, "LocalVectorFieldToWorld")[0])
        a.call("SetParametersForVectorField", told, instance, 1.0, -1.0, 0)
        a.set(told, kind, "Count", 1)
        numbers = self._four(kind, told)
        a.release(mark)
        return numbers

    def tick(self, emitters):
        """`emitters` is `[(emitter, what its GetDynamicData gave)]`."""
        a, moved, wipe, born = self.a, [], [], []
        for emitter, d in emitters:
            if emitter not in self.sheets:
                self.sheets[emitter] = self._sheet(emitter)
            at = lambda name: d + a.layouts.field(HANDED, name)[0]
            tiles = self._list(emitter + a.layouts.field(GPU, "AllocatedTiles")[0], 4)[:, 0]
            step = floats(words(a, at("PerFrameSimulationParameters"), 44) + (0,)).reshape(3, 4)
            moved.append((emitter, step, self._forces(emitter, d), tiles.astype(np.int64)))
            wipe.append(self._list(at("TilesToClear"), 4)[:, 0].astype(np.int64))
            born.append(self._list(at("NewParticles"), a.layouts.size("FNewParticle")))
        self.ticks.append((moved, wipe, born))

    def _list(self, at, each):
        count = self.a.i32(at + 8)
        return np.array(words(self.a, self.a.u64(at), each * count) if count else (), np.uint32).reshape(count, each // 4)


def play(effects, fields, taken):
    """Moves the particles of many effects at once. Of each, after every tick in `taken`: how many live, their middle, their middle
    speed, and how far from that middle they are (the root of the middle square)."""
    moves = Shader(shaders(CACHE)("TParticleSimulationPS<false>"))
    # Every effect has memory of its own, one after another in one line, and every emitter a number.
    first, rows, row_of, number, sheets, volume_of = [], [], [], {}, [], []
    names = sorted(fields)
    volumes = [smooth(fields[n][1]) for n in names]
    size = 0
    for k, e in enumerate(effects):
        first.append(size)
        size += ROOM * (1 + max((int(t.max()) for tick in e.ticks for (_, _, _, t) in tick[0] if len(t)), default=0))
        for emitter, sheet in e.sheets.items():
            number[k, emitter] = len(sheets)
            row_of.append(sum(map(len, rows)))
            sheets.append(sheet)
            volume_of.append(names.index(e.field_of[emitter]) if emitter in e.field_of else -1)
        rows.append(e.rows)
    held = np.stack([r for more in rows for r in more] or [np.zeros((WIDE, 4), np.int64)])
    sheets, row_of, volume_of = np.stack(sheets), np.array(row_of), np.array(volume_of)
    place, speed, habits = (np.zeros((size, 4), FLOAT) for _ in range(3))
    out = [[] for _ in effects]
    spots_of = lambda k, tiles: first[k] + (tiles[:, None] * ROOM + np.arange(ROOM)).ravel()
    for n in range(taken[-1]):
        steps = np.zeros((len(sheets), 3, 4), FLOAT)
        forces = np.zeros((len(sheets), 45, 4), FLOAT)
        spots, draw, owner = [], [], []
        for k, e in enumerate(effects):
            for emitter, step, force, tiles in e.ticks[n][0] if n < len(e.ticks) else ():
                i = number[k, emitter]
                steps[i] = step
                if force is not None:
                    forces[i] = force
                spots.append(spots_of(k, tiles))
                draw.append(np.full(len(spots[-1]), i))
                owner.append(np.full(len(spots[-1]), k))
        if spots:
            spots, draw, owner = np.concatenate(spots), np.concatenate(draw), np.concatenate(owner)

            def curve(at):
                # What lies between two texels of eight bits is each card's own affair. This is the software card ours is asked on:
                # it counts in whole 256ths, of a texel and of a colour.
                x = np.rint(np.nan_to_num(np.clip(at[:, 0], -1, 2)) * FLOAT(WIDE * 256)).astype(np.int64) - 128
                low, part = x >> 8, (x & 255)[:, None]
                y = np.minimum(row_of[draw] + np.floor(at[:, 1] * FLOAT(WIDE)).astype(np.int64), len(held) - 1)
                texel = lambda x: held[y, np.clip(x, 0, WIDE - 1)]
                return ((texel(low) * (256 - part) + texel(low + 1) * part + 128) >> 8).astype(FLOAT) / FLOAT(255)

            def arrows(at):
                got = np.zeros((len(at), 4), FLOAT)
                for v in np.unique(volume_of[draw]):
                    if v >= 0:
                        mine = volume_of[draw] == v
                        got[mine] = volumes[v](at[mine])
                return got
            mine = lambda memory: lambda _: memory[spots]
            nothing = lambda at: np.zeros((len(at), 4), FLOAT)
            place[spots], fast = moves.run(draw, [steps, forces, sheets], [mine(place), mine(speed), mine(habits), curve, arrows, nothing, nothing, nothing], 2)
            speed[spots] = halved(fast)
        for k, e in enumerate(effects):
            if n >= len(e.ticks):
                continue
            for tiles in e.ticks[n][1]:
                gone = spots_of(k, tiles)
                place[gone], speed[gone] = (0, 0, 0, 2), 0
            for new in e.ticks[n][2]:
                f = new.view(FLOAT)
                x, y = (np.rint(f[:, c] * 1024).astype(np.int64) for c in (16, 17))
                to = first[k] + (y // 4 * WIDE + x // 4) * ROOM + y % 4 * 4 + x % 4
                place[to], speed[to] = f[:, :4], halved(f[:, 4:8])
                habits[to] = np.rint(np.clip(f[:, 12:16], 0, 1) * 255) / FLOAT(255)
        if n + 1 in taken:
            for k in range(len(effects)):
                mine = spots[owner == k] if len(spots) else np.zeros(0, np.int64)
                mine = mine[place[mine, 3] < 1]
                p, v = place[mine, :3].astype(np.float64), speed[mine, :3].astype(np.float64)
                middle = p.mean(0) if len(mine) else np.zeros(3)
                pace = v.mean(0) if len(mine) else np.zeros(3)
                wide = np.sqrt(((p - middle) ** 2).sum(1).mean()) if len(mine) else 0.0
                out[k] += [len(mine), *map(float, middle), *map(float, pace), float(wide)]
    return out
