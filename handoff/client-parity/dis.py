# D3DDisassemble a DXBC blob with the system's d3dcompiler.
import sys,ctypes
from ctypes import c_void_p,c_size_t,POINTER,byref,WINFUNCTYPE
d=open(sys.argv[1],'rb').read()
lib=ctypes.WinDLL('C:/Windows/System32/d3dcompiler_47.dll')
blob=c_void_p()
hr=lib.D3DDisassemble(d,c_size_t(len(d)),0,None,byref(blob))
assert hr==0,hex(hr&0xffffffff)
vt=ctypes.cast(ctypes.cast(blob,POINTER(c_void_p))[0],POINTER(c_void_p))
ptr=WINFUNCTYPE(c_void_p,c_void_p)(vt[3])(blob)
print(ctypes.string_at(ptr).decode())
