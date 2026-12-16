#!/usr/bin/env python3
"""Make assets/phone-fonts/ThinkTermSymbols-Regular.ttf, the phones' last face for symbols.

Agents draw their screens with symbols that few fonts have. U+23F5, an arrow
some draw in their status line, is in none of the faces the apps bundle, and in
no font on a stock Android phone either: the phones drew it as an empty box.
This face is cut from Noto Sans Symbols 2 and goes after the bundled faces, in
the phones' terminals and in their chats.

What it keeps: the characters Noto Sans Symbols 2 has in five blocks agents
draw from -- Arrows, Miscellaneous Technical, Geometric Shapes, Miscellaneous
Symbols and Dingbats -- except every emoji (emoji-data.txt's `Emoji`). A phone
draws those today, many of them in colour (❤ ☀ ⏸), and a face of plain ones
ahead of its own would turn them black and white.

Its vertical metrics are made JetBrains Mono's, the terminals' face: the
terminal sizes a fallback face's glyphs by its line height, and Noto's taller
one would draw these smaller and lower than the text beside them. It is named
ThinkTerm Symbols, so that it is not taken for the whole of Noto Sans Symbols 2
(the OFL lets a modified version keep the name, as Noto reserves none).

The sources are pinned by URL and SHA-256, and the output does not depend on
when it was made: the same fontTools makes the same file.

Usage: python3 ci/make-symbols-font.py
Needs fontTools 4.69.1 (`pip install fonttools==4.69.1`), which made the file
in the repository.
"""

import hashlib
import io
import sys
import urllib.request
from pathlib import Path

from fontTools import subset
from fontTools.ttLib import TTFont

ROOT = Path(__file__).resolve().parent.parent
OUT = ROOT / "assets" / "phone-fonts" / "ThinkTermSymbols-Regular.ttf"

NOTO = (
    "https://raw.githubusercontent.com/google/fonts/"
    "7b6724ac7ececc713e9ba93af309f7520c9a80a3/ofl/notosanssymbols2/NotoSansSymbols2-Regular.ttf",
    "7d5fb73b7ca67a6798101741f5d280a3d016a56a197afcd4199dbb57b4b82a21",
)
# The Unicode version the terminal's own emoji tables come from
# (wezterm-char-props).
EMOJI_DATA = (
    "https://www.unicode.org/Public/16.0.0/ucd/emoji/emoji-data.txt",
    "f1365a5173eee18e1f98b240cdc492e84a25f1ce7e0c9d1094eb29c41a22696a",
)

BLOCKS = [
    (0x2190, 0x21FF),  # Arrows
    (0x2300, 0x23FF),  # Miscellaneous Technical
    (0x25A0, 0x25FF),  # Geometric Shapes
    (0x2600, 0x26FF),  # Miscellaneous Symbols
    (0x2700, 0x27BF),  # Dingbats
]

FAMILY = "ThinkTerm Symbols"
POSTSCRIPT = "ThinkTermSymbols-Regular"
DESCRIPTION = (
    "The symbols ThinkTerm's phone apps draw with no other face, "
    "cut from Noto Sans Symbols 2."
)

# JetBrains Mono's, in the same 1000 units per em.
ASCENT, DESCENT, LINE_GAP = 1020, -300, 0


def fetch(source):
    url, digest = source
    with urllib.request.urlopen(url, timeout=60) as response:
        data = response.read()
    got = hashlib.sha256(data).hexdigest()
    if got != digest:
        sys.exit(f"{url}: SHA-256 {got}, expected {digest}")
    return data


def emoji(text):
    """Every code point emoji-data.txt gives the `Emoji` property."""
    points = set()
    for line in text.splitlines():
        line = line.split("#", 1)[0].strip()
        if not line:
            continue
        span, prop = (field.strip() for field in line.split(";"))
        if prop != "Emoji":
            continue
        first, _, last = span.partition("..")
        points.update(range(int(first, 16), int(last or first, 16) + 1))
    return points


def main():
    noto = TTFont(io.BytesIO(fetch(NOTO)), recalcTimestamp=False)
    pictures = emoji(fetch(EMOJI_DATA).decode("utf-8"))
    kept = sorted(
        point
        for point in noto.getBestCmap()
        if any(first <= point <= last for first, last in BLOCKS) and point not in pictures
    )
    if not kept or not all(point in kept for point in range(0x23F4, 0x23F8)):
        sys.exit("the cut lost U+23F4..U+23F7, which it is made for")

    options = subset.Options()
    options.name_IDs = ["*"]
    options.name_languages = ["*"]
    cutter = subset.Subsetter(options)
    cutter.populate(unicodes=kept)
    cutter.subset(noto)

    for record in noto["name"].names:
        if record.nameID in (1, 16):
            record.string = FAMILY
        elif record.nameID == 3:
            record.string = f"{noto['head'].fontRevision:.3f};{POSTSCRIPT}"
        elif record.nameID == 4:
            record.string = FAMILY
        elif record.nameID == 6:
            record.string = POSTSCRIPT
    noto["name"].setName(DESCRIPTION, 10, 3, 1, 0x409)

    hhea, os2 = noto["hhea"], noto["OS/2"]
    hhea.ascent, hhea.descent, hhea.lineGap = ASCENT, DESCENT, LINE_GAP
    os2.sTypoAscender, os2.sTypoDescender, os2.sTypoLineGap = ASCENT, DESCENT, LINE_GAP
    os2.usWinAscent, os2.usWinDescent = ASCENT, -DESCENT

    noto.save(OUT)
    print(f"{OUT.relative_to(ROOT)}: {len(kept)} characters, {OUT.stat().st_size} bytes")


if __name__ == "__main__":
    main()
