"""Supply the profile's reflected fields and receive stock file writes in memory."""
from pathlib import Path
import struct

from ark_image import BASE, Unanswered
from engine_calls import class_of

FIELDS = Path(__file__).resolve().parents[1] / 'openark-mod-check/game_fields.txt'
WRITE = 'TGraphTask<FWriteFileTask>'


def link_profile(world):
    """Use the mod checker for registration flags, the Windows symbols for offsets."""
    a = world.ark
    kind = 'UPrimalPlayerData'
    cls = a.get(world.data, 'UPrimalGameData', 'OverridePlayerDataClass')
    package = a.class_names[cls]
    world.cooked.read([package])
    if world.cooked.native(package) != kind[1:]:
        raise Unanswered('unexpected native profile class')
    world.blueprint_class(package)
    world.blueprints.lay_out(package)
    a.write(cls, struct.pack('<Q', BASE + a.table_of('UBlueprintGeneratedClass')))
    a.set(cls, 'UClass', 'MinAlignment', world.blueprints.struct_alignment(kind))
    active = False
    props = []
    for line in FIELDS.read_text().splitlines():
        if not line.startswith(' '):
            active = line.startswith(kind[1:] + '<')
        elif active:
            name, _, flags, _ = line[1:].split(' ')
            prop = world.blueprints.member(kind, name)
            marks = sum(1 << {'g': 24, 'd': 52, 'o': 8, 'r': 10}[f] for f in flags)
            a.set(prop, 'UProperty', 'PropertyFlags', a.get(prop, 'UProperty', 'PropertyFlags') | marks)
            a.set(prop, 'UProperty', 'Outer', class_of(a, kind))
            props.append(prop)
    if not props:
        raise Unanswered('missing player data fields')
    world.blueprints._link(cls, props)
    # ShouldSerializeValue checks the owning struct of each field it encounters.
    for obj in list(world.blueprints.things.values()):
        if a.kind_of(obj) != 'UScriptStruct':
            continue
        member = a.get(obj, 'UStruct', 'PropertyLink')
        while member:
            a.set(member, 'UProperty', 'Outer', obj)
            member = a.get(member, 'UProperty', 'PropertyLinkNext')


def profile_writes(world):
    """A synchronous destination for ARK's asynchronous writes. No profile reaches the host disk."""
    a = world.ark
    link_profile(world)
    for name in ('GIsSaveData', 'GSerializedProperty', 'GIsDoingDedicatedZeroOnLoad',
                 'WorldSerializedObject::SerializedObjectsStack', 'WorldSerializedObject::SerializedObjectsMapStack',
                 'GTotalObjectHeaderBytesRead', 'GTotalObjectDataBytesRead', 'GuidAnnotation'):
        a.set_global(name, bytes(a.by_name[name][0][1]))
    a.call("`dynamic initializer for 'GuidAnnotation''")
    files = []
    a.notes.append(files)

    def task(a):
        # The stock constructor fills TaskStorage. There is no worker thread.
        dest = a.arg(0)
        node = a.alloc(a.layouts.size(WRITE), WRITE)
        a.write(dest, struct.pack('<QQI', node, a.arg(1), a.arg(2) & 0xffffffff))
        return dest

    def dispatch(a):
        obj = a.arg(0) + a.layouts.field(WRITE, 'TaskStorage')[0]
        info = a.u64(obj + a.layouts.field('FWriteFileTask', 'TaskInfo')[0])
        path = a.wide(a.u64(obj + a.layouts.field('FWriteFileTask', 'FileName')[0]))
        if not path.endswith('.arkprofile'):
            raise Unanswered('unexpected non-profile write')
        chunks = []
        for field in ('FileContent', 'EXTRA_FileContent', 'EXTRA2_FileContent', 'EXTRA3_FileContent', 'EXTRA4_FileContent'):
            at = info + a.layouts.field('FWriteFileTaskInfo', field)[0]
            n = a.i32(at + 8)
            if n < 0 or n > a.i32(at + 12):
                raise Unanswered('invalid profile buffer')
            if n:
                chunks.append(a.read(a.u64(at), n))
        if not chunks:
            raise Unanswered('empty profile')
        files.append((path, b''.join(chunks)))
        # The contents have already been written. There is no outstanding completion event.
        a.write(a.arg(1), bytes(8))
        return a.arg(1)

    a.answer(WRITE + '::CreateTask', task)
    a.answer(WRITE + '::Setup', dispatch)
    return files
