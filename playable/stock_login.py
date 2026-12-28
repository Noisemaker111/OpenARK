"""The control channel of an empty, local Island server in the stock x64 emulator.

Inputs are live control bunches from the headless client. The server image supplies
the protocol, session rules, URL parser, player identity parser and outgoing bytes.
The module opens no sockets and starts no game or online service.
"""
from datetime import datetime, timezone
import re
import struct

from ark_image import BASE, Unanswered
from cooked import CONTENT, _bytes
from engine_calls import class_of, construct, name_bytes
from world import GAME_DATA


def settings(kind, section):
    result = {}
    for path in (CONTENT.parents[1] / f'Engine/Config/Base{kind}.ini',
                 CONTENT.parent / f'Config/Default{kind}.ini'):
        active = False
        for line in path.read_text(encoding='utf-8-sig', errors='replace').splitlines():
            if line.startswith('['):
                active = line.strip() == f'[{section}]'
            elif active and '=' in line and not line.startswith(';'):
                key, value = line.split('=', 1)
                result[key] = value
    return result


def text(a, value):
    return _bytes(a, 'FString', value, 16)


def returned_text(a, value):
    a.write(a.arg(1), text(a, value))
    return a.arg(1)


def runtime(a, counter):
    """The CRT operations used on the ASCII URL and identity of a loopback login."""
    def printf(a):
        args = iter(range(16))

        def replace(match):
            arg = a.arg(3) + next(args) * 8
            spec = match[0]
            if spec == '%s':
                return a.wide(a.u64(arg))
            if spec == '%llu':
                return str(a.u64(arg))
            return spec % a.u32(arg)

        fmt = a.wide(a.arg(2))
        if '%' in re.sub(r'%(?:s|llu|i|08X|d|u)', '', fmt):
            raise Unanswered('unknown control channel format')
        value = re.sub(r'%(?:s|llu|i|08X|d|u)', replace, fmt)
        if len(value) >= a.arg(1):
            raise Unanswered('control channel string overflow')
        a.write(a.arg(0), (value + '\0').encode('utf-16-le'))
        return len(value)

    def parse(a):
        if a.arg(1):
            raise Unanswered('integer conversion with end pointer')
        return int(a.wide(a.arg(0)), a.arg(2))

    def decimal(a):
        number = re.match(r'\s*([+-]?[0-9]+)', a.wide(a.arg(0)))
        return int(number[1]) if number else 0

    def find(a, term):
        pos = (a.wide(a.arg(0)) + '\0').find(term)
        return a.arg(0) + 2 * pos if pos >= 0 else 0

    def copy(a):
        dst, src, n = (a.arg(i) for i in range(3))
        if n > 65536:
            raise Unanswered('unexpected URL length')
        a.write(dst, a.wide(src).encode('utf-16-le')[:2*n].ljust(2*n, b'\0'))
        return dst

    def compare(a, fold=False, limit=None):
        x, y = (a.wide(a.arg(i))[:limit] for i in (0, 1))
        if fold:
            x, y = x.lower(), y.lower()
        return (x > y) - (x < y)

    def clock(a):
        a.write(a.arg(0), struct.pack('<Q', counter))
        return 1

    def system_time(a):
        now = datetime.now(timezone.utc)
        a.write(a.arg(0), struct.pack('<8H', now.year, now.month, now.isoweekday() % 7,
                                     now.day, now.hour, now.minute, now.second, now.microsecond // 1000))

    a.handlers['KERNEL32!GetSystemTime'] = system_time
    a.handlers['KERNEL32!QueryPerformanceCounter'] = clock
    for name, fn in {
        '_vsnwprintf': printf, 'iswdigit': lambda a: int(48 <= (a.arg(0) & 65535) <= 57),
        '_wcstoi64': parse, '_wcstoui64': parse, '_wtoi': decimal, '_wtoi64': decimal,
        'wcschr': lambda a: find(a, chr(a.arg(1) & 65535)), 'wcsstr': lambda a: find(a, a.wide(a.arg(1))),
        'wcsncpy': copy, 'wcslen': lambda a: len(a.wide(a.arg(0))), 'wcscmp': compare,
        '_wcsnicmp': lambda a: compare(a, True, a.arg(2)), '_wcsicmp': lambda a: compare(a, True),
        'iswspace': lambda a: int(chr(a.arg(0) & 65535).isspace()),
        'towupper': lambda a: ord(chr(a.arg(0) & 65535).upper()),
        'towlower': lambda a: ord(chr(a.arg(0) & 65535).lower()),
    }.items():
        a.handlers['MSVCR120!' + name] = fn


def configuration(a):
    # The values of the server's globals as its image was loaded.
    for name, size in [('GEngineNetVersion', 4), ('GEngineMinNetVersion', 4), ('GUseInlineLoginAuthentication', 1)]:
        a.set_global(name, bytes(a.uc.mem_read(BASE + a.rva(name), size)))
    project = a.alloc(a.layouts.size('UGeneralProjectSettings'), 'UGeneralProjectSettings', zero=False)
    guid = settings('Game', '/Script/EngineSettings.GeneralProjectSettings')['ProjectID']
    a.set(project, 'UGeneralProjectSettings', 'ProjectID', struct.pack('<4I', *(int(guid[i:i+8], 16) for i in range(0, 32, 8))))
    a.answer('GetDefault<UGeneralProjectSettings>', lambda a: project)
    url = settings('Engine', 'URL')
    where = BASE + a.rva('FURL::UrlConfig')
    for field in ('Protocol', 'Host', 'Name', 'Portal'):
        a.set(where, 'FUrlConfig', 'Default' + field, text(a, url.get(field, '')))
    a.set(where, 'FUrlConfig', 'DefaultPort', int(url['Port']))
    maps = settings('Engine', '/Script/EngineSettings.GameMapsSettings')
    config = a.alloc(a.layouts.size('UGameMapsSettings'), 'UGameMapsSettings', zero=False)
    a.set(class_of(a, 'UGameMapsSettings'), 'UClass', 'ClassDefaultObject', config)
    for name in ('GameDefaultMap', 'ServerDefaultMap'):
        a.set(config, 'UGameMapsSettings', name, text(a, maps[name]))
    a.set_global('FURL::bDefaultsInitialized', bytes([1]))
    a.set_global('FPackageName::MapPackageExtension', text(a, '.umap'))
    a.set_global('FPackageName::AssetPackageExtension', text(a, '.uasset'))
    a.set_global('FPackageName::TotalConversionMod', bytes(a.layouts.size('FModInfo')))
    a.set_global('FPackageName::ActiveMods', bytes(16))
    a.set_global('FCommandLine::bIsInitialized', bytes([1]))
    a.set_global('FCommandLine::CmdLine', '-NoBattlEye\0'.encode('utf-16-le'))

    def section(a):
        # No per-user ini writes in the local world.
        if a.wide(a.arg(1)) != 'DefaultPlayer' or (a.arg(2) | a.arg(3)) & 255:
            raise Unanswered('unexpected writable configuration section')
        return 0

    def setting(a):
        if a.wide(a.arg(1)) != 'ServerSettings' or a.wide(a.arg(2)) not in ('WorldModifier', 'ActiveEvent'):
            raise Unanswered('unknown server setting')
        return 0  # This world has no modifier.

    a.set_global('GConfig', struct.pack('<Q', a.alloc(8, zero=False)))
    a.answer('FConfigCacheIni::GetSectionPrivate', section)
    a.answer('FConfigCacheIni::GetString', setting)


def island(world):
    a = world.ark
    path = CONTENT / 'Maps/TheIslandSubMaps/TheIsland.umap'
    if not path.is_file():
        raise Unanswered('missing Island map')
    world.map_name = '/Game/' + path.relative_to(CONTENT).with_suffix('').as_posix()
    pkg = a.alloc(a.layouts.size('UPackage'), 'UPackage')
    a.set(pkg, 'UPackage', 'Class', class_of(a, 'UPackage'))
    a.set(pkg, 'UPackage', 'Name', name_bytes(a, world.map_name))
    a.set(world.world, 'UWorld', 'Outer', pkg)
    mode_path = world.cooked.defaults(GAME_DATA)['DefaultGameMode', 0]['value'].split("'")[1]

    def search(a):
        name = a.wide(a.u64(a.arg(0)))
        if name != path.name or a.arg(2):
            raise Unanswered('unexpected map search')
        a.write(a.arg(1), text(a, world.map_name))
        return 1

    def file_exists(a):
        name = a.wide(a.arg(1))
        if name != path.stem:
            raise Unanswered('unexpected file query')
        return int((CONTENT.parent / name).is_file())

    def mode(a):
        if a.arg(0) != a.get(world.mode, 'AShooterGameMode', 'Class'):
            raise Unanswered('path of an object other than the game mode')
        return returned_text(a, mode_path)

    def field(a):
        name = a.name_of_index[a.arg(1) & 0xffffffff]
        offset = a.layouts.field('UShooterGameInstance', name)[0]
        p = a.alloc(a.layouts.size('UNameProperty'), 'UNameProperty', zero=False)
        a.set(p, 'UProperty', 'Offset_Internal', offset)
        return p

    def name_string(a):
        index, number = struct.unpack('<ii', a.read(a.arg(0), 8))
        return returned_text(a, a.name_of_index[index] + (f'_{number - 1}' if number else ''))

    def long_name(a):
        if a.wide(a.u64(a.arg(0))) != world.map_name:
            raise Unanswered('unexpected long package name')
        return int(path.is_file())

    a.answer('FPackageName::IsValidLongPackageName', long_name)
    a.answer('FPackageName::SearchForPackageOnDisk', search)
    a.answer('FWindowsPlatformFile::FileExists', file_exists)
    a.answer('UObjectBaseUtility::GetName', lambda a: returned_text(a, world.map_name) if a.arg(0) == pkg else world._name(a))
    a.answer('?GetPathName@UObjectBaseUtility@@QEBA?AVFString@@PEBVUObject@@@Z', mode)
    a.answer('FindField<UNameProperty>', field)
    a.answer('?ToString@FName@@QEBA?AVFString@@XZ', name_string)


class StockLogin:
    """A server-side connection with one control channel and no other players."""
    def __init__(self, world, counter):
        self.world = world
        a = world.ark
        self.sent = []
        # If a global needs initialization the emulator restarts the call, including its output.
        a.notes.append(self.sent)
        runtime(a, counter)
        configuration(a)
        island(world)
        a.call('UShooterGameInstance::SetupActiveEvent', a.get(world.world, 'UWorld', 'OwningGameInstance'))
        self.notify = world.world + next(offset for offset, kind in a.layouts.of('UWorld')[2] if kind == 'FNetworkNotify')
        a.write(world.world, struct.pack('<Q', BASE + a.rva('??_7UWorld@@6BUObject@@@')))
        a.write(self.notify, struct.pack('<Q', BASE + a.rva('??_7UWorld@@6BFNetworkNotify@@@')))
        self.conn = conn = a.alloc(a.layouts.size('UIpConnection'), 'UIpConnection', zero=False)
        a.write(conn, struct.pack('<Q', BASE + a.rva('??_7UIpConnection@@6BUObject@@@')))
        drv = a.alloc(a.layouts.size('UNetDriver'), 'UNetDriver', zero=False)
        a.set(drv, 'UNetDriver', 'ServerConnection', 0)
        a.set(drv, 'UNetDriver', 'RequireEngineVersionMatch', 0)
        a.set(drv, 'UNetDriver', 'ClientConnections', bytes(16))
        a.set(world.world, 'UWorld', 'NetDriver', drv)
        a.set(world.world, 'UWorld', 'PlayerControllerList', bytes(16))
        for field, value in [('Driver', drv), ('ClientLoginState', a.layouts.enum('EClientLoginState::Type')['LoggingIn']),
                             ('ExpectedClientLoginMsgType', 0), ('PlayerController', 0), ('OwningActor', 0),
                             ('MaxPacket', 512), ('bNeedsByteSwapping', 0), ('PackageMap', 0),
                             ('bInlineAuthTokenValid', 0), ('bWelcomed', 0)]:
            a.set(conn, 'UNetConnection', field, value)
        for field in ('ClientGivenIP', 'Challenge', 'ClientResponse', 'RequestURL', 'PlayerId', 'Children'):
            a.set(conn, 'UNetConnection', field, bytes(16))
        chan = a.alloc(a.layouts.size('UControlChannel'), 'UControlChannel')
        a.write(chan, struct.pack('<Q', BASE + a.table_of('UControlChannel')))
        a.set(chan, 'UChannel', 'Connection', conn)
        a.set(chan, 'UChannel', 'ChType', 1)
        a.write(conn + a.layouts.field('UNetConnection', 'Channels')[0], struct.pack('<Q', chan))
        a.answer('UIpConnection::LowLevelGetRemoteAddress', lambda a: returned_text(a, '127.0.0.1'))
        a.answer('UIpConnection::GetAddrAsString', lambda a: returned_text(a, '127.0.0.1'))
        a.answer('FConnection::Logf', lambda a: None)
        a.answer('UNetConnection::FlushNet', lambda a: None)
        a.answer('UControlChannel::SendBunch', self._send)

        # Use the stock parser of a Steam-format account number. The local world has
        # no online session, server privileges or external identity service.
        identity = a.alloc(8, note='identity interface', zero=False)
        a.write(identity, struct.pack('<Q', BASE + a.table_of('FOnlineIdentitySteam')))

        def shared(a, obj):
            a.write(a.arg(0), struct.pack('<QQ', obj, 0))
            return a.arg(0)

        a._divert(0xc88720, 'Online::GetIdentityInterface', lambda a: shared(a, identity))
        a.answer('IOnlineSubsystem::Get', lambda a: 0)
        a.answer('IOnlineSubsystem::GetAsShared', lambda a: shared(a, 0))
        session = construct(a, 'AShooterGameSession')
        a.set(world.mode, 'AGameMode', 'GameSession', session)
        a.set(session, 'AShooterGameSession', 'Outer', world.level)
        cfg = settings('Game', '/Script/Engine.GameSession')
        for field in ('MaxPlayers', 'MaxSpectators', 'MaxSplitscreensPerConnection'):
            a.set(session, 'AGameSession', field, int(cfg[field]))

    def _send(self, a):
        bunch = a.arg(2)
        n = a.get(bunch, 'FOutBunch', 'Num')
        if n % 8 or not n or a.get(bunch, 'FOutBunch', 'ArIsError'):
            raise Unanswered('bad outgoing control bunch')
        buf = a.u64(bunch + a.layouts.field('FOutBunch', 'Buffer')[0])
        self.sent.append(a.read(buf, n // 8))
        a.write(a.arg(1), bytes(8))
        return a.arg(1)

    def receive(self, bits, payload):
        """Run the actual control handler on the bytes after the opcode."""
        if not payload or bits != 8 * len(payload):
            raise Unanswered('incomplete control message')
        a = self.world.ark
        at = a.alloc(len(payload), note='client control payload')
        a.write(at, payload)
        reader = a.alloc(a.layouts.size('FInBunch'), 'FInBunch')
        a.call('FBitReader::FBitReader', reader, at + 1, bits - 8)
        a.call('UWorld::NotifyControlMessage', self.notify, self.conn, payload[0], reader)
        if a.get(reader, 'FInBunch', 'ArIsError') or a.get(reader, 'FInBunch', 'Pos') != bits - 8:
            raise Unanswered('stock did not consume the whole message')


def reply(data):
    """Decode only the outgoing messages used by a successful local login."""
    if not data:
        raise Unanswered('empty control reply')
    pos = 1

    def integer():
        nonlocal pos
        if pos + 4 > len(data):
            raise Unanswered('short control reply')
        pos += 4
        return struct.unpack_from('<i', data, pos - 4)[0]

    def string():
        nonlocal pos
        n = integer()
        if not n:
            return ''
        wide = n < 0
        end = pos + abs(n) * (2 if wide else 1)
        if end > len(data):
            raise Unanswered('short control string')
        value = data[pos:end].decode('utf-16-le' if wide else 'ascii')
        if not value.endswith('\0') or '\0' in value[:-1]:
            raise Unanswered('bad control string')
        pos = end
        return value[:-1]

    if data[0] == 3:
        row = ['challenge', str(integer()), string()]
    elif data[0] == 29:
        row = ['event', string()]
    elif data[0] == 1:
        row = ['welcome', string(), string()]
    else:
        raise Unanswered('unexpected stock reply')
    if pos != len(data):
        raise Unanswered('trailing control bytes')
    return row


def login(world, rows):
    """Ask stock about the client's actual Hello, Login and Netspeed. Leave Join for actor creation."""
    control = [r for r in rows if r[0] in ('sent', 'challenge', 'event', 'welcome', 'error')]
    if [r[0] for r in control] != ['sent', 'challenge', 'sent', 'event', 'welcome', 'sent', 'sent']:
        raise Unanswered('incomplete or out-of-order login')
    challenge = control[1]
    if len(challenge) != 3 or not re.fullmatch('[0-9A-F]{8}', challenge[2]):
        raise Unanswered('invalid challenge')
    # Any low word of a performance counter is possible. Stock formats it itself.
    conn = StockLogin(world, int(challenge[2], 16))
    outgoing = []
    for row, opcode in zip((control[i] for i in (0, 2, 5, 6)), (0, 5, 4, 9)):
        _, bits, numbers = row
        data = bytes(map(int, numbers.split(',')))
        if not data or data[0] != opcode or int(bits) != len(data) * 8:
            raise Unanswered('wrong client message')
        outgoing.append((int(bits), data))
    for msg, n in zip(outgoing, (1, 3, 3)):
        conn.receive(*msg)
        if len(conn.sent) != n:
            raise Unanswered('unexpected stock login sequence')
    a = world.ark
    if a.get(conn.conn, 'UNetConnection', 'ClientLoginState') != a.layouts.enum('EClientLoginState::Type')['Welcomed']:
        raise Unanswered('stock did not welcome this connection')
    return conn, outgoing[-1], [reply(raw) for raw in conn.sent], [control[i] for i in (1, 3, 4)]
