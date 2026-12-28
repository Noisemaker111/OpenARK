"""Compare the full first spawn for each Island region and keep the first client's world live."""
import random
import struct
import sys

from ark_image import Unanswered
from evening import REGIONS
from stock_creation import CONFIG, read_request
from stock_join import player_state
from stock_pawn import create, prepare_creation
from stock_starts import wire_transform, wire_turn


def strings(*values):
    return [str(v).lower() if isinstance(v, bool) else str(v) for v in values]


def bits(values):
    return strings(*struct.unpack(f'<{len(values)}I', struct.pack(f'<{len(values)}f', *values)))


def account(a, obj, kind, field):
    ptr = a.u64(obj + a.layouts.field(kind, field)[0])
    if not ptr:
        return ''
    buf = a.alloc(a.layouts.size('FString'), 'FString')
    a.call('FUniqueNetIdSteamOrEOS::ToString', ptr, buf)
    return a.wide(a.u64(buf))


def appearance(a, pawn):
    values = []
    for field in ('BodyColors', 'RawBoneModifiers'):
        at, size, *_ = a.layouts.field('AShooterCharacter', field)
        values.extend(struct.unpack(f'<{size // 4}I', a.read(pawn + at, size)))
    return ['look', ','.join(map(str, values))]


def stock_result(world, pc, ps, pawn, replies, starts, zone):
    a = world.ark
    character = 'AShooterCharacter'
    pdata = ps + a.layouts.field('AShooterPlayerState', 'MyPlayerDataStruct')[0]
    config = pdata + a.layouts.field('FPrimalPlayerDataStruct', 'MyPlayerCharacterConfig')[0]
    kind = 'FPrimalPlayerCharacterConfigStruct'
    selected = a.get(config, kind, 'PlayerSpawnRegionIndex')
    if selected != zone:
        raise Unanswered('stock did not keep the requested region')
    root = a.get(pawn, character, 'RootComponent')
    offset = a.layouts.field('USceneComponent', 'ComponentToWorld')[0]
    transform = struct.unpack('<12f', a.read(root + offset, 48))
    position = transform[4:7]
    if not any(a.get(start, 'APlayerStart', 'SpawnPointRegion') == zone
               and struct.pack('<3f', *point) == struct.pack('<3f', *position)
               for start, (point, _) in starts.items()):
        raise Unanswered('stock pawn did not land on a start in the chosen region')
    coords = bits(wire_transform(a, position, transform[:4]))
    package = a.class_names[a.get(pawn, character, 'Class')]
    base, cls = world.blueprints.class_path(package).rsplit('.', 1)
    _, _, login, _, survivor = player_state(world, pc, ps)

    def value(field):
        return a.get(pawn, character, field)

    def text(field):
        ptr = a.u64(pawn + a.layouts.field(character, field)[0])
        return a.wide(ptr) if ptr else ''

    calls = []
    for row in replies:
        if row[0] == 'turn':
            calls.append(['turn', *bits(wire_turn(a, row[1:4])), *strings(row[4])])
        else:
            calls.append(strings(*row))
    if ([r[0] for r in calls] != ['group'] * 10 + ['notify', 'clear', 'restart', 'turn', 'turn']
            or ['notify', 'true', 'true'] not in calls or ['restart', 'true'] not in calls):
        raise Unanswered('stock did not hand over a fresh pawn')
    return [
        *calls[:10], appearance(a, pawn), ['pawn', f'{base}.Default__{cls}', *coords],
        *calls[10:], ['created', *survivor[1:]],
        strings('selection', selected, bool(a.get(config, kind, 'bIsFemale')), login[2],
                account(a, pdata, 'FPrimalPlayerDataStruct', 'UniqueID')),
        strings('links', a.get(pc, 'AActor', 'TargetingTeam'), a.get(ps, 'AActor', 'TargetingTeam'),
                value('TargetingTeam'), value('LinkedPlayerDataID'), value('PlayerState') == ps,
                value('Controller') == pc, a.get(pc, 'AController', 'Pawn') == pawn),
        strings('profile', text('PlayerName'), text('PlatformProfileName'),
                account(a, pawn, character, 'PlatformProfileID'), value('UniqueNetIdTypeHash'), text('VivoxUsername')),
        strings('body', value('Role'), value('RemoteRole'), bool(value('bIsDead')),
                bool(value('bIsSleeping')), bool(value('bIsConnected'))),
    ]


def observations(rows):
    result = dict(selection=[], pawn=[], position=[], facing=[])
    for row in rows:
        if row[0] == 'pawn':
            if len(row) != 6:
                raise Unanswered('incomplete pawn header')
            result['pawn'].append(row[:2])
            result['position'].extend(row[2:5])
            result['facing'].append(row[5])
        elif row[0] == 'turn':
            result['facing'].append(row)
        elif row[0] in ('created', 'selection'):
            result['selection'].append(row)
        else:
            result['pawn'].append(row)
    return result


def compare_region(session, zone, prepared):
    conn, pc, ps = session['joined'][zone]
    world = conn.world
    a = world.ark
    events = session['events'][zone]
    first = next((i for i, row in enumerate(events) if row[0] == 'request'), None)
    if first is None or len(events) < first + 3 or events[first + 1] != ['choose', str(zone)]:
        raise Unanswered('missing creation choice')
    request = read_request(a, events[first])
    if a.get(request, CONFIG, 'PlayerSpawnRegionIndex') != zone:
        raise Unanswered('wire request for a different region')
    draw = events[first + 2]
    if len(draw) != 4 or draw[0] != 'draw':
        raise Unanswered('missing draw for the start')
    utc, ms, pick = map(int, draw[1:])
    if not 0 <= pick < 32768:
        raise Unanswered('invalid CRT draw')
    # Supply identical randomness. The generator in the image still selects the colours
    # and generates the new ID. No observed pawn or team field contributes to its inputs.
    sid = int(player_state(world, pc, ps)[2][1])
    stream = (sid << 1) | 1
    state = (((utc ^ ms) + stream) * 0x5851f42d4c957f2d + stream) % (1 << 64)
    a.set_global('UVictoryCore::PCGRandom', struct.pack('<QQ', state, stream))
    rng = random.Random(utc ^ ms)
    # The continuing player also rolls during periodic status updates while resting.
    draws = [pick, *(rng.randrange(32768) for _ in range(512 if zone == 0 else 128))]
    ground, starts, counts, writes, calls = prepared
    if set(counts) != set(REGIONS) or calls or writes:
        raise Unanswered('not a fresh Island choice')

    def observe(pawn, replies):
        return stock_result(world, pc, ps, pawn, replies, starts, zone)

    if zone == 0:
        pawn, replies = create(world, pc, ps, request, draws, writes, calls)
        session.update(pawn=pawn, ground=ground, writes=writes, starts=starts)
        stock = observe(pawn, replies)
    else:
        stock = create(world, pc, ps, request, draws, writes, calls, observe=observe)
        ground.asked.clear()
    end = next((i for i in range(first + 3, len(events)) if events[i][0] == 'acknowledge'), len(events))
    actual = events[first + 3:end]
    if [r[0] for r in actual] != [r[0] for r in stock]:
        raise Unanswered(f'missing, extra or out of order spawn event in region {zone}')
    if stock != actual:
        diff = next(x[0] for x, y in zip(stock, actual) if x != y)
        print(f'Region {zone} differs at {diff}', file=sys.stderr)
    return observations(stock), observations(actual)


def run(session, lifetime):
    expected, observed, prepared = {}, {}, {}
    try:
        # Every alternative is a first arrival. Region zero continues into the next action.
        for zone in reversed(REGIONS):
            world = session['joined'][zone][0].world
            if world not in prepared:
                prepared[world] = prepare_creation(world)
            expected[zone], observed[zone] = compare_region(session, zone, prepared[world])
    except Unanswered as error:
        print(f'Spawn incomplete. {error}', file=sys.stderr)
        return {}, {}
    return expected, observed
