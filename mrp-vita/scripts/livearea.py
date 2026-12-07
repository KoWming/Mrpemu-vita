"""Generate PS Vita LiveArea artwork (icon0.png, bg.png, startup.png, template.xml).

Design notes:
- `icon0.png` (128x128, 8-bit indexed PNG):
  Preserved unchanged from `mrp-vita/dist/pic/logo.jpg` so the home-screen bubble
  icon stays identical.
- `bg.png` (840x500, 8-bit indexed PNG via libimagequant, NO alpha/tRNS):
  Clean, minimalist midnight-sapphire studio backdrop tailored for `style="psmobile"`
  (gate occupies `x=520..800, y=154..312`). Showcases the original high-resolution
  `logo.jpg` hero emblem on the left with zero extra text clutter and zero legacy
  bottom game icons, framed by subtle concentric orbits, soft glass bubbles, and a
  calm stage for the right-side LiveArea gate.
- `startup.png` (280x158, 8-bit indexed PNG via libimagequant with tRNS alpha):
  Re-composes the authentic high-resolution foreground elements from `logo.jpg`
  (orange neon gamepad + glossy blue "m" bubble on the left, original "MRP" +
  "冒泡模拟器" wordmark on the right) strictly inside `y=10..104`, leaving `y=110..158`
  completely transparent so the PS Vita OS cyan "开始" button (`x=80..200, y=118..150`)
  never occludes the logo text.
"""

from collections import deque
import math
import pathlib
import struct
import sys


MRP_VITA_ROOT = pathlib.Path(__file__).resolve().parent.parent
REPO_ROOT = MRP_VITA_ROOT.parent
PIC_DIR = MRP_VITA_ROOT / "dist/pic"
TRACKED_LOGO_PATH = MRP_VITA_ROOT / "ui/assets/logo.jpg"
LOGO_PATH = TRACKED_LOGO_PATH if TRACKED_LOGO_PATH.is_file() else (PIC_DIR / "logo.jpg")

FONT_CJK = MRP_VITA_ROOT / "ui/assets/DroidSansFallbackFull.ttf"
FONT_CJK_SYS = pathlib.Path("/usr/share/fonts/truetype/droid/DroidSansFallbackFull.ttf")

TEMPLATE_XML = """<?xml version="1.0" encoding="utf-8"?>
<livearea style="psmobile" format-ver="01.00" content-rev="1">
\t<livearea-background>
\t\t<image>bg.png</image>
\t</livearea-background>
\t
\t<gate>
\t\t<startup-image>startup.png</startup-image>
\t</gate>
</livearea>
"""


def _load_font(path: pathlib.Path, size: int, fallback: pathlib.Path | None = None):
    from PIL import ImageFont

    for candidate in (path, fallback):
        if candidate and candidate.is_file():
            return ImageFont.truetype(str(candidate), size)
    return ImageFont.load_default()


def _save_indexed_png_no_alpha(img_rgb, out_path: pathlib.Path):
    """Save 8-bit indexed palette PNG (color_type=3, bit_depth=8) with NO tRNS chunk."""
    from PIL import Image, features

    out_path.parent.mkdir(parents=True, exist_ok=True)
    rgb = img_rgb.convert("RGB")
    if features.check("libimagequant"):
        # Pillow's LIBIMAGEQUANT requires RGBA input; extract the pure RGB palette +
        # index bytes into a fresh "P" image so zero tRNS alpha chunk is ever emitted.
        pal_q = rgb.convert("RGBA").quantize(
            colors=256,
            method=Image.Quantize.LIBIMAGEQUANT,
            dither=Image.Dither.FLOYDSTEINBERG,
        )
        pal = Image.new("P", pal_q.size)
        pal.frombytes(pal_q.tobytes())
        pal.putpalette(pal_q.getpalette("RGB"))
    else:
        pal = rgb.quantize(
            colors=256,
            method=Image.Quantize.MEDIANCUT,
            dither=Image.Dither.FLOYDSTEINBERG,
        )
    pal.info.pop("transparency", None)
    pal.save(out_path, format="PNG", bits=8)
    _assert_png_spec(out_path, rgb.size, allow_trns=False)


def _save_indexed_png_with_alpha(img_rgba, out_path: pathlib.Path, use_libimagequant: bool = True):
    """Save 8-bit indexed palette PNG (color_type=3, bit_depth=8) preserving RGBA via tRNS."""
    from PIL import Image, features

    out_path.parent.mkdir(parents=True, exist_ok=True)
    rgba = img_rgba.convert("RGBA")
    if use_libimagequant and features.check("libimagequant"):
        pal = rgba.quantize(
            colors=256,
            method=Image.Quantize.LIBIMAGEQUANT,
            dither=Image.Dither.FLOYDSTEINBERG,
        )
    else:
        pal = rgba.quantize(
            colors=255,
            method=Image.Quantize.FASTOCTREE,
            dither=Image.Dither.NONE,
        )
    pal.save(out_path, format="PNG", bits=8)
    _assert_png_spec(out_path, rgba.size, allow_trns=True)


def _assert_png_spec(path: pathlib.Path, expected_size: tuple[int, int], allow_trns: bool):
    data = path.read_bytes()
    assert data[:8] == b"\x89PNG\r\n\x1a\n", f"{path}: invalid PNG signature"
    w, h, bit_depth, color_type, _, _, _ = struct.unpack_from(">IIBBBBB", data, 16)
    assert (w, h) == expected_size, f"{path}: size {(w, h)} != {expected_size}"
    assert bit_depth == 8, f"{path}: bit_depth {bit_depth} != 8"
    assert color_type == 3, f"{path}: color_type {color_type} != 3 (indexed)"
    has_trns = b"tRNS" in data
    if not allow_trns:
        assert not has_trns, f"{path}: unexpected tRNS alpha chunk in opaque LiveArea image"


def _radial_glow(arr_f32, cx: float, cy: float, rx: float, ry: float, color, strength: float, power: float = 2.0):
    import numpy as np

    h, w = arr_f32.shape[:2]
    ys, xs = np.ogrid[0:h, 0:w]
    d2 = ((xs - cx) / rx) ** 2 + ((ys - cy) / ry) ** 2
    falloff = np.clip(1.0 - np.sqrt(np.clip(d2, 0.0, 4.0)), 0.0, 1.0) ** power
    falloff *= strength
    for c in range(3):
        arr_f32[:, :, c] += color[c] * falloff


def _draw_glass_bubble(canvas_rgba, cx: float, cy: float, radius: float, opacity: float = 0.22, tint=(110, 200, 255)):
    """Draw a subtle translucent glass sphere evoking '冒泡' depth-of-field bokeh."""
    from PIL import Image
    import numpy as np

    pad = int(math.ceil(radius * 1.12)) + 4
    box = pad * 2
    ys, xs = np.ogrid[0:box, 0:box]
    dx = (xs - pad) / radius
    dy = (ys - pad) / radius
    r = np.sqrt(dx ** 2 + dy ** 2)
    inside = r <= 1.0

    arr = np.zeros((box, box, 4), dtype=np.float32)
    fresnel = np.where(inside, np.clip(r, 0.0, 1.0) ** 2.7, 0.0)
    fill_a = np.where(inside, 0.12 + fresnel * 0.88, 0.0) * opacity * 255.0

    sx = (dx + 0.36) / 0.27
    sy = (dy + 0.38) / 0.21
    spec = np.where(inside, np.clip(1.0 - (sx ** 2 + sy ** 2), 0.0, 1.0) ** 2.0, 0.0)

    bx = (dx - 0.34) / 0.42
    by = (dy - 0.38) / 0.36
    bounce = np.where(inside, np.clip(1.0 - (bx ** 2 + by ** 2), 0.0, 1.0) ** 2.0, 0.0)

    arr[:, :, 0] = np.clip(tint[0] + spec * 155.0 + bounce * 28.0, 0, 255)
    arr[:, :, 1] = np.clip(tint[1] + spec * 145.0 + bounce * 18.0, 0, 255)
    arr[:, :, 2] = np.clip(tint[2] + spec * 115.0 + bounce * 16.0, 0, 255)
    arr[:, :, 3] = np.clip(fill_a + spec * opacity * 260.0, 0, 255)

    aa = np.clip((1.0 - r) * max(3.0, radius * 0.14), 0.0, 1.0)
    arr[:, :, 3] *= aa

    canvas_rgba.alpha_composite(Image.fromarray(arr.astype(np.uint8), "RGBA"), (int(round(cx - pad)), int(round(cy - pad))))


def _draw_ps_symbols(draw, start_x: float, cy: float, size: float, gap: float, stroke_w: int, color):
    """Draw minimalist PlayStation △ ○ × □ vector outlines."""
    half = size / 2.0
    tx = start_x
    tri = [
        (tx, cy - half * 0.92),
        (tx + half * 0.95, cy + half * 0.82),
        (tx - half * 0.95, cy + half * 0.82),
    ]
    draw.polygon(tri, outline=color, width=stroke_w)
    ox = start_x + gap
    draw.ellipse([ox - half * 0.88, cy - half * 0.88, ox + half * 0.88, cy + half * 0.88], outline=color, width=stroke_w)
    xx = start_x + gap * 2
    d = half * 0.76
    draw.line([(xx - d, cy - d), (xx + d, cy + d)], fill=color, width=stroke_w)
    draw.line([(xx + d, cy - d), (xx - d, cy + d)], fill=color, width=stroke_w)
    qx = start_x + gap * 3
    q = half * 0.78
    draw.rectangle([qx - q, cy - q, qx + q, cy + q], outline=color, width=stroke_w)


def _extract_full_logo_badge():
    """Extract the full circular logo badge from logo.jpg with clean transparent exterior."""
    from PIL import Image
    import numpy as np

    logo_src = Image.open(LOGO_PATH).convert("RGB")
    arr = np.array(logo_src)
    lum = np.max(arr, axis=2)
    mask = lum > 15
    y_indices, x_indices = np.where(mask)
    ymin, ymax = int(y_indices.min()), int(y_indices.max())
    xmin, xmax = int(x_indices.min()), int(x_indices.max())
    size = max(xmax - xmin + 1, ymax - ymin + 1)
    cx, cy = (xmin + xmax) // 2, (ymin + ymax) // 2
    crop_box = (cx - size // 2, cy - size // 2, cx + size // 2, cy + size // 2)
    cropped = logo_src.crop(crop_box).convert("RGBA")
    arr_c = np.array(cropped)

    h_c, w_c = arr_c.shape[:2]
    visited = np.zeros((h_c, w_c), dtype=bool)
    q = deque([(0, 0), (0, w_c - 1), (h_c - 1, 0), (h_c - 1, w_c - 1)])
    for x, y in list(q):
        visited[y, x] = True
    while q:
        x, y = q.popleft()
        for dx, dy in [(-1, 0), (1, 0), (0, -1), (0, 1)]:
            nx, ny = x + dx, y + dy
            if 0 <= nx < w_c and 0 <= ny < h_c and not visited[ny, nx]:
                r, g, b = arr_c[ny, nx, :3]
                if max(r, g, b) < 25:
                    visited[ny, nx] = True
                    q.append((nx, ny))
    arr_c[visited, 3] = 0
    # Smooth anti-aliased edge transition for near-black pixels bordering transparent exterior
    rgb_max = np.max(arr_c[:, :, :3], axis=2)
    soft = (~visited) & (rgb_max < 25)
    arr_c[soft, 3] = (rgb_max[soft].astype(np.float32) / 25.0 * 255.0).astype(np.uint8)
    return Image.fromarray(arr_c, "RGBA")


def _extract_logo_parts():
    """Extract clean foreground elements from logo.jpg:
    1) upper_icon: orange neon gamepad + glossy sky-blue 'm' speech bubble
    2) mrp_text: bold italic white 'MRP'
    3) cn_text: embossed golden-orange '冒泡模拟器'
    """
    from PIL import Image, ImageFilter
    import numpy as np

    src = np.array(Image.open(LOGO_PATH).convert("RGB"))

    def _trim_rgba(arr_rgba, pad: int = 4):
        ys, xs = np.where(arr_rgba[:, :, 3] > 18)
        y0 = max(0, int(ys.min()) - pad)
        y1 = min(arr_rgba.shape[0], int(ys.max()) + pad + 1)
        x0 = max(0, int(xs.min()) - pad)
        x1 = min(arr_rgba.shape[1], int(xs.max()) + pad + 1)
        return Image.fromarray(arr_rgba[y0:y1, x0:x1], "RGBA")

    # --- Part 1: Upper icon (orange neon gamepad + glossy blue "m" speech bubble) ---
    # Crop strictly above "MRP" text (which starts at y=877) so full speech-bubble tail stays intact
    up_rgb = src[15:874, 640:1980]
    r = up_rgb[:, :, 0].astype(np.float32)
    g = up_rgb[:, :, 1].astype(np.float32)
    b = up_rgb[:, :, 2].astype(np.float32)
    # Dark navy halftone disc & inner blue glow have G<=120 / B<=170 while both
    # the orange neon gamepad (high R, warm R-B) and sky-blue 'm' bubble (bright G & B) are luminous.
    warm_score = np.clip((r - 58.0) / 85.0, 0.0, 1.0) * np.clip((r - b + 20.0) / 70.0, 0.0, 1.0)
    bubble_score = np.clip((g - 122.0) / 48.0, 0.0, 1.0) * np.clip((b - 172.0) / 48.0, 0.0, 1.0)
    white_score = np.clip((np.minimum(np.minimum(r, g), b) - 160.0) / 55.0, 0.0, 1.0)
    fg_mask = np.maximum(np.maximum(warm_score, bubble_score), white_score)
    # Close tiny interior anti-alias gaps inside the bubble/gamepad via smooth dilation+erosion
    mask_u8 = np.clip(fg_mask * 255.0, 0, 255).astype(np.uint8)
    mask_img = Image.fromarray(mask_u8, "L")
    # Fill any interior dark shadow pixels inside the speech bubble or gamepad outline cleanly
    closed = mask_img.filter(ImageFilter.MaxFilter(5)).filter(ImageFilter.MinFilter(5))
    # Keep soft anti-aliased edge
    alpha_up = np.maximum(mask_u8, np.array(closed, dtype=np.uint8))
    # Remove tiny isolated halftone specks outside the main gamepad/bubble silhouette
    # by computing connected components via simple box/morph filter on binary > 40
    bin_mask = Image.fromarray(np.where(alpha_up > 35, 255, 0).astype(np.uint8), "L")
    clean_bin = bin_mask.filter(ImageFilter.MinFilter(5)).filter(ImageFilter.MaxFilter(7))
    clean_soft = np.array(clean_bin.filter(ImageFilter.GaussianBlur(radius=1.5)), dtype=np.float32) / 255.0
    final_a_up = np.clip(alpha_up.astype(np.float32) * clean_soft, 0, 255).astype(np.uint8)
    up_rgba = np.dstack([up_rgb, final_a_up])
    upper_icon = _trim_rgba(up_rgba, pad=6)

    # --- Part 2: Bold italic white "MRP" (y=850..1070, x=700..1330) ---
    mrp_rgb = src[850:1070, 700:1330]
    mr, mg, mb = mrp_rgb[:, :, 0].astype(np.float32), mrp_rgb[:, :, 1].astype(np.float32), mrp_rgb[:, :, 2].astype(np.float32)
    # Crisp bright white/ice-blue letters against dark blue halftone disc
    mrp_luma = np.minimum(mr, mg)
    mrp_a = np.clip((mrp_luma - 125.0) / 70.0, 0.0, 1.0)
    # Also retain a tiny clean dark drop-shadow rim around the letters
    mrp_core = Image.fromarray((mrp_a * 255.0).astype(np.uint8), "L")
    mrp_rgba = np.dstack([mrp_rgb, np.array(mrp_core, dtype=np.uint8)])
    mrp_text = _trim_rgba(mrp_rgba, pad=4)

    # --- Part 3: Embossed golden-orange "冒泡模拟器" (strictly above "Mrpemu-vita" at y=1332) ---
    cn_rgb = src[1065:1324, 790:1990]
    cr, cg, cb = cn_rgb[:, :, 0].astype(np.float32), cn_rgb[:, :, 1].astype(np.float32), cn_rgb[:, :, 2].astype(np.float32)
    # Golden-orange body + warm dark-brown outline (R > B strongly, unlike the cool blue disc where B > R!)
    warm_diff = cr - cb
    cn_body = np.clip((warm_diff - 22.0) / 38.0, 0.0, 1.0) * np.clip((cr - 52.0) / 40.0, 0.0, 1.0)
    cn_mask_u8 = (cn_body * 255.0).astype(np.uint8)
    # Slight close to preserve thin dark-brown inner outlines around each Chinese stroke
    cn_img = Image.fromarray(cn_mask_u8, "L")
    cn_closed = cn_img.filter(ImageFilter.MaxFilter(5)).filter(ImageFilter.MinFilter(3))
    cn_a = np.maximum(cn_mask_u8, np.array(cn_closed, dtype=np.uint8))
    cn_rgba = np.dstack([cn_rgb, cn_a])
    cn_text = _trim_rgba(cn_rgba, pad=4)

    return upper_icon, mrp_text, cn_text


def render_bg_image():
    """Render clean, minimalist 840x500 LiveArea background centered on original logo.jpg emblem.

    No extra text descriptions, no feature chips, no legacy bottom game icons.
    """
    from PIL import Image, ImageDraw, ImageFilter
    import numpy as np

    S = 3  # 2520x1500 supersampled -> Lanczos to 840x500
    W, H = 840 * S, 500 * S

    # 1. Deep midnight-sapphire studio gradient harmonized with logo.jpg's navy & orange-blue glow
    ys = np.linspace(0.0, 1.0, H, dtype=np.float32)[:, None]
    xs = np.linspace(0.0, 1.0, W, dtype=np.float32)[None, :]
    bg = np.zeros((H, W, 3), dtype=np.float32)
    diag = np.clip(0.50 * xs + 0.50 * ys, 0.0, 1.0)
    bg[:, :, 0] = 5.0 + diag * 8.0
    bg[:, :, 1] = 11.0 + diag * 16.0
    bg[:, :, 2] = 24.0 + diag * 34.0

    # Atmospheric studio lighting behind left hero badge & right gate
    _radial_glow(bg, 260 * S, 248 * S, 330 * S, 290 * S, (26.0, 118.0, 232.0), 0.34, power=1.9)
    _radial_glow(bg, 150 * S, 150 * S, 210 * S, 180 * S, (245.0, 118.0, 42.0), 0.16, power=2.1)
    _radial_glow(bg, 250 * S, 390 * S, 240 * S, 160 * S, (245.0, 128.0, 44.0), 0.12, power=2.2)
    # Calm atmospheric halo behind the right gate (center 660, 233)
    _radial_glow(bg, 660 * S, 233 * S, 250 * S, 195 * S, (38.0, 140.0, 235.0), 0.21, power=2.0)

    # Gentle edge vignette
    vx = (xs - 0.45) * 1.42
    vy = (ys - 0.50) * 1.42
    vig = np.clip(1.0 - 0.24 * (vx ** 2 + vy ** 2), 0.72, 1.0)
    bg *= vig[:, :, None]

    canvas = Image.fromarray(np.clip(bg, 0, 255).astype(np.uint8), "RGB").convert("RGBA")

    # 2. Ultra-clean subtle architectural orbits, micro-dots & right gate frame accents
    deco = Image.new("RGBA", (W, H), (0, 0, 0, 0))
    dd = ImageDraw.Draw(deco)

    # Very subtle dot matrix faded at edges
    step = 28 * S
    dot_r = max(1, int(round(0.95 * S)))
    for gx in range(step, W, step):
        for gy in range(step, H, step):
            nx = (gx / W - 0.5) * 2.0
            ny = (gy / H - 0.5) * 2.0
            fade = max(0.0, 1.0 - 0.65 * (nx * nx + ny * ny))
            alpha = int(17 * fade)
            if alpha >= 4:
                dd.ellipse([gx - dot_r, gy - dot_r, gx + dot_r, gy + dot_r], fill=(140, 192, 245, alpha))

    # Concentric thin luminous orbits radiating from hero emblem center (262, 248)
    cx_h, cy_h = 262 * S, 248 * S
    for r_orb, col in [
        (206 * S, (92, 194, 255, 42)),
        (252 * S, (250, 138, 58, 22)),
        (340 * S, (110, 196, 255, 16)),
        (465 * S, (120, 185, 255, 11)),
    ]:
        dd.ellipse(
            [cx_h - r_orb, cy_h - r_orb, cx_h + r_orb, cy_h + r_orb],
            outline=col,
            width=max(1, int(round(1.15 * S))),
        )

    # Soft faded vertical hairline separating left hero & right gate stage (x=496)
    div_h = 340 * S
    div_y0 = 80 * S
    div_arr = np.zeros((div_h, max(1, S), 4), dtype=np.uint8)
    dv = np.linspace(0.0, 1.0, div_h, dtype=np.float32)
    div_a = (np.clip(np.sin(dv * math.pi), 0.0, 1.0) ** 0.9) * 34.0
    div_arr[:, :, 0] = 128
    div_arr[:, :, 1] = 192
    div_arr[:, :, 2] = 255
    div_arr[:, :, 3] = div_a.astype(np.uint8)[:, None]
    deco.alpha_composite(Image.fromarray(div_arr, "RGBA"), (496 * S, div_y0))

    # Subtle framing corner brackets around right gate stage (520..800, 154..312)
    bx0, by0, bx1, by1 = 510 * S, 144 * S, 810 * S, 322 * S
    arm = 16 * S
    bw = max(1, int(round(1.5 * S)))
    bc = (118, 206, 255, 62)
    dd.line([(bx0, by0 + arm), (bx0, by0), (bx0 + arm, by0)], fill=bc, width=bw)
    dd.line([(bx1 - arm, by0), (bx1, by0), (bx1, by0 + arm)], fill=bc, width=bw)
    dd.line([(bx0, by1 - arm), (bx0, by1), (bx0 + arm, by1)], fill=bc, width=bw)
    dd.line([(bx1 - arm, by1), (bx1, by1), (bx1, by1 - arm)], fill=bc, width=bw)

    # Minimalist PlayStation △ ○ × □ motif cleanly below the gate
    _draw_ps_symbols(
        dd,
        start_x=612 * S,
        cy=424 * S,
        size=15 * S,
        gap=32 * S,
        stroke_w=max(2, int(round(1.5 * S))),
        color=(150, 198, 240, 48),
    )

    canvas = Image.alpha_composite(canvas, deco)

    # 3. Clean sparse depth-of-field glass bubbles around the edges
    bubbles = [
        (454 * S, 76 * S, 28 * S, 0.22, (112, 204, 255)),
        (784 * S, 68 * S, 42 * S, 0.20, (86, 190, 255)),
        (790 * S, 412 * S, 34 * S, 0.19, (108, 198, 255)),
        (546 * S, 94 * S, 13 * S, 0.25, (152, 222, 255)),
        (56 * S, 82 * S, 20 * S, 0.19, (252, 148, 72)),
        (468 * S, 408 * S, 18 * S, 0.20, (250, 138, 68)),
    ]
    for bx, by, br, op, tint in bubbles:
        _draw_glass_bubble(canvas, bx, by, br, opacity=op, tint=tint)

    # 4. Left-Center Hero: Original high-res logo.jpg circular emblem (cleanly blended, zero extra text!)
    badge = _extract_full_logo_badge()
    hero_size = 382 * S
    badge_resized = badge.resize((hero_size, hero_size), Image.Resampling.LANCZOS)

    # Soft dark-sapphire drop shadow behind the badge for depth
    sh_alpha = badge_resized.split()[3].filter(ImageFilter.GaussianBlur(radius=9 * S))
    sh_arr = np.zeros((hero_size, hero_size, 4), dtype=np.uint8)
    sh_arr[:, :, 0] = 3
    sh_arr[:, :, 1] = 8
    sh_arr[:, :, 2] = 20
    sh_arr[:, :, 3] = (np.array(sh_alpha, dtype=np.float32) * 0.55).astype(np.uint8)
    hx = int(round(cx_h - hero_size / 2))
    hy = int(round(cy_h - hero_size / 2))
    canvas.alpha_composite(Image.fromarray(sh_arr, "RGBA"), (hx, hy + 6 * S))
    canvas.alpha_composite(badge_resized, (hx, hy))

    return canvas.convert("RGB").resize((840, 500), Image.Resampling.LANCZOS)


def render_startup_image():
    """Render 280x158 transparent LiveArea startup gate image using authentic logo.jpg elements.

    Arranges the original orange neon gamepad + glossy sky-blue 'm' bubble on the left
    and the original 'MRP' + '冒泡模拟器' lettering on the right, strictly within y=10..104
    so the PS Vita OS cyan '开始' button (`x=80..200, y=118..150`) never covers any text.
    """
    from PIL import Image, ImageFilter
    import numpy as np

    S = 4  # 1120x632 supersampled -> Lanczos to 280x158
    W, H = 280 * S, 158 * S
    canvas = Image.new("RGBA", (W, H), (0, 0, 0, 0))

    upper_icon, mrp_text, cn_text = _extract_logo_parts()

    def _paste_with_shadow(dst, img, x: int, y: int, blur_r: float = 2.0, dy: int = 2, alpha_mul: float = 0.55):
        pad = int(math.ceil(blur_r * 3)) + 4
        w_i, h_i = img.size
        tmp = Image.new("RGBA", (w_i + pad * 2, h_i + pad * 2), (0, 0, 0, 0))
        a = img.split()[3]
        sh = Image.new("RGBA", (w_i, h_i), (4, 10, 26, 255))
        sh.putalpha(a.point(lambda v: int(v * alpha_mul)))
        tmp.paste(sh, (pad, pad))
        tmp = tmp.filter(ImageFilter.GaussianBlur(radius=blur_r))
        dst.alpha_composite(tmp, (x - pad, y - pad + dy))
        dst.alpha_composite(img, (x, y))

    # 1. Left: Original orange gamepad + blue 'm' bubble (target width ~100px @ 1x)
    icon_target_w = int(102 * S)
    icon_target_h = int(round(icon_target_w * upper_icon.height / upper_icon.width))
    # Clamp max height to 82px @ 1x so it sits cleanly inside y=12..94
    max_icon_h = int(82 * S)
    if icon_target_h > max_icon_h:
        icon_target_h = max_icon_h
        icon_target_w = int(round(icon_target_h * upper_icon.width / upper_icon.height))
    icon_scaled = upper_icon.resize((icon_target_w, icon_target_h), Image.Resampling.LANCZOS)

    # 2. Right: Original "MRP" (top) + "冒泡模拟器" (bottom)
    cn_target_w = int(146 * S)
    cn_target_h = int(round(cn_target_w * cn_text.height / cn_text.width))
    cn_scaled = cn_text.resize((cn_target_w, cn_target_h), Image.Resampling.LANCZOS)

    mrp_target_h = int(28 * S)
    mrp_target_w = int(round(mrp_target_h * mrp_text.width / mrp_text.height))
    mrp_scaled = mrp_text.resize((mrp_target_w, mrp_target_h), Image.Resampling.LANCZOS)

    # Compute centered horizontal lockup width
    gap_x = int(8 * S)
    right_w = max(cn_target_w, mrp_target_w)
    total_w = icon_target_w + gap_x + right_w
    start_x = (W - total_w) // 2

    # Vertical positioning strictly inside y=14..96 (generous air above Start button at y=118!)
    center_y = int(55 * S)
    icon_y = center_y - icon_target_h // 2
    _paste_with_shadow(canvas, icon_scaled, start_x, icon_y, blur_r=2.2 * S, dy=2 * S, alpha_mul=0.58)

    rx = start_x + icon_target_w + gap_x
    text_gap_y = int(4 * S)
    text_block_h = mrp_target_h + text_gap_y + cn_target_h
    text_y0 = center_y - text_block_h // 2 + int(2 * S)
    _paste_with_shadow(canvas, mrp_scaled, rx + int(2 * S), text_y0, blur_r=1.8 * S, dy=2 * S, alpha_mul=0.62)
    _paste_with_shadow(canvas, cn_scaled, rx, text_y0 + mrp_target_h + text_gap_y, blur_r=2.0 * S, dy=2 * S, alpha_mul=0.65)

    # 3. Clean luminous blue-to-orange gradient hairline at y=103 framing the OS Start button below
    bar_x0, bar_y0 = 30 * S, 103 * S
    bar_w, bar_h = 220 * S, max(2, int(round(2.0 * S)))
    bar = np.zeros((bar_h, bar_w, 4), dtype=np.uint8)
    u = np.linspace(0.0, 1.0, bar_w, dtype=np.float32)
    edge = np.clip(np.sin(u * math.pi), 0.0, 1.0) ** 0.85
    bar[:, :, 0] = (56.0 * (1.0 - u) + 250.0 * u).astype(np.uint8)[None, :]
    bar[:, :, 1] = (189.0 * (1.0 - u) + 136.0 * u).astype(np.uint8)[None, :]
    bar[:, :, 2] = (248.0 * (1.0 - u) + 46.0 * u).astype(np.uint8)[None, :]
    bar[:, :, 3] = (edge * 230.0).astype(np.uint8)[None, :]
    canvas.alpha_composite(Image.fromarray(bar, "RGBA"), (bar_x0, bar_y0))

    return canvas.resize((280, 158), Image.Resampling.LANCZOS)


def render_icon0_image():
    """Keep the existing 128x128 home-screen bubble icon from logo.jpg completely unchanged."""
    from PIL import Image

    badge = _extract_full_logo_badge()
    return badge.resize((128, 128), Image.Resampling.LANCZOS)


def render_composite_preview(bg_png_path: pathlib.Path, startup_png_path: pathlib.Path):
    """Simulate exact PS Vita / Vita3K LiveArea psmobile composition using final quantized PNGs."""
    from PIL import Image, ImageDraw

    comp = Image.open(bg_png_path).convert("RGBA")
    startup = Image.open(startup_png_path).convert("RGBA")
    gx, gy = 520, 154
    comp.alpha_composite(startup, (gx, gy))
    d = ImageDraw.Draw(comp)
    # Simulated Vita white gate frame (280x158)
    d.rounded_rectangle([gx, gy, gx + 280, gy + 158], radius=12, outline=(225, 232, 240, 215), width=2)
    # Simulated Sony cyan "开始" Start button at exact measured position (x=80..200, y=118..150)
    bx0, by0, bx1, by1 = gx + 80, gy + 118, gx + 200, gy + 150
    d.rounded_rectangle([bx0, by0, bx1, by1], radius=10, fill=(21, 169, 219, 255))
    f_btn = _load_font(FONT_CJK, 15, fallback=FONT_CJK_SYS)
    bb = d.textbbox((0, 0), "开始", font=f_btn)
    d.text(
        (bx0 + (120 - (bb[2] - bb[0])) / 2.0 - bb[0], by0 + (32 - (bb[3] - bb[1])) / 2.0 - bb[1] - 1),
        "开始",
        font=f_btn,
        fill=(255, 255, 255, 255),
    )
    return comp.convert("RGB")


def generate_livearea(out_root: pathlib.Path, save_pic_dir: bool = False):
    bg_img = render_bg_image()
    startup_img = render_startup_image()
    icon0_img = render_icon0_image()

    (out_root / "sce_sys").mkdir(parents=True, exist_ok=True)
    (out_root / "sce_sys/livearea/contents").mkdir(parents=True, exist_ok=True)

    icon0_path = out_root / "sce_sys/icon0.png"
    bg_path = out_root / "sce_sys/livearea/contents/bg.png"
    startup_path = out_root / "sce_sys/livearea/contents/startup.png"

    # Keep icon0.png using the exact original FASTOCTREE pipeline (unchanged bubble icon!)
    _save_indexed_png_with_alpha(icon0_img, icon0_path, use_libimagequant=False)
    # Save bg.png (840x500, 8-bit indexed via libimagequant, strictly NO alpha/tRNS)
    _save_indexed_png_no_alpha(bg_img, bg_path)
    # Save startup.png (280x158, 8-bit indexed via libimagequant with tRNS alpha)
    _save_indexed_png_with_alpha(startup_img, startup_path, use_libimagequant=True)
    (out_root / "sce_sys/livearea/contents/template.xml").write_text(TEMPLATE_XML, encoding="utf-8")

    if save_pic_dir:
        PIC_DIR.mkdir(parents=True, exist_ok=True)
        (PIC_DIR / "bg.png").write_bytes(bg_path.read_bytes())
        (PIC_DIR / "startup.png").write_bytes(startup_path.read_bytes())
        preview = render_composite_preview(bg_path, startup_path)
        preview.save(PIC_DIR / "livearea_preview.png", optimize=True)

    print("LiveArea assets successfully generated (clean bg.png + authentic startup.png, icon0 unchanged).")


def main():
    args = sys.argv[1:]
    save_pic_dir = "--save-pic-dir" in args
    positional = [a for a in args if not a.startswith("--")]
    if not positional:
        print("Usage: livearea.py <output_assets_dir> [--save-pic-dir]", file=sys.stderr)
        sys.exit(2)
    root = pathlib.Path(positional[0]).resolve()
    generate_livearea(root, save_pic_dir=save_pic_dir)


if __name__ == "__main__":
    main()
