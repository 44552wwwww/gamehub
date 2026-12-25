"""Generate deterministic artwork fixtures for the headless UI QA run.

These PNG files are *test fixtures* only. They are never imported by the app.
Requires Pillow + numpy (both present in the DSH bundled Python runtime).

Usage: python tests/ui/fixtures/generate_fixtures.py
"""
from __future__ import annotations

import math
import random
from pathlib import Path

import numpy as np
from PIL import Image, ImageDraw, ImageFilter, ImageFont

OUT = Path(__file__).resolve().parent


def vertical_gradient(size: tuple[int, int], stops: list[tuple[float, str]]) -> Image.Image:
    w, h = size
    top = np.array([int(stops[0][1][i : i + 2], 16) for i in (1, 3, 5)], dtype=float)
    pixels = np.zeros((h, w, 3), dtype=float)
    positions = [s[0] for s in stops]
    colors = [np.array([int(s[1][i : i + 2], 16) for i in (1, 3, 5)], dtype=float) for s in stops]
    for y in range(h):
        t = y / max(h - 1, 1)
        for i in range(len(stops) - 1):
            if positions[i] <= t <= positions[i + 1]:
                span = positions[i + 1] - positions[i]
                k = 0.0 if span == 0 else (t - positions[i]) / span
                pixels[y, :, :] = colors[i] * (1 - k) + colors[i + 1] * k
                break
    return Image.fromarray(pixels.astype("uint8"), "RGB")


def mountain_polygon(w: int, h: int, base_y: int, peaks: list[tuple[float, float]], seed: int) -> list[tuple[int, int]]:
    rng = random.Random(seed)
    points: list[tuple[int, int]] = [(0, h), (0, base_y + rng.randint(0, 30))]
    span = w / len(peaks)
    for i, (height, bias) in enumerate(peaks):
        x = span * i + span * bias
        top = base_y - height
        points.append((int(x - span * 0.32), base_y - int(height * 0.35)))
        points.append((int(x), int(top)))
        points.append((int(x + span * 0.3), base_y - int(height * 0.42)))
    points.extend([(w, base_y), (w, h)])
    return points


def add_glow(img: Image.Image, center: tuple[int, int], radius: int, color: tuple[int, int, int], alpha: int) -> None:
    glow = Image.new("RGBA", img.size, (0, 0, 0, 0))
    d = ImageDraw.Draw(glow)
    d.ellipse(
        (center[0] - radius, center[1] - radius, center[0] + radius, center[1] + radius),
        fill=(*color, alpha),
    )
    glow = glow.filter(ImageFilter.GaussianBlur(radius * 0.55))
    img.alpha_composite(glow)


def make_poster(path: Path, *, sunset: bool) -> None:
    w, h = 1280, 720
    if sunset:
        bg = vertical_gradient((w, h), [(0.0, "#1c1236"), (0.42, "#542650"), (0.72, "#b6576a"), (1.0, "#f2a06c")])
    else:
        bg = vertical_gradient((w, h), [(0.0, "#06172b"), (0.45, "#0b344d"), (0.78, "#11505a"), (1.0, "#0a2c32")])
    img = bg.convert("RGBA")
    rng = random.Random(42 if sunset else 7)
    d = ImageDraw.Draw(img)
    for _ in range(210):
        x, y = rng.randint(0, w - 1), rng.randint(0, int(h * 0.55))
        r = rng.choice([1, 1, 1, 2])
        a = rng.randint(60, 200)
        d.ellipse((x, y, x + r, y + r), fill=(220, 240, 255, a))

    if sunset:
        sun_center, sun_radius, sun_color = (905, 326), 132, (255, 220, 158)
        add_glow(img, sun_center, 260, (255, 160, 108), 120)
        layers = [
            (520, [(130, 0.25), (210, 0.55), (150, 0.4), (250, 0.7), (190, 0.2)], "#3a2347"),
            (600, [(110, 0.5), (170, 0.2), (220, 0.65), (120, 0.35), (180, 0.55)], "#2a1638"),
            (690, [(70, 0.3), (110, 0.6), (160, 0.25), (95, 0.55), (70, 0.3)], "#160b24"),
        ]
    else:
        moon_center, moon_radius, moon_color = (948, 168), 74, (222, 247, 236)
        add_glow(img, moon_center, 190, (145, 224, 215), 100)
        layers = [
            (500, [(135, 0.25), (220, 0.5), (170, 0.4), (260, 0.65), (185, 0.2)], "#18445c"),
            (590, [(100, 0.5), (160, 0.2), (215, 0.65), (125, 0.35), (170, 0.55)], "#103447"),
            (680, [(70, 0.3), (110, 0.6), (150, 0.25), (100, 0.55), (75, 0.3)], "#081f2c"),
        ]

    # soft sun / moon disc drawn before the mountains so they can overlap it
    disc = Image.new("RGBA", img.size, (0, 0, 0, 0))
    dd = ImageDraw.Draw(disc)
    cx, cy = sun_center if sunset else moon_center
    rr = sun_radius if sunset else moon_radius
    disc_color = sun_color if sunset else moon_color
    dd.ellipse((cx - rr, cy - rr, cx + rr, cy + rr), fill=(*disc_color, 235))
    if not sunset:
        dd.ellipse((cx - rr + 26, cy - rr - 18, cx + rr + 42, cy + rr - 34), fill=(0, 0, 0, 0))
    img.alpha_composite(disc)

    for index, (base_y, peaks, color) in enumerate(layers):
        poly = mountain_polygon(w, h, base_y, peaks, seed=(31 if sunset else 11) + index)
        layer = Image.new("RGBA", img.size, (0, 0, 0, 0))
        ImageDraw.Draw(layer).polygon(poly, fill=(*tuple(int(color[i : i + 2], 16) for i in (1, 3, 5)), 255))
        img.alpha_composite(layer)
        # mist band rolling in front of each ridge
        mist = Image.new("RGBA", img.size, (0, 0, 0, 0))
        md = ImageDraw.Draw(mist)
        for _ in range(9):
            mx = rng.randint(-120, w)
            my = base_y + rng.randint(-20, 70)
            md.ellipse((mx - 260, my - 34, mx + 260, my + 34), fill=(210, 235, 240, 26))
        mist = mist.filter(ImageFilter.GaussianBlur(22))
        img.alpha_composite(mist)

    # foreground pines (simple silhouettes)
    fg = Image.new("RGBA", img.size, (0, 0, 0, 0))
    fd = ImageDraw.Draw(fg)
    for tx, scale in [(60, 1.0), (150, 0.7), (1210, 0.85), (1130, 0.6)]:
        base = h
        for level in range(5):
            half = (68 - level * 10) * scale
            top = base - (260 - level * 48) * scale
            fd.polygon([(tx - half, base - level * 42 * scale), (tx, top), (tx + half, base - level * 42 * scale)], fill=(4, 17, 24, 255))
        fd.rectangle((tx - 6 * scale, base - 56 * scale, tx + 6 * scale, base), fill=(4, 17, 24, 255))
    img.alpha_composite(fg)

    try:
        font = ImageFont.truetype("C:/Windows/Fonts/segoeuib.ttf", 26)
    except OSError:
        font = ImageFont.load_default()
    label = "DUSK HARBOUR" if sunset else "FOG VALLEY"
    text_layer = Image.new("RGBA", img.size, (0, 0, 0, 0))
    ImageDraw.Draw(text_layer).text((w - 48, h - 58), label, font=font, anchor="rs", fill=(235, 246, 255, 175))
    img.alpha_composite(text_layer)

    img.convert("RGB").save(path, format="PNG", optimize=True)


def make_icon(path: Path, *, violet: bool) -> None:
    size = 256
    img = Image.new("RGBA", (size, size), (0, 0, 0, 0))
    # rounded square with breathing room => transparent corners / margin
    mask = Image.new("L", (size, size), 0)
    ImageDraw.Draw(mask).rounded_rectangle((34, 34, 222, 222), radius=52, fill=255)
    top = (123, 105, 255) if violet else (82, 227, 148)
    bottom = (73, 48, 196) if violet else (29, 140, 90)
    grad = vertical_gradient((size, size), [(0.0, "#%02x%02x%02x" % top), (1.0, "#%02x%02x%02x" % bottom)]).convert("RGBA")
    grad.putalpha(mask)
    img.alpha_composite(grad)

    d = ImageDraw.Draw(img)
    for i in range(3):
        off = i * 28
        d.polygon([(64, 186 - off), (104, 128 - off), (136, 168 - off), (162, 138 - off), (198, 186 - off)], fill=(255, 255, 255, 52 - i * 10))
    if violet:
        d.ellipse((154, 66, 196, 108), fill=(255, 230, 160, 255))
        for sx, sy, sr in [(84, 78, 5), (110, 102, 3), (76, 118, 3)]:
            d.ellipse((sx - sr, sy - sr, sx + sr, sy + sr), fill=(255, 255, 255, 220))
    else:
        d.ellipse((158, 62, 190, 94), fill=(255, 232, 168, 255))
    try:
        font = ImageFont.truetype("C:/Windows/Fonts/msyhbd.ttc", 52)
    except OSError:
        font = ImageFont.load_default()
    glyph_color = (28, 18, 78, 238) if violet else (6, 54, 38, 238)
    d.text((128, 150), "雾" if not violet else "港", font=font, anchor="mm", fill=glyph_color)
    img.save(path, format="PNG", optimize=True)


if __name__ == "__main__":
    make_poster(OUT / "poster.png", sunset=False)
    make_poster(OUT / "poster-alt.png", sunset=True)
    make_icon(OUT / "icon.png", violet=False)
    make_icon(OUT / "icon-alt.png", violet=True)
    for name in ("poster.png", "poster-alt.png", "icon.png", "icon-alt.png"):
        p = OUT / name
        with Image.open(p) as im:
            print(f"{name}: {im.size} {im.mode} {p.stat().st_size} bytes")
