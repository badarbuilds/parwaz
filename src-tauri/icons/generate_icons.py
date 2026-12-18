#!/usr/bin/env python3
"""Generate Parwaz app icons from the locked buddy design (ui/src/buddy.ts):
solid canopy-orange round body, wing-arms, dark eyes, smile, on transparent.
No gradients/glow, matching the one design system. Run: python3 generate_icons.py
Outputs icon.png (512), 32x32.png, 128x128.png, 128x128@2x.png (256), icon.ico.
"""
from pathlib import Path
from PIL import Image, ImageDraw

HERE = Path(__file__).resolve().parent
S = 1024  # supersample canvas, downscaled per size
BODY = (255, 98, 51, 255)      # canopy #FF6233
DEEP = (227, 74, 28, 255)      # canopy-deep #E34A1C
INK = (22, 24, 29, 255)        # #16181D
WHITE = (255, 255, 255, 255)


def draw_buddy() -> Image.Image:
    img = Image.new("RGBA", (S, S), (0, 0, 0, 0))
    d = ImageDraw.Draw(img)
    u = S / 120.0  # buddy SVG viewBox units -> px

    def ellipse(cx, cy, rx, ry, fill):
        d.ellipse([(cx - rx) * u, (cy - ry) * u, (cx + rx) * u, (cy + ry) * u], fill=fill)

    # feet + wing-arms (behind body)
    ellipse(46, 105, 9, 4.5, DEEP)
    ellipse(74, 105, 9, 4.5, DEEP)
    for cx, angle in ((19, 18), (101, -18)):
        wing = Image.new("RGBA", (S, S), (0, 0, 0, 0))
        wd = ImageDraw.Draw(wing)
        wd.ellipse([(cx - 9) * u, (70 - 16) * u, (cx + 9) * u, (70 + 16) * u], fill=DEEP)
        img.alpha_composite(wing.rotate(angle, center=(cx * u, 70 * u), resample=Image.BICUBIC))
    d = ImageDraw.Draw(img)
    # body: round canopy/teardrop approximated with ellipse + top circle blend
    d.ellipse([20.5 * u, 14 * u, 99.5 * u, 105 * u], fill=BODY)
    d.ellipse([30 * u, 10 * u, 90 * u, 62 * u], fill=BODY)
    # belly
    belly = Image.new("RGBA", (S, S), (0, 0, 0, 0))
    bd = ImageDraw.Draw(belly)
    bd.ellipse([(60 - 24) * u, (82 - 18) * u, (60 + 24) * u, (82 + 18) * u], fill=(255, 255, 255, 71))
    img.alpha_composite(belly)
    d = ImageDraw.Draw(img)
    # eyes + highlights
    for cx in (46, 74):
        ellipse(cx, 56, 5.2, 7, INK)
        ellipse(cx + 1.8, 53.2, 1.9, 1.9, WHITE)
    # smile
    d.arc([49 * u, 62 * u, 71 * u, 80 * u], start=25, end=155, fill=INK, width=int(3.2 * u))
    return img


def main() -> None:
    master = draw_buddy()
    for name, size in [("icon.png", 512), ("128x128@2x.png", 256),
                       ("128x128.png", 128), ("32x32.png", 32)]:
        master.resize((size, size), Image.LANCZOS).save(HERE / name)
        print("wrote", name, size)
    master.save(HERE / "icon.ico",
                sizes=[(16, 16), (24, 24), (32, 32), (48, 48), (64, 64), (128, 128), (256, 256)])
    print("wrote icon.ico")


if __name__ == "__main__":
    main()
