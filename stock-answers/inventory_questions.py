"""What every inventory class of the list lets in, lets out, shows, makes, keeps fresh, lets be worn and starts with, asked of
ARK's own code. What a class's own script says is asked with the scripts."""
import struct

from content_questions import INVENTORY as BAG, default_object, listed, name_number
from cooked import class_package
from item_questions import ITEM, make_weapon, weapons_of
from questions import family
from world import TRIBE_TEAM

STATIC = "UPrimalInventoryComponent_Static"
BOX, SURVIVOR, PLAYER = "APrimalStructureItemContainer", "AShooterCharacter", "AShooterPlayerController"
ask = {f: f"{BAG}::{f}" for f in ("GetMaxInventoryItems", "RemoteInventoryAllowAddItems", "AllowAddInventoryItem", "RemoteInventoryAllowRemoveItems", "RemoteInventoryAllowViewing",
                                  "IsCraftingAllowed", "RemoteInventoryAllowCraftingItems", "IsRepairingAllowed", "RemoteInventoryAllowRepairingItems", "GetCraftingSpeed", "ServerCraftItem", "ServerRequestItems",
                                  "GetItemWeightMultiplier", "GetSpoilingTimeMultiplier", "AllowEquippingItemType", "CanEquipItem", "GiveInitialItems", "NotifyCraftingItemConsumption")}
OTHER = "/Game/PrimalEarth/CoreBlueprints/Resources/PrimalItemResource_Stone"
# One worn on the head, one worn by its own creature only, one held in the other hand and one in the hand.
WORN = [f"/Game/PrimalEarth/CoreBlueprints/{p}" for p in ("Items/Armor/Cloth/PrimalItemArmor_ClothHelmet", "Items/Armor/Saddles/PrimalItemArmor_RaptorSaddle", "Items/Armor/Shields/PrimalItemArmor_WoodShield", "Weapons/PrimalItem_WeaponSpear")]
TYPES = 12
# What it starts with is asked by itself; elsewhere only their number counts.
STARTS = ("DefaultInventoryItems", "DefaultInventoryItems2", "DefaultInventoryItems3", "DefaultInventoryItemsClasses", "DefaultEngrams", "DefaultEngrams2", "EventItems")
EACH = 0.5


def inventories():
    return [(native, p) for native in (BAG, STATIC) for p in listed("inventory", native, mods=True)]


@family("inventory", *ask.values())
def inventory(w, rows):
    a = w.ark
    rows.head(ask["GetMaxInventoryItems"], ["as"], ["stacks"])
    rows.head(ask["RemoteInventoryAllowAddItems"], ["item", "how", "stacks", "weight"], ["may", "of_three"])
    rows.head(ask["AllowAddInventoryItem"], ["item", "stacks", "weight"], ["may", "of_three"])
    rows.head(ask["RemoteInventoryAllowRemoveItems"], ["as"], ["may"])
    rows.head(ask["RemoteInventoryAllowViewing"], ["who", "away"], ["may"])
    for f in ("IsCraftingAllowed", "RemoteInventoryAllowCraftingItems"):
        rows.head(ask[f], ["item"], ["may"])
    for f in ("IsRepairingAllowed", "RemoteInventoryAllowRepairingItems"):
        rows.head(ask[f], ["whose"], ["may"])
    rows.head(ask["ServerRequestItems"], ["between"], ["told"])
    rows.head(ask["GetCraftingSpeed"], ["as"], ["times"])
    rows.head(ask["ServerCraftItem"], ["waiting"], ["queued", "at_once"])
    for f in ("GetItemWeightMultiplier", "GetSpoilingTimeMultiplier"):
        rows.head(ask[f], ["item"], ["times"])
    rows.head(ask["AllowEquippingItemType"], ["as"], [f"type.{i}" for i in range(TYPES)])
    rows.head(ask["CanEquipItem"], ["item", "whose"], ["may"])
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
    given, seen, told = [], {"weight": 0.0, "back": []}, {"queued": 0.0, "at_once": 0.0}
    yes, no = (lambda a: 1), (lambda a: 0)
    for name in ("BPAllowAddInventoryItem", "BPCustomRemoteInventoryAllowAddItems", "BPCustomRemoteInventoryAllowRemoveItems", "BPRemoteInventoryAllowRemoveItems", "BPRemoteInventoryAllowViewing",
                 "BPRemoteInventoryAllowCrafting", "BPIsCraftingAllowed"):
        a.answer(f"{BAG}::{name}", yes)
    for name in ("BPPreventEquipItemType", "BPInitializeInventory", "BPPreInitDefaultInventory", "BPPostInitDefaultInventory"):
        a.answer(f"{BAG}::{name}", no)
    a.answer(f"{BAG}::BPPreventEquipItem", no)
    a.answer(f"{ITEM}::BPPreventEquip", no)
    a.answer(f"{ITEM}::BPCanAddToInventory", yes)
    a.answer(f"{ITEM}::BPForceAllowRemoteAddToInventory", no)
    a.answer(f"{PLAYER}::AllowTribeGroupPermission", yes)
    a.answer(f"{PLAYER}::GetPlayerCharacter", lambda a: survivor)
    a.answer(f"{PLAYER}::GetPlayerInventoryComponent", lambda a: own)
    a.answer(f"{BAG}::GetInventoryWeight", lambda a: seen["weight"])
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

    w.cooked.read(WORN)
    held = weapons_of(w, WORN)

    def looked(since):
        a.put_back(since)
        a.uc.ctl_flush_tb()

    def one(thing):
        native, package = thing
        named = {name: classes(package, name) for name in ("RemoteAddItemOnlyAllowItemClasses", "RemoteAddItemPreventItemClasses", "ForceAllowItemStackings", "OnlyAllowCraftingItemClasses")}
        named |= {name: classes(package, name, "ItemClass") for name in ("ItemClassWeightMultipliers", "ItemSpoilingTimeMultipliers", "MaxItemTemplateQuantities")}
        back = [c for r in values(package, "ItemCraftingConsumptionReplenishments") for c in map(class_package, r.get("ItemResourceClasses", [])) if c]
        starts = [c for n in ("", "2", "3", "4") for c in classes(package, f"DefaultInventoryItems{n}")]
        w.cooked.read(sorted({OTHER, *WORN, *back, *starts, *(c for each in named.values() for c in each)}))
        for c in starts:
            w.default_item(c)
        bag = default_object(w, native, package)
        a.set(bag, BAG, "World", w.world)
        a.set(bag, BAG, "bHasCachedOwner", 1)
        a.set(bag, BAG, "CachedOwner", box)
        a.set(bag, BAG, "Outer", box)
        out = a.alloc(8, note="how many of it")
        items = {c: w.item(c) for c in dict.fromkeys((OTHER, *WORN, *(c for each in named.values() for c in each)))}
        for c in WORN:
            make_weapon(w, held.get(c))
        for item in items.values():
            for name, value in (("BaseItemWeight", EACH), ("ItemQuantity", 3), ("MaxItemQuantity", 100), ("ItemDurability", 50.0)):
                a.set(item, ITEM, name, value)
        again = a.between_questions(bag, *shared)

        def holds(count, item):
            inside = a.alloc(8 * max(count, 1), note="what is in it")
            a.write(inside, struct.pack("<Q", item) * count)
            a.set(bag, BAG, "InventoryItems", struct.pack("<Qii", inside, count, count))

        def asked(f, *args):
            return float(a.call(ask[f], bag, *args) & 0xFF)

        def created():
            """One that is in the world: its further lists are joined on, and what its class names by path."""
            a.call(f"{BAG}::OnComponentCreated", bag)
            a.call(f"{BAG}::InitDefaultInventory", bag)

        def room():
            created()
            with rows.reading(ask["GetMaxInventoryItems"], package, bag, native, marks=("bIgnoreMaxInventoryItems", "bAddMaxInventoryItemsToDefaultItems"), unsaid=STARTS):
                rows.add(ask["GetMaxInventoryItems"], package, ["new"], [float(a.call(ask["GetMaxInventoryItems"], bag, 0, returns="i32"))])

        def letting_in():
            created()
            most = a.call(ask["GetMaxInventoryItems"], bag, 0, returns="i32")
            limit, heaviest = a.get(bag, BAG, "AbsoluteMaxInventoryItems"), a.get(bag, BAG, "MaxInventoryWeight")
            who = [OTHER] + [c for n in ("RemoteAddItemOnlyAllowItemClasses", "RemoteAddItemPreventItemClasses", "ForceAllowItemStackings", "MaxItemTemplateQuantities") for c in named[n][:4]]
            cases = [(c, "item", 0, 0.0) for c in who] + [(c, "blueprint", 0, 0.0) for c in who[:2]]
            cases += [(who[0], "item", limit - 1, 0.0), (who[-1], "item", limit, 0.0)]
            cases += [(c, "item", most, 0.0) for c in who if most > 0] + [(who[-1], "item", most - 1, 0.0)] * (most > 0)
            cases += [(who[-1], "item", 0, heaviest - EACH * k) for k in (3.0, 1.5, 0.5) if heaviest > 0]
            name, marks = ask["RemoteInventoryAllowAddItems"], ("bRemoteInventoryAllowAddItems", "bCanInventoryItems", "bAllowItemStacking", "bRemoteOnlyAllowBlueprintsOrItemClasses")
            since = may_look()
            try:
                with rows.reading(name, package, bag, native, marks=marks, unsaid=STARTS):
                    for c, how, stacks, seen["weight"] in cases:
                        again()
                        created()
                        item = items[c]
                        a.set(item, ITEM, "bIsBlueprint", int(how == "blueprint"))
                        holds(stacks, item)
                        a.write(out, struct.pack("<i", 3))
                        may = asked("RemoteInventoryAllowAddItems", player, item, out, 0)
                        rows.add(name, package, [c, how, stacks, seen["weight"]], [may, float(a.i32(out)) if may else 0.0])
                again()
                with rows.reading(ask["RemoteInventoryAllowRemoveItems"], package, bag, native, marks=("bRemoteInventoryAllowRemoveItems",)):
                    rows.add(ask["RemoteInventoryAllowRemoveItems"], package, ["new"], [asked("RemoteInventoryAllowRemoveItems", player, 0, 0, 0, 0)])
            finally:
                looked(since)

        def taking():
            limit, heaviest = a.get(bag, BAG, "AbsoluteMaxInventoryItems"), a.get(bag, BAG, "MaxInventoryWeight")
            cases = [(c, n, 0.0) for c in (OTHER, *named["MaxItemTemplateQuantities"][:4]) for n in (0, limit - 1, limit)]
            cases += [(OTHER, 0, 2.0 * heaviest - EACH * k) for k in (3.0, 1.5, 0.5) if heaviest > 0]
            with rows.reading(ask["AllowAddInventoryItem"], package, bag, native):
                for c, stacks, seen["weight"] in cases:
                    again()
                    item = items[c]
                    a.set(item, ITEM, "bIsBlueprint", 0)
                    holds(stacks, item)
                    a.write(out, struct.pack("<i", 3))
                    may = asked("AllowAddInventoryItem", item, out, 0)
                    rows.add(ask["AllowAddInventoryItem"], package, [c, stacks, seen["weight"]], [may, float(a.i32(out)) if may else 0.0])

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

        def making():
            for c in (OTHER, *named["OnlyAllowCraftingItemClasses"][:4]):
                again()
                with rows.reading(ask["IsCraftingAllowed"], package, bag, native, marks=("bCraftingEnabled",)):
                    rows.add(ask["IsCraftingAllowed"], package, [c], [asked("IsCraftingAllowed", items[c])])
            since = may_look()
            try:
                again()
                with rows.reading(ask["RemoteInventoryAllowCraftingItems"], package, bag, native, marks=("bAllowRemoteCrafting", "bCraftingEnabled")):
                    rows.add(ask["RemoteInventoryAllowCraftingItems"], package, ["none"], [asked("RemoteInventoryAllowCraftingItems", player, 0)])
                for whose, who in (("box", box), ("survivor", survivor)):
                    for f, marks in (("IsRepairingAllowed", ("bRepairingEnabled", "bUseExtendedCharacterCraftingFunctionality")),
                                     ("RemoteInventoryAllowRepairingItems", ("bAllowRemoteRepairing", "bRepairingEnabled", "bUseExtendedCharacterCraftingFunctionality"))):
                        again()
                        a.set(bag, BAG, "CachedOwner", who)
                        with rows.reading(ask[f], package, bag, native, marks=marks):
                            rows.add(ask[f], package, [whose], [asked(f, player, 0) if f.startswith("Remote") else asked(f)])
            finally:
                looked(since)

        def speed():
            with rows.reading(ask["GetCraftingSpeed"], package, bag, native):
                rows.add(ask["GetCraftingSpeed"], package, ["box"], [a.call(ask["GetCraftingSpeed"], bag, returns="float")])

        def queueing():
            most = a.get(bag, BAG, "MaxItemCraftQueueEntries")
            item = seen["item"] = items[OTHER]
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

        def multiplying():
            for f, name in (("GetItemWeightMultiplier", "ItemClassWeightMultipliers"), ("GetSpoilingTimeMultiplier", "ItemSpoilingTimeMultipliers")):
                with rows.reading(ask[f], package, bag, native):
                    for c in (OTHER, *named[name]):
                        again()
                        a.set(bag, BAG, "CachedOwner", survivor)
                        rows.add(ask[f], package, [c], [a.call(ask[f], bag, items[c], returns="float")])

        def wearing():
            again()
            with rows.reading(ask["AllowEquippingItemType"], package, bag, native):
                rows.add(ask["AllowEquippingItemType"], package, ["box"], [asked("AllowEquippingItemType", k) for k in range(TYPES)])
            for c in WORN:
                with rows.reading(ask["CanEquipItem"], package, bag, native, marks=("bCanEquipItems", "bEquipmentMustRequireExplicitOwnerClass", "bCanUseWeaponAsEquipment", "bEquipmentForceIgnoreExplicitOwnerClass", "bIgnoreEngramEquipRestrictions")):
                    for whose, who in (("box", box), ("survivor", survivor)):
                        again()
                        a.set(bag, BAG, "CachedOwner", who)
                        rows.add(ask["CanEquipItem"], package, [c, whose], [asked("CanEquipItem", items[c])])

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

        for name, part in (("room", room), ("letting in", letting_in), ("taking", taking), ("looking", looking), ("walls", walls), ("making", making), ("speed", speed), ("the queue", queueing),
                           ("weight and freshness", multiplying), ("wearing", wearing), ("what it starts with", starting), ("giving back", giving_back)):
            again()
            rows.part(name, part)

    rows.each(inventories(), one)
