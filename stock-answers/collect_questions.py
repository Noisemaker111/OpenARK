"""What a tamed creature takes from whom it kills: which kinds of damage leave the body alone and how near it has to be, asked of
the part of `APrimalCharacter::PlayDying` that decides it, and what goes into its own bag, asked of every creature."""
import struct

from ark_image import Unanswered
from content_questions import default_object, listed
from questions import family
from world import DINO, STATUS

DIES, TAKES = "APrimalCharacter::PlayDying", f"{DINO}::DinoKillerTransferItemsToInventory"
KIND, BAG, ITEM = "UShooterDamageType", "UPrimalInventoryComponent", "UPrimalItem"
# From where the killer is known to be a tamed creature, to where the body's own end goes on. What its stack holds there.
FROM, TO = 0x1404C6837, 0x1404C7110
VICTIM, EVENT, KILLER = 0xB10, 0xB20, 0xB28
# How far the middle of the killer is from the body, half its size each way, and how wide the body is.
GAPS = [(400.0, 50.0, 40.0), (600.0, 50.0, 40.0), (900.0, 50.0, 40.0), (900.0, 900.0, 40.0), (900.0, 50.0, 400.0)]
WEIGHT = 7
# Where in an item the part begins that a list on the screen knows it by.
LISTED_AT = 0x28
# What it carries already, the most it can, how many stacks it holds and may hold, and what each thing in the body's bag weighs.
LOADS = [(0.0, 100.0, 0, 50, (10.0, 5.0, 20.0, 30.0)), (45.0, 100.0, 0, 50, (10.0, 5.0, 2.0)), (50.0, 100.0, 0, 50, (1.0,)), (0.0, 1000.0, 50, 50, (1.0, 1.0)),
         (0.0, 1000.0, 49, 50, (1.0, 1.0, 1.0)), (10.0, 100.0, 0, 50, (60.0, 4.0, 40.0)), (0.0, 20.0, 0, 50, ())]


@family("left_with_body", DIES)
def left_with_body(w, rows):
    a = w.ark
    rows.head(DIES, ["gap", "half", "wide", "carries"], ["takes"])
    victim, killer = w.made(DINO, {}), w.made(DINO, {})
    capsule, bag = w.made("UCapsuleComponent", {}), w.made(BAG, {})
    a.set(victim, DINO, "CapsuleComponent", capsule)
    a.set(victim, DINO, "RootComponent", capsule)
    a.set(victim, DINO, "MyInventoryComponent", bag)
    a.set(killer, DINO, "RootComponent", w.made("USceneComponent", {}))
    place = a.layouts.field("USceneComponent", "ComponentToWorld")[0]
    a.write(capsule + place, struct.pack("<12f", 0, 0, 0, 1, 0, 0, 0, 0, 1, 1, 1, 0))
    event = a.alloc(a.layouts.size("FDamageEvent"), "FDamageEvent")
    now, took = {}, []

    def bounds(a):
        a.write(a.arg(2), struct.pack("<3f", now["gap"], 0.0, 0.0))
        a.write(a.arg(3), struct.pack("<3f", now["half"], 0.0, 0.0))

    a.answer("AActor::GetActorBounds", bounds)
    a.answer(TAKES, lambda a: took.append(1))
    killers = a.get(killer, DINO, "RootComponent")

    def ask(package):
        kind = default_object(w, KIND, package)
        a.set(event, "FDamageEvent", "DamageTypeClass", a.get(kind, KIND, "Class"))
        with rows.reading(DIES, package, kind, KIND, marks=("bPreventDinoKillVictimItemCollection",)):
            for gap, half, wide in GAPS:
                for stacks in (2, 0):
                    took.clear()
                    now.update(gap=gap, half=half)
                    a.set(capsule, "UCapsuleComponent", "CapsuleRadius", wide)
                    a.write(killers + place, struct.pack("<12f", 0, 0, 0, 1, gap, 0, 0, 0, 1, 1, 1, 0))
                    a.set(bag, BAG, "InventoryItems", struct.pack("<Qii", 0, stacks, stacks))
                    a.stretch(DIES, FROM, TO, {VICTIM: victim, EVENT: event, KILLER: killer})
                    rows.add(DIES, package, [gap, half, wide, stacks], [float(len(took))])

    kinds = listed("damage type", KIND, mods=True)
    w.cooked.read(kinds[::rows.some])
    rows.each(kinds, ask)


@family("collected", TAKES)
def collected(w, rows):
    """Which of the body's things it takes, as bits from the first on, and what it carries then."""
    a = w.ark
    rows.head(TAKES, ["carries", "most", "stacks", "most_stacks", "weights"], ["taken", "carries"])
    now = {}

    def handed(a):
        """Everything in the bag that is no engram, in its order: what a list for the player's screen is asked for with 0x20000."""
        if a.arg(2) & 0xFFFFFFFF != 0x20000:
            raise Unanswered(f"it asks the bag for {a.arg(2):#x}")
        inside = a.alloc(8 * max(len(now["left"]), 1), note="what the bag lists")
        a.write(inside, b"".join(struct.pack("<Q", item + LISTED_AT) for item in now["left"]) or bytes(8))
        a.write(a.arg(1), struct.pack("<Qii", inside, len(now["left"]), len(now["left"])))

    def gone(a):
        item = next(i for i in now["left"] if i + a.layouts.field(ITEM, "ItemID")[0] == a.arg(1))
        now["left"].remove(item)
        now["last"] = item
        return 1

    def comes(a):
        now["taken"].append(now["last"])
        status = now["status"]
        a.set(status, STATUS, "CurrentStatusValues", a.get(status, STATUS, "CurrentStatusValues", WEIGHT) + now["weighs"][now["last"]], WEIGHT)
        return now["last"]

    a.answer(f"{BAG}::GetDataListEntries", handed)
    a.answer(f"{ITEM}::GetItemWeight", lambda a: now["weighs"][a.arg(0)])
    a.answer(f"{ITEM}::GetItemNetInfo", lambda a: a.arg(1))
    a.answer("FItemNetInfo::~FItemNetInfo", lambda a: None)
    a.answer(f"{BAG}::RemoveItem", gone)
    a.answer(f"{BAG}::AddItem", comes)

    def ask(package):
        dino = default_object(w, DINO, package)
        status, own, theirs = w.made(STATUS, {}), w.made(BAG, {}), w.made(BAG, {})
        a.set(dino, DINO, "MyCharacterStatusComponent", status)
        a.set(dino, DINO, "MyInventoryComponent", own)
        with rows.reading(TAKES, package, dino, DINO, marks=("bCollectVictimItems",)):
            for carries, most, stacks, room, weights in LOADS:
                items = [w.made(ITEM, {}) for _ in weights]
                now.update(left=list(items), taken=[], weighs=dict(zip(items, weights)), status=status)
                a.set(status, STATUS, "CurrentStatusValues", carries, WEIGHT)
                a.set(status, STATUS, "AdditionalStatusValues", 0.0, WEIGHT)
                a.set(status, STATUS, "MaxStatusValues", most, WEIGHT)
                a.set(own, BAG, "MaxInventoryItems", room)
                a.set(own, BAG, "InventoryItems", struct.pack("<Qii", 0, stacks, stacks))
                a.call(TAKES, dino, theirs)
                rows.add(TAKES, package, [carries, most, stacks, room, ",".join(map(repr, weights)) or "-"],
                         [float(sum(1 << items.index(i) for i in now["taken"])), a.get(status, STATUS, "CurrentStatusValues", WEIGHT)])

    kinds = listed("creature", None, mods=True)
    w.cooked.read(kinds[::rows.some])
    rows.each(kinds, ask)
