# For one stock draw whose pixel shader name matches: disassembly plus every constant upload just before it.
import sys,re,zipfile,struct,os
S=os.path.expanduser('~/.openark/truth-captures/pure-stock-v1/')
scene,want=sys.argv[1],sys.argv[2]
names={l.split('\t')[0]:l.split('\t')[1].strip() for l in open(os.path.expanduser('~/.openark/perf-loop/shader-names.tsv'))}
z=zipfile.ZipFile(S+scene+'.zip'); zn={int(n):n for n in z.namelist() if n.isdigit()}
def fnv(b):
    h=0xcbf29ce484222325
    for c in b: h=((h^c)*0x100000001b3)&0xffffffffffffffff
    return '%016x'%h
def gid(c,n):
    m=re.search(r'<ResourceId name="%s"[^>]*>(\d+)<'%n,c); return m.group(1) if m else ''
sh={};cur='';ups=[]
for c in open(S+scene+'.zip.xml',encoding='utf-8',errors='replace').read().split('</chunk>'):
    m=re.search(r'name="(?:ID3D11Device\w*::|Internal::)([\w ]+)"',c)
    if not m: continue
    nm=m.group(1)
    if nm=='CreatePixelShader':
        b=re.search(r'<buffer name="pShaderBytecode"[^>]*>(\d+)<',c)
        d=z.read(zn[int(b.group(1))]); sh[gid(c,'pShader')]=(names.get(fnv(d),'?'),d)
    elif nm=='PSSetShader': cur=gid(c,'pShader'); ups=[]
    elif nm in ('UpdateSubresource','UpdateSubresource1','Unmap'):
        b=re.search(r'<buffer name="(?:pSrcData|MapWrittenData)"[^>]*>(\d+)<',c)
        if b and z.getinfo(zn[int(b.group(1))]).file_size<=4096: ups.append((gid(c,'pDstResource') or gid(c,'pResource'),int(b.group(1))))
    elif nm.startswith('Draw') and cur in sh and want in sh[cur][0]:
        open(os.path.expanduser('~/.cache/oa-pass/ps.dxbc'),'wb').write(sh[cur][1])
        for r,b in ups:
            d=z.read(zn[b]); f=struct.unpack('<%df'%(len(d)//4),d[:len(d)//4*4])
            print('upload',r,len(d),[[round(x,4) for x in f[4*k:4*k+4]] for k in range(114,min(130,len(f)//4))])
        break
