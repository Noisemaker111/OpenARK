"""The world ARK's functions trace against: a few flat faces, given to both sides.

ARK asks PhysX. Here its question is worked out exactly against planes, the same planes our server gets as triangles,
so a difference between the two is a difference in what they do with the ground and not in the ground.
"""
import math
import struct

from ark_image import Unanswered
from engine_calls import weak

LINE, BOX, SPHERE, CAPSULE = 0, 1, 2, 3
HIT = "FHitResult"


class Ground:
    """Planes, each a point on it and its slope, as the rise along X and along Y. As a landscape they are a surface and
    nothing below it: what is wholly under one touches nothing and falls away from it."""

    def __init__(self, w):
        self.a, self.planes, self.asked = w.ark, [], []
        # What a trace says it hit: a landscape's own collision, which nothing moves.
        self.actor = w.made("AActor", {})
        self.component = w.made("ULandscapeHeightfieldCollisionComponent", {})
        self.a.set(self.component, "UActorComponent", "bHasCachedOwner", 1)
        self.a.set(self.component, "UActorComponent", "CachedOwner", self.actor)
        # The air a body is in where no volume says otherwise. What it does to a falling body is in a settings file.
        air = self.a.alloc(self.a.layouts.size("ADefaultPhysicsVolume"), "ADefaultPhysicsVolume", zero=False)
        self.a.set(air, "ADefaultPhysicsVolume", "bWaterVolume", 0)
        # As `APhysicsVolume::APhysicsVolume` (0x02622570) sets it.
        self.a.set(air, "ADefaultPhysicsVolume", "PhysicsMinWalkableFloorZ", 1.0)
        self.a.set(w.world, "UWorld", "DefaultPhysicsVolume", air)
        self.install()

    def lay(self, *planes):
        self.planes, self.asked = [], []
        for x, y, z, rise_x, rise_y in planes:
            long = math.sqrt(rise_x * rise_x + rise_y * rise_y + 1)
            n = (-rise_x / long, -rise_y / long, 1 / long)
            self.planes.append((n, n[0] * x + n[1] * y + n[2] * z))

    def sweep(self, start, end, reach):
        """The first plane a shape moving from `start` to `end` meets. `reach(n)` is the shape's farthest point against a
        normal, from its middle."""
        best = None
        for n, d in self.planes:
            far = reach(n)
            middle = sum(a * b for a, b in zip(n, start)) - d
            gap = middle + sum(a * b for a, b in zip(n, far))
            top = middle + sum(a * b for a, b in zip(n, reach(tuple(-c for c in n))))
            going = sum(a * (e - s) for a, s, e in zip(n, start, end))
            if gap < 0 and top <= 0:
                if top + going > 0:
                    raise Unanswered("a sweep up through the ground from under it")
                continue
            if gap < 0:
                best = (0.0, n, far, True, -gap)
                break
            if going < 0 and gap <= -going and (best is None or gap / -going < best[0]):
                best = (gap / -going, n, far, False, 0.0)
        return best

    def touches(self, at, reach):
        for n, d in self.planes:
            middle = sum(a * b for a, b in zip(n, at)) - d
            low, high = (middle + sum(a * b for a, b in zip(n, reach(way))) for way in (n, tuple(-c for c in n)))
            if low < 0 < high:
                return True
        return False

    def reach(self, shape):
        """The lowest point of an `FCollisionShape` against a normal, from its middle."""
        a = self.a
        kind = a.u32(shape)
        x, y, z = struct.unpack("<3f", a.read(shape + 4, 12))
        if kind == LINE:
            return lambda n: (0.0, 0.0, 0.0)
        if kind == SPHERE:
            return lambda n: tuple(-x * c for c in n)
        if kind == CAPSULE:
            # Radius, then half the whole height.
            stem = max(y - x, 0.0)
            return lambda n: (-x * n[0], -x * n[1], -x * n[2] - math.copysign(stem, n[2]))
        if kind == BOX:
            return lambda n: tuple(-math.copysign(h, c) if c else 0.0 for h, c in zip((x, y, z), n))
        raise Unanswered(f"collision shape {kind}")

    def answer(self, out, start, end, hit):
        """Fills ARK's `FHitResult` and returns whether something was hit."""
        a = self.a
        self.asked.append((start, end, hit))
        a.write(out, bytes(a.layouts.size(HIT)))
        put = lambda field, v: a.write(out + a.layouts.field(HIT, field)[0], struct.pack("<3f", *v))
        put("TraceStart", start)
        put("TraceEnd", end)
        none = struct.pack("<ii", -1, 0)
        for field in ("PhysMaterial", "Actor", "Component"):
            a.write(out + a.layouts.field(HIT, field)[0], none)
        if hit is None:
            a.set(out, HIT, "Time", 1.0)
            put("Location", end)
            return 0
        t, n, far, inside, deep = hit
        at = tuple(s + (e - s) * t for s, e in zip(start, end))
        a.set(out, HIT, "bBlockingHit", 1)
        a.set(out, HIT, "bStartPenetrating", int(inside))
        a.set(out, HIT, "Time", t)
        a.set(out, HIT, "PenetrationDepth", deep)
        put("Location", at)
        put("ImpactPoint", tuple(p + f for p, f in zip(at, far)))
        put("Normal", n)
        put("ImpactNormal", n)
        for field, obj in (("Actor", self.actor), ("Component", self.component)):
            a.write(out + a.layouts.field(HIT, field)[0], weak(a, obj))
        return 1

    def install(self):
        a = self.a
        vector = lambda k: struct.unpack("<3f", a.read(a.arg(k), 12))
        point = lambda n: (0.0, 0.0, 0.0)

        def line(a):
            start, end = vector(2), vector(3)
            return self.answer(a.arg(1), start, end, self.sweep(start, end, point))

        def every(a):
            # A trace that lists what it passes: there is no water here, so only the ground that ends it.
            start, end = vector(2), vector(3)
            return listed(a, start, end, self.sweep(start, end, point))

        def every_of_kinds(a):
            # The same, for the kinds of thing it names, a bit each: the ground is the first, a thing that never moves.
            start, end = vector(2), vector(3)
            return listed(a, start, end, self.sweep(start, end, point) if a.u32(a.arg(5)) & 1 else None)

        def listed(a, start, end, hit):
            size = a.layouts.size(HIT)
            one = a.alloc(size, HIT)
            found = self.answer(one, start, end, hit)
            a.write(a.arg(1), struct.pack("<Qii", one if found else 0, found, found))
            return found

        def shape(a):
            start, end = vector(2), vector(3)
            return self.answer(a.arg(1), start, end, self.sweep(start, end, self.reach(a.arg(6))))

        def sweep_by_value(a):
            # GeomSweepSingle(World, Shape, Rotation, Hit, Start, End, ...)
            start, end = vector(4), vector(5)
            return self.answer(a.arg(3), start, end, self.sweep(start, end, self.reach(a.arg(1))))

        a.answer("?LineTraceSingle@UWorld@@QEBA_NAEAUFHitResult@@AEBVFVector@@1W4ECollisionChannel@@AEBUFCollisionQueryParams@@AEBUFCollisionResponseParams@@_NM@Z", line)
        a.answer("RaycastSingle", line)
        a.answer("?LineTraceMulti@UWorld@@QEBA_NAEAV?$TArray@UFHitResult@@V?$TSizedDefaultAllocator@$0CA@@@@@AEBVFVector@@1W4ECollisionChannel@@AEBUFCollisionQueryParams@@AEBUFCollisionResponseParams@@_N55M@Z", every)
        a.answer("?LineTraceMulti@UWorld@@QEBA_NAEAV?$TArray@UFHitResult@@V?$TSizedDefaultAllocator@$0CA@@@@@AEBVFVector@@1AEBUFCollisionQueryParams@@AEBUFCollisionObjectQueryParams@@_N44M@Z", every_of_kinds)
        a.answer("?SweepSingle@UWorld@@QEBA_NAEAUFHitResult@@AEBVFVector@@1AEBVFQuat@@W4ECollisionChannel@@AEBUFCollisionShape@@AEBUFCollisionQueryParams@@AEBUFCollisionResponseParams@@@Z", shape)
        a.answer("GeomSweepSingle", sweep_by_value)
        a.answer("EncroachingFast", lambda a: int(self.touches(vector(3), self.reach(a.arg(2)))))
