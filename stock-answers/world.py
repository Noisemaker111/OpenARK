"""One world for ARK's functions to run in: the game mode, the game's data and creatures, survivors and items, each made
by its own C++ constructor and given its cooked values."""
import re
import struct

from ark_image import BASE, Ark, Unanswered
from blueprints import Blueprints
from cooked import CONTENT, Cooked, apply, asset, class_package, package_file, put
from engine_calls import class_of, construct, engine_settings, has_interfaces, register

STATUS = "UPrimalCharacterStatusComponent"
DINO = "APrimalDinoCharacter"
GAME_DATA = "/Game/PrimalEarth/CoreBlueprints/PrimalGameData_BP"
# A tamed creature's team is a tribe's or a survivor's own, which start here.
TRIBE_TEAM = 50000 + 1234567

STAT_NAMES = ["Health", "Stamina", "Torpidity", "Oxygen", "Food", "Water", "Temperature", "Weight", "MeleeDamageMultiplier", "SpeedMultiplier", "TemperatureFortitude", "CraftingSpeedMultiplier"]


def make_level(a, world, *, zero=True):
    level = a.alloc(a.layouts.size("ULevel"), "ULevel", zero=zero)
    a.set(level, "ULevel", "OwningWorld", world)
    a.set(level, "ULevel", "ObjectFlags", 0)
    a.set(level, "ULevel", "Outer", world)
    a.set_global("GWorld", struct.pack("<Q", world))
    return level


def set_world_time(a, world):
    """The shared offline world is a thousand seconds old, ticking 30 times a second."""
    for field, value in (("TimeSeconds", 1000.0), ("DeltaTimeSeconds", 1 / 30)):
        a.set(world, "UWorld", field, value)
    a.set(world, "UWorld", "FrameCounter", 30000)
    a.set_global("GFrameCounter", struct.pack("<Q", 30000))


def first_actor(a, level, settings):
    first = a.alloc(8, note="the actors of the level")
    a.write(first, struct.pack("<Q", settings))
    a.set(level, "ULevel", "Actors", struct.pack("<Qii", first, 1, 1))


def make_timers(a, world):
    timers = a.alloc(a.layouts.size("FTimerManager"), "FTimerManager")
    a.call("??0FTimerManager@@QEAA@XZ", timers)
    a.set(world, "UWorld", "TimerManager", timers)
    # UWorld constructs the embedded manager on zeroed UObject storage.
    # Its two sets need the constructor's free lists before the first actor tick.
    delays = world + a.layouts.field("UWorld", "LatentActionManager")[0]
    a.write(delays, bytes(a.layouts.size("FLatentActionManager")))
    a.call("??0FLatentActionManager@@QEAA@XZ", delays)
    return timers


class World:
    def __init__(self):
        a = self.ark = Ark()
        self.map_name = "TheIsland"
        self.cooked, self.linked, self.tagged = Cooked(), set(), set()
        a.blueprint_class = self.blueprint_class
        self.blueprints = Blueprints(self)
        self.cooked.read([GAME_DATA])
        self.data = construct(a, "UPrimalGameData")
        apply(a, self.data, "UPrimalGameData", self.cooked.defaults(GAME_DATA))
        shared = a.alloc(a.layouts.size("UPrimalGlobals"), "UPrimalGlobals")
        a.set(shared, "UPrimalGlobals", "PrimalGameData", self.data)
        a.set(shared, "UPrimalGlobals", "PrimalGameDataOverride", 0)
        engine = a.alloc(a.layouts.size("UEngine"), "UEngine", zero=False)
        a.set(engine, "UEngine", "GameSingleton", shared)
        # A dedicated server shows no game and plays no sound.
        a.write(engine, struct.pack("<Q", BASE + a.by_mangled["??_7UShooterEngine@@6BUObject@@@"]))
        a.set(engine, "UEngine", "AudioDevice", 0)
        a.set(engine, "UEngine", "bUseSound", 0)
        a.set(engine, "UEngine", "ActiveMatinee", bytes(8))
        a.set(engine, "UEngine", "GameViewport", 0)
        a.set(engine, "UEngine", "DefaultDiffuseTexture", asset(a, "Texture2D'/Engine/EngineResources/DefaultTexture.DefaultTexture'"))
        a.set_global("GEngine", struct.pack("<Q", engine))
        # What a player chose on their own screen: a server has what the constructor leaves.
        a.set(engine, "UEngine", "GameUserSettings", construct(a, "UShooterGameUserSettings"))
        # A server nobody changed a setting of: the numbers the game mode's own constructor sets.
        self.mode = construct(a, "AShooterGameMode")
        # Nor is there a line in its settings files, so whoever asks for one keeps what they had.
        a.set_global("GConfig", struct.pack("<Q", a.alloc(8, note="the settings files")))
        a.set_global("GGameUserSettingsIni", bytes(16))
        for kind in ("Float", "Int", "Bool", "String", "Array"):
            a.answer(f"FConfigCacheIni::Get{kind}", lambda a: 0)
        a.set_global("GIsOfficialServer", b"\0")
        a.set_global("GIsGarbageCollecting", b"\0")
        a.set_global("GIsUnloadingWorld", b"\0")
        a.set_global("GUpdateStencilInfo", b"\0")
        a.make_new, a.is_actor = self.new, self.is_actor
        self._cdo_building = set()
        a.answer("UClass::GetDefaultObject", self._default_object)
        a.set_global("Internal::GObjInitialized", b"\1")
        a.set_global("ObjectRestoreAfterInitProps", bytes(8))
        a.set_global("`IPlatformFeaturesModule::Get'::`2'::StaticModule", bytes(8))
        a.set_global("`IPlatformFeaturesModule::GetSaveGameSystem'::`2'::`local static guard'", bytes(8))
        a.answer("FGenericSaveGameSystem::DoesSaveGameExist", lambda a: 0)
        a.answer("FGenericSaveGameSystem::LoadGame", lambda a: 0)
        a.answer("FGenericSaveGameSystem::SaveGame", lambda a: 0)
        a.set_global("GuidAnnotation", bytes(0xc0))
        transient = a.alloc(a.layouts.size("UPackage"), "UPackage", note="Transient")
        a.set(transient, "UObject", "Class", class_of(a, "UPackage"))
        a.set_global("GObjTransientPkg", struct.pack("<Q", transient))
        a.set_global("GUObjectAllocator", bytes(a.layouts.size("FUObjectAllocator")))
        # Minimal Slate singletons so UUserWidget::RemoveFromViewport / AddToViewport don't dereference null globals.
        slate_ref = a.alloc(24, note="slate shared ref controller")
        a.write(slate_ref, struct.pack("<iiQQ", 1, 1, 0, 0))
        null_widget = a.alloc(max(a.layouts.size("SNullWidget") if a.layouts.known("SNullWidget") else 0x200, 0x200), note="SNullWidget")
        a.set_global("SNullWidget::NullWidget", struct.pack("<QQ", null_widget, slate_ref))
        slate_app = a.alloc(max(a.layouts.size("FSlateApplication") if a.layouts.known("FSlateApplication") else 0x600, 0x600), note="FSlateApplication")
        a.set_global("FSlateApplication::CurrentApplication", struct.pack("<QQ", slate_app, slate_ref))
        # UObject::execLet assigns through None into a static zero-initialized scratch buffer
        # (`lea rax, [rip+disp32]`), only zeroing its first 16 bytes; zero the whole buffer
        # so struct copy ops (FSlateBrush, FSlateColor, FProgressBarStyle) never read unfilled .bss.
        let_rva, let_size, *_ = a.by_name["UObject::execLet"][0]
        let_code = a.read(BASE + let_rva, let_size)
        let_pos = let_code.rfind(b"\x48\x8d\x05")
        if let_pos >= 0:
            a.write(BASE + let_rva + let_pos + 7 + struct.unpack_from("<i", let_code, let_pos + 3)[0], bytes(1024))
        # What the game mode's start reads when no settings line names another.
        a.set_global("APrimalStructure::MaxStructuresToProcess", struct.pack("<i", 5000))
        # As the engine hands out memory for one, all zeros, and what a map's start sets set below. Nothing solid is in it.
        self.world = a.alloc(a.layouts.size("UWorld"), "UWorld")
        a.set(self.world, "UWorld", "AuthorityGameMode", self.mode)
        a.write(self.world, struct.pack("<Q", BASE + a.by_mangled["??_7UWorld@@6BUObject@@@"]))
        # The part of the map every actor is in.
        self.level = make_level(a, self.world)
        # The switch translators test a build with, off unless the server is started with it.
        a.set_global("GTestLocalization", b"\0\0\0\0")
        # What translates is there before anybody asks, and has nothing to do: the server speaks English.
        a.set(a.call("FTextLocalizationManager::Get"), "FTextLocalizationManager", "bIsEnglish", 1)
        self.state = construct(a, "AShooterGameState")
        a.set(self.world, "UWorld", "GameState", self.state)
        a.set(self.world, "UWorld", "Class", class_of(a, "UWorld"))
        register(a, self.world)
        # Nobody is connected, so there is nobody to tell what a script tells the players.
        a.set(self.world, "UWorld", "NetDriver", 0)
        self.engine = engine
        self.viewport = construct(a, "UShooterGameViewportClient")
        a.set(self.viewport, "UGameViewportClient", "World", self.world)
        set_world_time(a, self.world)
        a.set(self.world, "UWorld", "ParameterCollectionInstances", bytes(16))
        for field, value in (("Outer", 0), ("ObjectFlags", 0), ("bIsRunningConstructionScript", 0), ("bStartup", 0), ("OnActorSpawned", bytes(a.layouts.field("UWorld", "OnActorSpawned")[1]))):
            a.set(self.world, "UWorld", field, value)
        # The game around the map, before a day has begun in it.
        a.set(self.world, "UWorld", "OwningGameInstance", construct(a, "UShooterGameInstance"))
        a.set(self.world, "UWorld", "PersistentLevel", self.level)
        a.set(self.world, "UWorld", "CurrentLevel", self.level)
        a.set(self.world, "UWorld", "WorldType", 1)  # a game's
        # The trees everything is looked up in by where it stands, empty.
        for field, of in (("InternalPrimitiveOctree", "UPrimitiveComponent *,FInternalPrimitiveOctreeSemantics"), ("InternalActorComponentOctree", "UActorComponent *,FInternalActorCompOctreeSemantics")):
            self._tree(field, 0, of)
        for k in range(19):
            self._tree("InternalSpecializedPrimitiveOctree", k, "UPrimitiveComponent *,FInternalPrimitiveOctreeSemantics")
        # What waits: timers and the scripts' own delays, none so far.
        make_timers(a, self.world)
        # The settings a map starts from. A map's own changes to them are not in any class.
        self.settings = construct(a, "APrimalWorldSettings")
        # A level's first actor is its settings.
        first_actor(a, self.level, self.settings)
        # What the server tells players the time is: its own.
        a.set(self.state, "AShooterGameState", "NetworkTime", 1000.0)
        for name in ("UWorld::GetWorldSettings", "AActor::GetWorldSettings"):
            a.answer(name, lambda a: self.settings)
        for name in ("AActor::ForceNetUpdate", "UPrimalCharacterStatusComponent::NetSyncMaxStatusValues", "UPrimalCharacterStatusComponent::ServerSyncReplicatedValues"):
            a.answer(name, lambda a: None)
        a.answer("AActor::ForceReplicateNow", self._replicated)
        a.answer("StaticLoadObject", self._load)
        # What is shown to a player belongs to the one world there is.
        a.answer("UUserWidget::GetWorld", lambda a: self.world)
        engine_settings(a)
        # Nobody plays at the server itself.
        a.answer_all("UEngine::GetFirstGamePlayer", lambda m: lambda a: 0)
        a.answer("UShooterGameViewportClient::GetGameWorld", lambda a: self.world)
        a.answer("AActor::GetWorld", lambda a: self.world)
        a.answer("UEngine::GetWorldFromContextObject", lambda a: self.world)
        a.answer("UVictoryCore::RandInt", lambda a: a.rolls.pop(0))
        a.answer("UObjectBaseUtility::GetName", self._name)
        # An item's number in the world decides nothing about it.
        a.answer("UPrimalItem::GenerateItemID", lambda a: None)

    def _replicated(self, a):
        """`ForceReplicateNow`: who is connected is told at once. Nobody is, so all that stays is when."""
        this = a.arg(0)
        if a.get(this, "AActor", "bReplicates"):
            a.set(this, "AActor", "LastActorForceReplicationTime", 1000.0)

    def _load(self, a):
        """`StaticLoadObject(Class, Outer, Name, …)` of a Blueprint or its class by path. A server has its files, so one that is not on
        this machine is an error, not nothing."""
        wanted, path = a.class_names[a.arg(0)], a.wide(a.arg(2))
        path = re.sub(r"^\w+'|'$", "", path)
        if not path:
            return 0
        package, _, name = path.partition(".")
        if wanted not in ("UBlueprint", "UClass", "UBlueprintGeneratedClass") or not package.startswith("/Game/") or not package_file(package).exists():
            raise Unanswered(f"{path} is loaded by name")
        whole = package.rsplit("/", 1)[-1]
        if wanted != "UBlueprint":
            return self.blueprint_class(package) if name.lower() == f"{whole}_C".lower() else 0
        if name and name.lower() != whole.lower():
            return 0
        made = a.alloc(a.layouts.size("UBlueprint"), "UBlueprint", note=f"the Blueprint {package}", zero=False)
        a.set(made, "UBlueprint", "Class", class_of(a, "UBlueprint"))
        a.set(made, "UBlueprint", "ObjectFlags", 0)
        a.set(made, "UBlueprint", "GeneratedClass", self.blueprint_class(package))
        return made

    def _tree(self, field, k, of):
        a = self.ark
        tree = a.alloc(a.layouts.size(f"TOctree<{of}>"), f"TOctree<{of}>")
        middle = a.alloc(12, note="the middle of the world")
        a.write(middle, bytes(12))
        a.call(f"TOctree<{of}>::TOctree<{of}>", tree, middle, 2097152.0)
        a.write(self.world + a.layouts.field("UWorld", field)[0] + 8 * k, struct.pack("<Q", tree))

    def _name(self, a):
        """`GetName(Answer)`: the map's for the world, which some items look different on; a thing's begins with its class's."""
        obj = a.arg(0)
        if obj in a.class_names:
            name = a.class_names[obj]
            return self._text(a, name.rsplit("/", 1)[-1] + "_C" if "/" in name else name[1:])
        cls = a.class_names.get(a.u64(obj + 0x10), "") if obj != self.world else ""
        text = self.map_name if obj == self.world else cls.rsplit("/", 1)[-1] + ("_C_1" if cls.startswith("/Game/") else "_1")
        return self._text(a, text)

    def _text(self, a, text):
        chars = a.alloc(2 * len(text) + 2, note="text")
        a.write(chars, text.encode("utf-16-le") + b"\0\0")
        a.write(a.arg(1), struct.pack("<Qii", chars, len(text) + 1, len(text) + 1))
        return a.arg(1)

    def creatures(self):
        """Every creature Blueprint in the content with a status component of its own."""
        if not hasattr(self, "_creatures"):
            packages = sorted("/Game/" + p.relative_to(CONTENT).as_posix()[:-7] for p in CONTENT.rglob("*_Character_BP*.uasset"))
            self.cooked.read(packages)
            self.cooked.read([found for p in packages for found, _ in self.cooked.status_built(p)])
            names = {}
            for p in packages:
                if self.cooked.native(p) == "PrimalDinoCharacter" and self.cooked.status_part(p)[0]:
                    names.setdefault(p.rsplit("/", 1)[1], p)
            self._creatures = list(names.values())
        return self._creatures

    def items(self):
        """Every item Blueprint in the content whose C++ class is the plain item."""
        packages = sorted("/Game/" + p.relative_to(CONTENT).as_posix()[:-7] for p in CONTENT.rglob("PrimalItem*.uasset"))
        self.cooked.read(packages)
        return [p for p in packages if self.cooked.native(p) == "PrimalItem"]

    def structures(self):
        """Every structure an item builds."""
        items = sorted("/Game/" + p.relative_to(CONTENT).as_posix()[:-7] for p in CONTENT.rglob("PrimalItemStructure*.uasset"))
        self.cooked.read(items)
        built = {class_package(self.cooked.defaults(p).get(("StructureToBuild", 0), {"value": ""})["value"] or "") for p in items if self.cooked.native(p)}
        self.cooked.read(sorted(built - {""}))
        return sorted(built - {""})

    def item(self, package):
        """One item of a class, as `NewObject` leaves it: the class's own values and nothing rolled."""
        a = self.ark
        kind = self.blueprint_class(package)
        first = self.default_item(package)
        item = self.copy(self.item_kind(package), first)
        a.set(item, "UPrimalItem", "Class", kind)
        return item

    def default_item(self, package):
        """The class default object of an item class, which other items' functions read (a recipe's ingredients)."""
        a = self.ark
        kind = self.blueprint_class(package)
        first = self.made(self.item_kind(package), self.cooked.defaults(package))
        a.set(first, "UPrimalItem", "Class", kind)
        a.set(kind, "UClass", "ClassDefaultObject", first)
        return first

    def item_kind(self, package):
        """The C++ class an item is of: most are plain items, a dye, a radio and a guided missile have functions of their own."""
        self.cooked.read([package])
        return "U" + (self.cooked.native(package) or "PrimalItem")

    def default_dino(self, package):
        """The class default object of a creature, as far as others ask it for its name tag."""
        a, kind = self.ark, self.blueprint_class(package)
        if package not in self.tagged:
            obj = a.alloc(a.layouts.size(DINO), DINO, f"default {package}", zero=False, keep=True)
            tag = self.cooked.defaults(package).get(("DinoNameTag", 0))
            put(a, obj, DINO, "DinoNameTag", 0, tag["value"] if tag else "None")
            a.set(kind, "UClass", "ClassDefaultObject", obj)
            self.tagged.add(package)

    def blueprint_class(self, package):
        """The class of a Blueprint, with its parents up to the C++ class it extends."""
        a = self.ark
        if "/Script/" in package:
            name = re.search(r"/Script/\w+\.(\w+)", package)[1]
            return class_of(a, next(letter + name for letter in "UA" if a.layouts.known(letter + name)))
        if package in self.linked:
            return a.classes[package]
        self.linked.add(package)
        self.cooked.read([package])
        parent = self.cooked.parent(package)
        at = class_of(a, package)
        try:
            a.set(at, "UClass", "ClassFlags", self.blueprints.class_flags(package))
            has_interfaces(a, at, [(i, 0, 1) for i in self.blueprints.interfaces(package)])
        except Unanswered:
            pass  # Reading them is then the error.
        if parent:
            a.set(at, "UClass", "SuperStruct", self.blueprint_class(parent))
        elif native := self.cooked.native(package):
            letter = next((c for c in "UA" if (a.layouts.known(c + native))), None)
            if letter:
                a.set(at, "UClass", "SuperStruct", class_of(a, letter + native))
        return at

    def _default_object(self, a):
        cls = a.arg(0)
        off = a.layouts.field("UClass", "ClassDefaultObject")[0]
        addr = cls + off
        h = 0x20000000
        if h <= addr < h + len(a.filled) and a.filled[addr - h]:
            cdo = a.u64(addr)
            if cdo and (cdo < h or a.filled[cdo - h]):
                return cdo
        if cls not in a.class_names or cls in self._cdo_building:
            raise Unanswered("GetDefaultObject on unknown or recursive class")
        self._cdo_building.add(cls)
        try:
            cdo = self.new(cls)
        finally:
            self._cdo_building.discard(cls)
        a.set(cls, "UClass", "ClassDefaultObject", cdo)
        return cdo

    def new(self, cls):
        """An object of any class, as ARK's own code makes one."""
        name = self.ark.class_names[cls]
        if name[0] != "/":
            return self.made(name, {})
        self.cooked.read([name])
        return self.thing(self.blueprints.native_class(self.cooked.native(name)), name)

    def is_actor(self, cls):
        name = self.ark.class_names[cls]
        return (name if name[0] != "/" else self.blueprints.native_class(self.cooked.native(name)))[0] == "A"

    def made(self, kind, props):
        """An object as its constructor and then its cooked values leave it."""
        obj = construct(self.ark, kind)
        if kind[0] == "A" and hasattr(self, "level"):
            self.ark.set(obj, kind, "Outer", self.level)
        apply(self.ark, obj, kind, props)
        return obj

    def thing(self, kind, package):
        """An object of a Blueprint class: its C++ part, its own variables, and what the class sets of both."""
        props = self.cooked.defaults(package)
        cls = self.blueprint_class(package)
        obj = construct(self.ark, kind, self.blueprints.more(package))
        apply(self.ark, obj, kind, props)
        self.ark.set(obj, kind, "Class", cls)
        if kind[0] == "A":
            self.ark.set(obj, kind, "Outer", self.level)
        self.blueprints.fill(obj, package, props)
        return obj

    def copy(self, kind, source):
        a = self.ark
        size = a.layouts.size(kind)
        obj = a.alloc(size, kind)
        a.uc.mem_write(obj, a.read(source, size))
        h = 0x20000000
        a.filled[obj - h:obj - h + size] = a.filled[source - h:source - h + size]
        register(a, obj)
        return obj

    def standing(self, kind, package):
        """A survivor or creature with a capsule and the part that moves it, which the ground is asked about."""
        a = self.ark
        who = self.thing(kind, package)
        capsule = self.made("UCapsuleComponent", self.cooked.part_defaults(package, "CapsuleComponent")[1])
        moves = a.get(who, kind, "CharacterMovement")
        moves_kind = a.class_names[a.u64(moves + 0x10)]
        apply(a, moves, moves_kind, self.cooked.part_defaults(package, "CharacterMovement")[1])
        for part in ("CapsuleComponent", "RootComponent"):
            a.set(who, kind, part, capsule)
        for field, value in (("UpdatedComponent", capsule), ("CharacterOwner", who), ("Outer", who)):
            a.set(moves, moves_kind, field, value)
        a.set(capsule, "UCapsuleComponent", "Outer", who)
        a.set(who, kind, "Role", 3)
        # A server draws nothing, so no animation of its body is playing.
        body = a.get(who, kind, "Mesh")
        a.set(body, "USkeletalMeshComponent", "bRecentlyRendered", 0)
        a.set(body, "USkeletalMeshComponent", "AnimScriptInstance", 0)
        # Someone is near enough for it to matter: a creature nobody is near leaves out its costly attacks.
        a.set(body, "USkeletalMeshComponent", "LastMeshGameplayRelevantTime", a.get(self.world, "UWorld", "TimeSeconds"))
        return who, capsule, moves, moves_kind

    def creature(self, package):
        """A creature and its status component, freshly spawned at level 1 and wild."""
        dino = self.made(DINO, self.cooked.defaults(package))
        self.ark.set(dino, DINO, "Class", self.blueprint_class(package))
        return dino, self.give_status(dino, package)

    def give_status(self, dino, package):
        """Makes a creature's status component as its class cooks it, at level 1."""
        a = self.ark
        part, props = self.cooked.status_part(package)
        first = self.made("UPrimalDinoStatusComponent", props)
        status = self.copy(STATUS, first)
        if part:  # One no Blueprint makes keeps the class its constructor gave it.
            kind = self.blueprint_class(part)
            a.set(kind, "UClass", "ClassDefaultObject", first)
            a.set(status, STATUS, "Class", kind)
        a.set(dino, DINO, "MyCharacterStatusComponent", status)
        for obj, k in ((status, STATUS),):
            a.set(obj, k, "CachedOwner", dino)
            a.set(obj, k, "bHasCachedOwner", 1)
            a.set(obj, k, "World", self.world)
        a.set(status, STATUS, "BaseCharacterLevel", 1)
        a.set(status, STATUS, "OriginalMaxTorpor", a.get(status, STATUS, "MaxStatusValues", 2))
        return status
