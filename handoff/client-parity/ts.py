# Which of a stock capture's shaders are TrueSKY's (bytecode found inside Simul's .fxo files), and what each frame runs.
import sys,re,zipfile,struct,os,glob,collections
S=os.path.expanduser('~/.openark/truth-captures/pure-stock-v1/')
F=r'C:/Program Files (x86)/Steam/steamapps/common/ARK (Stream)/Engine/Binaries/ThirdParty/Simul/Win64/shaderbin/'
def fnv(b):
    h=0xcbf29ce484222325
    for c in b: h=((h^c)*0x100000001b3)&0xffffffffffffffff
    return h
known={}
for f in glob.glob(F+'*.fxo'):
    d=open(f,'rb').read()
    for m in re.finditer(rb'DXBC',d):
        o=m.start(); n=struct.unpack('<I',d[o+24:o+28])[0]
        known.setdefault(fnv(d[o:o+n]),os.path.basename(f))
scene=sys.argv[1]
z=zipfile.ZipFile(S+scene+'.zip'); zn={int(n):n for n in z.namelist() if n.isdigit()}
def gid(c,n):
    m=re.search(r'<ResourceId name="%s"[^>]*>(\d+)<'%n,c); return m.group(1) if m else ''
sh={};cur={};run=collections.Counter();seq=0;total=collections.Counter()
for c in open(S+scene+'.zip.xml',encoding='utf-8',errors='replace').read().split('</chunk>'):
    m=re.search(r'<chunk[^>]*name="([^"]+)"',c)
    if not m: continue
    nm=m.group(1).split('::')[-1]
    if nm.startswith('Create') and nm.endswith('Shader'):
        b=re.search(r'<buffer name="pShaderBytecode"[^>]*>(\d+)<',c)
        if b:
            h=fnv(z.read(zn[int(b.group(1))]))
            if h in known: sh[gid(c,'pShader')]=(known[h],nm[6:-6],'%016x'%h)
    elif nm in ('VSSetShader','PSSetShader','CSSetShader'): cur[nm[:2]]=gid(c,'pShader')
    elif nm.startswith('Draw') or nm.startswith('Dispatch'):
        seq+=1
        for st in (('CS',) if nm.startswith('Dispatch') else ('PS','VS')):
            k=sh.get(cur.get(st,''))
            if k: run[k]+=1; total['first']=total['first'] or seq; total['last']=seq; break
print(scene,'fxo blobs',len(known),'trueSky shaders created',len(sh),'calls',sum(run.values()),'of',seq,dict(total))
for k,v in run.most_common(): print(' ',v,*k)
