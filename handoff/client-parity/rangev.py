import sys,re,zipfile,struct,os
S=os.path.expanduser('~/.openark/truth-captures/pure-stock-v1/')
scene=sys.argv[1]; lo,hi=int(sys.argv[2]),int(sys.argv[3]); want=1
names={l.split('\t')[0]:l.split('\t')[1].strip() for l in open(os.path.expanduser('~/.openark/perf-loop/shader-names.tsv'))}
z=zipfile.ZipFile(S+scene+'.zip'); zn={int(n):n for n in z.namelist() if n.isdigit()}
def blob(i): return z.read(zn[i])
def fnv(b):
    h=0xcbf29ce484222325
    for x in b: h=((h^x)*0x100000001b3)&0xffffffffffffffff
    return '%016x'%h
ps={};cbs={};buf={};cur=None;seq=0;blend=None
def gid(c,n):
    m=re.search(r'<ResourceId name="%s"[^>]*>(\d+)<'%n,c); return m.group(1) if m else ''
for c in open(S+scene+'.zip.xml',encoding='utf-8',errors='replace').read().split('</chunk>'):
    m=re.search(r'<chunk[^>]*name="([^"]+)"',c)
    if not m: continue
    nm=m.group(1)
    if nm=='ID3D11Device::CreatePixelShader':
        b=re.search(r'<buffer name="pShaderBytecode"[^>]*>(\d+)<',c)
        h=fnv(blob(int(b.group(1)))); ps[gid(c,'pShader')]=names.get(h,h)
    elif nm in('ID3D11Device::CreateBuffer','Internal::Initial Contents','ID3D11DeviceContext::Unmap') or 'UpdateSubresource' in nm:
        i=gid(c,'pBuffer') or gid(c,'id') or gid(c,'pResource') or gid(c,'pDstResource')
        b=re.search(r'<buffer name="(?:InitialData|Contents|MapWrittenData|pSrcData)"[^>]*>(\d+)<',c)
        if i and b:
            L=z.getinfo(zn[int(b.group(1))]).file_size
            if L<=65536: buf[i]=int(b.group(1))
    elif nm=='ID3D11DeviceContext::PSSetShader': cur=gid(c,'pShader')
    elif nm.startswith('ID3D11DeviceContext::PSSetConstantBuffers'):
        s=int(re.search(r'<uint name="StartSlot"[^>]*>(\d+)<',c).group(1))
        a=re.search(r'<array name="ppConstantBuffers"[^>]*>(.*?)</array>',c,re.S)
        for k,i in enumerate(re.findall(r'<ResourceId[^>]*>(\d+)<',a.group(1))): cbs[s+k]=i
    elif nm.startswith('ID3D11DeviceContext::Draw'):
        seq+=1; n=ps.get(cur,'?')
        if lo<=seq<=hi:
            print('== draw',seq,n[:60])
            for slot in sorted(cbs):
                i=cbs[slot]
                if i in buf:
                    d=blob(buf[i])
                    f=struct.unpack('<%df'%(len(d)//4),d)
                    if len(d)<=512: print('  cb%d'%slot,i,len(d),[round(x,4) for x in f])
                    else:
                        if slot==0: print('  V', {k:[round(x,4) for x in f[4*k:4*k+4]] for k in (46,112,113,114,115,116,117,118,119,120,121)})
        if seq>hi: break
