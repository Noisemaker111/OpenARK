"""How a creature's body turns, and how it gains, keeps and loses speed."""
import math
import struct

from ground import Ground
from place_questions import Body, brain_of
from questions import family
from world import DINO, TRIBE_TEAM

MOVES = "UCharacterMovementComponent"
TURN, TURN_RATE = f"{MOVES}::PhysicsRotation", "APrimalDinoCharacter::GetRotationRateModifier"
SPEED, BRAKE = f"{MOVES}::CalcVelocity", f"{MOVES}::ApplyVelocityBraking"
TICK = 1 / 30

# What of the mover and of the creature decides how it turns and speeds up.
OF_MOVER = ["MaxAcceleration", "GroundFriction", "BrakingDecelerationWalking", "BrakingDecelerationSwimming", "BrakingDecelerationFlying", "RotationAcceleration", "RotationBraking",
            "AngleToStartRotationBraking", "bUseRotationAcceleration", "bIgnoreRotationAccelerationWhenSwimming", "bAccelerationFollowsRotation", "bUseControllerDesiredRotation", "bOrientRotationToMovement",
            "bForceModifyDesiredRotation", "bRequireAccelerationForUseControllerDesiredRotation", "bForceDontAllowDesiredRotationWhenFalling", "bZeroPitchWhenNoAcceleration", "bPreventZeroPitchAndRollWhileFalling",
            "AccelerationFollowsRotationMinDot", "AccelerationFollowsRotationStopDistance", "bReduceBackwardsMovement", "BackwardsMovementDotThreshold", "BackwardsMaxSpeedMultiplier",
            "bRequestedMoveUseAcceleration", "SwimmingAccelZMultiplier", "TamedSwimmingAccelZMultiplier", "MaxWalkSpeed", "MaxSwimSpeed", "MaxFlySpeed"]
OF_BODY = ["bPreventRotationRateModifier", "chargingRotationRateModifier", "FlyingForceRotationRateModifier", "NoRiderRotationModifier", "RiderRotationRateModifier",
           "RiderMovementSpeedScalingRotationRatePowerMultiplier", "MovementSpeedScalingRotationRatePower", "SwimmingRotationRateModifier", "WildSwimmingRotationRateModifier",
           "TamedSwimmingRotationRateModifier", "WalkingRotationRateModifier", "NoRiderFlyingRotationRateModifier", "RiderFlyingRotationRateModifier", "WildRunningRotationRateModifier",
           "TamedRunningRotationRateModifier", "AICombatRotationRateModifier", "AttackForceWalkRotationRateMultiplier", "bUseBP_CustomModifier_RotationRate", "bUseBPModifyDesiredRotation"]


class Mover(Body):
    """A creature with its brain, that notes the way its body is turned to and the move that is asked of it."""

    def __init__(self, w, ground, package):
        super().__init__(w, ground, DINO, package)
        a = self.a
        self.brain = brain_of(self, package)
        # Where the capsule's own quaternion lies: `USceneComponent::ComponentToWorld.Rotation`.
        self.facing = self.place - 0x10
        self.turned = None
        a.answer("UCharacterMovementComponent::MoveUpdatedComponentImpl", self._turned)
        a.answer(f"{MOVES}::RequestDirectMove", self._asked)
        self.face(0.0)

    def face(self, yaw):
        half = math.radians(yaw) / 2
        self.a.write(self.facing, struct.pack("<4f", 0.0, 0.0, math.sin(half), math.cos(half)))
        self.turned, self.asked = yaw, None

    def _turned(self, a):
        x, y, z, w = struct.unpack("<4f", a.read(a.arg(2), 16))
        self.turned = math.degrees(math.atan2(2 * (w * z + x * y), 1 - 2 * (y * y + z * z)))
        a.write(self.facing, struct.pack("<4f", x, y, z, w))
        return 1

    def _asked(self, a):
        self.asked = struct.unpack("<3f", a.read(a.arg(1), 12))

    def of_mover(self, field, index=0):
        return self.a.get(self.moves, self.moves_kind, field, index)

    def set_mover(self, field, value, index=0):
        self.a.set(self.moves, self.moves_kind, field, value, index)

    def owned(self, tamed):
        self.a.set(self.who, DINO, "TargetingTeam", TRIBE_TEAM if tamed else 0)

    def spins(self, field="CurrentRotationSpeed"):
        """The address of a rotator of the mover."""
        return self.moves + self.a.layouts.field(self.moves_kind, field)[0]


def settings(mover, rows, package):
    rate = struct.unpack("<3f", mover.a.read(mover.spins("RotationRate"), 12))
    said = [f"{f}={mover.of_mover(f)!r}" for f in OF_MOVER] + [f"{f}={mover.a.get(mover.who, DINO, f)!r}" for f in OF_BODY]
    rows.given(f"motion {package}", " ".join([*said, f"RotationRate={','.join(map(repr, rate))}"]))


# Which way it goes, whose it is, whether it runs, and the share of its own top speed it may go.
GOING = [("Walking", 0, 0, 1.0), ("Walking", 1, 0, 1.0), ("Walking", 0, 1, 2.5), ("Walking", 1, 1, 2.5), ("Walking", 0, 0, 0.5), ("Swimming", 0, 0, 1.0), ("Swimming", 1, 0, 1.0), ("Flying", 0, 0, 1.0), ("Flying", 1, 1, 1.4), ("Falling", 0, 0, 1.0)]
# The way it faces, the way it wants to, and the degrees a second it turns by already.
TURNS = [(0.0, 90.0, 0.0), (0.0, -90.0, 0.0), (170.0, -170.0, 0.0), (10.0, 12.0, 0.0), (0.0, 179.0, 40.0), (0.0, 25.0, 60.0), (0.0, 25.0, -60.0), (0.0, -100.0, -90.0), (0.0, 0.005, 30.0), (45.0, 45.0, 30.0)]


@family("turning", TURN_RATE, TURN)
def turning(w, rows):
    """What a creature's turning is multiplied by, and one tick of turning the way its brain looks. `rate` is that factor;
    `asked` is the speed it then asks to go at along the way it faces, 0 when it asks for none."""
    a = w.ark
    rows.head(TURN_RATE, ["how", "tamed", "running", "top", "own_top"], ["factor"])
    rows.head(TURN, ["how", "yaw", "wanted", "spin", "rate", "top"], ["yaw", "spin", "asked"])
    ground = Ground(w)
    ground.lay((0.0, 0.0, -50000.0, 0.0, 0.0))
    top = {}
    a.answer("UShooterCharacterMovement::GetMaxSpeed", lambda a: top["now"])
    a.answer("APrimalCharacter::IsRunning", lambda a: top["runs"])

    def one(package):
        body = Mover(w, ground, package)
        settings(body, rows, package)
        body.put(0.0, 0.0, 0.0)
        for how, tamed, runs, share in GOING:
            body.moves_by(how)
            body.owned(tamed)
            top["runs"] = runs
            own = body.of_mover({"Swimming": "MaxSwimSpeed", "Flying": "MaxFlySpeed"}.get(how, "MaxWalkSpeed"))
            top["now"] = own * share
            rate = a.call(TURN_RATE, body.who, returns="float")
            rows.add(TURN_RATE, package, [how, tamed, runs, own * share, own], [rate])
            if tamed or runs or share != 1.0:
                continue
            for yaw, wanted, spin in TURNS:
                body.face(yaw)
                a.set(body.brain, "APrimalDinoAIController", "ControlRotation", struct.pack("<3f", 0.0, wanted, 0.0))
                a.write(body.spins(), struct.pack("<3f", 0.0, spin, 0.0))
                a.write(body.spins("RequestedVelocity"), struct.pack("<3f", 100.0, 0.0, 0.0))
                body.set_mover("bHasRequestedVelocity", 1)
                a.call(TURN, body.moves, TICK)
                after = struct.unpack("<3f", a.read(body.spins(), 12))[1]
                rows.add(TURN, package, [how, yaw, wanted, spin, rate, own], [body.turned, after, math.hypot(*body.asked) if body.asked else 0.0])

    rows.each(w.creatures(), one)
