"""Run the client's own Slate style startup before asking ordinary native questions."""
import struct
from pathlib import PureWindowsPath

import ark_image as image
from ark_image import BASE, Unanswered


class NamePool:
    """Publish the emulator's interned names where code using FName::GetNames reads them directly."""

    kind = "TStaticIndirectArrayThreadSafeRead<FNameEntry,4194304,16384>"

    def __init__(self, a):
        self.a = a
        self.table = a.call("FName::GetNames")
        if a.get(self.table, self.kind, "NumElements"):
            raise Unanswered("name pool already in use")
        self.chunks = {}
        self.count = self.at = self.end = 0
        for index, text in a.name_of_index.items():
            self.add(index, text)

    def add(self, index, text):
        # Interning lasts as long as name_of_index, including across a restarted constructor.
        # The pool owns these writes. The calling script's other writes still roll back.
        a = self.a
        before, a.journal = a.journal, None
        try:
            chunk, slot = divmod(index, 16384)
            if chunk not in self.chunks:
                if index >= 4194304:
                    raise Unanswered("client name pool exhausted")
                self.chunks[chunk] = a.alloc(16384 * 8, zero=False, keep=True)
                a.set(self.table, self.kind, "Chunks", self.chunks[chunk], chunk)
                a.set(self.table, self.kind, "NumChunks", max(self.chunks) + 1)
            if index >= self.count:
                self.count = index + 1
                a.set(self.table, self.kind, "NumElements", self.count)
            wide = not text.isascii()
            raw = (text + "\0").encode("utf-16-le" if wide else "ascii")
            offset, capacity, *_ = a.layouts.field("FNameEntry", "WideName" if wide else "AnsiName")
            if len(raw) > capacity:
                raise Unanswered("name exceeds FNameEntry")
            size = (offset + len(raw) + 7) & -8
            if self.at + size > self.end:
                self.at = a.alloc(65536, zero=False, keep=True)
                self.end = self.at + 65536
            a.set(self.at, "FNameEntry", "Index", 2 * index + wide)
            a.write(self.at + offset, raw)
            a.write(self.chunks[chunk] + slot * 8, struct.pack("<Q", self.at))
            self.at += size
        finally:
            a.journal = before


def start(frame, engine, fill, application=None):
    """Boot styles alone or with the application. Restore startup replies before measurement."""
    a = frame.a
    frame.budget = 4000000
    executable = PureWindowsPath(image.PROGRAM.resolve())
    depot = executable.parents[3]
    root = depot / "Engine"
    engine = engine.resolve(strict=True)
    app_root = application.resolve(strict=True) if application else None

    def module(a):
        raw = str(executable).encode("utf-16-le")
        if a.arg(0) != BASE or len(raw) // 2 >= a.arg(2):
            raise Unanswered("unknown application module or short path buffer")
        a.write(a.arg(1), raw + bytes(2))
        return len(raw) // 2

    def directory(a):
        if PureWindowsPath(a.wide(a.arg(0))) != executable.parent:
            raise Unanswered("unexpected application working directory")
        return 1

    def attributes(a):
        target = PureWindowsPath(a.wide(a.arg(0)))
        if target.is_relative_to(root):
            relative = target.relative_to(root)
            path = engine.joinpath(*relative.parts).resolve()
            if path.is_relative_to(engine):
                if path.is_dir():
                    return 0x10
                if path.is_file():
                    return 0x80
        if app_root is not None and target.is_relative_to(depot):
            relative = target.relative_to(depot)
            path = app_root.joinpath(*relative.parts).resolve()
            if path.is_relative_to(app_root):
                if path.is_dir():
                    return 0x10
                if path.is_file():
                    return 0x80
                return 0xFFFFFFFF
        raise Unanswered(f"need {target.as_posix()} from the Steam depot")

    # The style copies obsolete fields (e.g. FSlateBrush::Tint_DEPRECATED) that were never initialized.
    # As in the screen comparison, every answer must repeat with a different initial allocation pattern.
    def allocate(slot):
        def new(a):
            size = max(a.arg(slot), 1)
            at = a.alloc(size, note="memory ARK allocated")
            if fill:
                a.write(at, bytes([fill]) * size)
            return at
        return new

    def find_first(a):
        # Optional plugin/mod directory scans during FLongPackagePathsSingleton startup.
        return 0xFFFFFFFFFFFFFFFF

    startup = {"KERNEL32!GetModuleFileNameW": module, "KERNEL32!SetCurrentDirectoryW": directory,
               "KERNEL32!GetFileAttributesW": attributes, "KERNEL32!FindFirstFileW": find_first,
               "GMalloc->Malloc": allocate(1), "FMemory::Malloc": allocate(0)}
    if application:
        from engine_calls import _realloc
        startup["FMemory::Realloc"] = lambda a: _realloc(a, 0, fill)
        startup["GMalloc->Realloc"] = lambda a: _realloc(a, 1, fill)
    before = {name: a.handlers[name] for name in startup}
    a.handlers.update(startup)
    try:
        # BaseDir checks the first wide character of its cached path before requesting the module filename.
        rva, size, _ = frame.p.variants("FWindowsPlatformProcess::BaseDir")[0]
        code = frame.p.md.disasm(a.read(BASE + rva, size), BASE + rva)
        test = next(op for op in code if op.mnemonic == "cmp" and "word ptr [rip" in op.op_str)
        path = test.address + test.size + test.disp
        a.set_global("hInstance", struct.pack("<Q", BASE))
        a.write(path, bytes(2))
        if a.call("FWindowsPlatformProcess::BaseDir") != path:
            raise Unanswered("unexpected base directory cache")
        a.name_pool = NamePool(a)
        for name in ("FCoreStyle::Instance", "FSlateApplicationBase::CurrentBaseApplication"):
            size, = {n for _, n, kind, _ in a.by_name[name] if kind == "data" and n}
            a.set_global(name, bytes(size))
        if application:
            start_application(frame, application)
            if "FLongPackagePathsSingleton::Get" in a.by_name:
                a.call("FLongPackagePathsSingleton::Get")
        else:
            a.call("FCoreStyle::ResetToDefault")
        if not a.u64(BASE + a.rva("FCoreStyle::Instance")):
            raise Unanswered("client did not register its style")
    finally:
        a.handlers.update(before)


def slate_settings(root):
    """Only scalar overrides in the application startup section, in engine load order."""
    for path in ("Engine/Config/BaseEngine.ini", "ShooterGame/Config/DefaultEngine.ini",
                 "Engine/Config/Windows/WindowsEngine.ini"):
        section = ""
        for row in (root / path).read_text(encoding="utf-8-sig").splitlines():
            line = row.strip()
            if line.startswith("[") and line.endswith("]"):
                section = line[1:-1]
            elif section == "MobileSlateUI" and line and not line.startswith(";"):
                key, sep, value = line.partition("=")
                if not sep or not key.isidentifier() or value.lower() not in ("true", "false"):
                    raise Unanswered("unsupported Slate configuration entry")
                yield section, key, value


def config_entries(root, paths):
    """Load real scalar INI settings from shipped Engine/ShooterGame config files in load order."""
    entries = {}
    for path in paths:
        file = root / path
        if not file.is_file():
            continue
        section = ""
        for row in file.read_text(encoding="utf-8-sig").splitlines():
            line = row.strip()
            if not line or line.startswith(";"):
                continue
            if line.startswith("[") and line.endswith("]"):
                section = line[1:-1]
                continue
            key, sep, value = line.partition("=")
            if not sep or not section:
                continue
            key = key.strip()
            if key.startswith(("+", "-", "!", ".")):
                continue
            entries[section, key] = value.strip()
    return entries


def start_application(frame, root):
    """Run the client startup through publication of its own shared application.
    Stop before creating a native window or acquiring any platform objects."""
    import cooked
    from engine_calls import name_index
    from virtual_keys import keyboard_character
    a = frame.a
    frame.budget = 25000000
    for key in ("GRemoteConfig", "GRemoteConfigIOManager"):
        a.call("`dynamic initializer for '" + key + "''")
    cache = frame.make("FConfigCacheIni")
    a.set_global("GConfig", struct.pack("<Q", cache))
    a.set_global("GEditorKeyBindingsIni", bytes(16))
    a.set_global("GEngineIni", cooked._string(a, "../../../ShooterGame/Saved/Config/WindowsNoEditor/Engine.ini"))
    if "GGameIni" in a.by_name:
        a.set_global("GGameIni", cooked._string(a, "../../../ShooterGame/Saved/Config/WindowsNoEditor/Game.ini"))
    if "GGameUserSettingsIni" in a.by_name:
        a.set_global("GGameUserSettingsIni", cooked._string(a, "../../../ShooterGame/Saved/Config/WindowsNoEditor/GameUserSettings.ini"))

    def chars(text):
        return struct.unpack("<Qii", cooked._string(a, text))[0]

    settings = list(slate_settings(root))
    if not settings:
        raise Unanswered("no MobileSlateUI startup settings")
    for (section, key), value in config_entries(root, (
        "Engine/Config/BaseEngine.ini",
        "ShooterGame/Config/DefaultEngine.ini",
        "Engine/Config/Windows/WindowsEngine.ini",
    )).items():
        a.call("FConfigCacheIni::SetString", cache, chars(section), chars(key), chars(value), BASE + a.rva("GEngineIni"))
    if "GGameIni" in a.by_name:
        for (section, key), value in config_entries(root, (
            "Engine/Config/BaseGame.ini",
            "ShooterGame/Config/DefaultGame.ini",
        )).items():
            a.call("FConfigCacheIni::SetString", cache, chars(section), chars(key), chars(value), BASE + a.rva("GGameIni"))
    if "GGameUserSettingsIni" in a.by_name:
        for (section, key), value in config_entries(root, (
            "Engine/Config/BaseGameUserSettings.ini",
            "ShooterGame/Config/DefaultGameUserSettings.ini",
        )).items():
            a.call("FConfigCacheIni::SetString", cache, chars(section), chars(key), chars(value), BASE + a.rva("GGameUserSettingsIni"))
    for section, key, value in settings:
        group, field, path = chars(section), chars(key), BASE+a.rva("GEngineIni")
        saved = a.alloc(16, "FString")
        if (not a.call("FConfigCacheIni::GetString", cache, group, field, saved, path, returns="bool")
                or not a.u64(saved) or a.wide(a.u64(saved)) != value):
            raise Unanswered("application setting did not round trip")

    a.set(cache, "FConfigCacheIni", "bAreFileOperationsDisabled", 1)
    a.call("`dynamic initializer for 'ModuleRegistrantInputCore''")
    manager = a.call("FModuleManager::Get")
    module = a.alloc(16)
    a.call("FModuleManager::LoadModule", manager, module, name_index(a, "InputCore"), 0)
    if not a.u64(module) or not a.u64(module+8):
        raise Unanswered("InputCore not loaded")
    for name in a.by_name:
        if name != "FInputKeyManager::Instance" and not (name.startswith("TCommands<") and name.endswith("::Instance")):
            continue
        at = a.rva(name)
        declaration = frame.p.variables.get(at)
        if not declaration or not declaration[1].startswith(("TWeakPtr<", "TSharedPtr<")) or frame.size(declaration[1]) != 16:
            raise Unanswered("unknown input singleton layout")
        if not any(a.set_globals[BASE+at-a.data_from:BASE+at-a.data_from+16]):
            a.set_global(name, bytes(16))

    # Create reads more individual key globals than a single lazy-start
    # transaction can retry. Run their registered initializers up front.
    for ptr, initializers in sorted(a.initialisers.items()):
        name = a.name_of(ptr)
        if not name.startswith("EKeys::") or not any(BASE+r == ptr and kind == "data"
                for r, _, kind, _ in a.by_name.get(name, ())):
            continue
        for rva in initializers:
            if rva not in a.initialised:
                a.call(BASE+rva)
                a.initialised.add(rva)

    def open_file(a):
        # A fresh profile has no per-user shortcut overrides.
        if (a.wide(a.arg(0)) == "Preferences/EditorKeyBindings.txt" and a.arg(1) == 0x80000000
                and a.arg(4) & 0xffffffff == 3):
            return -1
        raise Unanswered("unavailable application file")

    def key_character(a):
        if a.arg(1) != 2:
            raise Unanswered("unknown virtual key conversion")
        return keyboard_character(a)

    reached = False

    def stop(a):
        nonlocal reached
        # The Windows icon is requested after both application pointers
        # are published, before creating the platform application.
        after = a.u64(a.uc.reg_read(image.X.UC_X86_REG_RSP))
        if a._function_at(after - BASE - 1) != a.rva("FSlateApplication::Create"):
            raise Unanswered("unexpected icon request during application startup")
        reached = True
        a.uc.emu_stop()

    startup = {"USER32!MapVirtualKeyW": key_character, "KERNEL32!CreateFileW": open_file, "USER32!LoadIconW": stop}
    before = {name: a.handlers[name] for name in startup}
    a.handlers.update(startup)
    try:
        a.call("FSlateApplication::Create")
    finally:
        a.handlers.update(before)
    app = a.u64(BASE+a.rva("FSlateApplication::CurrentApplication"))
    owner = a.u64(BASE+a.rva("FSlateApplication::CurrentApplication")+8)
    base = BASE+a.rva("FSlateApplicationBase::CurrentBaseApplication")
    if not reached or not app or not owner or app != a.u64(base) or owner != a.u64(base+8):
        raise Unanswered("application not published")
    # Keep the fully loaded GConfig cache published for measured client functions.
    frame.level.objects[cache] = "config", "FConfigCacheIni"
    frame.level.regions.append((cache, a.layouts.size("FConfigCacheIni"), "config", "FConfigCacheIni"))
    # First contact sets both interaction clocks. Use the client's own
    # default key and release it again before any measured event.
    for event in ("ProcessKeyDownEvent", "ProcessKeyUpEvent"):
        a.call("FSlateApplication::" + event, app, frame.make("FKeyboardEvent"))
    now = app + a.layouts.field("FSlateApplication", "CurrentTime")[0]
    for field in ("LastUserInteractionTime", "LastUserInteractionTimeForThrottling"):
        at = app + a.layouts.field("FSlateApplication", field)[0]
        if a.u64(at) != a.u64(now):
            raise Unanswered("application interaction time was not initialized")
    frame.defaults["FSlateApplication"] = app
    frame.slate = WidgetContext(frame, app)


class WidgetContext:
    """The application's empty parent widget and hit-test grid before any windows are open."""

    def __init__(self, frame, app):
        a = frame.a
        self.parent = BASE + a.rva("SNullWidget::NullWidget")
        if not a.u64(self.parent):
            a.call("`dynamic initializer for 'SNullWidget::NullWidget''")
        widget, owner = struct.unpack("<QQ", a.read(self.parent, 16))
        controller = "SharedPointerInternals::FReferenceControllerState"
        if (not widget or not owner or a.get(owner, controller, "Object") != widget
                or a.get(owner, controller, "SharedReferenceCount") <= 0
                or a.u64(widget) != BASE + a.table_of("SNullWidgetContent")
                or a.get(widget, "SNullWidgetContent", "WeakThis") != int.from_bytes(a.read(self.parent, 16), "little")):
            raise Unanswered("unowned empty widget")
        self.grid = a.u64(app + a.layouts.field("FSlateApplication", "HittestGrid")[0])
        if not self.grid:
            raise Unanswered("application has no hit-test grid")
        self.clip = frame.make("FSlateRect")
        # No window has pushed a scissor. Only the optional's tag is valid.
        a.set(BASE + a.rva("GSlateScissorRect"), "TOptional<FShortRect>", "bIsSet", 0)
        self.owned = owning_reference(frame, widget, owner, controller)
        for at, label, kind in ((app, "application", "FSlateApplication"), (widget, "widget", "SNullWidgetContent"),
                                (owner, "widgetOwner", controller), (self.grid, "grid", "FHittestGrid"),
                                (self.clip, "clip", "FSlateRect")):
            frame.level.objects[at] = label, kind
            frame.level.regions.append((at, a.layouts.size(kind), label, kind))

    @staticmethod
    def factory(a, kind):
        name = f"TDecl<{kind},RequiredArgs::T0RequiredArgs>"
        if "Make" + name in a.by_name and (0, "SWidget") in a.layouts.of(kind)[2]:
            return name

    def construct(self, frame, kind):
        """Use Slate's zero-required-argument declaration, including its initialized weak self."""
        a = frame.a
        frame.budget = 500000
        name = self.factory(a, kind)
        arguments = kind + "::FArguments"
        if arguments + "::FArguments" not in a.by_name or name + "::~" + name not in a.by_name:
            raise Unanswered("incomplete widget declaration for " + kind)
        decl = a.alloc(frame.size(name), name)
        empty = a.alloc(1)
        required = frame.make("RequiredArgs::T0RequiredArgs")
        if a.call("Make" + name, decl, empty, empty, 0, required) != decl:
            raise Unanswered("widget declaration result mismatch")
        ref = a.alloc(16)
        if a.call(name + "::operator<<=", decl, ref, frame.make(arguments)) != ref:
            raise Unanswered("widget construction result mismatch")
        a.call(name + "::~" + name, decl)
        obj, owner = struct.unpack("<QQ", a.read(ref, 16))
        controller = "SharedPointerInternals::FReferenceControllerState"
        if (not obj or not owner or a.u64(obj) != BASE + a.table_of(kind)
                or a.get(owner, controller, "Object") != obj or a.get(owner, controller, "SharedReferenceCount") <= 0
                or a.get(obj, kind, "WeakThis") != int.from_bytes(a.read(ref, 16), "little")):
            raise Unanswered("unowned widget " + kind)
        label = "owner" + kind
        frame.level.objects[owner] = label, controller
        frame.level.regions.append((owner, a.layouts.size(controller), label, controller))
        return obj

    def paint_args(self, a, at):
        # Empty geometry, clipped to the empty rectangle. No previous hit.
        for field, value in (("ParentPtr", self.parent), ("Grid", self.grid),
                             ("LastHittestIndex", -1), ("ScissorRect", self.clip)):
            a.set(at, "FPaintArgs", field, value)


def owning_reference(frame, widget, owner, controller):
    """Create the argument for by-value calls through the client's own AsShared.
    The journal rolls back any release of this reference after each question."""
    a = frame.a
    method = "TSharedFromThis<SWidget,0>::AsShared"
    result = "TSharedRef<SWidget,0>"
    places = [frame.p.body(method, i+1) for i in range(len(frame.p.variants(method)))]
    targets = [r for r, _, sig in places if sig.member and not sig.params and sig.result == result]
    bases = [offset for offset, base in a.layouts.of("SNullWidgetContent")[2] if base == "TSharedFromThis<SWidget,0>"]
    if len(targets) != 1 or len(bases) != 1 or a.layouts.size(result) != 16:
        raise Unanswered("ambiguous widget ownership")
    at = a.alloc(16, result)
    before = a.get(owner, controller, "SharedReferenceCount")
    if (a.call(BASE + targets[0], widget + bases[0], at) != at
            or a.read(at, 16) != struct.pack("<QQ", widget, owner)
            or a.get(owner, controller, "SharedReferenceCount") != before+1):
        raise Unanswered("widget reference was not acquired")
    return at


def start_text(frame):
    """Use the script asker's locale startup. Keep its platform services out of measured calls."""
    import text_library
    if not text_library.here():
        raise Unanswered("missing ICU data under ARK_CONTENT's Engine sibling")
    a = frame.a
    before, mark = a.handlers.copy(), len(a.replaced)
    try:
        # An ordinary client uses no localization test mode. Create requires
        # the process-wide break iterator manager to be empty on entry.
        frame.budget = 46000000
        a.set_global("GTestLocalization", bytes(4))
        a.set_global("FICUBreakIteratorManager::Singleton", bytes(8))
        text_library.start(a, directory="../../../Engine/Content/Localization/ICU")
        if not a.u64(BASE+a.rva("FICUBreakIteratorManager::Singleton")):
            raise Unanswered("the client did not publish its break iterator manager")
    finally:
        a.put_back(mark)
        a.uc.ctl_flush_tb()
        a.handlers.clear()
        a.handlers.update(before)
