"""Walk and stop on the standing survivor. A second connection sees the server's movement."""
import struct
import sys

from ark_image import Unanswered
from cooked import apply
from step_02 import bits, strings
from step_03 import advance
from stock_creation import actor_request
from stock_join import capture_client_calls

MOVEMENT = 'UCharacterMovementComponent'
STATUS = 'UPrimalCharacterStatusComponent'


def begin(session):
    w = session['connection'].world
    a, pawn = w.ark, session['pawn']
    cm = a.get(pawn, 'ACharacter', 'CharacterMovement')
    root = a.get(pawn, 'AShooterCharacter', 'RootComponent')
    package = a.class_names[a.get(pawn, 'UObject', 'Class')]
    for part, obj in [('CapsuleComponent', root), ('CharacterMovement', cm)]:
        props = w.cooked.part_defaults(package, part)[1]
        apply(a, obj, a.class_names[a.get(obj, 'UObject', 'Class')], props)
    # The small world has no landscape tile. Lay the same horizontal floor under
    # the selected start before registration, when ARK first finds its floor.
    transform = root + a.layouts.field('USceneComponent', 'ComponentToWorld')[0]
    x, y, z = struct.unpack('<3f', a.read(transform + 16, 12))
    session['ground'].lay((x, y, z - a.get(root, 'UCapsuleComponent', 'CapsuleHalfHeight') - 2.15, 0., 0.))
    for name in ('GAllowServerCombineMoves', 'GRunningSimpleMove', 'GIsUsingSpeedHackDetection'):
        a.set_global(name, bytes(1))
    a.set_global('IConsoleManager::Singleton', bytes(8))
    a.set_global('FGenericPlatformTime::SecondsPerCycle', struct.pack('<d', 1e-9))

    def clock(a):
        a.write(a.arg(0), struct.pack('<Q', round(a.get(w.world, 'UWorld', 'TimeSeconds') * 1e9)))
        return 1

    a.handlers['KERNEL32!QueryPerformanceCounter'] = clock
    a.set(cm, MOVEMENT, 'World', w.world)
    a.call(MOVEMENT + '::OnRegister', cm)
    a.call('UMovementComponent::InitializeComponent', cm)
    a.call(MOVEMENT + '::SetDefaultMovementMode', cm)
    if a.get(cm, MOVEMENT, 'CharacterOwner') != pawn or not a.get(cm, MOVEMENT, 'bIsActive'):
        raise Unanswered('no active walking component on the new pawn')
    return cm


def read_move(a, row, pawn_id, component_id):
    def component(reader, number):
        guid = number('FBitReader::SerializeBits', 32)
        if guid != component_id:
            raise Unanswered('wrong component for ServerMove')
        if guid == 1:
            if number('FBitReader::SerializeBits', 32) != pawn_id:
                raise Unanswered('wrong owner of movement component')
            name = a.alloc(a.layouts.size('FString'), 'FString')
            a.call('??6@YAAEAVFArchive@@AEAV0@AEAVFString@@@Z', reader, name)
            if a.wide(a.u64(name)) != 'CharMoveComp':
                raise Unanswered('wrong movement component name')

    reader, n, number = actor_request(a, row, 'move', 17, 8, component)

    def take(width):
        return number('FBitReader::SerializeBits', width)

    def scalar(width):
        return take(width) if take(1) else 0

    def vector():
        p = a.alloc(12, 'FVector')
        if take(1):
            a.call('ReadPackedVector<1000,31>', p, reader)
        return p

    stamp = struct.unpack('<f', struct.pack('<I', scalar(32)))[0]
    accel, loc = vector(), vector()
    flags, roll, view = scalar(8), scalar(8), scalar(32)
    if take(1) or take(1):
        raise Unanswered('unexpected movement base or bone')
    mode = scalar(8)
    if a.get(reader, 'FBitReader', 'ArIsError') or a.get(reader, 'FBitReader', 'Pos') != n:
        raise Unanswered('incomplete ServerMove')
    return stamp, accel, loc, flags, roll, view, 0, 0, mode


def reply(world, name, params):
    a = world.ark
    stamp = str(a.u32(params))
    if name == 'ClientAckGoodMove':
        return ['ack', stamp], None
    if name == 'ClientAdjustPosition':
        has_base, relative, mode = struct.unpack('<??B', a.read(params + 48, 3))
        return strings('adjust', stamp, mode, bool(a.u64(params + 32)), has_base, relative), strings(
            *struct.unpack('<6I', a.read(params + 4, 24)))
    raise Unanswered(f'unexpected call during movement {name}')


def seen(a, pawn):
    """Gather the authoritative state, then round-trip through the image's own movement codec."""
    def new(kind):
        return a.alloc(a.layouts.size(kind), kind)

    a.call('AActor::GatherCurrentMovement', pawn)
    src = pawn + a.layouts.field('AActor', 'ReplicatedMovement')[0]
    writer, reader, dest = new('FBitWriter'), new('FBitReader'), new('FRepMovement')
    ok = a.alloc(1)
    a.call('FBitWriter::FBitWriter', writer, 512, 0)
    a.call('FRepMovement::NetSerialize', src, writer, 0, ok)
    n = a.get(writer, 'FBitWriter', 'Num')
    if not n or not a.read(ok, 1)[0] or a.get(writer, 'FBitWriter', 'ArIsError'):
        raise Unanswered('cannot serialize movement')
    data = a.u64(writer + a.layouts.field('FBitWriter', 'Buffer')[0])
    a.call('FBitReader::FBitReader', reader, data, n)
    a.write(ok, bytes(1))
    a.call('FRepMovement::NetSerialize', dest, reader, 0, ok)
    if not a.read(ok, 1)[0] or a.get(reader, 'FBitReader', 'Pos') != n or a.get(reader, 'FBitReader', 'ArIsError'):
        raise Unanswered('incomplete replicated movement')
    return [strings(*struct.unpack('<3I', a.read(dest + a.layouts.field('FRepMovement', key)[0], 12)))
            for key in ('Location', 'LinearVelocity')]


def walk(session):
    world, pawn = session['connection'].world, session['pawn']
    a = world.ark
    cm = begin(session)
    status = a.get(pawn, 'AShooterCharacter', 'MyCharacterStatusComponent')
    iface = cm + next(off for off, name in a.layouts.of(MOVEMENT)[2] if name == 'INetworkPredictionInterface')
    calls = []
    a.notes.append(calls)
    capture_client_calls(world, calls, reply)
    start = a.get(world.world, 'UWorld', 'FrameCounter')
    rows = session['events'][0]
    pawn_id = int(next(r[1] for r in rows if r[0] == 'targets'))
    component_id = 1
    i = session['next_event']
    expected = dict(position=[], velocity=[], acknowledgement=[], stamina=[])
    actual = {k: [] for k in expected}
    for tick in range(1, 9):
        request, response, local, other, stamina = rows[i:i+5]
        i += 5
        if [local[0], other[0], stamina[0]] != ['walk', 'seen', 'stamina'] or len(local) != 8 or len(other) != 7:
            raise Unanswered('incomplete motion observations')
        args = read_move(a, request, pawn_id, component_id)
        guid = int(local[1])
        if guid <= 1 or not guid & 1 or component_id not in (1, guid):
            raise Unanswered('unexpected movement export')
        component_id = guid
        if args[0] != struct.unpack('<f', struct.pack('<f', tick / 30))[0]:
            raise Unanswered('missing movement frame')
        accel = struct.unpack('<3f', a.read(args[1], 12))
        if accel != (a.get(cm, MOVEMENT, 'MaxAcceleration') if tick <= 4 else 0., 0., 0.) or args[3:] != (0, 0, 0, 0, 0, 1):
            raise Unanswered('expected forward acceleration then release')
        advance(world, start + tick)
        a.call(MOVEMENT + '::ServerMove_Implementation', cm, *args)
        a.call(STATUS + '::TickStatus', status, 1 / 30, 1)
        a.call(STATUS + '::ServerSyncReplicatedValues', status)
        a.call(MOVEMENT + '::SendClientAdjustment', iface)
        if len(calls) != 1 or calls[0][0] != cm:
            raise Unanswered('expected one stock response from the movement component')
        _, (ack, correction) = calls.pop()
        expected['acknowledgement'].append([ack, correction])
        actual['acknowledgement'].append([response, local[2:] if response[0] == 'adjust' else None])
        expected['stamina'].append(bits([a.get(status, STATUS, 'ReplicatedCurrentStatusValues', 1)]))
        actual['stamina'].append(stamina[1:])
        # At 18 Hz on a 30 Hz server the simulated proxy updates every second turn.
        if tick % 2:
            position, velocity = seen(a, pawn)
        expected['position'].append(position)
        expected['velocity'].append(velocity)
        actual['position'].append(other[1:4])
        actual['velocity'].append(other[4:])
    session.update(next_event=i, movement=cm, movement_id=component_id)
    for key in expected:
        if expected[key] != actual[key]:
            first = next(j for j, (x, y) in enumerate(zip(expected[key], actual[key]), 1) if x != y)
            print(f'Movement differs at {key} on frame {first}', file=sys.stderr)
    return {0: expected}, {0: actual}


def run(session, lifetime):
    try:
        return walk(session)
    except (Unanswered, StopIteration, IndexError, ValueError) as error:
        print(f'Movement incomplete. {error}', file=sys.stderr)
        return {}, {}
