#!/usr/bin/env python3
"""Check compiled DCFA atlases, not a device renderer; never rebuild assets.

Default acceptance: slot 0 covers all 6,763 GB2312 Han characters; missing
GB2312 symbols are reported, but nonfatal. --strict-charset requires every
configured character in the selected CJK slots. All font slots retain density 2.
Only Pillow (already available) is needed; TTF cmap inspection uses stdlib.
"""
from __future__ import annotations

import argparse
import hashlib
import json
from pathlib import Path
import re
import struct
import sys

from PIL import Image, ImageDraw

ROOT = Path(__file__).resolve().parent.parent
TITLES = ("白跑分", "冒泡", "模拟器", "文件管理", "游戏列表", "设置", "返回")


def require(ok, message):
    if not ok:
        raise ValueError(message)


def point(cp):
    return {"codepoint": f"U+{cp:04X}", "character": chr(cp)}


def eligible(cp):
    return cp >= 32 and cp != 127 and not 0xD800 <= cp <= 0xDFFF


def read_config(path):
    config = json.loads(path.read_text(encoding="utf-8"))
    points = set(map(ord, config.get("characters", "")))
    for name in config.get("characterFiles", []):
        points.update(map(ord, (path.parent / name).read_text(encoding="utf-8")))
    for text in config.get("ranges", []):
        match = re.fullmatch(r"U\+([0-9a-fA-F]{4,6})(?:-([0-9a-fA-F]{4,6}))?", text)
        require(match is not None, f"invalid character range: {text}")
        first, last = int(match[1], 16), int(match[2] or match[1], 16)
        require(first <= last <= 0x10FFFF and last - first < 65534, f"invalid range: {text}")
        points.update(range(first, last + 1))
    return sorted(cp for cp in points if eligible(cp)), [
        (path.parent / name).resolve() for name in config.get("fallback", [])
    ]


def gb2312_han():
    result = set()
    for lead in range(0xB0, 0xF8):
        for trail in range(0xA1, 0xFF):
            try:
                result.add(ord(bytes((lead, trail)).decode("gb2312")))
            except UnicodeDecodeError:
                pass
    require(len(result) == 6763, "unexpected Python GB2312 Han mapping")
    return result


def fallback_cmap(path):
    """Read Unicode cmap formats 4/12/13 from an sfnt TTF, without fontTools."""
    data = path.read_bytes()
    require(len(data) >= 12 and data[:4] in (b"\0\1\0\0", b"OTTO", b"true"), f"unsupported font: {path}")
    tables = struct.unpack_from(">H", data, 4)[0]
    cmap = None
    for i in range(tables):
        tag, _, offset, size = struct.unpack_from(">4sIII", data, 12 + i * 16)
        require(offset + size <= len(data), f"font table outside file: {path}")
        if tag == b"cmap":
            cmap = data[offset:offset + size]
    require(cmap is not None, f"no cmap in fallback: {path}")
    result, formats, seen = set(), set(), set()
    for i in range(struct.unpack_from(">H", cmap, 2)[0]):
        platform, encoding, offset = struct.unpack_from(">HHI", cmap, 4 + i * 8)
        if not (platform == 0 or (platform == 3 and encoding in (1, 10))) or offset in seen:
            continue
        seen.add(offset)
        fmt = struct.unpack_from(">H", cmap, offset)[0]
        formats.add(fmt)
        if fmt == 4:
            length = struct.unpack_from(">H", cmap, offset + 2)[0]
            table = cmap[offset:offset + length]
            require(len(table) == length, "truncated cmap format 4")
            count = struct.unpack_from(">H", table, 6)[0] // 2
            ends, starts, deltas, ranges = 14, 16 + count * 2, 16 + count * 4, 16 + count * 6
            for j in range(count):
                end = struct.unpack_from(">H", table, ends + j * 2)[0]
                start = struct.unpack_from(">H", table, starts + j * 2)[0]
                delta = struct.unpack_from(">h", table, deltas + j * 2)[0]
                ro = struct.unpack_from(">H", table, ranges + j * 2)[0]
                for cp in range(start, min(end, 0xFFFE) + 1):
                    if ro:
                        address = ranges + j * 2 + ro + (cp - start) * 2
                        require(address + 2 <= len(table), "cmap glyph index out of bounds")
                        gid = struct.unpack_from(">H", table, address)[0]
                        gid = (gid + delta) & 0xFFFF if gid else 0
                    else:
                        gid = (cp + delta) & 0xFFFF
                    if gid:
                        result.add(cp)
        elif fmt in (12, 13):
            length, _, groups = struct.unpack_from(">III", cmap, offset + 4)
            require(offset + length <= len(cmap), "truncated cmap format 12/13")
            for j in range(groups):
                start, end, gid = struct.unpack_from(">III", cmap, offset + 16 + j * 12)
                require(start <= end <= 0x10FFFF, "invalid cmap group")
                result.update(cp for cp in range(start, end + 1) if (gid if fmt == 13 else gid + cp - start))
    require(bool(formats & {4, 12, 13}), f"no supported Unicode cmap in {path}: {formats}")
    return result, sorted(formats)


def read_pak(path):
    data = path.read_bytes()
    require(len(data) >= 32 and data[:4] == b"DCPK", "not a DCPK pack")
    version, flags, count, directory, strings, blobs, size, reserved = struct.unpack_from("<HH6I", data, 4)
    require(version == 1 and size == len(data), "invalid PAK version or file size (build may be incomplete)")
    require(directory + count * 24 <= len(data) and strings <= blobs <= len(data), "PAK table bounds")
    entries = {}
    for i in range(count):
        _, offset, length, nameoff, namelen, _, _, _ = struct.unpack_from("<4IHBBI", data, directory + i * 24)
        require(blobs <= offset <= offset + length <= len(data), "PAK blob bounds")
        require(strings + nameoff + namelen <= blobs, "PAK name bounds")
        name = data[strings + nameoff:strings + nameoff + namelen].decode("utf-8")
        require(name not in entries, f"duplicate PAK entry: {name}")
        entries[name] = data[offset:offset + length]
    return data, entries


class Atlas:
    def __init__(self, name, data):
        require(len(data) >= 16 and data[:4] == b"DCFA", f"{name}: not DCFA")
        self.version, self.count = struct.unpack_from("<HH", data, 4)
        self.w, self.h, self.baseline, self.line_height, self.slot, self.flags, self.density, reserved = data[8:16]
        require(self.version == 3 and self.density == 2, f"{name}: requires DCFA v3 density 2")
        require(name == f"ui:font.{self.slot}", f"{name}: slot/header mismatch")
        require(self.count > 0 and self.w > 0 and self.h > 0 and reserved == 0, f"{name}: invalid header")
        self.rw, self.rh = self.w * self.density, self.h * self.density
        self.cell_bytes = self.rw * self.rh
        self.pixel_offset = 16 + self.count * 8
        require(len(data) == self.pixel_offset + self.count * self.cell_bytes, f"{name}: incorrect blob length")
        self.data, self.name, self.cmap = data, name, {}
        previous = -1
        for i in range(self.count):
            cp, gid, advance, xoff = struct.unpack_from("<IHBB", data, 16 + i * 8)
            require(previous < cp <= 0x10FFFF and not 0xD800 <= cp <= 0xDFFF, f"{name}: invalid/sorted cmap")
            require(gid < self.count, f"{name}: out-of-bounds gid")
            self.cmap[cp] = (gid, advance, xoff)
            previous = cp
        require(self.cmap.get(0xFFFD, (-1,))[0] == 0, f"{name}: missing gid-zero replacement")

    def pixels(self, gid):
        start = self.pixel_offset + gid * self.cell_bytes
        return self.data[start:start + self.cell_bytes]

    def has(self, cp):
        return self.cmap.get(cp, (0,))[0] != 0

    def report(self):
        return {"entry": self.name, "slot": self.slot, "glyph_count": self.count,
                "density": self.density, "logical_cell": [self.w, self.h],
                "raster_cell": [self.rw, self.rh], "baseline": self.baseline,
                "line_height": self.line_height, "flags": self.flags,
                "blob_bytes": len(self.data), "coverage_bytes": self.count * self.cell_bytes,
                "atlas_layout": "glyph-major contiguous alpha cells (not a GPU texture)",
                "sha256": hashlib.sha256(self.data).hexdigest()}


def sample_atlas(atlas, titles):
    samples, errors, hashes = [], [], {}
    tofu = atlas.pixels(0)
    for cp in sorted(set(map(ord, "".join(titles)))):
        gid, advance, xoff = atlas.cmap.get(cp, (0, 0, 0))
        pixels = atlas.pixels(gid)
        digest = hashlib.sha256(pixels).hexdigest()
        samples.append({**point(cp), "gid": gid, "advance": advance, "xoff": xoff,
                        "nonzero_pixels": sum(v != 0 for v in pixels), "sha256": digest})
        if not gid or not any(pixels) or pixels == tofu:
            errors.append(f"{atlas.name}: sample U+{cp:04X} {chr(cp)} is absent/empty/tofu")
        if digest in hashes:
            errors.append(f"{atlas.name}: samples {chr(hashes[digest])} and {chr(cp)} have identical pixels")
        hashes[digest] = cp
    return samples, errors


def preview(atlas, titles, output):
    # Paste the compiled alpha bytes; never rerasterize CJK using a host font.
    scale, margin = atlas.density, 24
    label_height = 25
    row_height = max(atlas.rh, atlas.line_height * scale) + 18
    widths = [sum(atlas.cmap.get(ord(c), (0, atlas.w, 0))[1] * scale for c in title) + atlas.rw for title in titles]
    image = Image.new("RGB", (max(720, max(widths) + 2 * margin), 75 + len(titles) * (row_height + label_height)), "#101827")
    draw = ImageDraw.Draw(image)
    draw.text((margin, 16), f"COMPILED ATLAS / slot {atlas.slot} / density {scale} / native raster pixels", fill="#dbeafe")
    draw.text((margin, 36), "HOST FONT-BLOB PREVIEW ONLY - not Vita/device or GPU validation", fill="#fbbf24")
    y = 70
    for number, title in enumerate(titles, 1):
        draw.text((margin, y), f"title {number}: " + " ".join(f"U+{ord(c):04X}" for c in title), fill="#93a4bc")
        y += label_height
        pen = margin + atlas.rw
        for char in title:
            gid, advance, xoff = atlas.cmap.get(ord(char), (0, atlas.w, 0))
            mask = Image.frombytes("L", (atlas.rw, atlas.rh), atlas.pixels(gid))
            image.paste((240, 246, 255), (pen - xoff * scale, y), mask)
            pen += advance * scale
        y += row_height
    image.save(output)


def self_test():
    """Small repeatable corruption/tofu regressions; no build or font files."""
    def blob(density=2, second=b"\0\xff\0\0"):
        header = b"DCFA" + struct.pack("<HH8B", 3, 3, 1, 1, 1, 1, 0, 0, density, 0)
        cmap = b"".join(struct.pack("<IHBB", cp, gid, 1, 0)
                        for cp, gid in ((ord("白"), 1), (ord("跑"), 2), (0xFFFD, 0)))
        return header + cmap + b"\xff\xff\xff\xff" + b"\xff\0\0\0" + second

    good = blob()
    atlas = Atlas("ui:font.0", good)
    require(atlas.has(ord("白")) and not atlas.has(ord("分")) and not atlas.has(0xFFFD), "mapping regression")
    _, errors = sample_atlas(atlas, ["白跑"])
    require(not errors, f"valid sample regression: {errors}")
    corrupt_gid = bytearray(good)
    struct.pack_into("<H", corrupt_gid, 20, 3)
    unsorted = bytearray(good)
    struct.pack_into("<I", unsorted, 24, ord("白"))
    for name, broken in (("density", blob(density=1)), ("truncated", good[:-1]),
                         ("gid bounds", corrupt_gid), ("cmap ordering", unsorted)):
        try:
            Atlas("ui:font.0", broken)
        except ValueError:
            pass
        else:
            raise ValueError(f"self-test did not reject {name}")
    for name, pixels in (("empty", bytes(4)), ("tofu", b"\xff" * 4), ("duplicate", b"\xff\0\0\0")):
        _, errors = sample_atlas(Atlas("ui:font.0", blob(second=pixels)), ["白跑"])
        require(errors, f"self-test did not reject {name} glyph")
    _, errors = sample_atlas(atlas, ["分"])
    require(errors, "self-test did not reject absent sample")
    require(len(gb2312_han()) == 6763, "Han charset regression")
    print("PASS: mapping, density, truncation, gid bounds, cmap ordering, empty/tofu/duplicate/missing samples, GB2312 Han count")
    return 0


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--self-test", action="store_true", help="run in-memory checker regressions without reading a PAK")
    parser.add_argument("--pak", type=Path, default=ROOT / ".pocket-build/ui/mrp-vita-ui.pak")
    parser.add_argument("--font-config", type=Path, default=ROOT / "ui/src/fonts.json")
    parser.add_argument("--output-dir", type=Path, default=ROOT / ".pocket-build/validation/ui-cjk")
    parser.add_argument("--cjk-slots", default="0", help="comma-separated slots requiring full GB2312 Han coverage")
    parser.add_argument("--strict-charset", action="store_true", help="also fail on missing non-Han charset characters")
    parser.add_argument("--verbose-missing", action="store_true", help="print first 100 missing codepoints; full lists always go to JSON")
    parser.add_argument("--title", action="append", help="additional sampled title; does not replace default Chinese samples")
    args = parser.parse_args(argv)
    if args.self_test:
        return self_test()
    points, fallbacks = read_config(args.font_config)
    han = gb2312_han()
    selected = {int(slot) for slot in args.cjk_slots.split(",")}
    titles = list(TITLES) + (args.title or [])
    data, entries = read_pak(args.pak)
    atlases = sorted((Atlas(name, blob) for name, blob in entries.items() if name.startswith("ui:font.")), key=lambda a: a.slot)
    require(atlases, "no font blobs in PAK")
    missing_slots = selected - {a.slot for a in atlases}
    require(not missing_slots, f"required CJK slots absent: {sorted(missing_slots)}")
    # This is one observation, not a polling loop. Never build or wait here.
    require(all(a.count > 7000 for a in atlases if a.slot in selected), "CJK atlas glyph count <=7000; build not ready (not polling or rebuilding)")
    args.output_dir.mkdir(parents=True, exist_ok=True)
    report = {"pak": str(args.pak.resolve()), "pak_sha256": hashlib.sha256(data).hexdigest(),
              "pak_bytes": len(data), "charset_count": len(points), "gb2312_han_count": len(han),
              "policy": "all slots density2; selected slots GB2312 Han required; symbols reported" if not args.strict_charset else "all configured characters required in selected slots",
              "cjk_slots": sorted(selected), "device_tested": False, "gpu_paging_tested": False,
              "preview_source": "compiled DCFA alpha bytes, host compositing at native density2 raster size",
              "fallbacks": [], "fonts": [], "errors": []}
    union = set()
    for path in fallbacks:
        coverage, formats = fallback_cmap(path)
        union.update(coverage)
        missing = sorted(set(points) - coverage)
        report["fallbacks"].append({"path": str(path), "sha256": hashlib.sha256(path.read_bytes()).hexdigest(),
                                    "cmap_formats": formats, "charset_missing_count": len(missing),
                                    "charset_missing": [point(cp) for cp in missing]})
    report["fallback_union_missing"] = [point(cp) for cp in points if cp not in union]
    for atlas in atlases:
        item = atlas.report()
        missing = [cp for cp in points if not atlas.has(cp)]
        missing_han = sorted(cp for cp in han if not atlas.has(cp))
        item.update(charset_mapped_nonzero=len(points) - len(missing), charset_missing_count=len(missing),
                    charset_missing=[point(cp) for cp in missing], gb2312_han_mapped_nonzero=len(han) - len(missing_han),
                    gb2312_han_missing=[point(cp) for cp in missing_han], cjk_required=atlas.slot in selected)
        if atlas.slot in selected:
            if missing_han:
                report["errors"].append(f"{atlas.name}: {len(missing_han)} GB2312 Han characters missing")
            if args.strict_charset and missing:
                report["errors"].append(f"{atlas.name}: {len(missing)} configured characters missing")
            item["samples"], errors = sample_atlas(atlas, titles)
            report["errors"].extend(errors)
            target = args.output_dir / f"chinese-titles-slot-{atlas.slot}.png"
            preview(atlas, titles, target)
            item["preview"] = str(target.resolve())
        report["fonts"].append(item)
        print(f"{atlas.name}: glyphs={atlas.count}, logical={atlas.w}x{atlas.h}, raster={atlas.rw}x{atlas.rh}, density={atlas.density}, bytes={len(atlas.data)}, charset={len(points)-len(missing)}/{len(points)}, Han={len(han)-len(missing_han)}/{len(han)}, CJK-required={atlas.slot in selected}")
        if args.verbose_missing and atlas.slot in selected and missing:
            print("  charset missing (first 100): " + " ".join(f"U+{cp:04X}({chr(cp)})" for cp in missing[:100]))
    absent = report["fallback_union_missing"]
    print(f"Fallback union lacks {len(absent)} configured characters (full missing lists in JSON).")
    if args.verbose_missing:
        print("  fallback missing (first 100): " + " ".join(f"{p['codepoint']}({p['character']})" for p in absent[:100]))
    report["passed"] = not report["errors"]
    report_path = args.output_dir / "font-report.json"
    report_path.write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    print(f"{'PASS' if report['passed'] else 'FAIL'}: {report_path}")
    print("Host atlas inspection only; no claim of Vita rendering or GPU paging correctness.")
    for error in report["errors"]:
        print(error, file=sys.stderr)
    return 0 if report["passed"] else 1


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (ValueError, OSError, struct.error, KeyError) as exc:
        print(f"FONT CHECK ERROR: {exc}", file=sys.stderr)
        sys.exit(2)
