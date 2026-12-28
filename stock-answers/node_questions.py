"""How much a tree, a rock or a bush holds at its size, how long it stays away once emptied, and when it comes back: ARK sets
one up, empties it and asks whether it is due, for every harvesting component of the list."""
import struct

from ark_image import BASE
from content_questions import default_object, listed
from harvest_questions import hurt_by
from questions import dice, family

KIND = "UPrimalHarvestingComponent"
NODE = "FAttachedInstancedHarvestingElement"
MESH = "UInstancedStaticMeshComponent"
PLACED, EMPTIED, DUE = (f"{NODE}::{f}" for f in ("SetAttachedTo", "ApplyHarvestDamageEntryDamage", "CheckForRepopulation"))
SIZES = (0.4, 1.0, 1.7)
# When it was last emptied and last came back, and how tired it was: never emptied, and the ways a second time can be.
PASTS = ((0.0, 0.0, 0.0), (500.0, 990.0, 0.0), (500.0, 700.0, 35.0), (100.0, 940.0, 2.5), (900.0, 995.0, 180.0))
# How long it has been gone, how long it was to stay, and how tired it is.
GONE = ((1000.0, 400.0, 0.0), (399.0, 400.0, 0.0), (450.0, 400.0, 260.0), (450.0, 400.0, 290.0), (900.0, 400.0, 700.0))
# What a search looks for: players, and the three marks a structure can have.
NEAR = (0x4, 0x10, 0x4000, 0x8000)
NOW = 1000.0
# A fist, which empties it: with what decides nothing here.
FIST = "/Game/PrimalEarth/CoreBlueprints/DamageTypes/DmgType_Melee_Human"


@family("nodes", PLACED, EMPTIED, DUE)
def nodes(w, rows):
    a = w.ark
    rows.head(PLACED, ["size"], ["full", "health", "sphere"])
    rows.head(EMPTIED, ["emptied", "came_back", "tired", "seed"], ["stays", "tired", "emptied"])
    rows.head(DUE, ["gone", "stays", "tired", "near", "lost_island"], ["comes", "tired", "emptied", *(f"looks_{n:x}" for n in NEAR)])
    mesh, looked = w.made(MESH, {}), {}
    a.answer(f"{NODE}::GetWorld", lambda a: w.world)
    a.answer(f"{KIND}::BPOnHarvestingDepleted", lambda a: None)
    a.answer("UShooterDamageType::BPAdjustHarvestingDamage", lambda a: a.farg(2))
    for told in ("MulticastHideInstance", "MulticastShowInstance", "BPOnInstanceDepleted"):
        a.answer(f"{MESH}::{told}", lambda a: None)
    for told in ("OnHarvestingComponentHidden", "OnHarvestingComponentShown"):
        a.answer(f"AShooterGameMode::{told}", lambda a: None)

    def search(a):
        found, marks = a.arg(1), a.arg(3) & 0xFFFFFFFF
        looked[marks] = a.f32(a.arg(2) + 16)
        hit = marks == looked["near"]
        if hit:
            one = a.alloc(8, note="what a search found")
            a.write(one, struct.pack("<Q", mesh))
            a.write(found, struct.pack("<Qii", one, 1, 1))
        return hit

    a.answer("UWorld::OverlapMultiInternalOctree", search)

    def ask(package):
        obj = default_object(w, KIND, package)
        a.set(obj, KIND, "World", w.world)
        node = a.alloc(a.layouts.size(NODE), NODE)
        place, turn = a.alloc(12, note="where it stands"), a.alloc(12, note="how it is turned")
        a.write(place, struct.pack("<3f", 100.0, -200.0, 50.0))
        rule = a.alloc(a.layouts.size("FDamageHarvestingEntry"), "FDamageHarvestingEntry")
        for field in ("DamageMultiplier", "HarvestQuantityMultiplier"):
            a.set(rule, "FDamageHarvestingEntry", field, 1.0)
        event = a.alloc(a.layouts.size("FDamageEvent"), "FDamageEvent")
        a.set(node, NODE, "ParentHarvestingComponent", obj)
        hurt_by(w, FIST, {})
        a.write(event, struct.pack("<Q", BASE + a.by_mangled["??_7FDamageEvent@@6B@"]))
        a.set(event, "FDamageEvent", "DamageTypeClass", w.blueprint_class(FIST))
        again = a.between_questions(obj)

        def placed():
            with rows.reading(PLACED, package, obj, KIND, marks=("bAllowHarvestHealthScaling", "bUsableHarvesting", "bUsableAllowHarvestHealthScaling", "bNonBlockingUsableHarvesting"),
                              unsaid=("AdditionalComponentAttachments",)):
                for size in SIZES:
                    again()
                    a.call(PLACED, node, mesh, 3, place, size, 0, turn)
                    bounds = node + a.layouts.field(NODE, "OctreeBounds")[0]
                    rows.add(PLACED, package, [size], [a.get(node, NODE, "MaxHarvestHealth"), a.get(node, NODE, "CurrentHarvestHealth"), a.f32(bounds + 24)])

        def emptied():
            with rows.reading(EMPTIED, package, obj, KIND, only=("ShouldReplenish", "BaseMinTimeAfterDepletionReplenishing", "BaseMaxTimeAfterDepletionReplenishing",
                                                              "ExhaustedDepletionTimeInterval", "ExhaustedDepletionEffectScale", "ExhaustedDepletionPower")):
                for k, (last, back, tired) in enumerate(PASTS):
                    for seed in range(3):
                        again()
                        a.rolls[:] = dice(seed + 5 * k, 20)
                        for field, value in (("BaseMeshComponent", mesh), ("OriginalIndexIntoBase", 3), ("MaxHarvestHealth", 100.0), ("CurrentHarvestHealth", 100.0),
                                             ("LastDepletionTime", last), ("LastReplenishTime", back), ("DepletionExhaustionEffect", tired)):
                            a.set(node, NODE, field, value)
                        a.call(EMPTIED, node, rule, 1, 0, 500.0, event, 0, 0, 0)
                        rows.add(EMPTIED, package, [last, back, tired, seed + 5 * k], [float(a.get(node, NODE, f)) for f in ("NextReplenishInterval", "DepletionExhaustionEffect", "LastDepletionTime")])

        def due():
            with rows.reading(DUE, package, obj, KIND):
                for gone, stays, tired in GONE:
                    for near, lost_island in ((0, 0), *((n, 0) for n in NEAR[1:]), (NEAR[2], 1)):
                        again()
                        # Lost Island's own rule for one that is crowded.
                        a.set_global("GIsLostIslandMap", bytes([lost_island]))
                        looked.clear()
                        looked["near"] = near
                        for field, value in (("BaseMeshComponent", mesh), ("LastDepletionTime", NOW - gone), ("NextReplenishInterval", stays), ("DepletionExhaustionEffect", tired)):
                            a.set(node, NODE, field, value)
                        comes = a.call(DUE, node, 0, 0, 0, 0) & 0xFF
                        rows.add(DUE, package, [gone, stays, tired, near, lost_island], [float(comes), a.get(node, NODE, "DepletionExhaustionEffect"), float(a.get(node, NODE, "LastDepletionTime")), *(looked.get(n, 0.0) for n in NEAR)])

        rows.part("placed", placed)
        rows.part("emptied", emptied)
        rows.part("due", due)

    rows.each(listed("harvest", KIND), ask)
