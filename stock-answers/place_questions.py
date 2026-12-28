"""Where bodies are put, how they stand and where they wander to. The ground under them is a plane both sides are given (`ground.py`)."""
import math
import struct

from ark_image import Unanswered
from cooked import class_package
from ground import Ground
from questions import dice, family
from world import DINO

SURVIVOR, SURVIVOR_PACKAGE = "AShooterCharacter", "/Game/PrimalEarth/CoreBlueprints/PlayerPawnTest"
CONTROLLER = "APrimalDinoAIController"
WANDERS = "APrimalDinoAIController::GetRandomWanderDestination"
ASKED_BY_TREE = "?GetRandomWanderDestination@APrimalDinoAIController@@UEAA?AVFVector@@V2@M_N1VFRotator@@@Z"
# The rise of the ground a creature wanders on, along X and Y.
WALKED = [(0.0, 0.0), (0.15, -0.05), (0.5, 0.2), (1.6, 0.0)]
AT = [f"at.{c}" for c in "xyz"]
SHAPE = ["half_height", "radius", "step_height", "walkable_z"]
GROUND = ["ground.z", "ground.rise_x", "ground.rise_y"]


class Body:
    """A survivor or creature on the plane `(x, y, z, rise along X, rise along Y)`, with its capsule's middle at a place."""

    def __init__(self, w, ground, kind, package):
        self.w, self.a, self.ground, self.kind = w, w.ark, ground, kind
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

    def moves_by(self, how):
        """Puts it in one of ARK's movement modes: Walking, Falling, Swimming or Flying. A creature's `bIsFlying` goes with
        the mode, as in `SetFlight`."""
        self.a.set(self.moves, self.moves_kind, "MovementMode", self.a.layouts.enum("EMovementMode")[f"MOVE_{how}"])
        if self.kind == DINO:
            self.a.set(self.who, DINO, "bIsFlying", int(how == "Flying"))

    def vector(self, *v):
        at = self.a.alloc(16)
        self.a.write(at, struct.pack("<3f", *v))
        return at

    def _moved(self, a):
        a.write(self.place, a.read(a.arg(1), 12))
        return 1

    def _swept(self, a):
        """Moves the capsule by a step until something is in its way. What it is sunk in does not stop it on the way out, as
        ARK's `ShouldIgnoreHitResult` (0x02640c30) has it."""
        start = self.at()
        end = tuple(s + d for s, d in zip(start, struct.unpack("<3f", a.read(a.arg(1), 12))))
        stem = self.half - self.radius
        hit = self.ground.sweep(start, end, lambda n: (-self.radius * n[0], -self.radius * n[1], -self.radius * n[2] - math.copysign(stem, n[2])))
        if hit and hit[3] and sum(n * (e - s) for n, s, e in zip(hit[1], start, end)) > 0:
            hit = None
        self.ground.answer(a.arg(4), start, end, hit)
        t = hit[0] if hit else 1.0
        self.put(*(s + (e - s) * t for s, e in zip(start, end)))
        return 1


def brain_of(body, package):
    """The AI controller a creature starts with."""
    w, a = body.w, body.a
    brain = class_package(w.cooked.defaults(package).get(("AIControllerClass", 0), {"value": ""})["value"])
    if not brain:
        raise Unanswered("no AIControllerClass in its Blueprint")
    controller = w.thing(CONTROLLER, brain)
    a.set(controller, CONTROLLER, "Pawn", body.who)
    a.set(body.who, DINO, "Controller", controller)
    return controller


def everybody(w):
    return [(SURVIVOR, SURVIVOR_PACKAGE), *((DINO, p) for p in w.creatures())]


def swimmer_left_out(body):
    if body.kind == DINO and body.a.get(body.who, DINO, "bIsWaterDino"):
        raise Unanswered("a swimmer: no water is laid yet")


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


# How far the capsule's lowest point is over the ground's height under its middle.
HOVERING = [(2.0, 0.0, 0.0), (0.25, 0.0, 0.0), (1.0, 0.0, 0.0), (12.0, 0.0, 0.0), (60.0, 0.0, 0.0), (20.0, 0.2, 0.0), (40.0, 0.35, -0.25), (-5.0, 0.0, 0.0)]


@family("floor", "UCharacterMovementComponent::FindFloor", "UCharacterMovementComponent::AdjustFloorHeight")
def floor(w, rows):
    """How a walking body settles: the floor it finds below it, and the height it is then moved to. `collides` is 0 for a
    body whose capsule meets nothing."""
    a = w.ark
    rows.head("UCharacterMovementComponent::FindFloor", [*SHAPE, *AT, *GROUND, "collides"], ["walkable", "distance"])
    rows.head("UCharacterMovementComponent::AdjustFloorHeight", [*SHAPE, *AT, *GROUND, "collides"], ["z"])
    ground = Ground(w)

    def one(who):
        body = Body(w, ground, *who)
        swimmer_left_out(body)
        found = body.moves + a.layouts.field(body.moves_kind, "CurrentFloor")[0]
        shell = body.capsule + a.layouts.field("UPrimitiveComponent", "BodyInstance")[0]
        collides = int(a.get(shell, "FBodyInstance", "CollisionEnabled") != a.layouts.enum("ECollisionEnabled::Type")["NoCollision"])
        for over, rise_x, rise_y in HOVERING:
            ground.lay((0.0, 0.0, 300.0, rise_x, rise_y))
            at = (0.0, 0.0, 300.0 + body.half + over)
            body.put(*at)
            asked = [body.half, body.radius, *(a.get(body.moves, body.moves_kind, f) for f in ("MaxStepHeight", "WalkableFloorZ")), *at, 300.0, rise_x, rise_y, collides]
            body.moves_by("Walking")
            a.call("UCharacterMovementComponent::FindFloor", body.moves, body.vector(*at), found, 0, 0)
            rows.add("UCharacterMovementComponent::FindFloor", who[1], asked,
                     [float(a.get(found, "FFindFloorResult", "bWalkableFloor")), a.get(found, "FFindFloorResult", "FloorDist")])
            a.call("UCharacterMovementComponent::AdjustFloorHeight", body.moves)
            rows.add("UCharacterMovementComponent::AdjustFloorHeight", who[1], asked, [body.at()[2]])

    rows.each(everybody(w), one)


@family("wander", "APrimalDinoAIController::GetRandomWanderDestination")
def wander(w, rows):
    """The next place an idle walking creature sets off for: on level ground, on slopes, and on one too steep to walk.
    ARK's behaviour trees ask for it as here: the whole distance, either way along X, not turned with the creature."""
    a = w.ark
    rows.head(WANDERS, ["seed", "fixed_distance", "random_distance", "half_height", *AT, *GROUND, "dont_wander"], ["x", "y", "z"])
    ground = Ground(w)

    def one(package):
        body = Body(w, ground, DINO, package)
        swimmer_left_out(body)
        controller = brain_of(body, package)
        body.moves_by("Walking")
        stays = float(a.get(controller, CONTROLLER, "bDontWander"))
        distances = [a.get(controller, CONTROLLER, f"Wander{f}DistanceAmount") for f in ("Fixed", "Random")]
        for seed, (rise_x, rise_y) in enumerate(WALKED * 2, 1):
            at = (1000.0, 2000.0, 400.0 + body.half + 2.15)
            ground.lay((at[0], at[1], 400.0, rise_x, rise_y))
            body.put(*at)
            a.rolls[:] = dice(seed, 200)
            out, nowhere = body.vector(0.0, 0.0, 0.0), body.vector(0.0, 0.0, 0.0)
            a.call(ASKED_BY_TREE, controller, out, nowhere, 1.0, 1, 0, nowhere)
            rows.add(WANDERS, package, [seed, *distances, body.half, *at, 400.0, rise_x, rise_y, stays], [*struct.unpack("<3f", a.read(out, 12))])

    rows.each(w.creatures(), one)
