# Bound pixel-shader constant buffers (latest contents) at the first stock draw using a shader hash.
import sys,re,zipfile,struct,os
S=os.path.expanduser('~/.openark/truth-captures/pure-stock-v1/'); scene,want=sys.argv[1],sys.argv[2]
rows=[tuple(map(int,a.split(':'))) for a in sys.argv[3:]]
z=zipfile.ZipFile(S+scene+'.zip'); zn={int(n):n for n in z.namelist() if n.isdigit()}
def fnv(b):
    h=0xcbf29ce484222325
    for c in b: h=((h^c)*0x100000001b3)&0xffffffffffffffff
    return '%016x'%h
def gid(c,n):
    m=re.search(r'<ResourceId name="%s"[^>]*>(\d+)<'%n,c); return m.group(1) if m else ''
sh={};cur='';data={};slots={}
for c in open(S+scene+'.zip.xml',encoding='utf-8',errors='replace').read().split('</chunk>'):
    m=re.search(r'name="(?:ID3D11Device\w*::|Internal::)([\w ]+)"',c)
    if not m: continue
    nm=m.group(1)
    if nm=='CreatePixelShader':
        b=re.search(r'<buffer name="pShaderBytecode"[^>]*>(\d+)<',c); sh[gid(c,'pShader')]=fnv(z.read(zn[int(b.group(1))]))
    elif nm=='PSSetShader': cur=gid(c,'pShader')
    elif nm.startswith('PSSetConstantBuffers'):
        st=int(re.search(r'name="StartSlot"[^>]*>(\d+)<',c).group(1))
        a=re.search(r'<array name="ppConstantBuffers"[^>]*>(.*?)</array>',c,re.S)
        for i,v in enumerate(re.findall(r'>(\d+)<',a.group(1)) if a else []): slots[st+i]=v
    elif nm in ('UpdateSubresource','UpdateSubresource1','Unmap','CreateBuffer'):
        b=re.search(r'<buffer name="(?:pSrcData|MapWrittenData|InitialData|pSysMem)"[^>]*>(\d+)<',c)
        if b and z.getinfo(zn[int(b.group(1))]).file_size<=8192:
            data[gid(c,'pDstResource') or gid(c,'pResource') or gid(c,'pBuffer')]=int(b.group(1))
    elif nm.startswith('Draw') and sh.get(cur)==want:
        for slot,r in sorted(slots.items()):
            if r not in data: print('cb%d res %s no data'%(slot,r)); continue
            d=z.read(zn[data[r]]); f=struct.unpack('<%df'%(len(d)//4),d[:len(d)//4*4])
            print('cb%d rows %d'%(slot,len(f)//4))
            for cb,row in rows:
                if cb==slot and 4*row<len(f): print('  [%d]'%row,[round(x,5) for x in f[4*row:4*row+4]])
        break
