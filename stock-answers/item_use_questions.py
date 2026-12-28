"""Whether an item may be used, asked of ARK's own `UPrimalItem::CanUse` for a survivor in every way that counts."""
from content_questions import listed
from cooked import class_package
from engine_calls import construct, name_bytes, weak
from item_questions import ITEM, make_weapon, weapons_of
from questions import family

CAN_USE = "UPrimalItem::CanUse"
BAG, BODY, STATUS, PLAYER = "UPrimalInventoryComponent", "AShooterCharacter", "UPrimalCharacterStatusComponent", "AShooterPlayerController"
SURVIVOR = "/Game/PrimalEarth/CoreBlueprints/PlayerPawnTest"
# How the survivor is, and the item: hungry and hurt on dry land when nothing else is said.
WAYS = ("standing", "full", "swimming", "falling", "asleep", "nothing_left", "broken_mendable", "seated", "logged_out", "waiting", "script_says_no", "at_tame_limit", "by_open_water")
MOVES = {"swimming": 3, "falling": 2, "seated": 0}


@family("item_use", CAN_USE)
def item_use(w, rows):
    a = w.ark
    rows.head(CAN_USE, ["how"], ["may"])
    a.set_global("GWorldIsSaveGame", b"\0")
    body, capsule, moves, moves_kind = w.standing(BODY, SURVIVOR)
    status, bag, player = construct(a, STATUS), construct(a, BAG), construct(a, PLAYER)
    a.set(body, BODY, "MyCharacterStatusComponent", status)
    a.set(body, BODY, "MyInventoryComponent", bag)
    a.set(player, PLAYER, "Pawn", body)
    a.set(bag, BAG, "bHasCachedOwner", 1)
    a.set(bag, BAG, "CachedOwner", body)
    for i in range(12):
        a.set(status, STATUS, "MaxStatusValues", 100.0, i)
    how = {"now": "standing", "emote": ""}
    wet = lambda a: int(how["now"] == "swimming")
    a.answer("UPrimalItem::IsOwnerInWater", wet)
    a.answer("APrimalCharacter::IsSubmerged", wet)
    a.answer(f"{PLAYER}::IsEmoteUnlocked", lambda a: int(how["now"].startswith("knows:") and a.arg(1) == int.from_bytes(name_bytes(a, how["emote"]), "little")))
    # Where there is water is a question of the world.
    a.answer("UPrimalItem::CanSpawnOverWater", lambda a: int(how["now"] == "by_open_water"))
    a.answer("UPrimalItem::IsCooldownReadyForUse", lambda a: int(how["now"] != "waiting"))
    a.answer("AShooterCharacter::IsOnSeatingStructure", lambda a: int(how["now"] == "seated"))
    a.answer(f"{PLAYER}::IsAtPersonalTameLimit", lambda a: int(how["now"] == "at_tame_limit"))
    a.set(w.state, "AShooterGameState", "MaxTamedDinos", 100)
    # What a class's own script says is given to both sides.
    a.answer("UPrimalItem::BPCanUse", lambda a: int(how["now"] != "script_says_no"))
    # The weapon's own script is asked by whoever puts it in the hand.
    a.answer("AShooterWeapon::BPCanEquip", lambda a: 1)
    # Whether there is enough to mend it is a question of its own.
    a.answer("UPrimalItem::MeetRepairingRequirements", lambda a: int(how["now"] == "broken_mendable"))
    shared = a.keep(body)

    everything = listed("item", None, mods=True)
    w.cooked.read(everything)
    held = weapons_of(w, everything)
    flags = [n for n, (_, _, _, bits, _) in a.layouts.of(ITEM)[1].items() if bits and n in USED_FLAGS]

    def one(package):
        first = w.default_item(package)
        make_weapon(w, held.get(package))
        gives = class_package(w.cooked.defaults(package).get(("BuffToGiveOwnerCharacter", 0), {"value": ""})["value"] or "")
        if gives:
            a.set(w.blueprint_class(gives), "UClass", "ClassDefaultObject", w.thing("A" + w.cooked.native(gives), gives))
        builds = class_package(w.cooked.defaults(package).get(("StructureToBuild", 0), {"value": ""})["value"] or "")
        if builds:
            a.set(w.blueprint_class(builds), "UClass", "ClassDefaultObject", w.thing("A" + w.cooked.native(builds), builds))
        item = w.copy(w.item_kind(package), first)
        a.set(item, ITEM, "Class", w.blueprint_class(package))
        a.set(item, ITEM, "OwnerInventory", weak(a, bag))
        again = a.between_questions(item, shared)

        def ask(way):
            again()
            how["now"] = way
            if way == "knows:another":
                how["emote"] = "another"
            a.set(item, ITEM, "ItemDurability", 0.0 if way in ("nothing_left", "broken_mendable") else 50.0)
            for i in range(12):
                a.set(status, STATUS, "CurrentStatusValues", 100.0 if way == "full" else 50.0, i)
            a.set(moves, moves_kind, "MovementMode", MOVES.get(way, 1))
            a.set(w.state, "AShooterGameState", "NumTamedDinos", 100 if way == "at_tame_limit" else 0)
            a.set(body, BODY, "bIsSleeping", int(way == "asleep"))
            a.set(body, BODY, "Controller", 0 if way == "logged_out" else player)
            with rows.reading(CAN_USE, package, item, ITEM, marks=flags, unsaid=GIVEN):
                may = a.call(CAN_USE, item, 0) & 0xFF
            rows.add(CAN_USE, package, [way], [float(may)])

        how["emote"] = w.cooked.defaults(package).get(("UseUnlocksEmoteName", 0), {"value": ""})["value"] or ""
        for way in (*WAYS, *([f"knows:{how['emote'].replace(' ', '_')}", "knows:another"] if how["emote"] not in ("", "None") else ())):
            rows.part(way, lambda: ask(way))
    rows.each(everything, one)


# What a use gives is asked of the use itself: here ARK only looks whether there is any.
GIVEN = ("UseItemAddCharacterStatusValues", "BuffToGiveOwnerCharacter", "UseSpawnActorClass", "EggDinoClassToSpawn")
# The yes-or-no values CanUse tests.
USED_FLAGS = {"bDurabilityRequirementIgnoredInWater", "bUseInAirRestoreDurability", "bDurabilityRequirementIgnoredInAir", "bUseInWaterRestoreDurability", "bAllowRepair", "bPreventUseWhenSleeping",
    "bPreventUseByDinos", "bPreventUseByHumans", "bPreventUseAtTameLimit", "bUseSpawnActorWhenRiding", "bOnlyCanUseInFalling", "bAllowUseWhileRiding", "bCanUseSwimming",
    "bUsingRequiresStandingOnSolidGround", "bOnlyCanUseInWater", "bCraftedRequestCustomItemDescription", "bUseItemDurability", "bPreventNativeItemBroken", "bBPCanUse", "bSpawnActorOnWaterOnly"}
