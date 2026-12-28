import json,base64,sys,os
from PIL import Image
d=json.load(open('truth-pack/recordings/stock_ark_client.json'))
def find(o,p=''):
    if isinstance(o,dict):
        if 'rgb_b64' in o and 'snow' in p: return o
        for k,v in o.items():
            r=find(v,p+'/'+str(k)+str(v.get('name','') if isinstance(v,dict) else ''))
            if r: return r
    if isinstance(o,list):
        for v in o:
            r=find(v,p+'/'+str(v.get('name',v.get('id','')) if isinstance(v,dict) else ''))
            if r: return r
ref=base64.b64decode(find(d)['rgb_b64'])
L=lambda b:[0.2126*b[i*3]+0.7152*b[i*3+1]+0.0722*b[i*3+2] for i in range(64*36)]
r=L(ref)
def grid(f):
    return L(Image.open(f).convert('RGB').resize((64,36),Image.BOX).tobytes())
def ncc(a,m=None):
    G=[(a[y*64+x+1]-a[y*64+x], r[y*64+x+1]-r[y*64+x],y,x) for y in range(36) for x in range(63)]
    c=sum(g*h for g,h,_,_ in G); va=sum(g*g for g,_,_,_ in G); vb=sum(h*h for _,h,_,_ in G)
    return c/(va*vb)**.5, G, va, vb, c
for f in sys.argv[1:]:
    n,G,va,vb,c=ncc(grid(f))
    print(f,round(n,4))
    # per 8x6 block: covariance share and client energy share
    for by in range(6):
        row=[]
        for bx in range(8):
            s=[(g,h) for g,h,y,x in G if y//6==by and x//8==bx]
            row.append('%5.2f/%4.1f/%4.1f'%(100*sum(g*h for g,h in s)/c, 100*sum(g*g for g,h in s)/va, 100*sum(h*h for g,h in s)/vb))
        print(' '.join(row))
