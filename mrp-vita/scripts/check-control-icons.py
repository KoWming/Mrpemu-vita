#!/usr/bin/env python3
"""Check transparent controls and optionally the compiled current PocketJS UI PAK.

source ./env.sh && python3 mrp-vita/scripts/check-control-icons.py
source ./env.sh && python3 mrp-vita/scripts/check-control-icons.py --pak mrp-vita/.pocket-build/ui/mrp-vita-ui.pak
"""
from __future__ import annotations

import argparse
import hashlib
import importlib.util
import json
from pathlib import Path
import re
import struct

import numpy as np
from PIL import Image
from scipy import ndimage

ROOT = Path(__file__).resolve().parents[2]
ASSETS = ROOT / "mrp-vita/ui/assets/control-icons"
ICONS = ROOT / "mrp-vita/ui/src/icons"


def require(condition: bool, message: str) -> None:
    if not condition:
        raise AssertionError(message)


def read_rgba(path: Path) -> np.ndarray:
    image = Image.open(path)
    require(image.mode == "RGBA", f"Not real RGBA: {path}")
    return np.asarray(image)


def pak_entries(path: Path) -> dict[str, bytes]:
    data = path.read_bytes()
    count, directory, names = struct.unpack_from("<III", data, 8)
    entries = {}
    for index in range(count):
        at = directory + index * 24
        offset, length, name_offset = struct.unpack_from("<III", data, at + 4)
        name_length = struct.unpack_from("<H", data, at + 16)[0]
        name = data[names + name_offset:names + name_offset + name_length].decode()
        entries[name] = data[offset:offset + length]
    return entries


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--pak", type=Path)
    parser.add_argument("--report", type=Path, default=ROOT / ".work-data/validation/hires-icons-20261202/checks.json")
    args = parser.parse_args()
    manifest = json.loads((ASSETS / "manifest.json").read_text())
    original = ASSETS / manifest["source"]
    require(hashlib.sha256(original.read_bytes()).hexdigest() == manifest["sourceSha256"], "Preserved source changed")
    master = read_rgba(ASSETS / "transparent-master.png")
    require(list(master.shape[:2][::-1]) == manifest["sourceSize"], "Master dimensions changed")
    require(np.array_equal(master, read_rgba(ROOT / "mrp-vita/dist/control-icons-transparent-2175x480.png")), "Dist master differs")
    alpha = master[..., 3]
    border = np.concatenate([alpha[0], alpha[-1], alpha[:, 0], alpha[:, -1]])
    require(not border.any(), "Master border retains an opaque checkerboard")
    require((alpha == 0).sum() > alpha.size * 0.60, "Expected >60% true transparency")
    require(((alpha > 0) & (alpha < 255)).sum() > 5000, "Missing antialiased contour pixels")
    require(not master[alpha == 0, :3].any(), "Transparent pixels retain matte RGB")
    _, components = ndimage.label(alpha >= 128)
    require(components == 17, f"Expected exactly 17 solid controls, found {components}")
    generator_spec = importlib.util.spec_from_file_location("control_icon_generator", Path(__file__).with_name("generate-control-icons.py"))
    generator = importlib.util.module_from_spec(generator_spec)
    generator_spec.loader.exec_module(generator)
    expected, solid = generator.remove_background(Image.open(original), manifest["background"])
    require(np.array_equal(master, np.asarray(generator.rgba_image(expected))), "Master is not reproducible")
    require(np.array_equal(master[solid, :3], np.asarray(Image.open(original))[solid]), "Interior white glyphs/artwork blurred or altered")
    ui = (ROOT / "mrp-vita/ui/src/MenuIcon.tsx").read_text()
    references = set(re.findall(r'src="icons/([^"/]+)\.png"', ui))
    runtime_names = {name for name, spec in manifest["icons"].items() if "canvas" in spec}
    require(references == runtime_names, f"Current MenuIcon does not use generated assets: {references ^ runtime_names}")
    report = {"passed": True, "sourceSha256": manifest["sourceSha256"], "masterSize": list(alpha.shape[::-1]),
              "masterAlpha0": int((alpha == 0).sum()), "masterPartialAlpha": int(((alpha > 0) & (alpha < 255)).sum()),
              "solidComponents": components, "unchangedInteriorPixels": int(solid.sum()), "fullresCount": 17,
              "runtime": {}, "pakIconsVerified": 0}
    pak = pak_entries(args.pak) if args.pak else None
    for name, spec in manifest["icons"].items():
        full = read_rgba(ASSETS / "fullres" / f"{name}.png")
        x0, y0, x1, y1 = spec["crop"]
        require(np.array_equal(full, master[y0:y1, x0:x1]), f"Full-resolution crop mismatch: {name}")
        _, count = ndimage.label(full[..., 3] >= 128)
        require(count == 1, f"Broken or contaminated full-resolution crop: {name}")
        edge = (full[..., 3] > 0) & (full[..., 3] < 128)
        # The blank placeholder has a gray rim; dpad has a gray border. All
        # other controls have dark outlines and must not retain a white matte.
        ceiling = 180 if name in ("blank", "dpad") else 65
        require(full[edge, :3].mean(axis=1).max() < ceiling, f"Matte contamination: {name}")
        if name != "blank":
            require(((full[..., :3].min(axis=2) > 220) & (full[..., 3] == 255)).sum() > 80, f"Enclosed white glyph removed: {name}")
        if "canvas" not in spec:
            continue
        for density in (1, 2):
            filename = f"{name}{'@2x' if density == 2 else ''}.png"
            image = Image.open(ICONS / filename)
            actual = read_rgba(ICONS / filename)
            require(image.size == tuple(v * density for v in spec["canvas"]), f"Wrong density: {filename}")
            require(all(v & (v - 1) == 0 for v in image.size), f"Non-power-of-two: {filename}")
            require(np.array_equal(actual, np.asarray(generator.resample_icon(expected, spec, density))), f"Nonreproducible runtime icon: {filename}")
            a = actual[..., 3]
            stats = generator.alpha_stats(image)
            require(max(abs(v) for v in stats["boundsCenterError"]) <= 0.5, f"Off-center alpha bounds: {filename}")
            require(((a > 0) & (a < 255)).sum() >= 20, f"Binary/jagged coverage: {filename}")
            require(not actual[a == 0, :3].any(), f"Transparent matte RGB: {filename}")
            if density == 2:
                require(not np.concatenate([a[0], a[-1], a[:, 0], a[:, -1]]).any(), f"Clipped native-density icon: {filename}")
            edge = (a > 0) & (a < 115)
            require(actual[edge, :3].mean(axis=1).max() < 180, f"White halo in runtime edge: {filename}")
            report["runtime"][filename] = stats
        if pak is not None:
            key = f"ui:img.icons/{name}.png"
            require(key in pak, f"Current UI PAK missing {key}")
            blob = pak[key]
            image = Image.open(ICONS / f"{name}@2x.png")
            require(struct.unpack_from("<HH", blob) == image.size, f"PAK did not use @2x: {key}")
            require(blob[4] == 3 and blob[8:] == image.tobytes(), f"PAK pixels differ from transparent assets: {key}")
            report["pakIconsVerified"] += 1
    args.report.parent.mkdir(parents=True, exist_ok=True)
    args.report.write_text(json.dumps(report, indent=2) + "\n")
    print(f"PASS: 17 fullres controls, 20 reproducible RGBA runtime assets, {components} components")
    print(f"PASS: {report['masterAlpha0']} transparent / {report['masterPartialAlpha']} partial-alpha pixels; {int(solid.sum())} interior RGB pixels unchanged")
    print("PASS: <=0.5 physical-pixel alpha-bounds centering; native @2x borders clear; no white-matte edges")
    if pak is not None:
        print(f"PASS: {report['pakIconsVerified']} current PocketJS PAK controls match @2x PNG bytes exactly")
    print(f"Report: {args.report}")


if __name__ == "__main__":
    main()
