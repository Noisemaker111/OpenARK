"""Acknowledge the new body and compare its initial inventory, control and wake timer."""
import struct
import sys

from ark_image import Unanswered
from step_02 import bits, strings
from stock_creation import actor_request
from stock_join import capture_client_calls


def decode(a, row, guid):
    # FClassNetCacheMgr::GetClassNetCache on ShooterPlayerController and PlayerPawnTest.
    label = row[0]
    limit, index = {'acknowledge': (363, 89), 'inventory': (363, 299), 'hands': (223, 119)}[label]
    reader, n, number = actor_request(a, row, label, limit, index)

    def take(width):
        return number('FBitReader::SerializeBits', width)

    if label == 'acknowledge':
        if not take(1) or take(32) != guid:
            raise Unanswered('acknowledged the wrong pawn')
    elif label == 'inventory':
        if not take(1) or take(32) != 1 or take(32) != guid:
            raise Unanswered('expected a named component under this pawn')
        name = a.alloc(a.layouts.size('FString'), 'FString')
        a.call('??6@YAAEAVFArchive@@AEAV0@AEAVFString@@@Z', reader, name)
        if a.wide(a.u64(name)) != 'PrimalInventory1' or not take(1) or not take(1):
            raise Unanswered('expected the first full inventory')
    if a.get(reader, 'FBitReader', 'Pos') != n or a.get(reader, 'FBitReader', 'ArIsError'):
        raise Unanswered('incomplete wake request')


def item_fields(a, arg):
    kind = 'FItemNetInfo'
    flags = [bool(a.get(arg, kind, key)) for key in (
        'bIsBlueprint', 'bIsEngram', 'bAllowRemovalFromInventory', 'bHideFromInventoryDisplay')]
    durability = bits([a.get(arg, kind, 'ItemDurability')])
    data = arg + a.layouts.field(kind, 'CustomItemDatas')[0]
    count = a.i32(data + 8)
    if count == 0:
        return [*flags, *durability, '', '', '']
    item = a.u64(data)
    name = item + a.layouts.field('FCustomItemData', 'CustomDataName')[0]
    values = item + a.layouts.field('FCustomItemData', 'CustomDataStrings')[0]
    if count != 1 or a.name_of_index[a.u32(name)] != 'InitData' or a.i32(values + 8) != 3:
        raise Unanswered('unknown initial item data')
    start = a.u64(values)
    return [*flags, *durability, *(a.wide(a.u64(start + i * a.layouts.size('FString'))) for i in range(3))]


def inventory_reply(world, name, params):
    a = world.ark
    inv = a.u64(params)
    arg = params + 8
    if name == 'ClientAddActorItem':
        cls = world.blueprints.class_path(a.class_names[a.u64(arg)])
        flags = arg + a.layouts.size('FItemNetInfo')
        equip, hud = struct.unpack('<??', a.read(flags, 2))
        # GetItemNetInfo stores quantity minus one and slot plus one.
        item_id = arg + a.layouts.field('FItemNetInfo', 'ItemID')[0]
        return inv, strings('item', True, cls, *struct.unpack('<II', a.read(item_id, 8)),
                            a.get(arg, 'FItemNetInfo', 'ItemQuantity') + 1,
                            a.get(arg, 'FItemNetInfo', 'SlotIndex') - 1, equip, hud, *item_fields(a, arg))
    if name in ('ClientStartReceivingActorItems', 'ClientFinishedReceivingActorItems'):
        return inv, strings(name, True, bool(a.read(arg, 1)[0]))
    if name == 'ClientSendFolderData':
        return inv, strings(name, True, a.i32(arg + 8))
    raise Unanswered(f'unexpected call while waking {name}')


def player_status(a, status):
    kind = 'UPrimalCharacterStatusComponent'
    a.call(kind + '::ServerSyncReplicatedValues', status)
    values = [strings('level', a.get(status, kind, 'BaseCharacterLevel'),
                      a.get(status, kind, 'ExtraCharacterLevel'),
                      *bits([a.get(status, kind, 'ReplicatedExperiencePoints')]))]
    for key in ('MaxStatusValues', 'ReplicatedCurrentStatusValues'):
        at, size, *_ = a.layouts.field(kind, key)
        values.append([key, ','.join(map(str, struct.unpack(f'<{size // 4}I', a.read(status + at, size))))])
    return values


def advance(world, frame, seconds=1 / 30):
    a = world.ark
    a.set_global('GFrameCounter', struct.pack('<Q', frame))
    a.set(world.world, 'UWorld', 'FrameCounter', frame)
    a.set(world.world, 'UWorld', 'TimeSeconds', frame / 30)
    a.call('FTimerManager::Tick', a.get(world.world, 'UWorld', 'TimerManager'), seconds)


def wake(session):
    world = session['connection'].world
    pc, pawn = session['pc'], session['pawn']
    a = world.ark
    initial = session['events'][0]
    begin = next(i for i, row in enumerate(initial) if row[0] == 'acknowledge')
    rows = initial[begin:]
    if len(rows) < 11 or [r[0] for r in rows[:7]] != [
            'acknowledge', 'targets', 'rise', 'level', 'MaxStatusValues', 'ReplicatedCurrentStatusValues', 'inventory']:
        raise Unanswered('missing initial wake messages')
    hands = next(i for i, row in enumerate(rows) if row[0] == 'hands')
    if [r[0] for r in rows[hands:hands+3]] != ['hands', 'weapon', 'ready']:
        raise Unanswered('missing weapon or control')
    guid = int(rows[1][1])
    if guid <= 1 or guid & 1:
        raise Unanswered('no pawn ID')
    for row in (rows[0], rows[6], rows[hands]):
        decode(a, row, guid)

    def get(key):
        return a.get(pawn, 'AShooterCharacter', key)

    def flags():
        return strings('rise', bool(get('bPlayFirstSpawnAnim')), bool(get('bPlaySpawnAnim')))

    inv = get('MyInventoryComponent')
    calls, registered, forced = [], [], []
    a.notes.extend([calls, registered, forced])
    capture_client_calls(world, calls, inventory_reply)
    # Observe the work handed to the engine's thread pool and network driver. The game
    # timers, actor construction, weapon switch and inventory calls still execute here.
    a.answer('FTickFunction::RegisterTickFunction', lambda a: registered.append(a.arg(0)))
    a.answer('AActor::ForceReplicateNow', lambda a: forced.append(a.arg(0)))
    first = flags()
    status = player_status(a, get('MyCharacterStatusComponent'))
    a.call('APlayerController::ServerAcknowledgePossession_Implementation', pc, pawn)
    if a.get(pc, 'APlayerController', 'AcknowledgedPawn') != pawn:
        raise Unanswered('stock refused possession')
    a.call('AShooterPlayerController::ServerRequestActorItems_Implementation', pc, inv, 1, 1)
    start = a.get(world.world, 'UWorld', 'FrameCounter')
    for tick in range(1, 19):
        if tick == 2:
            a.call('AShooterCharacter::ServerGiveDefaultWeapon_Implementation', pawn)
        advance(world, start + tick)
        a.call('UPrimalCharacterStatusComponent::TickStatus', get('MyCharacterStatusComponent'), 1 / 30, 1)
    if flags() != strings('rise', False, False) or first == flags():
        raise Unanswered('stock did not begin and finish getting up')
    weapon = get('CurrentWeapon')
    if not weapon or pawn not in forced:
        raise Unanswered('stock did not equip the survivor')
    cls = a.class_names[a.get(weapon, 'AShooterWeapon', 'Class')]
    package, name = world.blueprints.class_path(cls).rsplit('.', 1)
    equipment = []
    for who, (component, row) in calls:
        if who != pc or component != inv:
            raise Unanswered('inventory reply to the wrong actor')
        equipment.append(row)
    live = rows[7:hands]
    if [r[0] for r in live] != [r[0] for r in equipment]:
        raise Unanswered(f'first inventory sequence differs, stock {len(equipment)}, Blood {len(live)}')
    # Generated keys need a unique, stable correspondence for later item requests.
    ids = {}
    for stock, actual in zip(equipment, live):
        if stock[0] == 'item':
            key, value = tuple(actual[3:5]), tuple(stock[3:5])
            if key in ids or value in ids.values() or not any(map(int, key)) or not any(map(int, value)):
                raise Unanswered('missing or duplicate inventory ID')
            ids[key] = value
            stock[3:5] = key
    if not ids:
        raise Unanswered('no starter inventory')
    equipment.append(strings('weapon', f'{package}.Default__{name}',
                             a.get(weapon, 'AShooterWeapon', 'Owner') == pawn,
                             a.get(weapon, 'AShooterWeapon', 'MyPawn') == pawn))
    ready = strings('ready', 18, get('CurrentWeapon') == weapon, get('Controller') == pc,
                    bool(get('bIsSleeping')), bool(get('bIsDead')))
    session.update(item_ids=ids, weapon=weapon, inventory=inv, next_event=begin + hands + 3)
    expected = dict(control=[first, ready], status=status, equipment=equipment)
    observed = dict(control=[rows[2], rows[hands+2]], status=rows[3:6], equipment=[*live, rows[hands+1]])
    for key in expected:
        if expected[key] != observed[key]:
            print(f'Wake differs at {key}', file=sys.stderr)
    return {0: expected}, {0: observed}


def run(session, lifetime):
    try:
        return wake(session)
    except (Unanswered, StopIteration, IndexError, ValueError) as error:
        print(f'Wake incomplete. {error}', file=sys.stderr)
        return {}, {}
