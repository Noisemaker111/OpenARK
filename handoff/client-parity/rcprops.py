import re,glob,collections
c=collections.Counter(); ex={}
for f in glob.glob('rc_*.txt'):
    cur=False
    for l in open(f,encoding='utf-8',errors='replace'):
        if l.startswith('['): cur='ReflectionCaptureComponent' in l.split(' : ')[-1]
        elif cur and ' = ' in l:
            k,v=l.strip().split(' = ',1); c[k]+=1; ex.setdefault(k,[]);
            if v not in ex[k] and len(ex[k])<5: ex[k].append(v[:60])
for k,n in c.most_common(): print(n,k,ex[k][:4])
