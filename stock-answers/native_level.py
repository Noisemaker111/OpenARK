"""The level and clock shared with server questions, with unprovided fields left unreadable."""
import struct

import ark_image as image
from ark_image import BASE, Unanswered
from iced_x86 import Decoder, Mnemonic, OpKind, MemorySizeExt
from engine_calls import COUNTER_SAMPLE, class_of, construct, name_bytes, register, weak
from stock_archive import clear_allocations
from world import first_actor, make_level, make_timers, set_world_time


def singleton(a, getter):
    """An unnamed static pointer in zero-filled data. Require the getter to read and
    store the same slot, then let its own constructor supply the object.
    """
    (r, size), = {(r, n) for r, n, kind, _ in a.by_name[getter] if kind == "func" and n}
    loads, stores = set(), set()
    for op in Decoder(64, a.read(BASE+r, size), ip=BASE+r):
        if op.mnemonic == Mnemonic.MOV and op.is_ip_rel_memory_operand and MemorySizeExt.size(op.memory_size) == 8:
            (stores if op.op0_kind == OpKind.MEMORY else loads).add(op.ip_rel_memory_address)
    if len(loads & stores) != 1:
        raise Unanswered("ambiguous singleton storage for " + getter)
    slot, = loads & stores
    if not a.unset_from <= slot <= a.unset_to-8:
        raise Unanswered("not a zero-initialized singleton " + getter)
    if not any(a.set_globals[slot-a.data_from:slot-a.data_from+8]):
        a.write(slot, bytes(8))
    obj = a.call(getter)
    if not obj or a.u64(slot) != obj:
        raise Unanswered("singleton was not installed by " + getter)
    return obj


class Level:
    def __init__(self, a):
        # This world is running. It is neither loading a save nor writing a package.
        for flag in ("GWorldIsLoadingSaveGame", "GWorldIsSaveGame", "GIsSavingPackage"):
            a.set_global(flag, bytes(1))
        for ptr_name in ("TempOwnerInventory",):
            if ptr_name in a.by_name:
                a.set_global(ptr_name, bytes(8))
        # Initialize UE4's static Blueprint event FName globals (`SHOOTERGAME_<Event>`).
        for sym, places in a.by_name.items():
            if sym.startswith("SHOOTERGAME_") and not sym.endswith("$initializer$"):
                if any(kind == "data" and sz == 8 and m.endswith("@@3VFName@@A") for _, sz, kind, m in places):
                    a.set_global(sym, name_bytes(a, sym.removeprefix("SHOOTERGAME_")))
        # There is only the recorded game thread in the offline world.
        for name in ("GRenderingThread", "GRHIThread", "GSlateLoadingThreadId", "GIsThreadedRendering", "GIsRenderingThreadSuspended"):
            sizes = {n for _, n, kind, _ in a.by_name.get(name, ()) if kind == "data" and n}
            if len(sizes) == 1:
                a.set_global(name, bytes(sizes.pop()))
        world = self.world = a.alloc(a.layouts.size("UWorld"), "UWorld", zero=False)
        level = self.level = make_level(a, world, zero=False)
        for obj, kind in ((world, "UWorld"), (level, "ULevel")):
            a.write(obj, struct.pack("<Q", BASE + a.table_of(kind)))
            a.set(obj, kind, "Class", class_of(a, kind))
            register(a, obj)
        for field, value in (("PersistentLevel", level), ("CurrentLevel", level),
                             ("ObjectFlags", 0), ("Outer", 0), ("NetDriver", 0),
                             ("Name", name_bytes(a, "World")),
                             ("WorldType", a.layouts.enum("EWorldType::Type")["Game"])):
            a.set(world, "UWorld", field, value)
        a.set(world, "UWorld", "StreamingLevels", bytes(a.layouts.field("UWorld", "StreamingLevels")[1]))
        set_world_time(a, world)
        # The offline counter and unpaused world measure the same interval.
        ticks = int.from_bytes(COUNTER_SAMPLE, "little")
        seconds = a.get(world, "UWorld", "TimeSeconds")
        a.set(world, "UWorld", "RealTimeSeconds", seconds)
        a.set_global("FGenericPlatformTime::SecondsPerCycle", struct.pack("<d", seconds / ticks))

        def place(at):
            a.set(at, "AActor", "Outer", level)

        settings = construct(a, "APrimalWorldSettings", before=place)
        first_actor(a, level, settings)
        offset, _, _, _, decl = a.layouts.field("ULevel", "Actors")
        a.set(level + offset, decl.removesuffix(" Actors"), "Owner", level)
        a.set(world, "UWorld", "bActorsInitialized", 1)
        a.set(world, "UWorld", "bBegunPlay", 1)
        a.set(world, "UWorld", "StructuresDecayedThisFrame", 0)
        state = construct(a, "AShooterGameState", before=place)
        a.set(state, "AShooterGameState", "NetworkTime", a.get(world, "UWorld", "TimeSeconds"))
        a.set(world, "UWorld", "GameState", state)
        instance = construct(a, "UShooterGameInstance")
        a.set(world, "UWorld", "OwningGameInstance", instance)
        self.objects = {world: ("world", "UWorld"), level: ("level", "ULevel"),
                        state: ("state", "AShooterGameState"), settings: ("settings", "APrimalWorldSettings"),
                        instance: ("instance", "UShooterGameInstance")}
        timers = make_timers(a, world)
        offset, size, *_ = a.layouts.field("UWorld", "LatentActionManager")
        self.empty_delays = a.read(world + offset, size)
        self.objects[timers] = "timers", "FTimerManager"
        mode = construct(a, "AShooterGameMode", before=place)
        a.set(world, "UWorld", "AuthorityGameMode", mode)
        a.set(state, "AGameState", "AuthorityGameMode", mode)
        a.set(state, "AGameState", "GameModeClass", class_of(a, "AShooterGameMode"))
        a.set(mode, "AGameMode", "GameState", state)
        self.objects[mode] = "mode", "AShooterGameMode"
        engine = construct(a, "UShooterEngine")
        a.set_global("GEngine", struct.pack("<Q", engine))
        a.set(engine, "UShooterEngine", "GameInstance", instance)
        self.objects[engine] = "engine", "UShooterEngine"
        options = construct(a, "UShooterGameUserSettings")
        a.set(engine, "UEngine", "GameUserSettings", options)
        self.objects[options] = "options", "UShooterGameUserSettings"
        # CreateNewWorldContext constructs bitfields with read-modify-write.
        # Zero only its fresh allocations, as the existing archive reader does.
        handlers = clear_allocations(a)
        try:
            context = a.call("UEngine::CreateNewWorldContext", engine, a.get(world, "UWorld", "WorldType"))
        finally:
            a.handlers.update(handlers)
        a.call("FWorldContext::SetCurrentWorld", context, world)
        a.set(context, "FWorldContext", "OwningGameInstance", instance)
        a.set(instance, "UGameInstance", "WorldContext", context)
        self.objects[context] = "context", "FWorldContext"
        if image.PROGRAM.name == "ShooterGame.exe":
            # Text histories consult the process singleton, including on a blank level.
            words = singleton(a, "FTextLocalizationManager::Get")
            self.objects[words] = "localization", "FTextLocalizationManager"
            viewport = construct(a, "UShooterGameViewportClient")
            a.set(viewport, "UGameViewportClient", "World", world)
            a.set(viewport, "UGameViewportClient", "GameInstance", instance)
            a.set(engine, "UEngine", "GameViewport", viewport)
            a.set(context, "FWorldContext", "GameViewport", viewport)
            self.objects[viewport] = "viewport", "UShooterGameViewportClient"
            # Client gameplay methods also consult GameSingleton->PrimalGameData and owner/pawn/inventory/controller/HUD links.
            game_data = construct(a, "UPrimalGameData")
            for idx in range(3):
                snd = a.alloc(a.layouts.size("USoundBase"), "USoundBase")
                a.set(snd, "UObject", "Class", class_of(a, "USoundBase"))
                a.set(game_data, "UPrimalGameData", "Sound_TamedDinos", snd, idx)
                self.objects[snd] = f"tame_sound_{idx}", "USoundBase"
            qsz = a.layouts.size("FPrimalItemQuality")
            qualities = a.alloc(qsz * 2, note="item quality definitions")
            a.write(qualities, struct.pack("<4f", 1.0, 0.0, 0.0, 1.0) + bytes(qsz - 16)
                    + struct.pack("<4f", 0.0, 1.0, 0.0, 1.0) + bytes(qsz - 16))
            a.set(game_data, "UPrimalGameData", "ItemQualityDefinitions", struct.pack("<Qii", qualities, 2, 2))
            singleton_obj = construct(a, "UPrimalGlobals")
            a.set(singleton_obj, "UPrimalGlobals", "PrimalGameData", game_data)
            a.set(singleton_obj, "UPrimalGlobals", "PrimalGameDataOverride", 0)
            a.set(engine, "UEngine", "GameSingleton", singleton_obj)
            self.objects[game_data] = "game_data", "UPrimalGameData"
            self.objects[singleton_obj] = "singleton", "UPrimalGlobals"
            self.pawn = construct(a, "AShooterCharacter", before=place)
            self.objects[self.pawn] = "pawn", "AShooterCharacter"
            self.status = construct(a, "UPrimalCharacterStatusComponent")
            self.objects[self.status] = "status", "UPrimalCharacterStatusComponent"
            self.inventory = construct(a, "UPrimalInventoryComponent")
            for field, value in (("CachedOwner", self.pawn), ("bHasCachedOwner", 1), ("World", world)):
                a.set(self.inventory, "UPrimalInventoryComponent", field, value)
            self.objects[self.inventory] = "inventory", "UPrimalInventoryComponent"
            self.controller = construct(a, "APrimalDinoAIController", before=place)
            self.objects[self.controller] = "controller", "APrimalDinoAIController"
        else:
            # Server setting methods consult GEngine->GameSingleton->PrimalGameData and GEngine->GameViewport.
            game_data = construct(a, "UPrimalGameData")
            for idx in range(3):
                snd = a.alloc(a.layouts.size("USoundBase"), "USoundBase")
                a.set(snd, "UObject", "Class", class_of(a, "USoundBase"))
                a.set(game_data, "UPrimalGameData", "Sound_TamedDinos", snd, idx)
                self.objects[snd] = f"tame_sound_{idx}", "USoundBase"
            qsz = a.layouts.size("FPrimalItemQuality")
            qualities = a.alloc(qsz * 2, note="item quality definitions")
            a.write(qualities, struct.pack("<4f", 1.0, 0.0, 0.0, 1.0) + bytes(qsz - 16)
                    + struct.pack("<4f", 0.0, 1.0, 0.0, 1.0) + bytes(qsz - 16))
            a.set(game_data, "UPrimalGameData", "ItemQualityDefinitions", struct.pack("<Qii", qualities, 2, 2))
            singleton_obj = construct(a, "UPrimalGlobals")
            a.set(singleton_obj, "UPrimalGlobals", "PrimalGameData", game_data)
            a.set(singleton_obj, "UPrimalGlobals", "PrimalGameDataOverride", 0)
            a.set(engine, "UEngine", "GameSingleton", singleton_obj)
            self.objects[game_data] = "game_data", "UPrimalGameData"
            self.objects[singleton_obj] = "singleton", "UPrimalGlobals"
            viewport = construct(a, "UShooterGameViewportClient")
            a.set(viewport, "UGameViewportClient", "World", 0)
            a.set(viewport, "UGameViewportClient", "GameInstance", instance)
            a.set(engine, "UEngine", "GameViewport", viewport)
            self.objects[viewport] = "viewport", "UShooterGameViewportClient"
            self.pawn = construct(a, "AShooterCharacter", before=place)
            self.objects[self.pawn] = "pawn", "AShooterCharacter"
            self.status = construct(a, "UPrimalCharacterStatusComponent")
            self.objects[self.status] = "status", "UPrimalCharacterStatusComponent"
            self.inventory = construct(a, "UPrimalInventoryComponent")
            for field, value in (("CachedOwner", self.pawn), ("bHasCachedOwner", 1), ("World", world)):
                a.set(self.inventory, "UPrimalInventoryComponent", field, value)
            self.objects[self.inventory] = "inventory", "UPrimalInventoryComponent"
            self.controller = construct(a, "APrimalDinoAIController", before=place)
            self.objects[self.controller] = "controller", "APrimalDinoAIController"
            self.overlay_hud = construct(a, "UUI_HudOverlay")
            self.objects[self.overlay_hud] = "overlay_hud", "UUI_HudOverlay"
            item_cdo = construct(a, "UPrimalItem")
            a.set(class_of(a, "UPrimalItem"), "UClass", "ClassDefaultObject", item_cdo)
            self.objects[item_cdo] = "cdo_UPrimalItem", "UPrimalItem"
        # Offline headless UWorld fields that scene, physics and component queries check.
        air = construct(a, "APhysicsVolume", before=place)
        self.objects[air] = "default_physics_volume", "APhysicsVolume"
        for field, value in (
            ("Scene", 0),
            ("PhysicsScene", 0),
            ("DefaultPhysicsVolume", air),
            ("InternalSpecializedPrimitiveOctree", 0),
            ("WorldComposition", 0),
            ("NavigationSystem", 0),
            ("bIsWorldInitialized", 1),
            ("FullPurgeTriggered", 0),
            ("FeatureLevel", a.layouts.enum("ERHIFeatureLevel::Type")["SM5"]),
        ):
            if field in a.layouts.of("UWorld")[1]:
                a.set(world, "UWorld", field, value)
        if "CurrentDayTime" in a.layouts.of("UWorld")[1]:
            a.set(world, "UWorld", "CurrentDayTime", bytes(16))
        for container in ("NetworkActors", "PlayerControllerList"):
            if container in a.layouts.of("UWorld")[1]:
                a.set(world, "UWorld", container, bytes(a.layouts.field("UWorld", container)[1]))
        self.regions = [(p, a.layouts.size(t), label, t) for p, (label, t) in self.objects.items()]
        self.by_type = {kind: p for p, (_, kind) in self.objects.items()}

    def place(self, a, kind, at):
        if kind == "AActor" or (0, "AActor") in a.layouts.of(kind)[2]:
            a.set(at, kind, "Outer", self.level)
        elif kind == "UActorComponent" or (0, "UActorComponent") in a.layouts.of(kind)[2]:
            a.set(at, kind, "World", self.world)
        if hasattr(self, "pawn") and (kind == "AShooterWeapon" or (0, "AShooterWeapon") in a.layouts.of(kind)[2]):
            a.set(at, kind, "MyPawn", self.pawn)
        if hasattr(self, "status") and (kind == "APrimalCharacter" or (0, "APrimalCharacter") in a.layouts.of(kind)[2]):
            if a.get(at, kind, "MyCharacterStatusComponent") == 0:
                a.set(at, kind, "MyCharacterStatusComponent", self.status)

    def after_place(self, a, kind, at):
        """Post-constructor world wiring for fields overwritten or created by C++ constructors."""
        if hasattr(self, "inventory") and (kind == "UPrimalItem" or (0, "UPrimalItem") in a.layouts.of(kind)[2]):
            a.set(at, kind, "OwnerInventory", weak(a, self.inventory))
        if hasattr(self, "controller") and (kind == "APawn" or (0, "APawn") in a.layouts.of(kind)[2]):
            if a.get(at, kind, "Controller") == 0:
                a.set(at, kind, "Controller", self.controller)
        if hasattr(self, "overlay_hud") and (kind == "AShooterHUD" or (0, "AShooterHUD") in a.layouts.of(kind)[2]):
            if a.get(at, kind, "MyOverlayHUD") == 0:
                a.set(at, kind, "MyOverlayHUD", self.overlay_hud)
        if kind == "ACharacter" or (0, "ACharacter") in a.layouts.of(kind)[2]:
            mesh = a.get(at, kind, "Mesh")
            if mesh:
                a.set(mesh, "USkeletalMeshComponent", "LastMeshGameplayRelevantTime", a.get(self.world, "UWorld", "TimeSeconds"))


def actor_components(a, first, actor, kind, level):
    """Keep constructed components of this placed actor as distinct frame objects."""
    if not (kind == "AActor" or (0, "AActor") in a.layouts.of(kind)[2]):
        return []
    if a.get(actor, kind, "Outer") != level.level:
        return []
    parts = []
    for at, size, cls, _ in a.objects[first:]:
        if not cls or not a.layouts.known(cls):
            continue
        if cls != "UActorComponent" and (0, "UActorComponent") not in a.layouts.of(cls)[2]:
            continue
        if (a.get(at, cls, "Outer") != actor or a.get(at, cls, "Class") != a.classes.get(cls)
                or size != a.layouts.size(cls)):
            continue
        # As in the script asker, these fields belong to a component after
        # its actor has been placed. Never attach a class default.
        for field, value in (("CachedOwner", actor), ("bHasCachedOwner", 1), ("World", level.world)):
            a.set(at, cls, field, value)
        parts.append((at, size, "part" + str(len(parts)), cls))
    return parts
