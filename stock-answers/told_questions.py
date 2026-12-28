"""Who is told of an actor, from how far, how often its places are written whole, and what it sleeps by: what every actor of
`ark-server-list/content.tsv` sets of it, asked of ARK's own functions."""
import struct
from contextlib import nullcontext

from engine_calls import name_bytes
from parts_questions import actors_listed
from questions import family

TOLD = "AActor::IsNetRelevantFor"
STARTS = "AActor::PostInitProperties"
SLEEPS = "AActor::PostInitializeComponents"
MOVES = "AActor::PreReplication"
# The marks each function tests; what else shares their bytes it does not.
TOLD_BY = ("bAlwaysRelevant", "bOnlyRelevantToOwner", "bNetUseOwnerRelevancy", "bHidden", "bForceHiddenReplication")
STARTED_BY = ("bReplicates", "bUseNetworkSpatialization", "bOnlyRelevantToOwner")
SLEEPS_BY = ("bAutoStasis", "bUseNetworkSpatialization", "bForceNetworkSpatialization")
MOVES_BY = ("bReplicateMovement", "bReplicateRotationHighQuality", "bReplicateVelocityHighQuality")
# How an actor is to who looks at it: lying free, asleep to the network, asleep altogether, with something to bump into, someone
# else's, hung on someone else, the looker's own, their controller's own, or set loose by them.
WAYS = ("free", "dormant", "asleep", "solid", "others", "hangs", "mine", "player", "made")
FARTHEST = 1 << 21
# How far the one is told of that owns it or carries it.
CARRIER = 1500.0


@family("told", TOLD, STARTS, SLEEPS, MOVES)
def told(w, rows):
    """How far off a survivor may be and still be told of an actor: the most whole centimetres its own rule says yes to."""
    a = w.ark
    rows.head(STARTS, ["-"], ["told", "looked_at", "dormancy"])
    rows.head(TOLD, ["way"], ["reach"])
    rows.head(SLEEPS, ["way"], ["radius", "kinds"])
    rows.head(MOVES, ["-"], ["moves", "short_turn", "tilts", "whole_speed"])
    # What ticks is told elsewhere.
    for name in ("AActor::RegisterAllActorTickFunctions", "AActor::RegisterActorTickFunctions"):
        a.answer(name, lambda a: None)
    # `NPCNetworkStasisRangeScalePlayerCountEnd` in the server's settings: none unless they say so.
    a.set_global("GNPCNetworkStasisRangeScalePlayerCountEnd", bytes(4))
    # `-UseStructureStasisGrid` is not given to a server that says nothing of it.
    a.set_global("GUseStructureStasisGrid", b"\0")
    a.answer("AActor::ResetOwnedComponents", lambda a: None)
    a.answer("UNavigationSystem::OnActorRegistered", lambda a: None)
    a.answer("UWorld::ContainsLevel", lambda a: 1)
    a.answer_all(r"FComponentReregisterContext::.*", lambda m: lambda a: a.arg(0))
    # Whether a property is written at all is asked of a list of them, which holds none here.
    none = a.alloc(a.layouts.size("UProperty"), "UProperty")
    a.set(none, "UProperty", "ArrayDim", 0)
    a.answer_all(r"FindFieldChecked<UProperty>", lambda m: lambda a: none)
    looks, player = w.made("AShooterCharacter", {}), w.made("AShooterPlayerController", {})
    a.set(player, "AShooterPlayerController", "bAcknowledgedClientReceivedActor", 1)
    a.set(a.get(looks, "AShooterCharacter", "RootComponent"), "USceneComponent", "AttachParent", 0)
    root, theirs, carrier = w.made("UBoxComponent", {}), w.made("USkeletalMeshComponent", {}), w.made("AActor", {})
    for part in (root, theirs):
        a.write(part + a.layouts.field("USceneComponent", "ComponentToWorld")[0], struct.pack("<12f", 0, 0, 0, 1, 0, 0, 0, 0, 1, 1, 1, 0))
    a.set(theirs, "USceneComponent", "Outer", carrier)
    a.set(carrier, "AActor", "RootComponent", theirs)
    a.set(carrier, "AActor", "NetCullDistanceSquared", CARRIER * CARRIER)
    a.set(carrier, "AActor", "NetDormancy", 1)
    at = a.alloc(12, note="where the survivor looks from")
    unturned = a.alloc(48, note="a place that changes nothing")
    a.write(unturned, struct.pack("<12f", 0, 0, 0, 1, 0, 0, 0, 0, 1, 1, 1, 0))
    natives = dict(actors_listed())

    def one(package):
        kind = natives[package]
        w.cooked.read([package])
        # A mission is asked about on the map it is played on.
        a.set_global("GIsGenesis2Map", bytes([package.startswith("/Game/Genesis2/")]))
        actor = w.thing(kind, package)
        with rows.reading(STARTS, package, actor, kind, marks=STARTED_BY, unsaid=("PrimaryActorTick",)):
            a.set(w.world, "UWorld", "NetworkActors", bytes(16))
            a.call(STARTS, actor)
            a.call("UWorld::AddNetworkActor", w.world, actor)
            listed = struct.unpack("<Qii", a.read(w.world + a.layouts.field("UWorld", "NetworkActors")[0], 16))[1]
            rows.add(STARTS, package, ["-"], [float(a.get(actor, kind, "RemoteRole")), float(listed), float(a.get(actor, kind, "NetDormancy"))])
        a.set(root, "USceneComponent", "Outer", actor)
        a.set(actor, kind, "RootComponent", root)
        asked = a.u64(a.u64(actor) + 0x5F0)
        again = a.between_questions(actor)

        def ask(way):
            again()
            solid = a.layouts.field("UPrimitiveComponent", "BodyInstance")[0] + a.layouts.field("FBodyInstance", "CollisionEnabled")[0]
            a.write(root + solid, bytes([3 if way == "solid" else 0]))
            a.set(root, "USceneComponent", "AttachParent", theirs if way == "hangs" else 0)
            a.set(actor, kind, "Owner", {"others": carrier, "mine": looks, "player": player}.get(way, 0))
            a.set(actor, kind, "Instigator", looks if way == "made" else 0)
            if way == "dormant":
                a.set(actor, kind, "NetDormancy", 2)
            if way == "asleep":
                a.set(actor, kind, "bStasised", 1)

            def says(far):
                a.write(at, struct.pack("<3f", far, 0, 0))
                return a.call(asked, actor, player, looks, at) & 0xFF

            least, most = -1, FARTHEST
            if says(most):
                least = most
            while most - least > 1:
                middle = (least + most) // 2
                least, most = (middle, most) if says(middle) else (least, middle)
            rows.add(TOLD, package, [way], [float(least)])

        sphere = 0
        for name, part in w.cooked.parts(package).items():
            if name == "StasisComponent":
                if part["from"]:
                    w.cooked.read([part["from"]])
                    part["values"] = {**w.cooked.defaults(part["from"]), **part["values"]}
                sphere = w.made("U" + (w.cooked.native(part["from"]) if part["from"] else part["class"]), part["values"])
                a.set(sphere, "UObject", "Name", name_bytes(a, "StasisComponent"))
                a.set(sphere, "UActorComponent", "Outer", actor)

        def sleeps():
            owned = a.alloc(8, note="its parts")
            a.write(owned, struct.pack("<Q", sphere))
            a.set(actor, kind, "OwnedComponents", struct.pack("<Qii", owned, bool(sphere), 1))
            a.set(actor, kind, "Role", 3)
            # Which sixth of the sleepers it is counted with is the server's own bookkeeping: it has one here.
            a.set(actor, kind, "StasisSetIndex", 0)
            a.call(SLEEPS, actor)
            reach, kinds = -1.0, -1.0
            if a.get(actor, kind, "StasisCheckComponent"):
                out = a.alloc(28, note="how far it reaches")
                a.call("USphereComponent::CalcBounds", sphere, out, unturned)
                reach, kinds = a.f32(out + 24), float(a.get(sphere, "UPrimitiveComponent", "InternalOctreeMask"))
            rows.add(SLEEPS, package, ["-"], [reach, kinds])

        def moves():
            a.set(root, "USceneComponent", "AttachParent", 0)
            said = a.layouts.field(kind, "ReplicatedMovement")[0]
            a.write(actor + said, bytes(52))
            a.write(root + a.layouts.field("USceneComponent", "ComponentToWorld")[0] + 16, struct.pack("<3f", 70.0, 0, 0))
            a.call(MOVES, actor, 0)
            a.write(root + a.layouts.field("USceneComponent", "ComponentToWorld")[0] + 16, bytes(12))
            # Its place is written down where it was not zero.
            moved, flags = a.f32(actor + said + 0x18) != 0.0, a.read(actor + said + 0x30, 1)[0]
            rows.add(MOVES, package, ["-"], [float(moved), *(float(moved and flags >> bit & 1) for bit in (2, 3, 4))])

        # A radius some other part of it sets too is not told by this one.
        others = any(name != "StasisComponent" and ("SphereRadius", 0) in part["values"] for name, part in w.cooked.parts(package).items())
        part_marks = rows.reading(SLEEPS, package, sphere, "USphereComponent", unsaid=("SphereRadius",) if others else ()) if sphere else nullcontext()
        with rows.reading(SLEEPS, package, actor, kind, marks=SLEEPS_BY), part_marks:
            rows.part("sleeps", sleeps)
        again()
        with rows.reading(MOVES, package, actor, kind, marks=MOVES_BY):
            rows.part("moves", moves)
        with rows.reading(TOLD, package, actor, kind, marks=TOLD_BY):
            for way in WAYS:
                rows.part(way, lambda: ask(way))

    rows.each(list(natives), one)
