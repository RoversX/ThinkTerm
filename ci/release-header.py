#!/usr/bin/env python3
"""Writes a release's version onto the release header.

    python3 ci/release-header.py VERSION OUT.jpg

assets/release-header/base.jpg is the Figma frame "Release header · base"
(file "thinkterm-mobile", page F-Droid) exported without its number. The
number is set here as Figma sets it there: Inter Bold at 380 px (Figma's
variable Inter at optical size 20, which Inter-Bold.ttf is an instance of,
cut down to the characters a version has), tabular figures, letter spacing -4 %, line height
100 % in a box whose top is at y 340, from x 140, with a faint glow behind.
A version too wide for the dark sky left of the horizon is set smaller, on
the same baseline.
"""

import os
import sys

from PIL import Image, ImageDraw, ImageFilter, ImageFont, features

HERE = os.path.dirname(os.path.abspath(__file__))
ART = os.path.join(HERE, "..", "assets", "release-header")

LEFT = 140
BOX_TOP = 340
LINE = 380  # line height: 100 % of the size
SIZE = 380
TRACKING = -0.04  # of the size, between characters
MAX_WIDTH = 980  # the horizon starts about 60 px further right
# Tabular figures: every digit as wide as the others, so a 1 keeps its room
# (the narrow default 1 touches its neighbours at this spacing).
FEATURES = ["tnum"]
# The glow: (blur radius, opacity) of each layer, widest first.
GLOW = ((140, 0.45), (48, 0.45), (14, 0.35))


def width(font, text, size):
    return font.getlength(text, features=FEATURES) + TRACKING * size * (len(text) - 1)


def draw_number(draw, font, size, text, baseline, fill):
    # Pillow has no letter spacing: each character goes where the run up to
    # it ends (kerning included), plus the spacing so far.
    for i, ch in enumerate(text):
        x = LEFT + font.getlength(text[:i], features=FEATURES) + TRACKING * size * i
        draw.text((x, baseline), ch, font=font, fill=fill, anchor="ls", features=FEATURES)


def main():
    if len(sys.argv) != 3:
        sys.exit(__doc__)
    version, out = sys.argv[1], sys.argv[2]
    if not features.check("raqm"):
        sys.exit("release-header: this Pillow has no raqm text layout, which the tabular figures need")
    font_path = os.path.join(ART, "Inter-Bold.ttf")
    img = Image.open(os.path.join(ART, "base.jpg")).convert("RGB")

    font = ImageFont.truetype(font_path, SIZE)
    # Figma centres the font's ascender and descender in the line box.
    ascent, descent = font.getmetrics()
    baseline = BOX_TOP + (LINE - (ascent + descent)) / 2 + ascent

    size = SIZE
    while width(font, version, size) > MAX_WIDTH and size > 120:
        size -= 2
        font = ImageFont.truetype(font_path, size)

    mask = Image.new("L", img.size, 0)
    draw_number(ImageDraw.Draw(mask), font, size, version, baseline, 255)
    white = Image.new("RGB", img.size, (255, 255, 255))
    for radius, opacity in GLOW:
        glow = mask.filter(ImageFilter.GaussianBlur(radius)).point(lambda v: round(v * opacity))
        img.paste(white, (0, 0), glow)
    img.paste(white, (0, 0), mask)

    img.save(out, quality=90, optimize=True, progressive=True)


if __name__ == "__main__":
    main()
