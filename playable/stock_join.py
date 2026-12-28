"""Continue an emulator connection through stock Join, stopping before the first survivor request."""
import re
import struct

from ark_image import BASE, GoOn, Unanswered
from cooked import apply, class_package
from engine_calls import BUILT_PARTS, _event, class_of, construct, name_bytes
from stock_login import settings
from world import GAME_DATA

SPAWN = '?SpawnActor@UWorld@@QEAAPEAVAActor@@PEAVUClass@@PEBVFVector@@PEBVFRotator@@AEBUFActorSpawnParameters@@@Z'


def initialize_actors(world):
    """Use the real SpawnActor and component initialization. Login creates the player state there."""
    a = world.ark
    a.built_parts = re.compile(BUILT_PARTS.pattern + '|USceneComponent')
    mode = class_package(world.cooked.defaults(GAME_DATA)['DefaultGameMode', 0]['value'])
    world.cooked.read([mode])
    apply(a, world.mode, 'AShooterGameMode', world.cooked.defaults(mode))
    a.set(world.mode, 'AGameMode', 'GameState', world.state)
    a.set(world.state, 'AGameState', 'AuthorityGameMode', world.mode)
    for obj, kind in ((world.mode, 'AGameMode'), (world.state, 'AGameState')):
        a.set(obj, kind, 'MatchState', name_bytes(a, 'InProgress'))
    for field in ('bIsWorldInitialized', 'bActorsInitialized', 'bBegunPlay'):
        a.set(world.world, 'UWorld', field, 1)
    a.set_global('GWorldIsLoadingSaveGame', bytes(1))
    a.set_global('StaticPlayerControllerNums', bytes(4))
    # AActor::BeginPlay+0xf1 increments this unnamed byte once per actor.
    a.write(BASE + 0x498e82d, bytes(1))

    def default(cls):
        name = a.class_names[cls]
        if name.startswith('/'):
            obj = world.new(cls)
        else:
            obj = construct(a, name, before=lambda at: a.set(cls, 'UClass', 'ClassDefaultObject', at))
        a.set(cls, 'UClass', 'ClassDefaultObject', obj)

    a.make_default = default
    default(a.get(world.mode, 'AGameMode', 'PlayerControllerClass'))
    made = []
    a.notes.append(made)

    def create(a):
        cls, outer, name, flags = (a.arg(i) for i in range(4))
        obj = world.new(cls)
        a.set(obj, 'UObject', 'Outer', outer)
        a.set(obj, 'UObject', 'ObjectFlags', flags)
        stem = a.class_names[cls].split('/')[-1]
        a.set(obj, 'UObject', 'Name', struct.pack('<Q', name) if name else name_bytes(a, f'{stem}_{len(made)}'))
        made.append(obj)
        return obj

    a.answer('StaticConstructObject', create)
    for key in (SPAWN, 'AActor::PostActorConstruction'):
        address = a.original(key)
        a.answer(key, lambda a, where=address: GoOn(where))


def attach(connection):
    """One dedicated world with an open IP connection and no shared or online session."""
    w, conn = connection.world, connection.conn
    a = w.ark
    engine = a.u64(BASE + a.rva('GEngine'))
    drv = a.get(conn, 'UNetConnection', 'Driver')
    a.set(drv, 'UNetDriver', 'World', w.world)
    a.set(conn, 'UIpConnection', 'Class', class_of(a, 'UIpConnection'))
    a.set(conn, 'UIpConnection', 'ObjectFlags', 0)
    a.set(conn, 'UIpConnection', 'Outer', drv)
    a.set(conn, 'UNetConnection', 'State', a.layouts.enum('EConnectionState')['USOCK_Open'])
    a.set(conn, 'UNetConnection', 'bSharedConnection', 0)
    a.set(conn, 'UNetConnection', 'ClientWorldPackageName', name_bytes(a, w.map_name))
    ctx = a.alloc(a.layouts.size('FWorldContext'), 'FWorldContext')
    a.set(ctx, 'FWorldContext', 'ThisCurrentWorld', w.world)
    a.set(ctx, 'FWorldContext', 'WorldType', a.get(w.world, 'UWorld', 'WorldType'))
    a.set(ctx, 'FWorldContext', 'OwningGameInstance', a.get(w.world, 'UWorld', 'OwningGameInstance'))
    live = a.alloc(a.layouts.size('FNamedNetDriver'), 'FNamedNetDriver')
    a.set(live, 'FNamedNetDriver', 'NetDriver', drv)
    a.set(ctx, 'FWorldContext', 'ActiveNetDrivers', struct.pack('<Qii', live, 1, 1))
    slot = a.alloc(8)
    a.write(slot, struct.pack('<Q', ctx))
    a.set(engine, 'UEngine', 'WorldList', struct.pack('<Qii', slot, 1, 1))
    session = a.get(w.mode, 'AGameMode', 'GameSession')
    push = settings('Game', '/Script/Engine.GameSession')['bRequiresPushToTalk']
    a.set(session, 'AGameSession', 'bRequiresPushToTalk', push.lower() == 'true')
    a.answer('IOnlineSubsystem::DoesInstanceExist', lambda a: 0)
    # No cinematic capture, stereo display or console overrides in this server.
    a.set_global('GIsGameInStereoScopic', bytes(1))
    a.set_global('GForceToggleGunOff', bytes(a.uc.mem_read(BASE + a.rva('GForceToggleGunOff'), 4)))
    a.write(engine + a.layouts.field('UEngine', 'bCompressMatineeCapture')[0], bytes(4))
    kind = settings('Engine', '/Script/Engine.Engine')['GameUserSettingsClassName']
    a.set(engine, 'UEngine', 'GameUserSettings', construct(a, 'U' + kind.split('.')[-1]))


def client_call(world, name, params):
    """Capture the outgoing argument block before ProcessEvent can dispatch it on this machine."""
    a = world.ark
    if name == 'ClientShowCharacterCreationUI':
        return ['creation', str(bool(a.read(params, 1)[0])).lower()]
    if name == 'ClientSetHUD':
        args = [world.blueprints.class_path(a.class_names[a.u64(params)])]
    elif name == 'ClientCapBandwidth':
        args = [str(a.u32(params))]
    elif name == 'ClientEnableNetworkVoice':
        args = [str(bool(a.read(params, 1)[0])).lower()]
    elif name == 'ClientSetSpectatorCamera':
        args = list(map(str, struct.unpack('<6I', a.read(params, 24))))
    elif name == 'ClientLoginToVivox':
        args = [a.wide(a.u64(params))]
    elif name in ('ClientVoiceHandshakeComplete', 'ClientGameStarted', 'ClientStartOnlineGame'):
        args = ['0']
    else:
        raise Unanswered(f'unknown join reply {name}')
    return ['call', name, *args]


def capture_client_calls(world, calls, decode, extra=()):
    a = world.ark

    def process(a):
        obj, fn, params = (a.arg(i) for i in range(3))
        name = next((key for key, ptr in a.functions.items() if ptr == fn), None)
        if name is None:
            name = a.name_of_index[a.u32(fn + a.layouts.field('UFunction', 'Name')[0])]
        if name.startswith('Client') or name in extra:
            calls.append((obj, decode(world, name, params)))
            return
        return _event(a)

    a.answer('AActor::ProcessEvent', process)
    a.answer('UObject::ProcessEvent', process)


def join(connection, message):
    world = connection.world
    a = world.ark
    initialize_actors(world)
    attach(connection)
    calls = []
    a.notes.append(calls)

    capture_client_calls(world, calls, client_call)
    connection.receive(*message)
    pc = a.get(connection.conn, 'UNetConnection', 'PlayerController')
    if not pc or a.get(pc, 'AController', 'Pawn') or any(who != pc for who, _ in calls):
        raise Unanswered('expected an unpossessed controller with its own calls')
    ps = a.get(pc, 'AController', 'PlayerState')
    if not ps or a.get(ps, 'AShooterPlayerState', 'MyPlayerData'):
        raise Unanswered('expected a new account without survivor data')
    return pc, ps, [row for _, row in calls]


def player_state(world, pc, ps):
    a = world.ark
    pc_path = world.blueprints.class_path(a.class_names[a.get(pc, 'AActor', 'Class')])
    pc_package, pc_name = pc_path.rsplit('.', 1)
    ps_name = a.class_names[a.get(ps, 'AActor', 'Class')]
    if ps_name != 'AShooterPlayerState':
        raise Unanswered(f'unknown player state {ps_name}')
    owner = a.get(ps, 'AActor', 'Owner') == pc
    account = a.u64(ps + a.layouts.field('APlayerState', 'UniqueId')[0])
    string = a.alloc(16, 'FString')
    a.call('FUniqueNetIdSteamOrEOS::ToString', account, string)
    login_id = a.wide(a.u64(string))
    name = a.wide(a.u64(ps + a.layouts.field('APlayerState', 'PlayerName')[0]))
    data = ps + a.layouts.field('AShooterPlayerState', 'MyPlayerDataStruct')[0]
    first = a.get(data, 'FPrimalPlayerDataStruct', 'bFirstSpawned')
    team = a.get(pc, 'AActor', 'TargetingTeam')
    config = data + a.layouts.field('FPrimalPlayerDataStruct', 'MyPlayerCharacterConfig')[0]

    def string_field(at, kind, field):
        field_at = at + a.layouts.field(kind, field)[0]
        return a.wide(a.u64(field_at)) if a.i32(field_at + 8) else ''

    def roles(obj):
        return [str(a.get(obj, 'AActor', key)) for key in ('Role', 'RemoteRole')]

    return [
        ['controller', f'{pc_package}.Default__{pc_name}'],
        ['state', '/Script/ShooterGame.Default__' + ps_name[1:], name, str(owner).lower(),
         str(a.get(pc, 'AController', 'PlayerState') == ps).lower()],
        ['account', login_id, str(bool(first)).lower()],
        ['roles', *roles(pc), *roles(ps), str(team), str(a.get(ps, 'AActor', 'TargetingTeam')),
         str(a.get(ps, 'APlayerState', 'PlayerId')), str(a.get(ps, 'APlayerState', 'StartTime'))],
        ['survivor', str(a.get(data, 'FPrimalPlayerDataStruct', 'PlayerDataID')),
         str(bool(a.get(data, 'FPrimalPlayerDataStruct', 'UniqueID'))).lower(),
         string_field(data, 'FPrimalPlayerDataStruct', 'PlayerName'),
         string_field(config, 'FPrimalPlayerCharacterConfigStruct', 'PlayerCharacterName'),
         str(a.get(data, 'FPrimalPlayerDataStruct', 'TribeID'))],
    ]
