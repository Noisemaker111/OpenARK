import sys,re,os,collections
S=os.path.expanduser('~/.openark/truth-captures/pure-stock-v1/'); scene=sys.argv[1]
tgt='?'; n=collections.Counter()
for c in open(S+scene+'.zip.xml',encoding='utf-8',errors='replace').read().split('</chunk>'):
    m=re.search(r'name="ID3D11DeviceContext\d*::(\w+)"',c)
    if not m: continue
    nm=m.group(1)
    if nm.startswith('OMSetRenderTargets'):
        cnt=re.search(r'<uint name="NumViews"[^>]*>(\d+)<',c) or re.search(r'<uint name="NumRTVs"[^>]*>(\d+)<',c)
        d=re.search(r'<ResourceId name="pDepthStencilView"[^>]*>(\d+)<',c)
        tgt=(cnt.group(1) if cnt else '?', d.group(1) if d else '0')
    elif nm.startswith('Draw'):
        n[(tgt,nm)]+=1
for k,v in sorted(n.items(),key=str):
    if 'Indirect' in k[1] or k[0][0]=='0': print(k,v)
