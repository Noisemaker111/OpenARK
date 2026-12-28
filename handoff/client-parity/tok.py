import struct
p=r'C:/Program Files (x86)/Steam/steamapps/common/ARK (Stream)/ShooterGame/SeekFreeContent/Maps/theislandsubmaps/theisland.umap'
d=open(p,'rb').read()[19345580:19345580+4660]
n=struct.unpack_from('<I',d,28)[0]
for k in range(n):
    o=struct.unpack_from('<I',d,32+4*k)[0]
    if d[o:o+4] in (b'SHEX',b'SHDR'):
        sz=struct.unpack_from('<I',d,o+4)[0]; t=struct.unpack_from('<%dI'%(sz//4),d,o+8)
i=2; seq=[]
while i<len(t):
    op=t[i]&0x7ff; l=(t[i]>>24)&0x7f
    if op==53: l=t[i+1]
    seq.append(op); i+=l
print([x for x in seq if x in (0,56)].count(0), seq.count(56))
j=[k for k,x in enumerate(seq) if x in (73,72,69)]
for k in range(j[2],j[-1]+2): print(seq[k],end=' ')
