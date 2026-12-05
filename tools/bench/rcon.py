"""rcon.py <port> <password> <command...>: one admin command to the ARK server on this
machine (Source RCON). Exits non-zero when the server isn't answering yet."""
import socket, struct, sys

def packet(i, kind, body):
    b = body.encode() + b"\0\0"
    return struct.pack("<iii", len(b) + 8, i, kind) + b

def read(s):
    n = struct.unpack("<i", s.recv(4))[0]
    data = b""
    while len(data) < n:
        data += s.recv(n - len(data))
    return struct.unpack("<i", data[:4])[0], data[8:-2].decode(errors="replace")

port, pw, cmd = int(sys.argv[1]), sys.argv[2], " ".join(sys.argv[3:])
s = socket.create_connection(("127.0.0.1", port), timeout=10)
s.sendall(packet(1, 3, pw))
while True:
    i, _ = read(s)
    if i == -1:
        sys.exit("password refused")
    if i == 1:
        break
s.sendall(packet(2, 2, cmd))
print(read(s)[1].strip())
