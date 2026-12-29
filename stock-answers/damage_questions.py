"""What a hit takes from a creature or a structure: ARK's own say of every kind of damage against each."""
import re
import struct

from ark_image import BASE, Unanswered
from content_questions import default_object, listed
from cooked import CONTENT, class_package
from ground import Ground
from nearby import Nearby
from place_questions import Body
from questions import Scripts, family
from target_questions import PLAYER_TEAM, SURVIVOR_PACKAGE, cast, wild_team
from world import DINO

HURT = "APrimalDinoCharacter::AdjustDamage"
STRUCK = "APrimalTargetableActor::AdjustDamage"
WHO_FROM = {"bIgnoreMultiplierIfWildDinoAttacker": "not_wild", "bIgnoreMultiplierIfTamedDinoAttacker": "not_tamed", "bOnlyUseMultiplierIfWildDinoAttacker": "only_wild",
            "bOnlyUseMultiplierIfTamedDinoAttacker": "only_tamed", "bOnlyUseMultiplierIfTamed": "if_tamed"}
# How a damage type, and whoever is hit, has its script change the damage.
SCRIPTS = [("UShooterDamageType::BPAdjustDamage", 2), ("APrimalCharacter::BPAdjustDamage", 1)]
SAID = ["type_script_given", "type_script_said", "own_script_given", "own_script_said"]
# Who hits whom: the attacker, whether it is tamed, and whether the creature hit is.
HITS = [("Player", 1, 0), ("Player", 1, 1), ("Rex", 0, 0), ("Rex", 0, 1), ("Rex", 1, 0), ("Rex", 1, 1), ("nobody", 0, 0)]
# Who strikes a structure, and whether they are in the tribe that owns it.
STRIKES = [("Player", 1), ("Player", 0), ("Rex", 0), ("nobody", 0)]


def settings_of(w, package, field):
    return class_package(w.cooked.defaults(package).get((field, 0), {"value": ""})["value"] or "")


def adjusters(w, package, settings):
    """The rows a class and its settings class cook."""
    own = w.cooked.defaults(package)
    lists = [own.get(("DamageTypeAdjusters", 0))]
    if settings:
        w.cooked.read([settings])
        lists += [w.cooked.defaults(settings).get((f"{which}DamageTypeAdjusters", 0)) for which in ("Base", "Extra")]
    out = []
    for listed in lists:
        for row in (listed or {"value": []})["value"]:
            kind = row.get("DamageTypeClass") or ""
            out.append((class_package(kind) or kind.split("'")[1] if "'" in kind else "", float(row.get("DamageMultiplier", 1.0)), [short for flag, short in WHO_FROM.items() if row.get(flag)]))
    return out


def class_named(reference):
    """A class a cooked file names: a Blueprint by its package, a C++ class by its name."""
    native = re.search(r"/Script/\w+\.(\w+)", reference or "")
    return class_package(reference or "") or (native[1] if native else "")


def line_of(w, package):
    """A class and its parents, down to the C++ ones."""
    return w.cooked.chain(package) + [kind[1:] for kind in w.blueprints.native_chain("A" + w.cooked.native(package))]


def kinds_of_damage(w):
    """Every damage type, with itself and its parents, whom it hurts more or less, and its marks:
    `script`, its own has a say; `no_friendly`, it spares its own tribe."""
    packages = sorted("/Game/" + p.relative_to(CONTENT).as_posix()[:-7] for p in CONTENT.rglob("DmgType*.uasset"))
    w.cooked.read(packages)
    out = {}
    for p in packages:
        if w.cooked.native(p):
            scalers = w.cooked.defaults(p).get(("TargetClassDamageScalers", 0), {"value": []})["value"]
            out[p] = (w.cooked.chain(p), [(class_named(s.get("TargetClass")), float(s.get("DamageScale", 1.0))) for s in scalers if s.get("TargetClass")],
                      tuple(mark for field, mark in (("bUseBPAdjustDamage", "script"), ("bNoFriendlyDamage", "no_friendly")) if w.cooked.defaults(p).get((field, 0), {"value": False})["value"]))
    return out


def told_apart(types, listed, line, marked=False):
    """One damage type of each group that these rows, and the types' own, tell apart; with `marked`, their marks too."""
    groups = {}
    for kind, (parents, scalers, marks) in types.items():
        groups.setdefault((tuple(row[0] in parents for row in listed), tuple(s for s in scalers if s[0] in line), marks if marked else ()), kind)
    return groups.values()


class Hit:
    """The damage event: plain damage of one type, and what is left of it."""

    def __init__(self, w, rows):
        a = w.ark
        self.w, self.rows, self.types = w, rows, kinds_of_damage(w)
        self.event, self.amount = a.alloc(a.layouts.size("FDamageEvent"), "FDamageEvent", keep=True), a.alloc(8, keep=True)
        self.scripts = Scripts(a, numbers=SCRIPTS)
        a.write(self.event, struct.pack("<Q", BASE + a.by_mangled["??_7FDamageEvent@@6B@"]))

    def with_type(self, kind):
        """Makes the damage type the next hits are of."""
        w, a = self.w, self.w.ark
        parents, scalers, marks = self.types[kind]
        self.rows.given(f"type {kind}", " ".join((",".join(parents), *(f"{of},{times!r}" for of, times in scalers), *marks)))
        cls = w.blueprint_class(kind)
        a.set(cls, "UClass", "ClassDefaultObject", w.thing("U" + w.cooked.native(kind), kind))
        a.set(self.event, "FDamageEvent", "DamageTypeClass", struct.pack("<Q", cls))

    def left(self, function, victim, attacker):
        a = self.w.ark
        a.write(self.amount, struct.pack("<f", 100.0))
        self.scripts.fresh()
        a.call(function, victim, self.amount, self.event, 0, attacker.who if attacker else 0)
        return a.f32(self.amount)

    def said(self):
        return [v for name, _ in SCRIPTS for v in self.scripts.number(name)]

    def describe(self, package, listed, line):
        self.rows.given(f"damage {package}", " ".join(",".join((kind, repr(times), *marks)) for kind, times, marks in listed))
        self.rows.given(f"class {package}", " ".join(line))


@family("hurt", HURT)
def hurt(w, rows):
    """What is left of 100 damage. A creature is asked about one damage type of each group its own rows, and the type's,
    tell apart. The rows themselves are given in the file: `damage <creature>`, `type <damage type>`, `class <creature>`.
    `always <creature>` is what multiplies every hit on it, and `script` there or at a type says that a script decides last."""
    a = w.ark
    rows.head(HURT, ["type", "attacker", "attacker_tamed", "tamed", "damage", "same_team", *SAID], ["damage"])
    ground = Ground(w)
    ground.lay((0.0, 0.0, -50000.0, 0.0, 0.0))
    nearby = Nearby(w)
    others, as_they_were = cast(w, ground, nearby, ["Player", "Rex"])
    wild_rex = a.get(others["Rex"].who, DINO, "TargetingTeam")
    hit = Hit(w, rows)

    def alone(a):
        """A search around the creature finds nobody: whoever strikes it stands far off, and it has no mate near."""
        a.write(a.arg(1), bytes(16))
        return 0

    a.answer("UVictoryCore::OverlappingActors", alone)

    def one(package):
        as_they_were()
        start = a.top
        settings = settings_of(w, package, "DinoSettingsClass")
        listed, line = adjusters(w, package, settings), line_of(w, package)
        hit.describe(package, listed, line)
        victim = Body(w, ground, DINO, package)
        # A script may take a share of the health it has.
        w.give_status(victim.who, package)
        always = [f"{field},{a.get(victim.who, DINO, field)!r}" for field in ("SinglePlayerIncomingDamageModifier", "ExtraReceiveDamageMultiplier")]
        rows.given(f"always {package}", " ".join(always + (["script"] if a.get(victim.who, DINO, "bUseBPAdjustDamage") else [])))
        if settings:
            a.set(victim.who, DINO, "MyDinoSettingsCDO", w.thing("UPrimalDinoSettings", settings))
        team = wild_team(w, victim.who)
        victim.put(0.0, 0.0, 0.0)
        scripted = a.get(victim.who, DINO, "bUseBPAdjustDamage")
        alone_with_it = a.between_questions(start, as_they_were)

        def hits(kind):
            """All of them where a row, the type or a script looks at who strikes whom; one where nothing does."""
            parents, _, marks = hit.types[kind]
            if "no_friendly" in marks or any(row[2] and row[0] in parents for row in listed):
                return HITS
            return [HITS[0], HITS[3]] if scripted or marks else HITS[:1]

        def of(kind):
            hit.with_type(kind)
            fresh = a.between_questions(start, as_they_were)
            for who, theirs, its in hits(kind):
                a.set(victim.who, DINO, "TargetingTeam", PLAYER_TEAM if its else team)
                attacker = others.get(who)
                if who == "Rex":
                    a.set(attacker.who, DINO, "TargetingTeam", PLAYER_TEAM + 1 if theirs else wild_rex)
                left = hit.left(HURT, victim.who, attacker)
                same = int(attacker is not None and a.get(attacker.who, attacker.kind, "TargetingTeam") == a.get(victim.who, DINO, "TargetingTeam"))
                rows.add(HURT, package, [kind, who, theirs, its, 100.0, same, *hit.said()], [left])
                fresh()

        for kind in told_apart(hit.types, listed, line):
            rows.part(kind, lambda: of(kind))
            alone_with_it()

    rows.each(w.creatures(), one)


@family("struck", STRUCK)
def struck(w, rows):
    """What is left of 100 damage to a structure a tribe owns, for every structure an item builds. The rows are given as
    for creatures."""
    a = w.ark
    rows.head(STRUCK, ["type", "attacker", "same_tribe", "damage", *SAID], ["damage"])
    ground = Ground(w)
    ground.lay((0.0, 0.0, -50000.0, 0.0, 0.0))
    others, as_they_were = cast(w, ground, Nearby(w), ["Player", "Rex"])
    wild_rex = a.get(others["Rex"].who, DINO, "TargetingTeam")
    hit = Hit(w, rows)
    # No part of the map is one where structures are kept out: what a server allows there is a setting.
    a.answer("AStructurePreventionZoneVolume::IsWithinAnyVolume", lambda a: 0)
    a.answer("AShooterGameMode::AreTribesAllied", lambda a: 0)

    def one(package):
        as_they_were()
        start = a.top
        settings = settings_of(w, package, "StructureSettingsClass")
        listed, line = adjusters(w, package, settings), line_of(w, package)
        hit.describe(package, listed, line)
        native = "A" + w.cooked.native(package)
        victim = w.thing(native, package)
        if native.startswith("APrimalStructureItemContainer") and a.get(victim, native, "bAdjustDamageAsPlayerWithEquipmenet"):
            raise Unanswered("it is struck as a survivor in armor is")
        a.set(victim, native, "Role", 3)
        scripted = a.get(victim, native, "bUseBPAdjustDamage")
        rows.given(f"always {package}", "script" if scripted else "")
        a.set(victim, native, "MyStructureSettingsCDO", w.thing("UPrimalStructureSettings", settings) if settings else 0)
        a.set(victim, native, "TargetingTeam", PLAYER_TEAM)
        a.set(victim, native, "RootComponent", others["Player"].capsule)
        alone_with_it = a.between_questions(start, as_they_were)

        def of(kind):
            hit.with_type(kind)
            fresh = a.between_questions(start, as_they_were)
            # Who strikes matters only to a script, and to a type that spares its own tribe.
            for who, same in STRIKES if scripted or hit.types[kind][2] else STRIKES[1:2]:
                attacker = others.get(who)
                if attacker:
                    a.set(attacker.who, attacker.kind, "TargetingTeam", PLAYER_TEAM if same else wild_rex if who == "Rex" else PLAYER_TEAM + 1)
                left = hit.left(STRUCK, victim, attacker)
                rows.add(STRUCK, package, [kind, who, same, 100.0, *hit.said()], [left])
                fresh()

        for kind in told_apart(hit.types, listed, line, marked=True):
            rows.part(kind, lambda: of(kind))
            alone_with_it()

    rows.each(w.structures(), one)


KIND = "UShooterDamageType"
TAKEN = {"creature": HURT, "raft": HURT, "survivor": "AShooterCharacter::AdjustDamage", "wall": STRUCK}
# Which bits of a damage type each of them tests: they share a word, so a read does not say.
EVERYONES = ("bNoFriendlyDamage", "bUseBPAdjustDamage")
KIND_MARKS = {HURT: (*EVERYONES, "bDestroyOnKill", "bIsTurretDamage", "bHasRiderIgnoreDamage"), TAKEN["survivor"]: (*EVERYONES, "bDestroyOnKill", "bRiderIgnoreDamage"), STRUCK: EVERYONES}
# The creature is tamed; ridden, or the survivor rides; what the server's `DinoTurretDamageMultiplier` is; how many seconds ago a blow of a type that needs a rest hurt it; it is of the striker's tribe.
STANDS = [(0, 0, 1.0, 1e6, 0), (1, 1, 1.0, 1e6, 0), (1, 0, 2.5, 1e6, 0), (0, 0, 2.5, 1e6, 0), (0, 0, 1.0, 0.25, 0), (1, 0, 1.0, 1e6, 1)]


@family("kinds_of_hit", *dict.fromkeys(TAKEN.values()))
def kinds_of_hit(w, rows):
    """What is left of 100 damage of each kind of the list: on a creature, a raft, a survivor who wears nothing and a wall,
    which are all that the kinds name to hurt more or less. The columns of `hurt` hold for the scripts."""
    a = w.ark
    for function in dict.fromkeys(TAKEN.values()):
        rows.head(function, ["victim", "tamed", "ridden", "turret_times", "since_last", "same_team", *SAID], ["damage"])
    ground = Ground(w)
    ground.lay((0.0, 0.0, -50000.0, 0.0, 0.0))
    others, _ = cast(w, ground, Nearby(w), ["Player", "Dodo"])
    striker = others["Player"].who
    a.answer("AStructurePreventionZoneVolume::IsWithinAnyVolume", lambda a: 0)
    a.answer("UVictoryCore::OverlappingActors", lambda a: a.write(a.arg(1), bytes(16)))

    def first(all_of, native):
        return next(p for p in all_of if w.cooked.native(p) == native)

    creatures, structures = listed("creature", "APrimalRaft"), [p for p in listed("structure", "APrimalStructure") if "Wall" in p]
    w.cooked.read(creatures + structures)
    victims = {}
    for name, native, package in (("creature", DINO, others["Dodo"].package), ("raft", "APrimalRaft", first(creatures, "PrimalRaft")), ("survivor", "AShooterCharacter", None), ("wall", "APrimalStructure", first(structures, "PrimalStructure"))):
        if name == "wall":
            who = w.thing(native, package)
            a.set(who, native, "RootComponent", others["Dodo"].capsule)
        elif name == "survivor":
            body = Body(w, ground, native, SURVIVOR_PACKAGE)
            who, package = body.who, SURVIVOR_PACKAGE
        else:
            body = Body(w, ground, native, package)
            who = body.who
            w.give_status(who, package)
        a.set(who, native, "Role", 3)
        settings = settings_of(w, package, "StructureSettingsClass" if name == "wall" else "DinoSettingsClass")
        if name != "survivor":
            what = "UPrimalStructureSettings" if name == "wall" else "UPrimalDinoSettings"
            a.set(who, native, "MyStructureSettingsCDO" if name == "wall" else "MyDinoSettingsCDO", w.thing(what, settings) if settings else 0)
        victims[name] = who, native, package
    scripts = Scripts(a, numbers=SCRIPTS)
    event, amount = a.alloc(a.layouts.size("FDamageEvent"), "FDamageEvent", keep=True), a.alloc(8, keep=True)
    a.write(event, struct.pack("<Q", BASE + a.by_mangled["??_7FDamageEvent@@6B@"]))
    a.set(striker, "AShooterCharacter", "TargetingTeam", PLAYER_TEAM)
    now = a.get(w.world, "UWorld", "TimeSeconds")

    def ask(package):
        kind = default_object(w, KIND, package)
        a.set(event, "FDamageEvent", "DamageTypeClass", a.get(kind, KIND, "Class"))
        again = a.between_questions(kind, a.keep(striker))
        for function in dict.fromkeys(TAKEN.values()):
            with rows.reading(function, package, kind, KIND, marks=KIND_MARKS[function]):
                for name, (who, native, victim) in victims.items():
                    if TAKEN[name] != function:
                        continue
                    for tamed, ridden, turret, since, same in STANDS:
                        if name in ("wall", "survivor") and turret != 1.0 or name == "wall" and (ridden or since < 1e6):
                            continue
                        again()
                        a.set(who, native, "TargetingTeam", PLAYER_TEAM if same else PLAYER_TEAM + 1 if tamed or name in ("wall", "survivor") else 0)
                        a.set(w.mode, "AShooterGameMode", "DinoTurretDamageMultiplier", turret)
                        if name != "wall":
                            a.set(who, native, "LastSpecialDamageTime", now - since)
                            a.set(who, native, "bIsRiding" if name == "survivor" else "bHasRider", ridden)
                        scripts.fresh()
                        a.write(amount, struct.pack("<f", 100.0))
                        a.call(function, who, amount, event, 0, striker)
                        rows.add(function, package, [victim, tamed, ridden, turret, since, same, *(v for n, _ in SCRIPTS for v in scripts.number(n))], [a.f32(amount)])

    kinds = listed("damage type", KIND, mods=True)
    w.cooked.read(kinds[::rows.some])
    rows.each(kinds, ask)
