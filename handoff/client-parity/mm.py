import sys, os
from PIL import Image
src = os.path.expanduser('~/.openark/truth-captures/pure-stock-v1/%s-rdc.png')
png, scene = sys.argv[1], sys.argv[2]
s = Image.open(src % scene).convert('RGB'); c = Image.open(png).convert('RGB')
box = (1690, 8, 1912, 244)
c.paste(s.crop(box), box[:2]); c.save(png)
