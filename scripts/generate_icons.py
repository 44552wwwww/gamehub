"""Generate the local GameHub application icons. Requires Pillow."""

from pathlib import Path

from PIL import Image, ImageDraw, ImageFilter


ROOT = Path(__file__).resolve().parents[1]
OUT = ROOT / "src-tauri" / "icons"
SIZE = 1024


def lerp(a: int, b: int, t: float) -> int:
    return round(a + (b - a) * t)


def make_base() -> Image.Image:
    image = Image.new("RGBA", (SIZE, SIZE), (0, 0, 0, 0))
    pixels = image.load()
    top = (12, 36, 69)
    bottom = (15, 62, 108)
    for y in range(SIZE):
        for x in range(SIZE):
            t = (x * 0.35 + y * 0.65) / SIZE
            glow = max(0.0, 1.0 - (((x - 740) / 420) ** 2 + ((y - 250) / 360) ** 2)) * 0.24
            pixels[x, y] = (
                min(255, lerp(top[0], bottom[0], t) + round(glow * 35)),
                min(255, lerp(top[1], bottom[1], t) + round(glow * 110)),
                min(255, lerp(top[2], bottom[2], t) + round(glow * 150)),
                255,
            )

    mask = Image.new("L", (SIZE, SIZE), 0)
    ImageDraw.Draw(mask).rounded_rectangle((34, 34, 990, 990), radius=230, fill=255)
    image.putalpha(mask)

    draw = ImageDraw.Draw(image)
    # Soft shadow behind the controller.
    shadow = Image.new("RGBA", (SIZE, SIZE), (0, 0, 0, 0))
    ImageDraw.Draw(shadow).rounded_rectangle(
        (200, 385, 824, 748), radius=188, fill=(0, 8, 20, 150)
    )
    shadow = shadow.filter(ImageFilter.GaussianBlur(34))
    image.alpha_composite(shadow)

    draw = ImageDraw.Draw(image)
    # Controller body.
    draw.rounded_rectangle((188, 342, 836, 712), radius=190, fill=(235, 246, 255, 255))
    draw.rounded_rectangle((206, 360, 818, 694), radius=174, outline=(146, 201, 255, 170), width=10)

    # D-pad.
    ink = (23, 57, 96, 255)
    draw.rounded_rectangle((303, 470, 369, 566), radius=17, fill=ink)
    draw.rounded_rectangle((270, 503, 402, 533), radius=15, fill=ink)
    draw.rounded_rectangle((311, 478, 361, 558), radius=13, fill=ink)
    draw.rounded_rectangle((278, 511, 394, 525), radius=7, fill=ink)
    draw.ellipse((319, 511, 337, 529), fill=(110, 183, 255, 255))

    # Face buttons.
    draw.ellipse((608, 428, 682, 502), fill=(47, 207, 131, 255))
    draw.ellipse((706, 504, 780, 578), fill=(81, 159, 255, 255))
    draw.ellipse((690, 600, 764, 674), fill=(255, 190, 91, 255))
    draw.ellipse((598, 548, 672, 622), fill=(177, 132, 255, 255))
    for cx, cy, r in [(645, 465, 18), (743, 541, 18), (727, 637, 18), (635, 585, 18)]:
        draw.ellipse((cx - r, cy - r, cx + r, cy + r), fill=(235, 246, 255, 235))

    # Small highlights and controller seam.
    draw.arc((300, 392, 724, 700), start=105, end=166, fill=(160, 204, 248, 155), width=11)
    draw.ellipse((470, 586, 506, 622), fill=(23, 57, 96, 235))
    draw.ellipse((510, 620, 546, 656), fill=(23, 57, 96, 235))
    return image


def main() -> None:
    OUT.mkdir(parents=True, exist_ok=True)
    base = make_base()
    for size, name in [(32, "32x32.png"), (128, "128x128.png"), (256, "128x128@2x.png"), (512, "icon.png")]:
        base.resize((size, size), Image.Resampling.LANCZOS).save(OUT / name)
    base.save(
        OUT / "icon.ico",
        format="ICO",
        sizes=[(16, 16), (24, 24), (32, 32), (48, 48), (64, 64), (128, 128), (256, 256)],
    )


if __name__ == "__main__":
    main()
