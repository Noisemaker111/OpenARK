"""Construct a survivor's cooked parts in the empty world used by the stock spawn function."""
import json
import re
import struct
import subprocess

from ark_image import BASE, GoOn, Unanswered
from cooked import apply, class_package, package_file
from engine_calls import class_of, construct, name_bytes
from stock_creation import creation_rules
from stock_join import capture_client_calls
from stock_login import returned_text
from stock_profile import profile_writes
from stock_starts import mount_starts


def exports(package):
    path = package_file(package)
    if not path.is_file():
        raise Unanswered(f'missing package {package}')
    return json.loads(subprocess.check_output(
        ['openark', 'asset', 'dump', str(path), '--json'], text=True))['exports']


def load_data_asset(world, ref):
    """Resolve the actual object a Blueprint checks with IsValid and reads during BeginPlay."""
    a = world.ark
    pkg = class_package(ref)
    for row in exports(pkg):
        if ref == f"{row['class']}'{pkg}.{row['name']}'":
            props = {}
            world.cooked._lay(props, row['props'])
            a.assets[ref] = world.made(world.blueprints.native_class(row['class']), props)
            return
    raise Unanswered(f'missing data asset {ref}')


def component(world, actor, name, template, owner):
    """Build the native or Blueprint component and overlay its instance template."""
    a = world.ark
    cooked = world.cooked
    props = {}
    cooked._lay(props, template['props'])
    cls = template['class']
    if cls.endswith('_C'):
        packages = {class_package(r) for r in cooked.packages[owner]['refs']
                    if r.rstrip("'").endswith('.' + cls)}
        if len(packages) != 1:
            raise Unanswered(f'cannot resolve {cls} in {owner}')
        package, = packages
        ptr = world.new(world.blueprint_class(package))
        kind = world.blueprints.native_class(cooked.native(package))
        apply(a, ptr, kind, props)
    else:
        kind = world.blueprints.native_class(cls)
        ptr = world.made(kind, props)
    a.set(ptr, kind, 'Name', name_bytes(a, name))
    a.set(ptr, kind, 'Outer', actor)
    a.set(ptr, kind, 'World', world.world)
    a.set(ptr, kind, 'CachedOwner', actor)
    a.set(ptr, kind, 'bHasCachedOwner', 1)
    a.call('AActor::AddOwnedComponent', actor, ptr)
    # Run the gameplay registrations directly. No render or physics thread exists here.
    if kind == 'UPrimalInventoryComponent':
        a.call('UPrimalInventoryComponent::OnComponentCreated', ptr)
        a.call('UPrimalInventoryComponent::OnRegister', ptr)
    elif kind in ('UPrimalCharacterStatusComponent', 'UPrimalPlayerStatusComponent'):
        a.call('UActorComponent::OnRegister', ptr)
    return ptr


def prepare_pawn(world):
    """Install the Island pawn's construction nodes. The engine still runs SpawnActor,
    PostActorConstruction, PreInitializeComponents and the inventory and status code.
    """
    a = world.ark
    # RestartPlayer checks the selected class against the native root already loaded here.
    slot, = a.class_pointers['UObject']
    a.write(BASE + slot, struct.pack('<Q', a.classes['UObject']))
    a.built_parts = re.compile(a.built_parts.pattern + r'|UCapsuleComponent|U\w*SkeletalMeshComponent')
    a.set_global('ThisFramePawnSpawns', bytes(a.by_name['ThisFramePawnSpawns'][0][1]))
    a.set(world.world, 'UWorld', 'DefaultPhysicsVolume', construct(a, 'ADefaultPhysicsVolume'))
    templates = {}
    assets = set()

    def load_nodes(package):
        for p in world.cooked.chain(package):
            if p in templates:
                continue
            rows = exports(p)
            templates[p] = {r['name'] + ' (' + r['class'] + ')': r for r in rows}

    at, size, *_ = a.layouts.field('UPrimalGameData', 'PlayerCharacterGenderDefinitions')
    kind = 'FPlayerCharacterGenderDefinition'
    for i in range(0, size, a.layouts.size(kind)):
        cls = a.get(world.data + at + i, kind, 'CharacterBlueprint')
        package = a.class_names[cls]
        world.cooked.all_here(package)
        for (key, _), prop in world.cooked.defaults(package).items():
            if key == 'OverrideCheatInventoryDataAsset' and prop['value']:
                assets.add(prop['value'])
        load_nodes(package)
    for ref in sorted(assets):
        load_data_asset(world, ref)

    def attach(a):
        actor = a.arg(0)
        package = a.class_names[a.get(actor, 'UObject', 'Class')]
        if not package.startswith('/'):
            return
        if package not in templates:
            world.cooked.read([package])
            world.cooked.all_here(package)
            load_nodes(package)
        for p in reversed(world.cooked.chain(package)):
            fields = {name: offset for offset, name, *args in world.blueprints.lay_out(p)[1]}
            for node in templates[p].values():
                if node['class'] != 'SCS_Node':
                    continue
                data = {prop['name']: prop['value'] for prop in node['props']}
                name = data.get('VariableName')
                if not name:
                    continue
                template = templates[p][data['ComponentTemplate']]
                part = component(world, actor, name, template, p)
                if name in fields:
                    a.write(actor + fields[name], struct.pack('<Q', part))

    def path(a):
        obj = a.arg(0)
        if a.arg(2):
            raise Unanswered('relative path during spawn')
        if obj in a.class_names:
            return returned_text(a, world.blueprints.class_path(a.class_names[obj]))
        if a.get(obj, 'UObject', 'Outer') != world.level:
            raise Unanswered('path outside the Island level')
        index, number = struct.unpack('<ii', a.read(obj + a.layouts.field('UObject', 'Name')[0], 8))
        name = a.name_of_index[index] + (f'_{number - 1}' if number else '')
        level = world.map_name.rsplit('/', 1)[1]
        return returned_text(a, f'{world.map_name}.{level}:PersistentLevel.{name}')

    a.answer('?GetPathName@UObjectBaseUtility@@QEBA?AVFString@@PEBVUObject@@@Z', path)
    a.answer('AActor::ExecuteConstruction', attach)


def inventory_and_replication(world):
    """The stock inventory renames items, and possession multicasts the pawn's voice identity."""
    a = world.ark
    # AShooterGameMode::InitGame+0xb3, +0x14b. Local world without optional server switches.
    for flag in ('GUseStructureStasisGrid', 'GUseItemDupeCheck'):
        a.set_global(flag, bytes(1))
    counter = 'UPrimalItem::RawStat_CurrentAccumlated_AddItems'
    a.set_global(counter, bytes(a.by_name[counter][0][1]))

    create = a.handlers['StaticConstructObject']

    def register(a):
        obj = create(a)
        # UObject::Rename removes the old entry from the native outer and name tables.
        a.call('HashObject', obj)
        return obj

    a.answer('StaticConstructObject', register)
    for name in ('UPrimalItem::GenerateItemID', 'UPrimalCharacterStatusComponent::ServerSyncReplicatedValues',
                 'UPrimalCharacterStatusComponent::NetSyncMaxStatusValues'):
        rva, original = a.first_bytes[name]
        a.uc.mem_write(BASE + rva, original[:5])

    # GeneratePropertySerializeBlock+0x15 checks whether its PreLoadMap delegate is bound.
    a.write(BASE + 0x498e82c, bytes(1))

    def reflect(a):
        # The serializer looks up this one named property in PropertyLink. Resolve it from
        # the Windows layout before letting stock build the serialization block and cache.
        cls = a.arg(0)
        name = a.name_of_index[a.u32(a.arg(1))]
        kind = a.class_names[cls]
        if kind.startswith('/'):
            kind = world.blueprints.native_class(world.cooked.native(kind))
        prop = world.blueprints.member(kind, name)
        a.set(prop, 'UProperty', 'Outer', class_of(a, kind))
        world.blueprints._link(cls, [prop])
        return GoOn(serialize)

    a.answer('GeneratePropertySerializeBlock', reflect)
    serialize = a.original('GeneratePropertySerializeBlock')


def creation_call(world, name, params):
    """Copy arguments while the native RPC block is still on the stack."""
    a = world.ark
    if name == 'ClientRefreshDinoOrderGroup':
        # Index, FDinoOrderGroup (string, classes, dinos), selected group.
        index, selected = a.i32(params), a.i32(params + 56)
        counts = [a.i32(params + offset) for offset in (16, 32, 48)]
        if any(counts):
            raise Unanswered('nonempty order group on a new account')
        return ['group', index, selected, *counts]
    if name == 'ClientSetRotation':
        pitch, yaw, roll, reset = struct.unpack('<3fB', a.read(params, 13))
        return ['turn', pitch, yaw, roll, bool(reset)]
    if name == 'ClientNotifyRespawned':
        return ['notify', a.u64(params), bool(a.read(params + 8, 1)[0])]
    if name == 'ClientClearTribeRequest':
        return ['clear']
    if name == 'ClientRestart':
        return ['restart', a.u64(params)]
    raise Unanswered(f'unknown reply during creation {name}')


def prepare_creation(world):
    a = world.ark
    creation_rules(world)
    writes = profile_writes(world)
    ground, starts, counts = mount_starts(world)
    prepare_pawn(world)
    inventory_and_replication(world)
    calls = []
    a.notes.append(calls)
    capture_client_calls(world, calls, creation_call)
    return ground, starts, counts, writes, calls


def create(world, pc, ps, request, draws, writes, calls, observe=None):
    """Continue the same controller and state from Join through the stock restart."""
    a = world.ark
    if a.get(pc, 'AController', 'Pawn') or a.get(ps, 'AShooterPlayerState', 'MyPlayerData'):
        raise Unanswered('already has a survivor')
    a.set_global('GConstructedObject', bytes(8))
    a.set_global('GIsInConstructor', bytes(4))
    a.rolls = list(draws)

    def inspect(_):
        return observe(*possession(a, pc, ps, writes, calls))

    # The replicated config has no hair-style indices. A reused stack carries the bytes
    # of earlier RPCs in those slots through the native conversion to the full config.
    result = a.call('AShooterPlayerState::ServerRequestCreateNewPlayer_Implementation', ps, request,
                    observe=inspect if observe else None, fresh_stack=True)
    return result if observe else possession(a, pc, ps, writes, calls)


def possession(a, pc, ps, writes, calls):
    pawn = a.get(pc, 'AController', 'Pawn')
    if not pawn or not writes or not a.get(ps, 'AShooterPlayerState', 'MyPlayerData'):
        raise Unanswered('stock did not create a survivor and save its profile')
    if a.get(pawn, 'APawn', 'Controller') != pc or a.get(pawn, 'APawn', 'PlayerState') != ps:
        raise Unanswered('incomplete possession')
    for field in ('MyInventoryComponent', 'MyCharacterStatusComponent', 'RootComponent'):
        if not a.get(pawn, 'AShooterCharacter', field):
            raise Unanswered(f'missing {field} on the new pawn')
    status = a.get(pawn, 'AShooterCharacter', 'MyCharacterStatusComponent')
    if not all(a.get(status, 'UActorComponent', key) for key in ('bRegistered', 'bHasBeenInitialized')):
        raise Unanswered('stock survivor status did not initialize')
    replies = []
    for obj, row in calls:
        target = {'group': ps, 'clear': pawn}.get(row[0], pc)
        if obj != target:
            raise Unanswered(f'wrong target of {row[0]}')
        if row[0] in ('notify', 'restart'):
            row = [row[0], row[1] == pawn, *row[2:]]
        replies.append(row)
    return pawn, replies
