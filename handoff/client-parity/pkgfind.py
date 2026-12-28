# Which cooked packages export an object of this name and class?
import struct,sys,glob,os
want,cls_want=sys.argv[1],sys.argv[2]
def scan(path):
    f=open(path,'rb'); d=f.read(16*1024*1024); p=[0]
    def i():
        v=struct.unpack_from('<i',d,p[0])[0]; p[0]+=4; return v
    def s():
        n=i()
        if n<0: b=d[p[0]:p[0]-2*n].decode('utf-16le'); p[0]+=-2*n
        else: b=d[p[0]:p[0]+n].decode('latin1'); p[0]+=n
        return b.rstrip('\0')
    if i()!=struct.unpack('<i',struct.pack('<I',0x9E2A83C1))[0]: return
    legacy=i(); ue3=i() if legacy!=-4 else 0; ver=i(); lic=i()
    n=i()
    for _ in range(n):
        if legacy==-2: p[0]+=8
        elif -5<=legacy<=-3: p[0]+=20; s()
        else: p[0]+=20
    total=i()
    if total>len(d): d+=f.read(total-len(d))
    s(); i()
    nc,no,ec,eo,ic,io,dep=[i() for _ in range(7)]
    p[0]=no; names=[s() for _ in range(nc)]
    if want not in names: return
    imps=[]
    for k in range(ic):
        imps.append(names[struct.unpack_from('<i',d,io+28*k+20)[0]])
    stride=(dep-eo)//ec if ec and dep>eo and (dep-eo)%ec==0 else 76
    for k in range(ec):
        c,su,ou,on,oi,fl=struct.unpack_from('<6i',d,eo+k*stride)
        if names[on]==want:
            cls=imps[-c-1] if c<0 else '?'
            size,off=struct.unpack_from('<qq' if stride>=76 else '<ii',d,eo+k*stride+24)
            if cls==cls_want: print(path,'export',k,'size',size,'offset',off,flush=True); return True
root=sys.argv[3]
for path in sorted(glob.glob(root+'/**/*.u*',recursive=True),key=os.path.getsize):
    try:
        if scan(path): break
    except Exception as e: pass
