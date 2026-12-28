"""Read a creation request with the server image's bit reader and its replicated config layout."""
import struct
import time

from ark_image import BASE, Unanswered

CONFIG = 'FPrimalPlayerCharacterConfigStructReplicated'


def actor_request(a, row, expected, limit, index, component=None):
    label, bits, numbers = row
    data = bytes(map(int, numbers.split(',')))
    n = int(bits)
    if label != expected or n <= 0 or (n + 7) // 8 != len(data):
        raise Unanswered('invalid actor bunch length')
    raw = a.alloc(len(data), note='actor request')
    a.write(raw, data)
    reader = a.alloc(a.layouts.size('FBitReader'), 'FBitReader')
    a.call('FBitReader::FBitReader', reader, raw, n)

    def number(fn, *args):
        dest = a.alloc(4)
        a.call(fn, reader, dest, *args)
        if a.get(reader, 'FBitReader', 'ArIsError'):
            raise Unanswered('invalid actor header')
        return a.u32(dest)

    def length():
        size = number('FArchive::SerializeIntPacked')
        if size != n - a.get(reader, 'FBitReader', 'Pos'):
            raise Unanswered('unexpected actor block size')

    if number('FBitReader::SerializeBits', 2) != (2 if component is None else 0):
        raise Unanswered('unexpected actor RPC target')
    if component is not None:
        component(reader, number)
    length()
    if number('FBitReader::SerializeInt', limit) != index:
        raise Unanswered('unexpected actor RPC')
    length()
    return reader, n, number


def read_request(a, row):
    # FClassNetCacheMgr::GetClassNetCache, ShooterPlayerState.ServerRequestCreateNewPlayer
    reader, n, number = actor_request(a, row, 'request', 106, 82)
    if not number('FBitReader::SerializeBits', 1):
        raise Unanswered('absent character configuration')
    config = a.alloc(a.layouts.size(CONFIG), CONFIG)
    for name in ('bIsFemale', 'BodyColors', 'PlayerCharacterName', 'RawBoneModifiers',
                 'PlayerSpawnRegionIndex', 'MerpersonAttribute'):
        offset, size, _, width, _ = a.layouts.field(CONFIG, name)
        if name == 'PlayerCharacterName':
            a.call('??6@YAAEAVFArchive@@AEAV0@AEAVFString@@@Z', reader, config + offset)
        else:
            a.call('FBitReader::SerializeBits', reader, config + offset, width or size * 8)
    if a.get(reader, 'FBitReader', 'ArIsError') or a.get(reader, 'FBitReader', 'Pos') != n:
        raise Unanswered('incomplete survivor configuration')
    return config


def creation_rules(world):
    a = world.ark
    # The small world permits selection. The map's start actors determine available regions.
    a.set(world.state, 'AShooterGameState', 'bAllowSpawnPointSelection', 1)
    # The shared world routes RandInt to an explicit list of rolls. Character validation
    # draws from the cooked palettes itself, including when a channel was left black.
    def timestamp(a):
        now = int(time.time())
        if a.arg(0):
            a.write(a.arg(0), struct.pack('<q', now))
        return now

    a.handlers['MSVCR120!_time64'] = timestamp
    rva, original = a.first_bytes['UVictoryCore::RandInt']
    a.uc.mem_write(BASE + rva, original[:5])


def validate(world, rows):
    """Use each transmitted configuration, including its region, as input to the game mode."""
    a = world.ark
    kind = 'FPrimalPlayerCharacterConfigStruct'
    creation_rules(world)
    results = {}
    for region, events in rows.items():
        requests = [r for r in events if r[0] == 'request']
        if len(requests) != 1:
            raise Unanswered('expected one creation request')
        request = read_request(a, requests[0])
        full = a.alloc(a.layouts.size(kind), kind)
        checked = a.alloc(a.layouts.size(kind), kind)
        a.call(CONFIG + '::GetPlayerCharacterConfig', request, full)
        if a.call('AShooterGameMode::ValidateCharacterConfig', world.mode, checked, full) != checked:
            raise Unanswered('missing validated character')
        name = checked + a.layouts.field(kind, 'PlayerCharacterName')[0]
        results[region] = dict(
            region=a.get(checked, kind, 'PlayerSpawnRegionIndex'),
            name=a.wide(a.u64(name)) if a.i32(name + 8) else '',
            female=bool(a.get(checked, kind, 'bIsFemale')),
            request=request, checked=checked,
        )
    return results
