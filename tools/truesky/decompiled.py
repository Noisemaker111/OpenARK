"""usage: python -I decompiled.py list|show|refs <regex> [maxlines], in the directory holding all.c
(written by DumpSimul.java over a Simul DLL), with the errno logging blocks dropped."""
import re,sys
s=open('all.c',encoding='utf-8').read()
def clean(b):
    b=re.sub(r'\n( +)(piVar\d+) = _errno\(\);\n\1if \(\*\2 != 0\) \{.*?\n\1\}','',b,flags=re.S)
    b=re.sub(r'\n */\*.*?\*/','',b,flags=re.S)
    b=re.sub(r'\n +(char ac\w+ \[\d+\]|int \*piVar\d+|basic_ostream<.*>? ?\*?pbVar\d+|bool bVar\d+|BOOL BVar\d+);','',b)
    b=re.sub(r'\n\s*\n','\n',b)
    return b
blocks=['//@@ '+b for b in s.split('//@@ ')[1:]]
mode,pat=sys.argv[1],sys.argv[2]
for b in blocks:
    head=b.split('\n')[0]
    if mode=='refs':
        if re.search(pat,b.split('\n',2)[2]): print(head,len(b.split('\n')))
    elif re.search(pat,head[5:].split(' @ ')[0]) or head.endswith(' '+pat):
        if mode=='list': print(head[5:],len(clean(b).split('\n')))
        else:
            L=clean(b).split('\n')
            n=int(sys.argv[3]) if len(sys.argv)>3 else 400
            print('\n'.join(L[:n]))
