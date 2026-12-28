"""Ask the real controller and player state about the same client messages that reached Blood."""
import os
from pathlib import Path
import subprocess
import sys

from ark_image import Unanswered
from cooked import CONTENT
from evening import REGIONS
from stock_join import join, player_state
from stock_login import login
from world import World

SERVER = Path(__file__).resolve().parents[1] / 'blood-ark-server'
CLIENT_TEST = 'a stock protocol client requests all twelve regions on the Island'


def client():
    """One named loopback check, no input file, no retained trace."""
    result = subprocess.run(['timeout', '120', 'blood', 'test', 'island_evening_tests.blood',
                             '-k', CLIENT_TEST, '--show-output'], cwd=SERVER,
                            env=dict(os.environ, OPENARK_CONTENT=str(CONTENT)),
                            stdout=subprocess.PIPE, text=True, check=True)
    sessions = {}
    for line in result.stdout.splitlines():
        if line.startswith('island\t'):
            _, region, *row = line.split('\t')
            if not row or row[0] == 'error':
                raise Unanswered('invalid loopback event')
            sessions.setdefault(int(region), []).append(row)
    if set(sessions) != set(REGIONS):
        raise Unanswered('missing Island clients')
    return sessions


def controls(payloads, replies):
    return [[str(bits), data.hex()] for bits, data in payloads] + replies


def compare_join(session, sessions):
    # A new account in each empty world. Ask once per distinct input within this run.
    # The client has not yet selected a region, so all twelve may have the same inputs.
    expected, observed, starts = {}, {}, {}
    for region, rows in sessions.items():
        end = next((i for i, row in enumerate(rows) if row[0] == 'request'), None)
        if end is None:
            raise Unanswered('missing survivor request')
        before = rows[:end]
        kinds = [r[0] for r in before]
        if kinds[:10] != ['sent', 'received', 'challenge', 'sent', 'received', 'event',
                          'received', 'welcome', 'sent', 'sent']:
            raise Unanswered('control messages out of order')
        signature = tuple(tuple(r) for r in before[:10] if r[0] in ('sent', 'challenge'))
        if signature not in starts:
            world = World()
            conn, msg, answers, _ = login(world, before)
            packets = [(len(b) * 8, b) for b in conn.sent]
            pc, ps, calls = join(conn, msg)
            state = player_state(world, pc, ps)
            if sum(row[0] == 'creation' for row in calls) != 1:
                raise Unanswered('stock did not request character creation')
            starts[signature] = (conn, pc, ps, controls(packets, answers), calls, state)
        conn, pc, ps, control, calls, state = starts[signature]
        session.setdefault('joined', {})[region] = (conn, pc, ps)
        if region == 0:
            session.update(connection=conn, pc=pc, ps=ps)
        packets = [(int(r[1]), bytes(map(int, r[2].split(',')))) for r in before if r[0] == 'received']
        replies = [r for r in before if r[0] in ('challenge', 'event', 'welcome')]
        actors = before[10:]
        if kinds[10:] != [state[0][0], *(r[0] for r in calls), *(r[0] for r in state[1:])]:
            raise Unanswered(f'incomplete or unexpected actor messages in region {region}')
        expected[region] = dict(control=control, player_state=state, creation_screen=calls)
        observed[region] = dict(control=controls(packets, replies),
                                player_state=[actors[0], *actors[1+len(calls):]],
                                creation_screen=actors[1:1+len(calls)])
    session['events'] = sessions
    return expected, observed


def run(session, lifetime):
    try:
        return compare_join(session, client())
    except Unanswered as error:
        print(f'Join incomplete. {error}', file=sys.stderr)
        return {}, {}
