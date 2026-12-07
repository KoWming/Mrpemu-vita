"""Check native RGB565->BMP tutorial glyphs against a supplied UC2 font.
Only for MPC's fresh 240x320 welcome page; not a general screenshot recognizer.
"""
from pathlib import Path
import struct,sys
bmp=Path(sys.argv[1]).read_bytes();font=Path(sys.argv[2]).read_bytes()
w,h=struct.unpack_from('<II',bmp,18);assert (w,h)==(240,320)
stride=(w*3+3)&~3
for ch,x,y in [('能',128,72),('够',48,54),('带',176,72),('来',192,72),('丰',208,72),('厚',0,90),('姆',112,126),('指',128,126)]:
    glyph=font[ord(ch)*32:(ord(ch)+1)*32];assert len(glyph)==32
    for dy in range(16):
        for dx in range(16):
            offset=54+(h-1-y-dy)*stride+(x+dx)*3
            b,g,r=bmp[offset:offset+3]
            pixel=g>150 and r<50 and b<50
            expected=bool(glyph[dy*2+dx//8]&(128>>(dx%8)))
            assert pixel==expected,(ch,x+dx,y+dy,pixel,expected)
    print(f'{ch} U+{ord(ch):04X} at {x},{y}: 256/256 glyph pixels match')
