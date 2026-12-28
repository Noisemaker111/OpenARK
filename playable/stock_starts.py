"""Ask the stock chooser about the first arrival in an empty Island world.

Only the map, game executable and symbols supply the answers. No positions are kept.
"""
import json
import struct
import subprocess
from collections import Counter

from ark_image import Unanswered
from cooked import CONTENT
from engine_calls import construct
from ground import Ground


def transforms():
    path = CONTENT / 'Maps/TheIslandSubMaps/TheIsland.umap'
    data = subprocess.check_output(['openark', 'asset', 'dump', str(path), '--json'], text=True)
    exports = json.loads(data)['exports']
    capsules = {(e['outer'], e['name']): e for e in exports if e['class'] == 'CapsuleComponent'}
    for actor in exports:
        if actor['class'] != 'PlayerStart' or actor['default']:
            continue
        fields = {p['name']: p['value'] for p in actor['props']}
        root = capsules[actor['name'], fields['RootComponent'].split(' (')[0]]
        transform = next(p['value'] for p in root['props'] if p['name'] == 'ComponentToWorld')
        point = tuple(transform['Translation'][k] for k in 'XYZ')
        rotation = transform.get('Rotation', {'W': 1})
        yield fields.get('SpawnPointRegion', -1), point, tuple(rotation.get(k, 0) for k in 'XYZW')


def wire_transform(a, position, quaternion):
    """Round-trip as UPackageMapClient::SerializeNewActor does on opening a pawn channel."""
    def new(kind):
        return a.alloc(a.layouts.size(kind), kind)

    vec, quat, rot = new('FVector'), new('FQuat'), new('FRotator')
    a.write(vec, struct.pack('<3f', *position))
    a.write(quat, struct.pack('<4f', *quaternion))
    a.call('FQuat::Rotator', quat, rot)
    coordinates, angles = wire_values(a, rot, vec)
    return (*coordinates, angles[1])


def wire_turn(a, rotation):
    rot = a.alloc(a.layouts.size('FRotator'), 'FRotator')
    a.write(rot, struct.pack('<3f', *rotation))
    return wire_values(a, rot)[1]


def wire_values(a, rot, vec=None):
    def new(kind):
        return a.alloc(a.layouts.size(kind), kind)

    writer = new('FBitWriter')
    a.call('FBitWriter::FBitWriter', writer, 512, 0)
    if vec is not None:
        a.call('WritePackedVector<10,24>', vec, writer)
    a.call('FRotator::SerializeCompressedShort', rot, writer)
    n = a.get(writer, 'FBitWriter', 'Num')
    data = a.u64(writer + a.layouts.field('FBitWriter', 'Buffer')[0])
    reader = new('FBitReader')
    a.call('FBitReader::FBitReader', reader, data, n)
    decoded, angles = new('FVector'), new('FRotator')
    if vec is not None:
        a.call('ReadPackedVector<10,24>', decoded, reader)
    a.call('FRotator::SerializeCompressedShort', angles, reader)
    if (a.get(reader, 'FBitReader', 'Pos') != n or a.get(reader, 'FBitReader', 'ArIsError')
            or a.get(writer, 'FBitWriter', 'ArIsError')):
        raise Unanswered('incomplete stock spawn header')
    return struct.unpack('<3f', a.read(decoded, 12)), struct.unpack('<3f', a.read(angles, 12))


def mount_starts(world):
    """Give both RestartPlayer and the exhaustive first-draw check the same map actors."""
    a = world.ark
    ground = Ground(world)

    def overlaps(a):
        # As in the empty world in damage_questions. Nobody has spawned or built here.
        a.write(a.arg(1), bytes(16))
        return 0

    a.answer('UVictoryCore::OverlappingActors', overlaps)
    starts, counts = {}, Counter()
    for zone, point, quat in transforms():
        start = construct(a, 'APlayerStart')
        capsule = construct(a, 'UCapsuleComponent')
        a.set(start, 'APlayerStart', 'RootComponent', capsule)
        a.set(capsule, 'UCapsuleComponent', 'Outer', start)
        a.set(capsule, 'UCapsuleComponent', 'ComponentToWorld', struct.pack('<12f', *quat, *point, 0, 1, 1, 1, 0))
        a.set(start, 'APlayerStart', 'SpawnPointRegion', zone)
        starts[start] = (point, quat)
        counts[zone] += 1
    if not starts or -1 in counts:
        raise Unanswered('expected region-specific Island starts')
    buf = a.alloc(len(starts) * 8)
    a.write(buf, struct.pack(f'<{len(starts)}Q', *starts))
    a.set(world.mode, 'AGameMode', 'PlayerStarts', struct.pack('<Qii', buf, len(starts), len(starts)))
    return ground, starts, counts


def first_starts(world):
    """All draws in every region. Each request has no previous spawn or nearby bodies."""
    a = world.ark
    ground, starts, counts = mount_starts(world)
    pc = construct(a, 'AShooterPlayerController')
    ps = construct(a, 'AShooterPlayerState')
    data = construct(a, 'UPrimalPlayerData')
    a.set(pc, 'AController', 'PlayerState', ps)
    a.set(ps, 'AShooterPlayerState', 'MyPlayerData', data)
    config = (data + a.layouts.field('UPrimalPlayerData', 'MyData')[0]
              + a.layouts.field('FPrimalPlayerDataStruct', 'MyPlayerCharacterConfig')[0])
    a.set(world.state, 'AShooterGameState', 'bAllowSpawnPointSelection', 1)
    answers = {}
    for zone, count in counts.items():
        a.set(config, 'FPrimalPlayerCharacterConfigStruct', 'PlayerSpawnRegionIndex', zone)
        answers[zone] = set()
        for j in range(count):
            a.set(world.mode, 'AGameMode', 'UsedPlayerStarts', bytes(16))
            a.rolls = [(2 * j + 1) * 16384 // count]
            chosen = a.call('AShooterGameMode::ChoosePlayerStart_Implementation', world.mode, pc)
            if chosen not in starts or a.rolls:
                raise Unanswered('the chooser did not draw a mapped start')
            answers[zone].add(wire_transform(a, *starts[chosen]))
            ground.asked.clear()
    return answers


def compare_spawns(allowed, events):
    """Test the location and rotation received after the choice, before possession."""
    if set(allowed) != set(range(12)) or set(allowed) != set(events):
        return False
    for zone, rows in events.items():
        order = [row[0] for row in rows if row[0] in ('creation', 'choose', 'pawn', 'restart', 'error')]
        if order != ['creation', 'choose', 'pawn', 'restart']:
            return False
        if ['choose', str(zone)] not in rows or ['restart', 'true'] not in rows:
            return False
        pawn = next(row for row in rows if row[0] == 'pawn')
        if len(pawn) != 6 or not pawn[1]:
            return False
        got = tuple(map(int, pawn[2:]))
        if got not in {struct.unpack('<4I', struct.pack('<4f', *t)) for t in allowed[zone]}:
            return False
    return True


if __name__ == '__main__':
    from world import World
    points = first_starts(World())
    print('Stock first-spawn transforms by region')
    for zone in sorted(points):
        print(zone, len(points[zone]))
