"""The same survivor rests, earns a level and spends it through the controller."""
import struct
import sys

from ark_image import Unanswered
from step_02 import bits, strings
from step_03 import advance
from step_04 import STATUS
from stock_creation import actor_request
from stock_join import capture_client_calls


def level_request(a, row, guid):
    reader, n, number = actor_request(a, row, 'spend', 363, 312)

    def take(width):
        return number('FBitReader::SerializeBits', width)

    if not take(1) or take(32) != guid:
        raise Unanswered('wrong level target')
    stat = number('FBitReader::SerializeInt', 14) if take(1) else 0
    if a.get(reader, 'FBitReader', 'ArIsError') or a.get(reader, 'FBitReader', 'Pos') != n:
        raise Unanswered('incomplete level request')
    return stat


def values(a, p):
    return ','.join(map(str, struct.unpack('<12I', a.read(p, 48))))


def level(session):
    w = session['connection'].world
    a, pawn, pc, ps = w.ark, session['pawn'], session['pc'], session['ps']
    status = a.get(pawn, 'AShooterCharacter', 'MyCharacterStatusComponent')
    rows = session['events'][0]
    i = session['next_event']
    calls = []
    a.notes.append(calls)

    def notice(world, name, params):
        if name == 'ClientNotifyLevelUpAvailable':
            return ps, [['available']]
        if name == 'ClientPlayLocalSound':
            ref = next(k for k, v in a.assets.items() if v == a.u64(params))
            return pc, [strings('sound', ref.split("'")[1], bool(a.read(params + 8, 1)[0]))]
        if name == 'ClientNotifyLevelUp':
            if params:
                return pc, [strings('progress', a.u64(params) == pawn, a.i32(params + 8))]
            return pawn, [['raised']]
        if name == 'ClientSyncMaxStatusValues':
            arrays = []
            for j in range(2):
                arr = params + 16 * j
                if a.i32(arr + 8) != 12:
                    raise Unanswered('incomplete level maxima')
                arrays.append(strings('maxima', j, values(a, a.u64(arr))))
            return status, arrays
        raise Unanswered(f'unexpected call while levelling {name}')

    capture_client_calls(w, calls, notice)

    def messages():
        replies = []
        for who, (target, batch) in calls:
            if who != target:
                raise Unanswered('level notice to a different owner')
            replies.extend(batch)
        calls.clear()
        return replies

    def progress(label):
        return strings(label, *bits([a.get(status, STATUS, 'ReplicatedExperiencePoints')]),
                       a.get(status, STATUS, 'BaseCharacterLevel'), a.get(status, STATUS, 'ExtraCharacterLevel'))

    def second():
        advance(w, a.get(w.world, 'UWorld', 'FrameCounter') + 30, 1.)
        a.call(STATUS + '::TickStatus', status, 1., 1)
        a.call(STATUS + '::ServerSyncReplicatedValues', status)

    # Stock decides how long it takes. The client independently waits for the notification.
    earned = [progress('rest')]
    if a.call(STATUS + '::HasExperienceForLevelUp', status):
        raise Unanswered('already able to level before resting')
    for _ in range(300):
        second()
        replies = messages()
        earned.extend(replies)
        earned.append(progress('idle'))
        if a.call(STATUS + '::HasExperienceForLevelUp', status):
            if replies != [['available']]:
                raise Unanswered('missing stock level notice')
            break
    else:
        raise Unanswered('no level earned')
    observed = rows[i:i+len(earned)]
    i += len(earned)
    if rows[i][0] != 'status-id':
        raise Unanswered('different time or sequence earning the first level')
    guid = int(rows[i][1])
    if guid <= 1 or not guid & 1 or guid == session['movement_id']:
        raise Unanswered('invalid player status export')
    stat = level_request(a, rows[i+1], guid)
    i += 2
    if stat != 0:
        raise Unanswered('expected a point in health')
    before = a.get(status, STATUS, 'ExtraCharacterLevel')
    a.call('AShooterPlayerController::ServerRequestLevelUp_Implementation', pc, status, stat)
    second()
    if a.get(status, STATUS, 'ExtraCharacterLevel') != before + 1:
        raise Unanswered('stock refused to level')
    replies = messages()
    if [r[0] for r in replies] != ['sound', 'raised', 'progress', 'maxima', 'maxima']:
        raise Unanswered('incomplete level response')
    replies.append(progress('after'))
    points = strings('points', *(a.get(ps, 'AShooterPlayerState', k) for k in ('TotalEngramPoints', 'FreeEngramPoints')))
    arrays = [[k, values(a, status + a.layouts.field(STATUS, k)[0])] for k in
              ('MaxStatusValues', 'ReplicatedCurrentStatusValues', 'ReplicatedBaseLevelMaxStatusValues')]
    expected = dict(experience=earned, level=replies, points=[points], stats=arrays)
    actual = dict(experience=observed, level=rows[i:i+len(replies)])
    i += len(replies)
    actual.update(points=rows[i:i+1], stats=rows[i+1:i+1+len(arrays)])
    session.update(next_event=i+1+len(arrays), status=status, status_id=guid)
    for key in expected:
        if expected[key] != actual[key]:
            print(f'Level differs at {key}', file=sys.stderr)
    return {0: expected}, {0: actual}


def run(session, lifetime):
    try:
        return level(session)
    except (Unanswered, StopIteration, IndexError, ValueError) as error:
        print(f'Level incomplete. {error}', file=sys.stderr)
        return {}, {}
