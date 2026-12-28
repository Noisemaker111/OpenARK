import ctypes,struct,hashlib
p=r'C:/Program Files (x86)/Steam/steamapps/common/ARK (Stream)/ShooterGame/SeekFreeContent/Maps/theislandsubmaps/theisland.umap'
d=open(p,'rb').read()
c=ctypes.WinDLL('d3dcompiler_47')
def dis(b):
    blob=ctypes.c_void_p(); 
    if c.D3DDisassemble(b,len(b),0,None,ctypes.byref(blob)): return ''
    vt=ctypes.cast(ctypes.cast(blob,ctypes.POINTER(ctypes.c_void_p))[0],ctypes.POINTER(ctypes.c_void_p))
    ptr=ctypes.WINFUNCTYPE(ctypes.c_void_p,ctypes.c_void_p)(vt[3])(blob)
    n=ctypes.WINFUNCTYPE(ctypes.c_size_t,ctypes.c_void_p)(vt[4])(blob)
    return ctypes.string_at(ptr,n).decode('latin1')
i=19000000
while True:
    i=d.find(b'DXBC',i+4)
    if i<0 or i>20000000: break
    n=struct.unpack_from('<I',d,i+24)[0]
    b=d[i:i+n]; t=dis(b)
    if 'CB4[7]' in t and 'ps_5_0' in t and 't3' in t:
        l=t.split('\n')
        a=[x for x in l if 'r2.z, r2.w, r2.z' in x]
        print(i,n,hashlib.md5(b).hexdigest()[:8],[x.strip() for x in a])
