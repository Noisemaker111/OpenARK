"""Where bodies are put. The ground under them is a plane both sides are given (`ground.py`)."""
import math
import struct

from ground import Ground
from questions import dice, family
from world import DINO

SURVIVOR, SURVIVOR_PACKAGE = "AShooterCharacter", "/Game/PrimalEarth/CoreBlueprints/PlayerPawnTest"
AT = [f"at.{c}" for c in "xyz"]
GROUND = ["ground.z", "ground.rise_x", "ground.rise_y"]


class Body:
    """A survivor or creature on the plane `(x, y, z, rise along X, rise along Y)`, with its capsule's middle at a place."""

    def __init__(self, w, ground, kind, package):
        self.a, self.ground = w.ark, ground
        self.who, self.capsule, self.moves, self.moves_kind = w.standing(kind, package)
        a = self.a
        self.place = self.capsule + a.layouts.field("USceneComponent", "ComponentToWorld")[0] + 0x10
        self.half, self.radius = (a.get(self.capsule, "UCapsuleComponent", f) for f in ("CapsuleHalfHeight", "CapsuleRadius"))
        a.answer("AActor::SetActorLocation", self._moved)
        a.answer("UMovementComponent::SafeMoveUpdatedComponent", self._swept)

    def at(self):
        return struct.unpack("<3f", self.a.read(self.place, 12))

    def put(self, x, y, z):
        self.a.write(self.place, struct.pack("<3f", x, y, z))

    def vector(self, *v):
        at = self.a.alloc(16)
        self.a.write(at, struct.pack("<3f", *v))
        return at

    def _moved(self, a):
        a.write(self.place, a.read(a.arg(1), 12))
        return 1

    def _swept(self, a):
        """Moves the capsule by a step until something is in its way."""
        start = self.at()
        end = tuple(s + d for s, d in zip(start, struct.unpack("<3f", a.read(a.arg(1), 12))))
        stem = self.half - self.radius
        hit = self.ground.sweep(start, end, lambda n: (-self.radius * n[0], -self.radius * n[1], -self.radius * n[2] - math.copysign(stem, n[2])))
        self.ground.answer(a.arg(4), start, end, hit)
        t = hit[0] if hit else 1.0
        self.put(*(s + (e - s) * t for s, e in zip(start, end)))
        return 1


def everybody(w):
    return [(SURVIVOR, SURVIVOR_PACKAGE), *((DINO, p) for p in w.creatures())]


# How high the body lies over the ground, and the ground's slope: on it, over it, sunk in it, and too high to find it.
LYING = [(20.0, 0.0, 0.0), (0.5, 0.0, 0.0), (110.0, 0.0, 0.0), (130.0, 0.0, 0.0), (12.0, 0.2, 0.0), (12.0, 0.35, -0.25), (30.0, 0.7, 0.0), (-20.0, 0.0, 0.0)]


@family("good_spot", "APrimalCharacter::DoFindGoodSpot")
def good_spot(w, rows):
    """Where a body that wakes, or is let go, stands up: asked with the place its mesh lies at.
    A body that does not fit there is tried at places around it, picked by dice."""
    a = w.ark
    rows.head("APrimalCharacter::DoFindGoodSpot", ["seed", "half_height", "radius", *AT, *GROUND], ["x", "y", "z"])
    ground = Ground(w)

    def one(who):
        body = Body(w, ground, *who)
        for seed, (over, rise_x, rise_y) in enumerate(LYING, 1):
            level = -12833.0
            ground.lay((5000.0, -7000.0, level, rise_x, rise_y))
            lies = (5000.0, -7000.0, level + over)
            body.put(*lies)
            a.rolls[:] = dice(seed, 2000)
            a.call("APrimalCharacter::DoFindGoodSpot", body.who, body.vector(*lies), 0)
            rows.add("APrimalCharacter::DoFindGoodSpot", who[1], [seed, body.half, body.radius, *lies, level, rise_x, rise_y], [*body.at()])

    rows.each(everybody(w), one)
