"""vt.py <dll> <regex> [n]: print vtables exported (??_7) matching regex, slot -> export name"""
import struct,sys,re
sys.path.insert(0, __file__.rsplit("/", 1)[0].rsplit("\\", 1)[0])
from pe import pe
d,off,_=pe(sys.argv[1])
o=struct.unpack_from('<I',d,0x3c)[0]
base=struct.unpack_from('<Q',d,o+24+24)[0]
ex=struct.unpack_from('<I',d,o+24+112)[0]
a=off(ex)
nf,nn=struct.unpack_from('<II',d,a+20)
fa,na,oa=[off(x) for x in struct.unpack_from('<III',d,a+28)]
names={}
byname={}
for i in range(nn):
    r=struct.unpack_from('<I',d,na+4*i)[0]
    s=off(r); nm=d[s:d.index(0,s)].decode()
    k=struct.unpack_from('<H',d,oa+2*i)[0]
    rva=struct.unpack_from('<I',d,fa+4*k)[0]
    names.setdefault(rva,nm); byname[nm]=rva
def thunk(r):
    for _ in range(4):
        x=off(r)
        if d[x]==0xe9: r=r+5+struct.unpack_from('<i',d,x+1)[0]
        else: break
    return r
tn={thunk(r):n for r,n in names.items()}
for nm,rva in byname.items():
    if nm.startswith('??_7') and re.search(sys.argv[2],nm):
        print(nm,hex(rva))
        for s in range(int(sys.argv[3]) if len(sys.argv)>3 else 24):
            v=struct.unpack_from('<Q',d,off(rva)+8*s)[0]-base
            if off(v) is None: break
            t=thunk(v)
            print('  +0x%x %s %s'%(s*8,hex(base+t),names.get(v) or tn.get(t)))
