"""Place an Island resource beside the same survivor and use it through the stock controller."""
import struct

from ark_image import BASE, GoOn, Unanswered
from cooked import class_package
from engine_calls import class_of
from harvest_questions import KIND, NODE, STATUS, hurt_by
from questions import dice
from step_02 import bits, strings
from step_03 import advance, inventory_reply
from stock_creation import actor_request
from stock_join import capture_client_calls
from stock_profile import FIELDS

MESH = 'UInstancedStaticMeshComponent'


def read_use(a, row, owner_path, package_guid):
    """Read the whole inline object chain, including the map package ID."""
    reader, n, number = actor_request(a, row, 'gather', 363, 283)

    def take(width):
        return number('FBitReader::SerializeBits', width)

    def name():
        text = a.alloc(a.layouts.size('FString'), 'FString')
        a.call('??6@YAAEAVFArchive@@AEAV0@AEAVFString@@@Z', reader, text)
        return a.wide(a.u64(text))

    chain = owner_path.split('.')
    if not take(1) or any(take(32) != 1 for _ in chain) or take(32):
        raise Unanswered('expected a named foliage actor')
    package = name()
    guid = ''.join(f'{take(32):08X}' for _ in range(4))
    if guid != package_guid or [package, *(name() for _ in chain[1:])] != chain:
        raise Unanswered('wrong gathering target')
    pick = take(32) if take(1) else 0
    if a.get(reader, 'FBitReader', 'ArIsError') or a.get(reader, 'FBitReader', 'Pos') != n:
        raise Unanswered('incomplete use request')
    return pick


def read_visible(a, row, package):
    reader, n, number = actor_request(a, row, 'visible', 363, 105)

    def take(width):
        return number('FBitReader::SerializeBits', width)

    if not take(1) or take(1):
        raise Unanswered('expected a named sublevel')
    text = a.alloc(a.layouts.size('FString'), 'FString')
    a.call('??6@YAAEAVFArchive@@AEAV0@AEAVFString@@@Z', reader, text)
    if a.wide(a.u64(text)) != package or take(32) or not take(1):
        raise Unanswered('wrong visible sublevel')
    if a.get(reader, 'FBitReader', 'ArIsError') or a.get(reader, 'FBitReader', 'Pos') != n:
        raise Unanswered('incomplete visibility request')


def item_properties(w, package):
    """The item destructor walks its Blueprint properties and native fields."""
    a, bp = w.ark, w.blueprints
    w.default_item(package)
    props = []
    for parent in w.cooked.chain(package):
        path = bp.class_path(parent)
        props.extend(bp.things[path + '.' + label] for _, label, *_ in bp.lay_out(parent)[1])
    active = False
    for row in FIELDS.read_text().splitlines():
        if not row.startswith(' '):
            active = row.startswith('PrimalItem<')
        elif active:
            prop = bp.member('UPrimalItem', row[1:].split(' ')[0])
            a.set(prop, 'UProperty', 'Outer', class_of(a, 'UPrimalItem'))
            props.append(prop)
    bp._link(w.blueprint_class(package), props)


def prepare(w):
    """A live object array with no deletion, exit or garbage collection in progress."""
    a = w.ark
    a.set_global('Internal::GObjInitialized', bytes([1]))
    for flag in ('GIsCriticalError', 'GIsGarbageCollecting', 'GExitPurge', 'bDontRefreshUploadTime'):
        a.set_global(flag, bytes(1))
    table = BASE + a.rva('GUObjectArray')
    start, size, *_ = a.layouts.field('FUObjectArray', 'ObjObjects')
    a.write(table, bytes(start))
    a.write(table + start + size, bytes(a.layouts.size('FUObjectArray') - start - size))
    a.set_global('GUObjectAllocator', bytes(a.layouts.size('FUObjectAllocator')))
    for stat in a.by_name:
        if stat.startswith('UPrimalItem::RawStat_CurrentAccumlated_'):
            a.set_global(stat, bytes(a.by_name[stat][0][1]))
    w._tree('InternalSimpleOctree', 0, 'FOctreeElementSimple *,FInternalSimpleOctreeSemantics')
    # The native copy constructor sets individual bits in a fresh destination.
    # Initialise the backing word before it reads the unused bits.
    ctor = '??0FMultiUseEntry@@QEAA@AEBU0@@Z'

    def copy(a):
        off, width, *_ = a.layouts.field('FMultiUseEntry', 'bHideFromUI')
        a.write(a.arg(0) + off, bytes(width))
        return GoOn(original)

    a.answer(ctor, copy)
    original = a.original(ctor)


def patch(w, pc, pawn, row):
    a = w.ark
    label, path, _, index, scale, x, y, z, _ = row
    level, _, outer, owner_name, component = path.split('.')
    if label != 'resource' or outer != 'PersistentLevel':
        raise Unanswered('expected an Island map component')
    if level != '/Game/Maps/TheIslandSubMaps/B2_Near_WIP':
        raise Unanswered('unexpected harvest patch')
    w.cooked.read([level])
    entry, = [e for e in w.cooked.packages[level]['exports'] if e['name'] == component and e['outer'] == owner_name]
    placed = {p['name']: p['value'] for p in entry['props']}
    package = class_package(placed['AttachedComponentClass'])
    if package != '/Game/PrimalEarth/CoreBlueprints/HarvestComponents/RockHarvestComponent':
        raise Unanswered('expected a loose stone')
    props = w.cooked.defaults(package)

    def value(key, default=()):
        return props.get((key, 0), {'value': default})['value']

    owner = w.made('AInstancedFoliageActor', {})
    a.set(owner, 'AActor', 'Outer', w.level)
    obj = w.thing(KIND, package)
    mesh = w.made('U' + entry['class'], {})
    for kind, ptr in ((KIND, obj), (MESH, mesh)):
        for key, v in [('Outer', owner), ('World', w.world), ('CachedOwner', owner), ('bHasCachedOwner', 1)]:
            a.set(ptr, kind, key, v)
    camera = w.made('AShooterPlayerCameraManager', {})
    a.set(pc, 'APlayerController', 'PlayerCameraManager', camera)
    a.set(camera, 'APlayerCameraManager', 'PCOwner', pc)
    view = camera + a.layouts.field('APlayerCameraManager', 'CameraCache')[0] + a.layouts.field('FCameraCacheEntry', 'POV')[0]
    root = a.get(pawn, 'AShooterCharacter', 'RootComponent')
    center = root + a.layouts.field('USceneComponent', 'ComponentToWorld')[0] + 16
    a.write(view + a.layouts.field('FMinimalViewInfo', 'Location')[0], a.read(center, 12))
    for key in ('HarvestResourceEntries', 'BaseHarvestResourceEntries'):
        for resource in value(key):
            if item := class_package(resource.get('ResourceItem')):
                item_properties(w, item)
    hurt_by(w, class_package(value('UseHarvestDamageType', '')), {})
    node = a.alloc(a.layouts.size(NODE), NODE)
    a.call(NODE + '::' + NODE, node, obj)
    a.set(node, NODE, 'ParentHarvestingComponent', obj)
    point, rotation = a.alloc(12, 'FVector'), a.alloc(12, 'FRotator')
    a.write(point, struct.pack('<III', int(x), int(y), int(z)))
    i = int(index)
    count, words = placed['NumBuiltInstances'], placed['InstancesVisibility']
    if not 0 <= i < count or len(words) != (count + 31) // 32:
        raise Unanswered('wrong resource instance')
    a.call(NODE + '::SetAttachedTo', node, mesh, i, point, struct.unpack('<f', struct.pack('<I', int(scale)))[0], 0, rotation)
    a.set(mesh, MESH, 'AttachedComponentClass', w.blueprint_class(package))

    def array(name, length, stride):
        buf = a.alloc(length * stride)
        a.write(mesh + a.layouts.field(MESH, name)[0], struct.pack('<Qii', buf, length, length))
        return buf

    array('PerInstanceSMData', count, a.layouts.size('FInstancedStaticMeshInstanceData'))
    a.write(array('InstanceAttachedComponents', count, 8) + i * 8, struct.pack('<Q', node))
    visibility = array('InstancesVisibility', len(words), 4)
    a.write(visibility, struct.pack(f'<{len(words)}I', *words))
    return owner, mesh, node, visibility, len(words)


def gather(session):
    w, pc, pawn = session['connection'].world, session['pc'], session['pawn']
    a, status = w.ark, session['status']
    rows, i = session['events'][0], session['next_event']
    resource, visible, request = rows[i:i+3]
    i += 3
    path = resource[1]
    read_visible(a, visible, path.split('.')[0])
    pick = read_use(a, request, path.rsplit('.', 1)[0], resource[2])
    prepare(w)
    owner, mesh, node, visibility, count = patch(w, pc, pawn, resource)
    calls = []
    a.notes.append(calls)

    def decode(world, name, p):
        if name == 'ClientAddActorItem':
            return inventory_reply(world, name, p)
        if name == 'ClientUpdateItemQuantity':
            return a.u64(p), strings('quantity', True, *struct.unpack('<IIi', a.read(p + 8, 12)))
        if name == 'PlayUseHarvestAnimation':
            return session['weapon'], ['swing']
        raise Unanswered(f'unexpected hand harvest call {name}')

    capture_client_calls(w, calls, decode, extra=('PlayUseHarvestAnimation',))
    a.rolls[:] = dice(int(resource[-1]), 2048)
    a.call('AShooterPlayerController::ServerMultiUse_Implementation', pc, owner, pick)
    advance(w, a.get(w.world, 'UWorld', 'FrameCounter') + 1)
    a.call(STATUS + '::TickStatus', status, 1/30, 1)
    a.call(STATUS + '::ServerSyncReplicatedValues', status)
    ids = session['item_ids']
    expected, actual = [], []
    for who, (target, reply) in calls:
        live = rows[i]
        i += 1
        if live[0] != reply[0]:
            raise Unanswered(f'expected {reply[0]}, received {live[0]}')
        if reply[0] == 'swing':
            if who != session['weapon'] or target != who:
                raise Unanswered('wrong weapon')
        else:
            if who != pc or target != session['inventory']:
                raise Unanswered('wrong harvest inventory')
            field = 3 if reply[0] == 'item' else 2
            client_id, stock_id = (tuple(r[field:field+2]) for r in (live, reply))
            if reply[0] == 'item':
                if client_id in ids or stock_id in ids.values() or not any(map(int, client_id)) or not any(map(int, stock_id)):
                    raise Unanswered('invalid new item ID')
                ids[client_id] = stock_id
            if ids.get(client_id) != stock_id:
                raise Unanswered('wrong stack updated')
            reply[field:field+2] = client_id
        expected.append(reply)
        actual.append(live)
    if [r[0] for r in expected] != ['item', 'quantity', 'swing']:
        raise Unanswered('incomplete hand pickup')
    if a.get(node, NODE, 'CurrentHarvestHealth') > 0:
        raise Unanswered('no depletion')
    hidden, seen = [], []
    for word in range(count):
        hidden.append(strings('instances', path.lower(), word, a.u32(visibility + 4 * word)))
        tag, component, offset, value = rows[i]
        seen.append([tag, component.lower(), offset, value])
        i += 1
    word, bit = divmod(int(resource[3]), 32)
    if int(hidden[word][3]) & (1 << bit):
        raise Unanswered('stock did not hide the depleted instance')
    expected.append(strings('harvest', *bits([a.get(status, STATUS, 'ReplicatedExperiencePoints')]),
                            a.get(status, STATUS, 'BaseCharacterLevel'), a.get(status, STATUS, 'ExtraCharacterLevel')))
    actual.append(rows[i])
    session.update(next_event=i+1, resource=(owner, mesh, node))
    return expected, actual, hidden, seen
