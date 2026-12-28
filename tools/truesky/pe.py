import struct,sys
def pe(p):
    d=open(p,'rb').read()
    o=struct.unpack_from('<I',d,0x3c)[0]
    n=struct.unpack_from('<H',d,o+6)[0]; so=struct.unpack_from('<H',d,o+20)[0]
    opt=o+24
    dirs=opt+112
    secs=[]
    for i in range(n):
        s=opt+so+i*40
        vs,va,rs,rp=struct.unpack_from('<IIII',d,s+8)
        secs.append((va,max(vs,rs),rp))
    def off(r):
        for va,sz,rp in secs:
            if va<=r<va+sz: return rp+r-va
    def cs(r):
        a=off(r); return d[a:d.index(0,a)].decode()
    imp=struct.unpack_from('<I',d,dirs+8)[0]; a=off(imp)
    imports={}
    while True:
        ilt,_,_,nm,iat=struct.unpack_from('<5I',d,a)
        if not nm: break
        t=off(ilt or iat); L=[]
        while True:
            v=struct.unpack_from('<Q',d,t)[0]
            if not v: break
            L.append('#%d'%(v&0xffff) if v>>63 else cs(v+2)); t+=8
        imports[cs(nm)]=L; a+=20
    return d,off,imports
if __name__=='__main__':
    d,off,im=pe(sys.argv[1])
    for k,v in im.items():
        print(k,len(v),[x for x in v if len(sys.argv)>2 and sys.argv[2] in x][:40])
