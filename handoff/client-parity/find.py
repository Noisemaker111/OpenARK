import sys,glob,struct,os
# A cooked vector property value of exactly this location.
pat=struct.pack('<3f',2530.0,9850.0,990.0)
for p in glob.glob(sys.argv[1]+'/*.umap'):
    d=open(p,'rb').read()
    i=d.find(pat)
    if i>=0: print(os.path.basename(p),i)
