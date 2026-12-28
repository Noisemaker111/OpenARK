"""Who may have a buff, what a second one does, and what one gives back as it ends, asked of ARK's own functions for every buff
of `ark-server-list/content.tsv`."""
import struct

from buff_questions import BODY, CREATURE, SHARED, STATUS, buffs_listed, scripts_told, stands, wearers
from content_questions import default_object, name_number
from cooked import class_package
from engine_calls import construct, name_bytes, weak
from item_use_questions import PLAYER
from questions import family

GIVEN = "APrimalBuff::AddBuff"
GIVES = ["got", "asks", "asks_worn", "activated", "again", "since", "stands_down", "drops", "stops_attack"]
GIVEN_BY = {"bForceAlwaysAllowBuff", "bPreventOnWildDino", "bPreventOnDino", "bPreventOnPlayer", "bPreventOnBigDino", "bPreventOnBossDino", "bPreventOnRobotDino", "bIsDisease", "bUseBPCustomAllowAddBuff",
            "bRequireController", "bForceAllowAddingWithoutController", "bAddResetsBuffTime", "bAddReactivates", "bReactivateWithNewDamageCauser", "bPreventInstigatorAttack",
            "bPreventDinoRiding", "bUseBPActivated", "bUsesInstigator", "bAddExtendBuffTime"}
# Told by other questions, or decided by who gave it, whom these do not have.
NOT_GIVEN = ("bUseBPInformDamageCauserOfBuffAdded", "Children", "OwnedComponents", "CharacterStatusValueModifiers", "bIsBuffPersistent")
# How a survivor or a creature stands to it: `again` has one like it on already, `full` as many as may be.
WHO = {"survivor": {}, "unmanned": {}, "again": {}, "riding": {}, "wild": {}, "tame": {}, "big": {"bIsBigDino": 1}, "boss": {"bIsBossDino": 1}, "robot": {"bIsRobot": 1}}

ENDED = "APrimalBuff::Deactivate"
ENDS = ["stays", "air", "water", "food", "cold", "heat", "harm", "pace", "push", "turn", "grip", "no_jump", "next", "asks_next", "told", "tells", "wades", "worn"]
ENDED_BY = {"bReplicates", "bPreventJump", "bModifyMaxSpeed", "bModifyMaxAcceleration", "bModifyRotationRate", "bModifyFriction", "bUseBPOverrideBuffToGiveOnDeactivation", "bUseBPDeactivated", "bEnableUnderwaterWalking"}
# The most of a value is told by another question; the rest changes nothing on a server.
NOT_ENDED = ("DeactivatedSound", "bDeactivatedSoundOnlyLocal", "MaxStatScalers", "bApplyStatModifierToPlayers", "bApplyStatModifierToDinos", "AOEBuffRange", "CharacterAOEBuffDamage", "CharacterAOEBuffResistance",
             "bUseBPOnInstigatorCapsuleComponentHit", "bListenForInput", "bUseBPDinoRefreshColorization", "DinoColorizationInterpSpeed", "Children", "OwnedComponents")
PACES = ("ExtraMaxSpeedModifier", "ExtraMaxAccelerationModifier", "ExtraRotationRateModifier", "ExtraFrictionModifier")

HIDDEN = "APrimalBuff::HideBuffFromHUD_Implementation"


def wear(a, who, buffs):
    """Leaves `who` with these buffs on and no others."""
    worn = a.alloc(8 * len(buffs) + 8, note="what is worn")
    a.write(worn, struct.pack(f"<{len(buffs)}Q", *buffs) + bytes(8))
    a.set(who, "APrimalCharacter", "Buffs", struct.pack("<Qii", worn, len(buffs), len(buffs) + 1))


@family("buff_gives", GIVEN)
def buff_gives(w, rows):
    """Who gets a buff, and what becomes of one they already have. Its scripts allow it and do nothing: only whether they are asked
    is compared."""
    a = w.ark
    rows.head(GIVEN, ["who", "worn", "tag"], GIVES)
    a.set_global("GWorldIsSaveGame", b"\0")
    body, beast, _, moves, _ = wearers(w)
    player = construct(a, PLAYER)
    a.set(player, PLAYER, "Pawn", body)
    a.set(beast, CREATURE, "CurrentAttackIndex", 0)
    now = {}
    told = scripts_told(w, now)
    allowed = told("BPCustomAllowAddBuff")
    a.answer("APrimalBuff::BPCustomAllowAddBuff", lambda a: allowed(a) or 1)
    for name in ("BPActivated", "BPReactivateWithDamageCauser", "BPResetBuffStart", "BPPreventAddingOtherBuff"):
        a.answer(f"APrimalBuff::{name}", told(name))
    a.answer("?SpawnActor@UWorld@@QEAAPEAVAActor@@PEAVUClass@@PEBVFVector@@PEBVFRotator@@AEBUFActorSpawnParameters@@@Z", lambda a: now["new"])
    a.answer("AActor::FinishSpawning", lambda a: None)
    a.answer("AActor::SetOwner", lambda a: None)
    a.answer("?InternalSetTimer@FTimerManager@@AEAAXAEBVFTimerUnifiedDelegate@@M_NM1@Z", lambda a: None)
    a.answer("APrimalBuff::NetResetBuffStart", lambda a: None)
    a.answer("AShooterCharacter::ClearCarryingDino", lambda a: now.__setitem__("drops", 1))
    a.answer("APrimalDinoCharacter::ClearRider", lambda a: now.__setitem__("stands_down", 1))
    a.answer("APrimalDinoCharacter::CancelCurrentAttack", lambda a: now.__setitem__("stops_attack", 1))
    shared = a.keep(body)
    natives = dict(buffs_listed())
    w.cooked.read(list(natives))

    def one(package):
        values = w.cooked.defaults(package)
        value = lambda name, other: values.get((name, 0), {"value": other})["value"]
        kind = natives[package]
        own = default_object(w, kind, package)
        new = w.thing(kind, package)
        most = min(int(value("AddBuffMaxNumStacks", 0)), 6)
        had = [w.thing(kind, package) for _ in range(max(most, 1))]
        for buff in (new, *had):
            stands(a, buff)
        tag = value("CustomTag", "None") or "None"
        again = a.between_questions(own, shared)

        def ask(who, worn, barred="-"):
            again()
            now.clear()
            now.update(new=new, BPCustomAllowAddBuff=0, BPPreventAddingOtherBuff=0, BPActivated=0, BPReactivateWithDamageCauser=0, drops=0, stands_down=0, stops_attack=0)
            to, of = (body, BODY) if who in ("survivor", "unmanned", "again", "riding") else (beast, CREATURE)
            a.set(body, BODY, "Controller", 0 if who == "unmanned" else player)
            a.set(beast, CREATURE, "Controller", player)
            a.set(beast, CREATURE, "TargetingTeam", 0 if who == "wild" else 1000000001)
            for flag, on in WHO.get(who, {}).items():
                a.set(beast, CREATURE, flag, on)
            if who == "riding":
                a.set(body, BODY, "RidingDino", weak(a, beast))
            if who.startswith("/"):
                a.set(beast, CREATURE, "Class", w.blueprint_class(who))
            if barred != "-":
                names = a.alloc(16, note="what tags are barred")
                a.write(names, name_bytes(a, barred) + bytes(8))
                a.set(to, "APrimalCharacter", "PreventBuffClassesWithTag", struct.pack("<Qii", names, 1, 1))
            for buff in had[:worn]:
                for field in ("Owner", "Instigator"):
                    a.set(buff, "AActor", field, to)
                a.set(buff, kind, "BuffStartTime", 900.0)
            wear(a, to, had[:worn])
            got = a.call(GIVEN, own, to, 0)
            got = 1 if got == new else 2 if got in had else 0
            since = a.get(had[0], kind, "BuffStartTime") if worn else 0.0
            rows.add(GIVEN, package, [who, worn, barred], [float(v) for v in (got, now["BPCustomAllowAddBuff"], now["BPPreventAddingOtherBuff"], now["BPActivated"], now["BPReactivateWithDamageCauser"], since, now["stands_down"], now["drops"], now["stops_attack"])])

        with rows.reading(GIVEN, package, own, kind, marks=GIVEN_BY, unsaid=NOT_GIVEN), rows.reading(GIVEN, package, new, kind, marks=GIVEN_BY, unsaid=NOT_GIVEN):
            for who in WHO:
                rows.part(who, lambda: ask(who, int(who == "again")))
            if most > 1:
                for worn in (most - 1, most):
                    rows.part("again", lambda: ask("again", worn))
            if tag != "None":
                rows.part("barred", lambda: ask("survivor", 0, tag))
            for cls in dict.fromkeys(class_package(c) for name in ("BuffRequiresOwnerClass", "BuffPreventsOwnerClass") for c in value(name, [])):
                if cls and "Dino" in w.cooked.native(cls):
                    rows.part(cls, lambda: ask(cls, 0))
    everything = {class_package(c) for p in natives for name in ("BuffRequiresOwnerClass", "BuffPreventsOwnerClass") for c in w.cooked.defaults(p).get((name, 0), {"value": []})["value"]}
    w.cooked.read(sorted(everything - {""}))
    rows.each(list(natives), one)


@family("buff_ends", ENDED)
def buff_ends(w, rows):
    """What a buff takes back and hands on as it ends, and how long it still lies there. It lent nothing before, so what it gives
    back is seen by itself."""
    a = w.ark
    rows.head(ENDED, ["who"], ENDS)
    a.set_global("GWorldIsSaveGame", b"\0")
    body, beast, parts, _, _ = wearers(w)
    now = {}
    told = scripts_told(w, now)
    a.answer("APrimalBuff::BPDeactivated", told("BPDeactivated"))
    names_next = told("BPOverrideBuffToGiveOnDeactivation")
    # It gives its class back in memory of the caller: here it names none.
    a.answer("APrimalBuff::BPOverrideBuffToGiveOnDeactivation", lambda a: names_next(a) or a.write(a.arg(1), bytes(8)) or a.arg(1))
    a.answer("APrimalBuff::NetDeactivate", lambda a: now.__setitem__("tells", 1))
    a.answer("APrimalEmitterSpawnable::Deactivate", lambda a: None)
    a.answer("AActor::SetLifeSpan", lambda a: now.__setitem__("stays", a.farg(1)))
    a.answer("APrimalBuff::StaticAddBuff", lambda a: now.__setitem__("next", name_number(a.class_names[a.arg(0)])) or 0)
    a.answer("UPrimalCharacterStatusComponent::RescaleMaxStat", lambda a: None)
    a.answer("APrimalCharacter::SetUnderwaterWalkingEnabled", lambda a: now.__setitem__("wades", 1 - (a.arg(1) & 0xFF)))
    a.answer("AActor::Destroy", lambda a: now.__setitem__("stays", 0.0) or 1)
    shared = a.keep(body)
    natives = dict(buffs_listed())
    w.cooked.read(list(natives))

    def one(package):
        kind = natives[package]
        gives = class_package(w.cooked.defaults(package).get(("BuffToGiveOnDeactivation", 0), {"value": ""})["value"] or "")
        w.cooked.read([gives])
        buff = w.thing(kind, package)
        stands(a, buff)
        again = a.between_questions(buff, shared)

        def ask(who):
            again()
            now.clear()
            now.update(stays=-1.0, next=0.0, BPDeactivated=0, BPOverrideBuffToGiveOnDeactivation=0, tells=0, wades=0)
            to = beast if who == "creature" else body
            status = parts[to]
            for field in ("Owner", "Instigator"):
                a.set(buff, "AActor", field, to)
            wear(a, to, [buff])
            a.set(status, STATUS, "bPreventJump", 1)
            for pace in PACES:
                a.set(to, "APrimalCharacter", pace, 0.5)
            before = {name: a.get(status, STATUS, name) for name in SHARED}
            a.call(ENDED, buff)
            get = lambda name: a.get(status, STATUS, name)
            count = struct.unpack("<Qii", a.read(to + a.layouts.field("APrimalCharacter", "Buffs")[0], 16))[1]
            out = [now["stays"], *(get(name) / before[name] for name in SHARED), get("DefaultHypothermicInsulation"), get("DefaultHyperthermicInsulation"), a.get(to, BODY, "BuffExtraDamageMultiplier") if to == body else 1.0,
                   *(a.get(to, "APrimalCharacter", pace) for pace in PACES), get("bPreventJump"), now["next"], now["BPOverrideBuffToGiveOnDeactivation"], now["BPDeactivated"], now["tells"], now["wades"], count]
            rows.add(ENDED, package, [who], [float(v) for v in out])

        with rows.reading(ENDED, package, buff, kind, marks=ENDED_BY, unsaid=NOT_ENDED):
            for who in ("survivor", "creature"):
                rows.part(who, lambda: ask(who))
    rows.each(list(natives), one)


@family("buff_hides", HIDDEN)
def buff_hides(w, rows):
    a = w.ark
    rows.head(HIDDEN, ["asked"], ["hides"])
    natives = dict(buffs_listed())

    def one(package):
        obj = default_object(w, natives[package], package)
        with rows.reading(HIDDEN, package, obj, natives[package], marks=("bHideBuffFromHUD",)):
            hides = a.call(HIDDEN, obj) & 0xFF
        rows.add(HIDDEN, package, ["now"], [float(hides)])
    w.cooked.read(list(natives))
    rows.each(list(natives), one)
