#!/usr/bin/env python3
"""Build true-alpha controls from the preserved user-supplied RGB icon sheet.

From the project root: source ./env.sh && python3 mrp-vita/scripts/generate-control-icons.py
Requires the existing Pillow, NumPy and SciPy installations. Never reads legacy /tmp data.
Only the ten controls already referenced by MenuIcon.tsx replace runtime assets;
the complete seventeen-icon set is also exported at source resolution.
"""
from __future__ import annotations

import argparse
import hashlib
import json
from pathlib import Path

import numpy as np
from PIL import Image, ImageDraw, ImageFont
from scipy import ndimage

ROOT = Path(__file__).resolve().parents[2]
SOURCES = ROOT / "mrp-vita/ui/assets/control-icons"
RUNTIME = ROOT / "mrp-vita/ui/src/icons"
DIST = ROOT / "mrp-vita/dist"
MASTER_NAME = "control-icons-transparent-2175x480.png"
COMPARISON_NAME = "control-icons-background-removal-comparison.png"
STRUCTURE = np.ones((3, 3), dtype=bool)


def digest(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def rgba_image(array: np.ndarray) -> Image.Image:
    return Image.fromarray(np.clip(array * 255 + 0.5, 0, 255).astype(np.uint8), "RGBA")


def nearest_colors(rgb: np.ndarray, known: np.ndarray) -> np.ndarray:
    """Extend colors only for the unknown edge band, without filtering the artwork."""
    indices = ndimage.distance_transform_edt(~known, return_distances=False, return_indices=True)
    return rgb[indices[0], indices[1]]


def remove_background(source: Image.Image, settings: dict) -> tuple[np.ndarray, np.ndarray]:
    """Border-connected trimap + local foreground/background color-line matting.

    A global white key would erase the enclosed Circle/Start/Play lettering. Only
    border-connected neutral bright pixels are background. Opaque interiors are
    copied byte-for-byte; the narrow contour band alone gets fractional coverage
    and RGB decontamination (not a blur of the white glyphs).
    """
    rgb = np.asarray(source.convert("RGB"), dtype=np.float32) / 255
    neutral = np.ptp(rgb, axis=2) < settings["maximumChroma"] / 255
    candidate = (rgb.mean(axis=2) > settings["minimumLuminance"] / 255) & neutral
    seed = np.zeros(candidate.shape, dtype=bool)
    seed[0, :] = candidate[0, :]
    seed[-1, :] = candidate[-1, :]
    seed[:, 0] = candidate[:, 0]
    seed[:, -1] = candidate[:, -1]
    exterior = ndimage.binary_propagation(seed, mask=candidate)
    foreground = ~exterior
    labels, count = ndimage.label(foreground)
    areas = np.bincount(labels.ravel())
    # Isolated compression/ringing specks must not survive as floating pixels.
    keep = areas >= 100
    keep[0] = False
    foreground = keep[labels]
    assert np.count_nonzero(keep) == 17, f"Expected 17 controls, found {np.count_nonzero(keep)} / {count}"
    exterior = ~foreground
    radius = settings["trimapRadius"]
    solid = ndimage.binary_erosion(foreground, structure=STRUCTURE, iterations=radius)
    clear = ndimage.binary_erosion(exterior, structure=STRUCTURE, iterations=radius, border_value=1)
    fg = nearest_colors(rgb, solid)
    bg = nearest_colors(rgb, clear)
    color_line = fg - bg
    alpha = np.clip(np.sum((rgb - bg) * color_line, axis=2) /
                    np.maximum(np.sum(color_line * color_line, axis=2), 1e-6), 0, 1)
    alpha[clear] = 0
    alpha[solid] = 1
    alpha[alpha < settings["alphaNoiseFloor"]] = 0
    alpha[alpha > 1 - settings["alphaNoiseFloor"]] = 1
    # Unknown colors use the nearest uncontaminated rim instead of retaining the
    # white/gray matte in RGB. Transparent RGB is zero, suitable for premult baking.
    clean_rgb = np.where(solid[..., None], rgb, fg)
    clean_rgb[alpha == 0] = 0
    return np.dstack((clean_rgb, alpha)), solid


def crop_icon(master: np.ndarray, spec: dict) -> np.ndarray:
    x0, y0, x1, y1 = spec["crop"]
    return master[y0:y1, x0:x1]


def resample_icon(master: np.ndarray, spec: dict, density: int) -> Image.Image:
    """Map alpha-50% bounds to the canvas center with premultiplied resampling.

    Hamming coverage has no Lanczos exterior ringing. Interior RGB uses Lanczos
    to retain small white glyph detail. This does not add a global sharpening or
    blur pass, and it retains the original logical canvas/box dimensions.
    """
    source = crop_icon(master, spec)
    ys, xs = np.where(source[..., 3] >= 0.5)
    bounds = (xs.min(), ys.min(), xs.max() + 1, ys.max() + 1)
    width, height = bounds[2] - bounds[0], bounds[3] - bounds[1]
    cx, cy = (bounds[0] + bounds[2]) / 2, (bounds[1] + bounds[3]) / 2
    cw, ch = (v * density for v in spec["canvas"])
    iw, ih = (v * density for v in spec["content"])
    # Contain, not independent x/y stretching: circular controls stay circular.
    source_per_pixel = max(width / iw, height / ih)
    premult = np.dstack((source[..., :3] * source[..., 3:4], source[..., 3]))
    pad = int(np.ceil(max(cw, ch) * source_per_pixel / 2)) + 16
    padded = np.pad(premult, ((pad, pad), (pad, pad), (0, 0)))
    box = (cx + pad - cw * source_per_pixel / 2,
           cy + pad - ch * source_per_pixel / 2,
           cx + pad + cw * source_per_pixel / 2,
           cy + pad + ch * source_per_pixel / 2)
    channels = [Image.fromarray(np.ascontiguousarray(padded[..., c]), "F") for c in range(4)]
    alpha = np.clip(np.asarray(channels[3].resize((cw, ch), Image.Resampling.HAMMING, box=box)), 0, 1)
    soft = np.dstack([np.asarray(c.resize((cw, ch), Image.Resampling.HAMMING, box=box)) for c in channels[:3]])
    sharp = np.dstack([np.asarray(c.resize((cw, ch), Image.Resampling.LANCZOS, box=box)) for c in channels[:3]])
    weight = np.clip((alpha - 0.70) / 0.25, 0, 1)[..., None]
    rgb = np.clip((sharp * weight + soft * (1 - weight)) / np.maximum(alpha[..., None], 1e-6), 0, 1)
    alpha[alpha < 0.012] = 0
    # Low-alpha edge RGB comes from a reliable opaque rim, not division noise.
    reliable = alpha >= 0.85
    if spec.get("darkRim"):
        # The thin black Play outline surrounds a white center; using that
        # center as an edge donor would create a white halo at 1x.
        reliable &= rgb.mean(axis=2) < 0.5
    if reliable.any():
        rim = nearest_colors(rgb, reliable)
        edge_cutoff = 0.55 if spec.get("darkRim") else 0.45
        rgb = np.where((alpha < edge_cutoff)[..., None], rim, rgb)
    rgb[alpha == 0] = 0
    return rgba_image(np.dstack((rgb, alpha)))


def alpha_stats(image: Image.Image) -> dict:
    data = np.asarray(image)
    alpha = data[..., 3]
    ys, xs = np.where(alpha >= 128)
    bounds = [int(xs.min()), int(ys.min()), int(xs.max() + 1), int(ys.max() + 1)]
    return {"size": list(image.size), "alpha0": int(np.count_nonzero(alpha == 0)),
            "alpha255": int(np.count_nonzero(alpha == 255)),
            "alphaPartial": int(np.count_nonzero((alpha > 0) & (alpha < 255))),
            "coverageBounds": bounds,
            "boundsCenterError": [round((bounds[0] + bounds[2] - image.width) / 2, 4),
                                  round((bounds[1] + bounds[3] - image.height) / 2, 4)]}


def checkerboard(size: tuple[int, int], cell: int = 20) -> Image.Image:
    yy, xx = np.indices((size[1], size[0]))
    values = np.where((xx // cell + yy // cell) % 2, 210, 246).astype(np.uint8)
    return Image.fromarray(np.repeat(values[..., None], 3, axis=2), "RGB").convert("RGBA")


def comparison(source: Image.Image, master: Image.Image, manifest: dict, before_dir: Path | None = None) -> Image.Image:
    """A labeled proof only; never use this opaque image as an icon asset."""
    width, height = 1500, 1140
    result = Image.new("RGB", (width, height), "#141a22")
    draw = ImageDraw.Draw(result)
    font_path = "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf"
    font = ImageFont.truetype(font_path, 20)
    small = ImageFont.truetype(font_path, 16)
    rows = [("SOURCE RGB (checkerboard baked in)", source.convert("RGBA")),
            ("TRUE RGBA over a NEW checkerboard (preview only)", master),
            ("TRUE RGBA over dark UI background", master)]
    for index, (label, strip) in enumerate(rows):
        top = 48 + index * 274
        draw.text((18, top - 32), label, fill="#ffffff", font=font)
        # Each source row uses the complete composition at a compact 0.5 scale.
        resized = strip.resize((1088, 240), Image.Resampling.LANCZOS)
        surface = checkerboard(resized.size, 17) if index == 1 else Image.new("RGBA", resized.size, "#141a22")
        surface.alpha_composite(resized)
        result.paste(surface.convert("RGB"), (18, top))
        if index:
            light = Image.new("RGBA", (360, 240), "#f2f0e9")
            x0, y0, x1, y1 = manifest["icons"]["circle"]["crop"]
            circle = master.crop((x0, y0, x1, y1))
            light.alpha_composite(circle, ((360 - circle.width) // 2, (240 - circle.height) // 2))
            result.paste(light.convert("RGB"), (1122, top))
    label = "BEFORE / AFTER" if before_dir is not None else "CURRENT"
    draw.text((18, 842), f"Current MenuIcon assets: {label} (enlarged native @2x pixels)", fill="#ffffff", font=small)
    for index, (name, spec) in enumerate((n, s) for n, s in manifest["icons"].items() if "canvas" in s):
        x = 18 + index * 147
        draw.text((x, 868), name, fill="#ffffff", font=small)
        paths = ([before_dir / f"{name}@2x.png"] if before_dir is not None else []) + [RUNTIME / f"{name}@2x.png"]
        for row, path in enumerate(paths):
            image = Image.open(path).convert("RGBA")
            # Fixed 4x here so all ten controls fit; @2x asset -> 8x logical pixels.
            zoom = image.resize((image.width * 4, image.height * 4), Image.Resampling.NEAREST)
            if zoom.width > 132:
                zoom = zoom.resize((128, 64), Image.Resampling.NEAREST)
            surface = checkerboard((132, 112), 12)
            surface.alpha_composite(zoom, ((132 - zoom.width) // 2, (112 - zoom.height) // 2))
            result.paste(surface.convert("RGB"), (x, 896 + row * 118))
    return result


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--preview", action="store_true", help="also export an opaque source/alpha comparison")
    parser.add_argument("--before-dir", type=Path, help="optional snapshot for a runtime before/after preview")
    args = parser.parse_args()
    manifest = json.loads((SOURCES / "manifest.json").read_text())
    source_path = SOURCES / manifest["source"]
    assert digest(source_path) == manifest["sourceSha256"], "Source digest mismatch; do not replace the preserved original"
    source = Image.open(source_path)
    assert list(source.size) == manifest["sourceSize"]
    array, solid = remove_background(source, manifest["background"])
    master = rgba_image(array)
    fullres = SOURCES / "fullres"
    fullres.mkdir(exist_ok=True)
    RUNTIME.mkdir(exist_ok=True)
    DIST.mkdir(exist_ok=True)
    master.save(SOURCES / "transparent-master.png", optimize=True)
    master.save(DIST / MASTER_NAME, optimize=True)
    report = {"sourceSha256": digest(source_path), "master": alpha_stats(master), "fullres": {}, "runtime": {}}
    for name, spec in manifest["icons"].items():
        full = rgba_image(crop_icon(array, spec))
        full.save(fullres / f"{name}.png", optimize=True)
        report["fullres"][name] = alpha_stats(full)
        if "canvas" in spec:
            for density in [1, 2]:
                icon = resample_icon(array, spec, density)
                filename = f"{name}{'@2x' if density == 2 else ''}.png"
                icon.save(RUNTIME / filename, optimize=True)
                report["runtime"][filename] = alpha_stats(icon)
    # Core identity is an acceptance invariant, not a global smoothing operation.
    source_rgb = np.asarray(source.convert("RGB"))
    assert np.array_equal(np.asarray(master)[solid, :3], source_rgb[solid])
    report["unchangedOpaqueInteriorPixels"] = int(solid.sum())
    (SOURCES / "generated.json").write_text(json.dumps(report, indent=2) + "\n")
    if args.preview:
        comparison(source, master, manifest, args.before_dir).save(DIST / COMPARISON_NAME, optimize=True)
    print(f"Exported RGBA master {master.size}, 17 full-resolution crops and {len(report['runtime'])} runtime PNGs")
    print(f"Opaque interior pixels retained byte-for-byte: {int(solid.sum())}")
    print(f"Transparent deliverable: {DIST / MASTER_NAME}")


if __name__ == "__main__":
    main()
