import sys,re
for f in sys.argv[1:]:
    s=open(f,encoding='utf-8',errors='replace').read()
    print(f, '; '.join(m.group(2)+' '+m.group(3) for m in re.finditer(r'(match |DIFFER) (?:visual_parity|ui_hud)\.(\S+?)[._]pixel_tight_mae: rgb_mae=([\d.]+)',s)))
