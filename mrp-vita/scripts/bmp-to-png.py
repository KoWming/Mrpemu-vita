"""Convert probe's 24-bit uncompressed BMP output; no image dependencies."""
from pathlib import Path
import struct,zlib,sys
b=Path(sys.argv[1]).read_bytes();w,h=struct.unpack_from('<II',b,18);s=(w*3+3)&~3
assert b[:2]==b'BM' and struct.unpack_from('<H',b,28)[0]==24 and 0<w<=1024 and 0<h<=1024
rows=[]
for y in reversed(range(h)):
 row=b[54+y*s:54+y*s+w*3];rgb=bytearray()
 for x in range(w):rgb.extend(row[x*3:x*3+3][::-1])
 rows.append(b'\0'+rgb)
def ch(t,d):return struct.pack('>I',len(d))+t+d+struct.pack('>I',zlib.crc32(t+d)&0xffffffff)
with open(sys.argv[2],'xb') as f:f.write(b'\x89PNG\r\n\x1a\n'+ch(b'IHDR',struct.pack('>IIBBBBB',w,h,8,2,0,0,0))+ch(b'IDAT',zlib.compress(b''.join(rows)))+ch(b'IEND',b''))
