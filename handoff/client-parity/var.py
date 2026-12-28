import sys
p='blood-ark-client/gpu_encode.blood'
s=open(p,newline='').read()
v=sys.argv[1]
for k,a,b in (('a','r.pvs_h[68u64]','0u64'),('i','r.ibl_pipe, r.ibl_bg','0u64, r.ibl_bg'),('h','if r.ehf_active &&','if false &&')):
    if k in v:
        assert a in s,a
        s=s.replace(a,b)
open(p,'w',newline='').write(s)
