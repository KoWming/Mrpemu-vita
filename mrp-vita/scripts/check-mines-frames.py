#!/usr/bin/env python3
"""Analyze mines_probe RGB565 frames using sprites from a user-supplied MRP.

No game assets are embedded or written into the source tree. Standard library only.
Usage: python3 scripts/check-mines-frames.py GAME.mrp FRAME_DIR [--expect-count 035]
Writes FRAME_DIR/analysis.json. Unknown cells usually contain focus/other overlays;
they must not be counted as mines or empty cells. Digit mapping is for winmine's
12-frame 13x23 num.bmp. Board geometry is 14x16 cells at (8,52), 16px per cell.
"""
import argparse
from collections import Counter
import gzip
import hashlib
import json
from pathlib import Path
import struct
import sys


def package_entries(data):
    if data[:4] != b'MRPG':
        raise ValueError('not an MRP package')
    info, size, pos = struct.unpack_from('<III', data, 4)
    if size != len(data) or info <= 232 or not 16 <= pos <= info + 8 <= size:
        raise ValueError('unsupported or invalid MRP header')
    entries = {}
    while pos < info + 8:
        n, = struct.unpack_from('<I', data, pos)
        pos += 4
        if not 0 < n < 128 or pos + n + 12 > info + 8:
            raise ValueError('invalid MRP entry')
        name = data[pos:pos+n].split(b'\0')[0].decode('gb18030')
        pos += n
        off, length, _ = struct.unpack_from('<III', data, pos)
        pos += 12
        if off + length > len(data):
            raise ValueError('MRP entry out of bounds')
        raw = data[off:off+length]
        entries[name] = gzip.decompress(raw) if raw[:2] == b'\x1f\x8b' else raw
    return entries


def crop(buf, x, y, w, h):
    return b''.join(buf[((y+j)*240+x)*2:((y+j)*240+x+w)*2] for j in range(h))


def match(data, templates):
    return next((i for i, template in enumerate(templates) if data == template), -1)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('mrp', type=Path)
    parser.add_argument('frames', type=Path)
    parser.add_argument('--expect-count', help='require this exact three-character counter on every frame')
    args = parser.parse_args()
    package = args.mrp.read_bytes()
    assets = package_entries(package)
    num, block = assets['num.bmp'], assets['block.bmp']
    if len(num) != 12*13*23*2 or len(block) != 16*16*16*2:
        raise ValueError('unsupported winmine sprite dimensions')
    digits = dict(enumerate('- 9876543210'))
    digit_templates = [num[i*598:(i+1)*598] for i in range(12)]
    block_templates = [block[i*512:(i+1)*512] for i in range(16)]
    rows = []
    paths = sorted(args.frames.glob('*.rgb565'))
    if not paths:
        raise ValueError('no RGB565 frames found')
    for path in paths:
        frame = path.read_bytes()
        if len(frame) != 240*320*2:
            raise ValueError(f'not a 240x320 RGB565 frame: {path}')
        # Probe writes native-endian pixels; MRP bitmaps are little-endian.
        if sys.byteorder == 'big':
            frame = b''.join(frame[i:i+2][::-1] for i in range(0, len(frame), 2))
        ds = [match(crop(frame, x, 13, 13, 23), digit_templates) for x in (14, 27, 40)]
        counts = Counter(match(crop(frame, x, y, 16, 16), block_templates)
                         for y in range(52, 308, 16) for x in range(8, 232, 16))
        row = dict(frame=path.stem, counter=''.join(digits.get(i, '?') for i in ds),
                   digit_sprites=ds, block_sprites=dict(sorted(counts.items())),
                   rgb565_sha256=hashlib.sha256(path.read_bytes()).hexdigest())
        rows.append(row)
        print(json.dumps(row, sort_keys=True))
    result = dict(package_sha256=hashlib.sha256(package).hexdigest(),
                  geometry=dict(width=240, height=320, columns=14, rows=16), frames=rows)
    (args.frames/'analysis.json').write_text(json.dumps(result, indent=2)+'\n')
    if args.expect_count is not None:
        bad = [r['frame'] for r in rows if r['counter'] != args.expect_count]
        if bad:
            raise SystemExit(f'FAIL: expected {args.expect_count}; mismatches: {bad}')
        print(f'PASS: all {len(rows)} frames display {args.expect_count}')


if __name__ == '__main__':
    main()
