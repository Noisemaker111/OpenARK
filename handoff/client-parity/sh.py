import sys,struct,math
d=open(sys.argv[1],'rb').read()
o=d.index(b'PF_DXT1\0',600); data=o+40
def bc1(f):
    img=[[None]*64 for _ in range(64)]
    for by in range(16):
        for bx in range(16):
            p=data+f*2048+(by*16+bx)*8
            c0,c1,bits=struct.unpack('<HHI',d[p:p+8])
            def rgb(c): return ((c>>11)*255/31,((c>>5)&63)*255/63,(c&31)*255/31)
            a,b=rgb(c0),rgb(c1)
            pal=[a,b]+([tuple((2*x+y)/3 for x,y in zip(a,b)),tuple((x+2*y)/3 for x,y in zip(a,b))] if c0>c1 else [tuple((x+y)/2 for x,y in zip(a,b)),(0,0,0)])
            for i in range(16): img[by*4+i//4][bx*4+i%4]=pal[(bits>>(2*i))&3]
    return img
faces=[bc1(f) for f in range(6)]
def lin(v):
    v/=255
    return v/12.92 if v<=0.04045 else ((v+0.055)/1.055)**2.4
def dirn(f,u,v):
    return [(1,-v,-u),(-1,-v,u),(u,1,v),(u,-1,-v),(u,-v,1),(-u,-v,-1)][f]
for f in range(6): 
    print('face',f,[round(sum(lin(faces[f][y][x][c]) for y in range(64) for x in range(64))/4096,4) for c in range(3)])
for mode in ('full','upper'):
    sh=[[0]*9 for _ in range(3)];W=0
    for f in range(6):
        for y in range(64):
            for x in range(64):
                u=(x+.5)/32-1;v=(y+.5)/32-1
                X,Y,Z=dirn(f,u,v);r2=X*X+Y*Y+Z*Z;w=4/(r2*math.sqrt(r2))/4096
                n=math.sqrt(r2);X/=n;Y/=n;Z/=n;W+=w
                b=[0.282095,-0.488603*Y,0.488603*Z,-0.488603*X,0.546274*2*X*Y*0.5*2,-1.092548*Y*Z,0.315392*(3*Z*Z-1),-1.092548*X*Z,0.546274*(X*X-Y*Y)]
                for c in range(3):
                    L=lin(faces[f][y][x][c]) if not(mode=='upper' and Z<0) else 0
                    for i in range(9): sh[c][i]+=L*b[i]*w
    sp=math.sqrt(math.pi)
    c0=1/(2*sp);c1=math.sqrt(3)/(3*sp);c3=math.sqrt(5)/(16*sp)
    for c in range(3):
        v=[s*4*math.pi/W for s in sh[c]]
        print(mode,c,'L1',round(-c1*v[3],4),round(-c1*v[1],4),round(c1*v[2],4),'w',round(c0*v[0]-c3*v[6],4),'z2',round(3*c3*v[6],4))
