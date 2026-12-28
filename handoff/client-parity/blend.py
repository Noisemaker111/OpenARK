import sys,re,zipfile,os
S=os.path.expanduser('~/.openark/truth-captures/pure-stock-v1/'); scene,want=sys.argv[1],sys.argv[2]
z=zipfile.ZipFile(S+scene+'.zip'); zn={int(n):n for n in z.namelist() if n.isdigit()}
def fnv(b):
    h=0xcbf29ce484222325
    for c in b: h=((h^c)*0x100000001b3)&0xffffffffffffffff
    return '%016x'%h
def gid(c,n):
    m=re.search(r'<ResourceId name="%s"[^>]*>(\d+)<'%n,c); return m.group(1) if m else ''
sh={};cur='';bs={};curb=''
for c in open(S+scene+'.zip.xml',encoding='utf-8',errors='replace').read().split('</chunk>'):
    m=re.search(r'name="(?:ID3D11Device\w*::|Internal::)([\w ]+)"',c)
    if not m: continue
    nm=m.group(1)
    if nm=='CreatePixelShader':
        b=re.search(r'<buffer name="pShaderBytecode"[^>]*>(\d+)<',c); sh[gid(c,'pShader')]=fnv(z.read(zn[int(b.group(1))]))
    elif nm.startswith('CreateBlendState'): bs[re.findall(r'<ResourceId[^>]*>(\d+)<',c)[-1]]=c
    elif nm.startswith('OMSetBlendState'): curb=(re.findall(r'<ResourceId name="pBlendState"[^>]*>(\d+)<',c) or [''])[0]
    elif nm=='PSSetShader': cur=gid(c,'pShader')
    elif nm.startswith('Draw') and sh.get(cur)==want:
        t=bs.get(curb,'')
        i=t.find('RenderTarget')
        for k,v in re.findall(r'name="(BlendEnable|SrcBlend|DestBlend|BlendOp|SrcBlendAlpha|DestBlendAlpha|BlendOpAlpha|RenderTargetWriteMask)"[^>]*?(?:string="([^"]*)")?>',t[i:])[:8]: print(k,v)
        break
