# The compute dispatches that follow FPrepareClutterCS in a stock capture, with their constants and bytecode.
import sys,re,zipfile,struct,os,collections
S=os.path.expanduser('~/.openark/truth-captures/pure-stock-v1/')
scene=sys.argv[1]
names={l.split('\t')[0]:l.split('\t')[1].strip() for l in open(os.path.expanduser('~/.openark/perf-loop/shader-names.tsv'))}
z=zipfile.ZipFile(S+scene+'.zip'); zn={int(n):n for n in z.namelist() if n.isdigit()}
def fnv(b):
    h=0xcbf29ce484222325
    for c in b: h=((h^c)*0x100000001b3)&0xffffffffffffffff
    return '%016x'%h
def gid(c,n):
    m=re.search(r'<ResourceId name="%s"[^>]*>(\d+)<'%n,c); return m.group(1) if m else ''
sh={};code={};buf={};cur='';cbs={};seen=collections.Counter();prev=''
for c in open(S+scene+'.zip.xml',encoding='utf-8',errors='replace').read().split('</chunk>'):
    m=re.search(r'<chunk[^>]*name="([^"]+)"',c)
    if not m: continue
    nm=m.group(1).split('::')[-1]
    if nm=='CreateComputeShader':
        b=re.search(r'<buffer name="pShaderBytecode"[^>]*>(\d+)<',c)
        d=z.read(zn[int(b.group(1))]); h=fnv(d); sh[gid(c,'pShader')]=names.get(h,h); code[names.get(h,h)]=d
    elif nm in ('CreateBuffer','Initial Contents','Unmap','UpdateSubresource','UpdateSubresource1'):
        i=gid(c,'pBuffer') or gid(c,'id') or gid(c,'pResource') or gid(c,'pDstResource')
        b=re.search(r'<buffer name="(?:InitialData|Contents|MapWrittenData|pSrcData)"[^>]*>(\d+)<',c)
        if i and b and z.getinfo(zn[int(b.group(1))]).file_size<=65536: buf[i]=int(b.group(1))
    elif nm=='CSSetShader': cur=gid(c,'pShader')
    elif nm=='CSSetConstantBuffers':
        s=int(re.search(r'<uint name="StartSlot"[^>]*>(\d+)<',c).group(1))
        for k,i in enumerate(re.findall(r'<ResourceId typename[^>]*>(\d+)<',c)): cbs[s+k]=i
    elif nm.startswith('Dispatch'):
        n=sh.get(cur,'?')
        if 'Clutter' in prev or n in seen:
            seen[n]+=1
            if seen[n]<=4 and 'Clutter' not in n:
                print('==',n)
                for slot in sorted(cbs)[:3]:
                    i=cbs[slot]
                    if i in buf:
                        d=z.read(zn[buf[i]])
                        print('  cb%d'%slot,len(d),[hex(u) if not (1e-5<abs(f)<1e8 or f==0) else round(f,5) for u,f in zip(struct.unpack('<%dI'%(len(d)//4),d),struct.unpack('<%df'%(len(d)//4),d))][:48])
        prev=n
for n in seen:
    if 'Clutter' not in n and n in code:
        open(os.path.expanduser('~/.cache/oa-pass/cs_%s.dxbc'%re.sub(r'\W','_',n)),'wb').write(code[n]); print(n,len(code[n]),seen[n])
