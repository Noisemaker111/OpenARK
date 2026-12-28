import struct,math,sys
A=r'C:/Program Files (x86)/Steam/steamapps/common/ARK (Stream)/ShooterGame/Content/reflectioncaptures/theisland/persistentlevel/dynamiccapturemanager1'
sp=math.sqrt(math.pi); c0=1/(2*sp); c1=math.sqrt(3)/(3*sp); c3=math.sqrt(5)/(16*sp)
for i in range(32):
    d=open(f'{A}/snapshot_{i}.uasset','rb').read()[-148:]
    f=struct.unpack('<36f',d[:144])
    out=[]
    for ch in range(3):
        v=f[ch*12:ch*12+9]
        out.append([round(-c1*v[3],5),round(-c1*v[1],5),round(c1*v[2],5),round(c0*v[0]-c3*v[6],5)])
    print(i,out[0],out[1][3],out[2][3])
