import sys,re,zipfile,os
S=os.path.expanduser('~/.openark/truth-captures/pure-stock-v1/'); scene,want=sys.argv[1],sys.argv[2]
z=zipfile.ZipFile(S+scene+'.zip'); zn={int(n):n for n in z.namelist() if n.isdigit()}
def fnv(b):
    h=0xcbf29ce484222325
    for c in b: h=((h^c)*0x100000001b3)&0xffffffffffffffff
    return '%016x'%h
def gid(c,n):
    m=re.search(r'<ResourceId name="%s"[^>]*>(\d+)<'%n,c); return m.group(1) if m else ''
sh={};tex={};views={};slots={};cur=''
for c in open(S+scene+'.zip.xml',encoding='utf-8',errors='replace').read().split('</chunk>'):
    m=re.search(r'name="(?:ID3D11Device\w*::|Internal::)([\w ]+)"',c)
    if not m: continue
    nm=m.group(1)
    if nm=='CreatePixelShader':
        b=re.search(r'<buffer name="pShaderBytecode"[^>]*>(\d+)<',c); sh[gid(c,'pShader')]=fnv(z.read(zn[int(b.group(1))]))
    elif nm.startswith('CreateTexture2D'):
        g=lambda k:(re.search(r'name="%s"[^>]*>([^<]+)<'%k,c) or [0,'?'])[1]
        f=re.search(r'name="Format"[^>]*string="([^"]+)"',c)
        t=gid(c,'pTexture2D') or gid(c,'ppTexture2D') or re.findall(r'<ResourceId[^>]*>(\d+)<',c)[-1]
        tex[t]=(g('Width'),g('Height'),g('MipLevels'),f.group(1) if f else '?')
    elif nm.startswith('CreateShaderResourceView'):
        r=re.findall(r'<ResourceId name="(\w+)"[^>]*>(\d+)<',c)
        d=dict(r); views[d.get('pView') or d.get('ppSRView') or r[-1][1]]=d.get('pResource') or r[0][1]
    elif nm=='PSSetShaderResources':
        st=int(re.search(r'name="StartSlot"[^>]*>(\d+)<',c).group(1))
        a=re.search(r'<array name="ppShaderResourceViews"[^>]*>(.*?)</array>',c,re.S)
        for i,v in enumerate(re.findall(r'>(\d+)<',a.group(1)) if a else []): slots[st+i]=v
    elif nm=='PSSetShader': cur=gid(c,'pShader')
    elif nm.startswith('Draw') and sh.get(cur)==want:
        for s in range(4):
            v=slots.get(s); print('t%d'%s,v,tex.get(views.get(v)))
        break
