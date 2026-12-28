"""Who may look into every inventory class of the list and past what, how it takes orders and mends, and what it gives back and
starts with, asked of ARK's own code. What goes in and out is in `bag_rule_questions.py`; a class's own script is asked with
the scripts."""
import struct

from content_questions import INVENTORY as BAG, default_object, listed, name_number
from cooked import class_package
from engine_calls import construct, weak
from item_questions import ITEM
from questions import family
from world import TRIBE_TEAM

STATIC = "UPrimalInventoryComponent_Static"
BOX, SURVIVOR, PLAYER = "APrimalStructureItemContainer", "AShooterCharacter", "AShooterPlayerController"
ask = {f: f"{BAG}::{f}" for f in ("RemoteInventoryAllowViewing", "ServerRequestItems", "IsRepairingAllowed", "GetCraftingSpeed", "ServerCraftItem", "GiveInitialItems", "NotifyCraftingItemConsumption")}
OTHER = "/Game/PrimalEarth/CoreBlueprints/Resources/PrimalItemResource_Stone"


def inventories():
    return [(native, p) for native in (BAG, STATIC) for p in listed("inventory", native, mods=True)]


@family("inventory_use", *ask.values())
def inventory_use(w, rows):
    a = w.ark
    rows.head(ask["RemoteInventoryAllowViewing"], ["who", "away"], ["may"])
    rows.head(ask["IsRepairingAllowed"], ["whose"], ["may"])
    rows.head(ask["ServerRequestItems"], ["between"], ["told"])
    rows.head(ask["GetCraftingSpeed"], ["as"], ["times"])
    rows.head(ask["ServerCraftItem"], ["waiting"], ["queued", "at_once"])
    rows.head(ask["GiveInitialItems"], ["bag"], ["count", "order", "engrams", "blueprints", "hidden", "fixed"])
    rows.head(ask["NotifyCraftingItemConsumption"], ["item"], ["back", "many"])

    box, survivor, player, state = (w.made(k, {}) for k in (BOX, SURVIVOR, PLAYER, "AShooterPlayerState"))
    for kind, who in ((BOX, box), (SURVIVOR, survivor)):
        a.set(who, kind, "RootComponent", 0)
        a.set(who, kind, "TargetingTeam", TRIBE_TEAM)
        a.set(who, kind, "Role", 3)
    a.set(player, PLAYER, "Pawn", survivor)
    a.set(player, PLAYER, "PlayerState", state)
    a.set(player, PLAYER, "TargetingTeam", TRIBE_TEAM)
    given, seen, told = [], {"back": []}, {"queued": 0.0, "at_once": 0.0}
    yes, no = (lambda a: 1), (lambda a: 0)
    a.answer(f"{BAG}::BPRemoteInventoryAllowViewing", yes)
    for name in ("BPInitializeInventory", "BPPreInitDefaultInventory", "BPPostInitDefaultInventory"):
        a.answer(f"{BAG}::{name}", no)
    a.answer(f"{PLAYER}::AllowTribeGroupPermission", yes)
    a.answer(f"{PLAYER}::GetPlayerCharacter", lambda a: survivor)
    a.answer(f"{PLAYER}::GetPlayerInventoryComponent", lambda a: own)
    a.answer(f"{BAG}::GetOwnerController", lambda a: seen.get("controller", 0))
    a.answer("APrimalCharacter::BuffsPreventInventoryAccess", no)
    # One thing is made or queued, and nothing else happens.
    a.answer(f"{ITEM}::MeetBlueprintCraftingRequirements", yes)
    a.answer(f"{BAG}::FindItem", lambda a: seen["item"])
    a.answer(f"{BAG}::UpdatedCraftQueue", lambda a: told.__setitem__("queued", told["queued"] + 1.0) or 0)
    a.answer(f"{BAG}::TickCraftQueue", no)
    a.answer(f"{BAG}::InventoryViewersPlayLocalSound", no)
    a.answer(f"{ITEM}::CanFullyCraft", yes)
    a.answer(f"{ITEM}::CraftBlueprint", lambda a: told.__setitem__("at_once", 1.0) or 0)
    own = w.made(BAG, {})
    # What stands between a stranger's eyes and what they look into.
    a.answer("?LineTraceSingle@UWorld@@QEBA_NAEAUFHitResult@@AEBVFVector@@1W4ECollisionChannel@@AEBUFCollisionQueryParams@@AEBUFCollisionResponseParams@@_NM@Z", yes)
    a.answer("FHitResult::GetActor", lambda a: box if seen["wall"] else 0)
    a.answer("APlayerController::GetPlayerViewPoint", lambda a: a.write(a.arg(1), bytes(12)))
    a.answer(f"{PLAYER}::ClientFinishedReceivingActorItems", lambda a: told.__setitem__("list", 1.0) or 0)

    def new_item(a):
        cls = a.arg(0)
        if not cls:
            return 0  # An item the game no longer has.
        if a.arg(1):
            seen["back"].append(name_number(a.class_names[cls]))
            return 0
        given.append((cls, w.copy(ITEM, a.get(cls, "UClass", "ClassDefaultObject"))))
        return given[-1][1]

    a.notes.append(given)
    a.answer(f"{ITEM}::AddNewItem", new_item)
    a.answer(f"{ITEM}::GetItemNetInfo", lambda a: a.arg(1))
    a.answer(f"{BAG}::AddItem", no)
    a.answer("FItemNetInfo::~FItemNetInfo", lambda a: None)
    a.answer("TAssetPtr<UObject>::LoadSynchronous", lambda a: 0)
    shared = [a.keep(o) for o in (box, survivor, player, state)]

    def values(package, name):
        said = w.cooked.defaults(package).get((name, 0), {"value": None})["value"]
        return said if isinstance(said, list) else [said] if said else []

    def classes(package, name, field=None):
        return list(dict.fromkeys(c for one in values(package, name) if (c := class_package((one or {}).get(field) if field else one)) and c.startswith("/Game/")))

    def may_look():
        since = len(a.replaced)
        a.answer(ask["RemoteInventoryAllowViewing"], yes)
        a.uc.ctl_flush_tb()
        return since

    def looked(since):
        a.put_back(since)
        a.uc.ctl_flush_tb()

    def one(thing):
        native, package = thing
        back = [c for r in values(package, "ItemCraftingConsumptionReplenishments") for c in map(class_package, r.get("ItemResourceClasses", [])) if c]
        starts = [c for n in ("", "2", "3", "4") for c in classes(package, f"DefaultInventoryItems{n}")]
        by_path = [class_package(path) or path.rsplit(".", 1)[0] for path in values(package, "DefaultInventoryItemsClasses")]
        w.cooked.read(sorted({OTHER, *back, *starts, *by_path}))
        for c in (*starts, *by_path):
            w.default_item(c)
        bag = default_object(w, native, package)
        # These it names by path, and each path is of a Blueprint, which the cooked files hold: only the class it makes matters.
        held = a.alloc(0x20 * max(len(by_path), 1), note="what it names by path")
        a.write(held, bytes(0x20 * max(len(by_path), 1)))
        for i, c in enumerate(by_path):
            blueprint = construct(a, "UBlueprint")
            a.set(blueprint, "UBlueprint", "GeneratedClass", w.blueprint_class(c))
            a.write(held + 0x20 * i, weak(a, blueprint))
        a.set(bag, BAG, "DefaultInventoryItemsClasses", struct.pack("<Qii", held if by_path else 0, len(by_path), len(by_path)))
        a.set(bag, BAG, "World", w.world)
        a.set(bag, BAG, "bHasCachedOwner", 1)
        a.set(bag, BAG, "CachedOwner", box)
        a.set(bag, BAG, "Outer", box)
        ordered = w.item(OTHER)
        a.set(ordered, ITEM, "ItemQuantity", 3)
        again = a.between_questions(bag, *shared)

        def asked(f, *args):
            return float(a.call(ask[f], bag, *args) & 0xFF)

        def created():
            """One that is in the world: its further lists are joined on, and what its class names by path."""
            a.call(f"{BAG}::OnComponentCreated", bag)
            a.call(f"{BAG}::InitDefaultInventory", bag)

        def looking():
            near = a.get(bag, BAG, "MaxInventoryAccessDistance")
            with rows.reading(ask["RemoteInventoryAllowViewing"], package, bag, native, marks=("bAllowRemoteInventory", "bRemoteInventoryOnlyAllowTribe", "bCanInventoryItems")):
                for who, away in (("tribe", near - 1.0), ("tribe", near + 1.0), ("stranger", near - 1.0)):
                    again()
                    a.set(box, BOX, "TargetingTeam", TRIBE_TEAM + (who == "stranger"))
                    a.set(survivor, SURVIVOR, "DefaultActorLocation", struct.pack("<3f", away, 0.0, 0.0))
                    a.set(box, BOX, "DefaultActorLocation", struct.pack("<3f", 0.0, 0.0, 0.0))
                    a.set(survivor, SURVIVOR, "ControlledInventoryAccessDistanceOffset", 0.0)
                    rows.add(ask["RemoteInventoryAllowViewing"], package, [who, away], [asked("RemoteInventoryAllowViewing", player, 0.0)])

        def walls():
            since = may_look()
            try:
                with rows.reading(ask["ServerRequestItems"], package, bag, native, marks=("bPreventInventoryViewTrace",)):
                    for seen["wall"] in (0, 1):
                        again()
                        told["list"] = 0.0
                        a.set(box, BOX, "TargetingTeam", TRIBE_TEAM + 1)
                        a.call(ask["ServerRequestItems"], bag, player, 0, 1)
                        rows.add(ask["ServerRequestItems"], package, ["wall" if seen["wall"] else "nothing"], [told["list"]])
            finally:
                looked(since)

        def mending():
            for whose, who in (("box", box), ("survivor", survivor)):
                again()
                a.set(bag, BAG, "CachedOwner", who)
                with rows.reading(ask["IsRepairingAllowed"], package, bag, native, marks=("bRepairingEnabled", "bUseExtendedCharacterCraftingFunctionality")):
                    rows.add(ask["IsRepairingAllowed"], package, [whose], [asked("IsRepairingAllowed")])

        def speed():
            with rows.reading(ask["GetCraftingSpeed"], package, bag, native):
                rows.add(ask["GetCraftingSpeed"], package, ["box"], [a.call(ask["GetCraftingSpeed"], bag, returns="float")])

        def queueing():
            most = a.get(bag, BAG, "MaxItemCraftQueueEntries")
            item = seen["item"] = ordered
            with rows.reading(ask["ServerCraftItem"], package, bag, native, marks=("bUseCraftQueue", "bOnlyOneCraftQueueItem"), unsaid=("AbsoluteMaxInventoryItems",)):
                for waiting in sorted({0, max(most - 1, 0), most}):
                    again()
                    told.update(queued=0.0, at_once=0.0)
                    a.set(item, ITEM, "ItemID", struct.pack("<II", 77, 78))
                    entries = a.alloc(24 * (waiting + 1), note="what is waiting to be made")
                    a.write(entries, bytes(24 * (waiting + 1)))
                    a.set(bag, BAG, "ItemCraftQueueEntries", struct.pack("<Qii", entries, waiting, waiting + 1))
                    made = a.alloc(8 * (waiting + 1), note="what is being made")
                    a.write(made, struct.pack("<Q", item) * (waiting + 1))
                    a.set(bag, BAG, "CraftingItems", struct.pack("<Qii", made, waiting, waiting + 1))
                    a.call(ask["ServerCraftItem"], bag, item, 0)
                    rows.add(ask["ServerCraftItem"], package, [waiting], [told["queued"], told["at_once"]])

        def starting():
            again()
            given.clear()
            with rows.reading(ask["GiveInitialItems"], package, bag, native, marks=("bAllDefaultInventoryIsEngrams", "bForceInventoryBlueprints", "bForceInventoryNonRemovable", "bHideDefaultInventoryItemsFromDisplay"), unsaid=("EventItems",)):
                created()
                a.call(ask["GiveInitialItems"], bag, 0)
            get = lambda name: float(sum(a.get(i, ITEM, name) != 0 for _, i in given))
            order = float(sum((n + 1) * int(name_number(a.class_names[c])) for n, (c, _) in enumerate(given)) % 1000003)
            rows.add(ask["GiveInitialItems"], package, ["bag"], [float(len(given)), order, get("bIsEngram"), get("bIsBlueprint"), get("bHideFromInventoryDisplay"), float(sum(not a.get(i, ITEM, "bAllowRemovalFromInventory") for _, i in given))])

        def giving_back():
            with rows.reading(ask["NotifyCraftingItemConsumption"], package, bag, native):
                for c in (OTHER, *dict.fromkeys(back)):
                    again()
                    seen["back"].clear()
                    a.call(ask["NotifyCraftingItemConsumption"], bag, w.blueprint_class(c), 3)
                    rows.add(ask["NotifyCraftingItemConsumption"], package, [c], [seen["back"][0] if seen["back"] else 0.0, float(len(seen["back"]))])

        for name, part in (("looking", looking), ("walls", walls), ("mending", mending), ("speed", speed), ("the queue", queueing), ("what it starts with", starting), ("giving back", giving_back)):
            again()
            rows.part(name, part)

    rows.each(inventories(), one)
