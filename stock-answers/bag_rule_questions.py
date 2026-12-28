"""What an inventory's class lets it do: how much it holds, what goes in and how many of it, what comes out, what it is
worn by, what it makes and mends, and what it does to the weight and the freshness of what lies in it."""
import struct

from content_questions import LIST, default_object, listed
from cooked import class_package
from engine_calls import class_of, construct
from questions import family

BAG, ITEM, RIDDEN = "UPrimalInventoryComponent", "UPrimalItem", "APrimalDinoCharacter"
HOLDS, TAKES, BEARS, GIVES = (f"{BAG}::{f}" for f in ("GetMaxInventoryItems", "RemoteInventoryAllowAddItems", "AllowAddInventoryItem", "RemoteInventoryAllowRemoveItems"))
WEARS, MAKES, MENDS = (f"{BAG}::{f}" for f in ("CanEquipItem", "RemoteInventoryAllowCraftingItems", "RemoteInventoryAllowRepairingItems"))
LIGHTENS, KEEPS, CRAFTS = f"{BAG}::GetItemWeightMultiplier", f"{BAG}::GetSpoilingTimeMultiplier", f"{BAG}::IsCraftingAllowed"
# In no list of most inventories.
STRANGERS = ("/Game/PrimalEarth/CoreBlueprints/Resources/PrimalItemResource_Wood",)
LISTS = ("RemoteAddItemOnlyAllowItemClasses", "RemoteAddItemPreventItemClasses", "ForceAllowItemStackings", "OnlyAllowCraftingItemClasses")
PRICED = ("MaxItemTemplateQuantities", "ItemClassWeightMultipliers", "ItemSpoilingTimeMultipliers")
# Joins the lists of an inventory's own things into one, before anything is asked of it.
CREATED = f"{BAG}::OnComponentCreated"
PLACES = 12  # a hat to an augment
# How each case differs from ten of an item, weighing 2 each, going into an empty inventory:
# as a blueprint; how many are asked for; how many stacks are in it already, less than it holds; whether one of them has room;
# how much less than it bears is in it already; how many of a class it counts are in it.
EMPTY = 1.0e6
CASES = [(0, 0, EMPTY, 0, EMPTY, 0), (1, 0, EMPTY, 0, EMPTY, 0), (0, 0, 1, 0, EMPTY, 0), (0, 0, 0, 0, EMPTY, 0), (0, 0, 0, 1, EMPTY, 0), (1, 0, 0, 1, EMPTY, 0),
         (0, 0, EMPTY, 0, 20.0, 0), (0, 0, EMPTY, 0, 7.0, 0), (0, 3, EMPTY, 0, 7.0, 0), (0, 2, EMPTY, 0, 7.0, 0), (0, 0, EMPTY, 0, 1.0, 0), (0, 6, EMPTY, 0, EMPTY, 0), (0, 0, EMPTY, 0, EMPTY, 1), (0, 0, EMPTY, 0, EMPTY, 5000)]


@family("bag_rules", HOLDS, TAKES, BEARS, GIVES, WEARS, MAKES, MENDS, LIGHTENS, KEEPS, CRAFTS)
def bag_rules(w, rows):
    a, world = w.ark, {}
    rows.head(HOLDS, ["how"], ["stacks"])
    # Every case in one: `<blueprint>:<wanted>:<stacks>:<room>:<load>:<counted>;...`, and for each how many may go in, -1 for none.
    for f in (TAKES, BEARS):
        rows.head(f, ["item", "cases"], [f"many.{k}" for k in range(len(CASES))])
    rows.head(GIVES, ["how"], ["may"])
    rows.head(WEARS, ["item"], [f"place.{k}" for k in range(PLACES)])
    for f in (MAKES, MENDS):
        rows.head(f, ["whose", "runs"], ["may"])
    for f in (LIGHTENS, KEEPS):
        rows.head(f, ["item"], ["times"])
    rows.head(CRAFTS, ["item"], ["may"])
    owner, player = construct(a, "APrimalStructureItemContainer"), construct(a, "AShooterPlayerController")
    a.set(owner, "APrimalStructureItemContainer", "Class", class_of(a, "APrimalStructureItemContainer"))
    item = construct(a, ITEM)
    # Who an item can say wears it: nobody in particular, the owner of these inventories, or another.
    named = {}
    for whose, kind in (("owner", "APrimalStructureItemContainer"), ("another", RIDDEN)):
        named[whose] = a.alloc(8, note="who wears it")
        a.write(named[whose], struct.pack("<Q", class_of(a, kind)))
    # Whether someone may look into it is a question of its own, and so are the items and the scripts in it.
    a.answer(f"{BAG}::RemoteInventoryAllowViewing", lambda a: 1)
    a.answer(f"{BAG}::GetOwnerController", lambda a: world["whose"])
    a.answer("UActorComponent::GetOwner", lambda a: owner)
    a.answer(f"{BAG}::GetInventoryWeight", lambda a: world["load"])
    a.answer(f"{BAG}::GetItemOfTemplate", lambda a: item if world["room"] else 0)
    a.answer(f"{BAG}::GetItemTemplateQuantity", lambda a: world["counted"])
    a.answer(f"{ITEM}::GetItemWeight", lambda a: 2.0 if a.arg(1) & 0xFF else 20.0)
    a.answer(f"{ITEM}::GetMaxItemQuantity", lambda a: 100)
    a.answer("AShooterPlayerController::GetPlayerInventoryComponent", lambda a: world["bag"])
    for asked in ("BPAllowAddInventoryItem", "BPCustomRemoteInventoryAllowAddItems", "BPCustomRemoteInventoryAllowRemoveItems", "BPRemoteInventoryAllowRemoveItems", "BPIsCraftingAllowed", "BPRemoteInventoryAllowCrafting"):
        a.answer(f"{BAG}::{asked}", lambda a: 1)
    for asked in (f"{BAG}::BPPreventEquipItemType", f"{BAG}::BPPreventEquipItem", f"{ITEM}::BPPreventEquip"):
        a.answer(asked, lambda a: 0)
    many = a.alloc(4, note="how many")
    shared = a.keep(item)

    def ask(package):
        props = w.cooked.defaults(package)
        says = lambda name: props.get((name, 0), {"value": []})["value"] or []
        lists = {name: [c for c in map(class_package, filter(None, says(name))) if c] for name in LISTS}
        lists |= {name: [c for c in (class_package(e.get("ItemClass") or "") for e in says(name)) if c] for name in PRICED}
        bag = default_object(w, BAG, package)
        a.set(bag, BAG, "bHasCachedOwner", 1)
        a.set(bag, BAG, "CachedOwner", owner)
        world.update(bag=bag, whose=0, load=0.0, room=0, counted=0)
        again = a.between_questions(bag, shared)
        most, bears = a.get(bag, BAG, "MaxInventoryItems"), a.get(bag, BAG, "MaxInventoryWeight")

        def items_of(*names):
            return list(dict.fromkeys([*(c for name in names for c in lists[name]), *STRANGERS]))

        def is_a(of):
            a.set(item, ITEM, "Class", w.blueprint_class(of))

        def holds():
            again()
            with rows.reading(HOLDS, package, bag, BAG, marks=("bIgnoreMaxInventoryItems",)):
                a.call(CREATED, bag)
                rows.add(HOLDS, package, ["new"], [float(a.call(HOLDS, bag, 0, returns="i32"))])

        def adding(function, marks, times, *names):
            again()
            a.call(CREATED, bag)
            limit = a.call(HOLDS, bag, 0, returns="i32")
            holds = {TAKES: limit if limit > 0 else 300, BEARS: a.get(bag, BAG, "AbsoluteMaxInventoryItems")}[function]
            bears_here = bears * times if bears > 0 else 1000.0
            with rows.reading(function, package, bag, BAG, marks=marks):
                for of in items_of(*names):
                    is_a(of)
                    kind, asked, got = a.get(item, ITEM, "Class"), [], []
                    for blueprint, wanted, left, room, spare, counted in CASES:
                        again()
                        a.call(CREATED, bag)
                        for field, value in (("Class", kind), ("ItemQuantity", 10), ("bIsBlueprint", blueprint)):
                            a.set(item, ITEM, field, value)
                        stacks = 0 if left == EMPTY else max(holds - left, 0)
                        world.update(load=0.0 if spare == EMPTY else max(bears_here - spare, 0.0), room=room, counted=counted)
                        a.set(bag, BAG, "InventoryItems", struct.pack("<Qii", 0, stacks, stacks))
                        a.write(many, struct.pack("<i", wanted))
                        may = (a.call(TAKES, bag, player, item, many, 0) if function == TAKES else a.call(BEARS, bag, item, many, 0)) & 0xFF
                        asked.append(f"{blueprint}:{wanted}:{stacks}:{room}:{world['load']:g}:{counted}")
                        got.append(float(a.i32(many)) if may else -1.0)
                    rows.add(function, package, [of, ";".join(asked)], got)

        def gives():
            again()
            with rows.reading(GIVES, package, bag, BAG, marks=("bRemoteInventoryAllowRemoveItems",)):
                rows.add(GIVES, package, ["new"], [float(a.call(GIVES, bag, player, 0, 0, 0, 0) & 0xFF)])

        def wears():
            again()
            with rows.reading(WEARS, package, bag, BAG, marks=("bCanEquipItems", "bIsTaxidermyBase", "bEquipmentMustRequireExplicitOwnerClass", "bEquipmentForceIgnoreExplicitOwnerClass")):
                for of in ("plain", "owner", "another", "never_shown"):
                    got = []
                    for place in range(PLACES):
                        again()
                        for field, value in (("bAllowEquppingItem", 1), ("MyItemType", 1), ("MyEquipmentType", place), ("ItemDurability", 50.0), ("bPreventEquipOnTaxidermyBase", int(of == "never_shown"))):
                            a.set(item, ITEM, field, value)
                        if of in named:
                            a.set(item, ITEM, "EquipRequiresExplicitOwnerClasses", struct.pack("<Qii", named[of], 1, 1))
                        got.append(float(a.call(WEARS, bag, item) & 0xFF))
                    rows.add(WEARS, package, [of], got)

        def works():
            for function, marks in ((MAKES, ("bAllowRemoteCrafting", "bCraftingEnabled")), (MENDS, ("bAllowRemoteRepairing", "bRepairingEnabled"))):
                again()
                with rows.reading(function, package, bag, BAG, marks=marks):
                    for whose in ("own", "other"):
                        for runs in (0, 1):
                            world["whose"] = player if whose == "own" else 0
                            rows.add(function, package, [whose, runs], [float(a.call(function, bag, player, runs) & 0xFF)])

        def does_to(function, name):
            again()
            with rows.reading(function, package, bag, BAG):
                for of in items_of(name):
                    is_a(of)
                    rows.add(function, package, [of], [a.call(function, bag, item, returns="float")])

        def crafts():
            again()
            with rows.reading(CRAFTS, package, bag, BAG, marks=("bCraftingEnabled",)):
                for of in items_of("OnlyAllowCraftingItemClasses"):
                    is_a(of)
                    rows.add(CRAFTS, package, [of], [float(a.call(CRAFTS, bag, item) & 0xFF)])

        rows.part("holds", holds)
        rows.part("takes", lambda: adding(TAKES, ("bRemoteInventoryAllowAddItems", "bCanInventoryItems", "bAllowItemStacking", "bRemoteOnlyAllowBlueprintsOrItemClasses"), 1.0, "RemoteAddItemOnlyAllowItemClasses", "RemoteAddItemPreventItemClasses", "ForceAllowItemStackings", "MaxItemTemplateQuantities"))
        rows.part("bears", lambda: adding(BEARS, (), 2.0, "MaxItemTemplateQuantities"))
        rows.part("gives", gives)
        rows.part("wears", wears)
        rows.part("works", works)
        rows.part("lightens", lambda: does_to(LIGHTENS, "ItemClassWeightMultipliers"))
        rows.part("keeps", lambda: does_to(KEEPS, "ItemSpoilingTimeMultipliers"))
        rows.part("crafts", crafts)

    bags = [listed("inventory", native, mods=True) for native in sorted({line.split("\t")[2] for line in LIST.open() if line.startswith("inventory\t")})]
    w.cooked.read([p for some in bags for p in some[::rows.some]])
    for some in bags:
        rows.each(some, ask)
