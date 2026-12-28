"""What comes of making and mending each item: the experience, how many are handed over, what is given along with it or
stands there instead, and what mending one takes. ARK's own functions say so by what they call; the calls are heard."""
from ark_image import Unanswered
from content_questions import listed
from cooked import class_package
from engine_calls import class_of, construct, weak
from item_questions import ITEM, make_weapon, weapons_of
from questions import family, text_number

BAG, BODY, STATUS = "UPrimalInventoryComponent", "AShooterCharacter", "UPrimalCharacterStatusComponent"
MAKE, MEND = "UPrimalItem::FinishCraftingBlueprint", "UPrimalItem::FinishRepairing"


@family("item_made", MAKE, MEND)
def item_made(w, rows):
    a = w.ark
    rows.head(MAKE, ["tier"], ["experience", "times", "each", "stands", "along", "cost"])
    rows.head(MEND, ["tier", "share_left"], ["experience", "cost"])
    a.set_global("GWorldIsSaveGame", b"\0")
    a.set_global("TempOwnerInventory", bytes(8))
    body, status, bag = construct(a, BODY), construct(a, STATUS), construct(a, BAG)
    a.set(body, BODY, "MyCharacterStatusComponent", status)
    a.set(bag, BAG, "bHasCachedOwner", 1)
    a.set(bag, BAG, "CachedOwner", body)
    # Most take the ingredients as the work starts; one that takes them at the end shows here what they are.
    a.set(bag, BAG, "bConsumeCraftingRepairingRequirementsOnStart", 0)
    a.set_global("UPrimalItem::RawStat_CurrentAccumlated_AddItems", bytes(4))
    shared = a.keep(body)
    # A call that has to start over forgets what was heard of it so far.
    heard = {name: [] for name in ("experience", "given", "stands", "along", "cost")}
    a.notes += heard.values()
    worn = {"left": 0.0}
    quantity = a.layouts.field("FItemNetInfo", "ItemQuantity")
    named = lambda cls: a.class_names[cls] if cls else ""

    def signed(v):
        return (v & 0xFFFFFFFF) - (1 << 32 if v & 0x80000000 else 0)

    for name in ("StopCraftingRepairing", "BPCrafted"):
        a.answer(f"UPrimalItem::{name}", lambda a: None)
    for name in ("InventoryViewersPlayLocalSound", "InventoryViewersStopLocalSound", "ClientItemMessageNotification", "NotifyCraftingItemConsumption"):
        a.answer(f"{BAG}::{name}", lambda a: None)
    # What an item tells the players of itself is left blank: nothing of it is asked here, so nothing of it may count as read.
    def blank(a):
        a.write(a.arg(1), bytes(a.layouts.size("FItemNetInfo")))
        return a.arg(1)
    a.answer("UPrimalItem::GetItemNetInfo", blank)
    # That there is enough to make it from is a question of its own.
    a.answer("UPrimalItem::MeetBlueprintCraftingRequirements", lambda a: 1)
    a.answer("UPrimalItem::MeetRepairingRequirements", lambda a: 1)
    a.answer(f"{BAG}::AllowCraftingResourceConsumption", lambda a: 1)
    def taken(a):
        if signed(a.arg(2)):
            heard["cost"].append(f"{named(a.arg(1))}*{-signed(a.arg(2))}")
        return 1
    a.answer(f"{BAG}::IncrementItemTemplateQuantity", taken)
    a.answer(f"{STATUS}::AddExperience", lambda a: heard["experience"].append(a.farg(1)))
    a.answer(f"{BAG}::AddItem", lambda a: heard["given"].append(int.from_bytes(a.read(a.arg(1) + quantity[0], quantity[1]), "little") + 1))
    a.answer(f"{BAG}::CraftedBlueprintSpawnActor", lambda a: heard["stands"].append(named(a.arg(2))))
    # How worn a thing is that asks its script is given to both sides.
    a.answer("UPrimalItem::BPGetItemDurabilityPercentage", lambda a: worn["left"])
    a.answer("UPrimalItem::AddNewItem", lambda a: heard["along"].append(named(a.arg(0))))

    everything = listed("item", None, mods=True)
    w.cooked.read(everything)
    held = weapons_of(w, everything)

    def one(package):
        first = w.default_item(package)
        make_weapon(w, held.get(package))
        props = w.cooked.defaults(package)
        for needs in ("BaseCraftingResourceRequirements", "OverrideRepairingRequirements"):
            for need in props.get((needs, 0), {"value": []})["value"]:
                if class_package(need.get("ResourceItemType") or ""):
                    w.default_item(class_package(need["ResourceItemType"]))
        stands = class_package(props.get(("CraftingActorToSpawn", 0), {"value": ""})["value"] or "")
        if stands:
            of = w.blueprint_class(stands)
            if not w.cooked.parent(stands) and not w.cooked.native(stands):
                # Its file is not here. That it is an actor's class the setting itself says, and nothing more is asked of it.
                a.set(of, "UClass", "SuperStruct", class_of(a, "AActor"))
        item = w.copy(w.item_kind(package), first)
        a.set(item, ITEM, "Class", w.blueprint_class(package))
        a.call("UPrimalItem::InitializeItem", item, 1, w.world)
        a.set(item, ITEM, "OwnerInventory", weak(a, bag))
        a.set(item, ITEM, "LastOwnerPlayer", weak(a, body))
        again = a.between_questions(item, shared)

        def ask(function, tier, left=0.0, more=()):
            again()
            for said in heard.values():
                said.clear()
            worn["left"] = left
            a.set(item, ITEM, "ItemQualityIndex", tier)
            for field, value in more:
                a.set(item, ITEM, field, value)
            a.call(function, item)

        def make():
            with rows.reading(MAKE, package, item, ITEM, marks=("bUseItemStats", "bCraftDontActuallyGiveItem"), unsaid=("CraftingCooldownInterval", "BlueprintTimeToCraft", "MinBlueprintTimeToCraft", "CraftingMinLevelRequirement", "SpoilingTime")):
                for tier in (0, 3):
                    ask(MAKE, tier)
                    given = heard["given"]
                    if len(set(given)) > 1:
                        raise Unanswered("handed over in unequal stacks")
                    rows.add(MAKE, package, [tier], [sum(heard["experience"]), float(len(given)), float(given[0] if given else 0), text_number("|".join(heard["stands"])), text_number("|".join(heard["along"])), text_number("|".join(heard["cost"]))])

        def mend():
            full = a.call("UPrimalItem::GetItemStatModifier", item, 2, returns="float")
            if not full and not a.call("UPrimalItem::UsesDurability", item) & 0xFF:
                return  # Nothing of it wears, so ARK's CanRepair never lets it be mended.
            with rows.reading(MEND, package, item, ITEM, marks=("bUseItemStats", "bOverrideRepairingRequirements", "bUseBPGetItemDurabilityPercentage"), unsaid=("EggDinoClassToSpawn", "DurabilityIncreaseMultiplier")):
                for tier, left in ((0, 0.0), (0, 0.625), (3, 0.25)):
                    ask(MEND, tier, left, (("ItemDurability", full * left),))
                    rows.add(MEND, package, [tier, left], [sum(heard["experience"]), text_number("|".join(heard["cost"]))])
        rows.part("FinishCraftingBlueprint", make)
        rows.part("FinishRepairing", mend)
    rows.each(everything, one)
