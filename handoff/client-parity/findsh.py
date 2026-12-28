import struct,sys,re
def fnv(b):
    h=0xcbf29ce484222325
    for c in b: h=((h^c)*0x100000001b3)&0xffffffffffffffff
    return '%016x'%h
want=set(sys.argv[2:]); d=open(sys.argv[1],'rb').read()
i=d.find(b'DXBC'); n=0
while i>=0:
    size=struct.unpack_from('<I',d,i+24)[0]
    if 32<size<1<<20:
        h=fnv(d[i:i+size]); n+=1
        if h in want: print(h,'offset',i,'len',size)
    i=d.find(b'DXBC',i+4)
print('blobs',n,'file',len(d))
