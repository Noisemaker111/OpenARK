import re,zipfile,ctypes,os,sys
dll=ctypes.WinDLL('d3dcompiler_47')
def dis(b):
    blob=ctypes.c_void_p(); 
    if dll.D3DDisassemble(b,len(b),0,None,ctypes.byref(blob)): return ''
    vt=ctypes.cast(ctypes.cast(blob,ctypes.POINTER(ctypes.c_void_p))[0],ctypes.POINTER(ctypes.c_void_p))
    ptr=ctypes.WINFUNCTYPE(ctypes.c_void_p,ctypes.c_void_p)(vt[3])(blob)
    n=ctypes.WINFUNCTYPE(ctypes.c_size_t,ctypes.c_void_p)(vt[4])(blob)
    return ctypes.string_at(ptr,n).decode('latin1')
S=os.path.expanduser('~/.openark/truth-captures/pure-stock-v1/')
z=zipfile.ZipFile(S+'underwater.zip'); zn={int(n):n for n in z.namelist() if n.isdigit()}
def fnv(b):
    h=0xcbf29ce484222325
    for x in b: h=((h^x)*0x100000001b3)&0xffffffffffffffff
    return '%016x'%h
want=sys.argv[1:]
for c in open(S+'underwater.zip.xml',encoding='utf-8',errors='replace').read().split('</chunk>'):
    if 'CreatePixelShader' not in c: continue
    b=re.search(r'<buffer name="pShaderBytecode"[^>]*>(\d+)<',c)
    d=z.read(zn[int(b.group(1))]); h=fnv(d)
    c_=None
    if h in want:
        t=dis(d); l=t.split('\n')
        open('ps_'+h+'.txt','w').write(t)
        print(h,len(d),'instr',len([x for x in l if x and not x.startswith(('//','dcl','ps_'))]),' '.join(x.split()[1] for x in l if x.startswith('dcl_constantbuffer')),'tex',sum(x.startswith('dcl_resource') for x in l))
