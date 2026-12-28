import struct,hashlib,ctypes
exec(open('lfblobs.py').read().split('i=19000000')[0])
i=0
def key(b):
    h=14695981039346656037; P=1099511628211; M=(1<<64)-1
    for v in [1,0,0,0,32,0,16,0,1]: h=((h^v)*P)&M
    for v in b'fs_light_fn': h=((h^v)*P)&M
    h=((h^len(b))*P)&M
    for v in b: h=((h^v)*P)&M
    return h
seen=set()
while True:
    i=d.find(b'DXBC',i+4)
    if i<0: break
    n=struct.unpack_from('<I',d,i+24)[0]
    if n!=4660: continue
    b=d[i:i+n]; k=key(b)
    print(i,hashlib.md5(b).hexdigest()[:8],k==15914316882465371280,[x.strip() for x in dis(b).split('\n') if x.startswith(('add r2.z, r2.w','mul r2.z, r2.w'))])
