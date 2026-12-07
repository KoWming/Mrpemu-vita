"""Deterministic GB2312 coverage for runtime filenames; no sample scan needed."""
from pathlib import Path
chars=set()
for a in range(0xa1,0xf8):
    for b in range(0xa1,0xff):
        try: chars.add(bytes((a,b)).decode('gb2312'))
        except UnicodeDecodeError: pass
output=Path(__file__).resolve().parent.parent/'ui/assets/gb2312.txt'
output.write_text(''.join(sorted(chars))+'\n',encoding='utf-8')
print(f'{len(chars)} GB2312 characters -> {output}')
