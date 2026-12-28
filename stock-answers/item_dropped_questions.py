"""What becomes of each item its owner lets go of: whether it lands on the ground at all, as which actor, what everyone is
told it looks like, which body it falls with, and how long it lies there."""
import struct

from content_questions import listed
from cooked import class_package
from engine_calls import construct
from item_questions import ITEM
from questions import family, text_number
from world import GAME_DATA

BAG, LYING, HOLDER = "UPrimalInventoryComponent", "ADroppedItem", "APrimalStructureItemContainer"
LETS_GO, FALLS, LIES, WEARS = f"{BAG}::RemoveItem", f"{BAG}::StaticDropItem", f"{LYING}::SetupDroppedItemLifeSpan", f"{LYING}::SetupVisuals"
SPAWNS = "?SpawnActor@UWorld@@QEAAPEAVAActor@@PEAVUClass@@PEBVFVector@@PEBVFRotator@@AEBUFActorSpawnParameters@@@Z"
SCALE = "GlobalItemDecompositionTimeMultiplier"


@family("item_dropped", LETS_GO, FALLS, LIES, WEARS)
def item_dropped(w, rows):
    a = w.ark
    rows.head(LETS_GO, [], ["lands"])
    rows.head(FALLS, [], ["as", "mesh", "material", "wide", "deep", "high"])
    rows.head(LIES, [], ["seconds", "at_half_the_pace"])
    rows.head(WEARS, [], ["mesh", "wide", "deep", "high"])
    a.set_global("GWorldIsSaveGame", b"\0")
    a.set_global("UPrimalItem::RawStat_CurrentAccumlated_DeleteItems", bytes(4))
    # A debugging switch nothing turns on.
    a.set_global("bForceDroppedItemCollisionTrace", b"\0")
    holder, bag = construct(a, HOLDER), construct(a, BAG)
    a.set(bag, BAG, "bHasCachedOwner", 1)
    a.set(bag, BAG, "CachedOwner", holder)
    a.set(holder, HOLDER, "Role", 3)
    a.set(w.world, "UWorld", "GameState", w.state)
    now = {}
    named = {}

    def path(at):
        """The asset ARK points at, as our server names it."""
        if not at:
            return ""
        if len(named) != len(a.assets):
            named.update({place: reference.rstrip("'").partition("'")[2] for reference, place in a.assets.items()})
        return named[at].lower()

    size_at = lambda at: struct.unpack("<3f", a.read(at, 12))

    # Taking it out of the bag and telling who looks into it are questions of their own.
    a.answer(f"{BAG}::FindItem", lambda a: now["item"])
    a.answer("UPrimalItem::RemoveItemFromInventory", lambda a: 1)
    for name in ("RemoveItemSpoilingTimer", "NotifyClientsItemStatus"):
        a.answer(f"{BAG}::{name}", lambda a: None)

    def blank(a):
        a.write(a.arg(1), bytes(a.layouts.size("FItemNetInfo")))
        return a.arg(1)
    a.answer("UPrimalItem::GetItemNetInfo", blank)
    a.answer(f"{BAG}::DropItem", lambda a: now.update(lands=1.0) or 0)

    def spawned(a):
        now["as"] = a.class_names[a.arg(1)]
        return now["lying"]
    a.answer(SPAWNS, spawned)
    a.answer("AActor::FinishSpawning", lambda a: None)
    a.answer("AActor::SetLifeSpan", lambda a: now.update(seconds=a.farg(1)))
    # The body it falls with: which mesh it takes and how big that is. How it then tumbles is the physics engine's.
    a.answer("AActor::FindComponentByClass", lambda a: now["body"])
    for name in ("GetPhysicsLinearVelocity", "GetPhysicsAngularVelocity"):
        def still(a):
            a.write(a.arg(1), bytes(12))
            return a.arg(1)
        a.answer(f"UPrimitiveComponent::{name}", still)
    for name in ("SetPhysicsLinearVelocity", "SetPhysicsAngularVelocity"):
        a.answer(f"UPrimitiveComponent::{name}", lambda a: None)
    a.answer("UStaticMeshComponent::SetStaticMesh", lambda a: now.update(mesh=path(a.arg(1))) or 1)
    a.answer("UMeshComponent::SetMaterial", lambda a: None)
    a.answer("USceneComponent::SetWorldScale3D", lambda a: now.update(size=size_at(a.arg(1))))
    a.answer("AActor::ForceNetUpdate", lambda a: None)
    body = construct(a, "UStaticMeshComponent")
    shared = a.keep(holder)
    everything = listed("item", None, mods=True)
    w.cooked.read(everything)

    def one(package):
        first = w.default_item(package)
        item = w.copy(w.item_kind(package), first)
        a.set(item, ITEM, "Class", w.blueprint_class(package))
        said = class_package(w.cooked.defaults(package).get(("DroppedItemTemplateOverride", 0), {"value": ""})["value"] or "")
        lies_as = said or class_package(w.cooked.defaults(GAME_DATA)[("GenericDroppedItemTemplate", 0)]["value"])
        w.cooked.read([lies_as])
        lying = w.thing(LYING, lies_as)
        info = a.alloc(a.layouts.size("FItemNetInfo"), "FItemNetInfo")
        a.set(info, "FItemNetInfo", "ItemArchetype", w.blueprint_class(package))
        nothing, key = a.alloc(12, note="no place, turn or size"), a.alloc(8, note="its number")
        now.update(item=item, lying=lying, body=body)
        again = a.between_questions(first, shared)

        def ask(function, inputs, about, call, marks=(), unsaid=()):
            def asked():
                again()
                now.update(lands=0.0, seconds=0.0, mesh="", size=(0.0, 0.0, 0.0))
                now["as"] = ""
                with rows.reading(function, package, about, ITEM, marks=marks, unsaid=unsaid):
                    out = call()
                rows.add(function, package, inputs, out)
            rows.part(function.split("::")[1], asked)

        def lets_go():
            a.call(LETS_GO, bag, key, 1, 0, 0, 0)
            return [now["lands"]]
        ask(LETS_GO, [], item, lets_go, marks=("bForceDropDestruction",))

        def falls():
            a.call(FALLS, holder, info, 0, nothing, 1, nothing, nothing, 1, 0, 0, 0, 0, nothing, 0, 0.0)
            return [text_number(now["as"].lower()), text_number(path(a.get(lying, LYING, "NetDroppedMeshOverride"))), text_number(path(a.get(lying, LYING, "NetDroppedMeshMaterialOverride"))),
                    *size_at(lying + a.layouts.field(LYING, "NetDroppedMeshOverrideScale3D")[0])]
        # Its class is asked, not the item.
        ask(FALLS, [], first, falls)

        def lies():
            out = []
            for scale in (1.0, 2.0):
                now["seconds"] = 0.0
                a.set(lying, LYING, "MyItem", item)
                a.set(w.state, "AShooterGameState", SCALE, scale)
                a.call(LIES, lying)
                out.append(now["seconds"] or a.get(lying, LYING, "InitialLifeSpan"))
            return out
        ask(LIES, [], item, lies)

        def wears():
            a.set(lying, LYING, "MyItem", item)
            a.set(lying, LYING, "NetDroppedMeshOverride", a.get(first, ITEM, "NetDroppedMeshOverride"))
            a.write(lying + a.layouts.field(LYING, "NetDroppedMeshOverrideScale3D")[0], a.read(first + a.layouts.field(ITEM, "NetDroppedMeshOverrideScale3D")[0], 12))
            a.call(WEARS, lying)
            return [text_number(now["mesh"]), *now["size"]]
        # What it is painted with changes nothing about how it falls.
        ask(WEARS, [], item, wears, unsaid=("DroppedMeshMaterialOverride",))
    rows.each(everything, one)
