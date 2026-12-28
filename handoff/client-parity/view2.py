import sys,re,zipfile,struct,os
S=os.path.expanduser('~/.openark/truth-captures/pure-stock-v1/'); scene=sys.argv[1]
z=zipfile.ZipFile(S+scene+'.zip'); zn={int(n):n for n in z.namelist() if n.isdigit()}
seen={}
for c in open(S+scene+'.zip.xml',encoding='utf-8',errors='replace').read().split('</chunk>'):
    b=re.search(r'<buffer name="(?:pSrcData|MapWrittenData|InitialData|Contents)"[^>]*>(\d+)<',c)
    if not b or z.getinfo(zn[int(b.group(1))]).file_size<2080 or z.getinfo(zn[int(b.group(1))]).file_size>4096: continue
    d=z.read(zn[int(b.group(1))]); f=struct.unpack("<520f",d[:2080])
    key=tuple(round(x,3) for x in f[114*4:129*4])
    if not (0.0<=f[114*4]<20 and abs(f[121*4+3]-1.0)<0.01) or key in seen: continue
    seen[key]=1
    print('--')
    for k in range(114,129): print(k,[round(x,3) for x in f[4*k:4*k+4]])
