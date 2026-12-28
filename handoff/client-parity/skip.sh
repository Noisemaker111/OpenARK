# Renders the creatures scene once per skipped clutter mesh prefix, to find which mesh breaks the frame.
cd "$HOME/.t3-pc-sandbox/worktrees/OpenARK/t3-320d7226-02899ea9517aa82e/blood-ark-client"
cp ground_clutter.blood ~/.cache/oa-pass/gc.keep
export ARK_DIR="C:/Program Files (x86)/Steam/steamapps/common/ARK (Stream)"
for skip in "$@"; do
  SKIP=$skip python -I -c '
import os
p="ground_clutter.blood"; b=open(p,"rb").read()
a=b"    if bucket.count == 0u32 { return }"
assert b.count(a)==1
b=b.replace(a, a+b"\n    if mesh_name.starts_with(\"%s\") { return }" % os.environ["SKIP"].encode())
open(p,"wb").write(b)'
  blood build -o $HOME/.cache/oa-pass/client_dbg.exe 2>&1 | tail -1
  (cd ~/.cache/oa-pass; rm -rf crdbg; ./client_dbg.exe slice-batch cr.tsv --cache-dir crdbg >/dev/null 2>&1; cp cr.png "skip_$skip.png"
   python -c "from PIL import Image; im=Image.open('skip_$skip.png').convert('L').crop((0,700,1600,1000)); d=list(im.getdata()); print('$skip ground mean', sum(d)/len(d))" 2>/dev/null)
  cp ~/.cache/oa-pass/gc.keep ground_clutter.blood
done
