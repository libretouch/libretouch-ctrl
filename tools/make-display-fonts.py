#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""Make the bitmap fonts the display uses. Needs Pillow.

Usage: make-display-fonts.py <Dosis variable TTF> <helvR10.bdf> <helvR08.bdf> <output directory>

Sources:
  https://github.com/google/fonts/tree/main/ofl/dosis
  https://github.com/olikraus/u8g2/tree/master/tools/font/bdf (X.Org's 100 dpi fonts)

Glyphs are drawn once, on whole pixels, in the panel's 16 grey levels, so the
device needs no font renderer. All numbers are little-endian:

  u8 ascent, u8 descent, u16 glyph count
  per glyph, by code point: u16 code point, u8 advance, i8 left, i8 top,
      u8 width, u8 height, u8 zero, u32 offset into the pixels
  pixels: 4 bits each, high nibble first, rows padded to a byte

`top` is the distance from the baseline up to the glyph's first row.
"""
import pathlib
import struct
import sys

from PIL import Image, ImageDraw, ImageFont

CHARACTERS = [
    *range(0x20, 0x7F), *range(0xA0, 0x180), 0x218, 0x219, 0x21A, 0x21B,
    0x2013, 0x2014, 0x2018, 0x2019, 0x201A, 0x201C, 0x201D, 0x201E, 0x2022,
    0x2026, 0x2039, 0x203A, 0x20AC, 0x2122,
]
# Drawn from a look-alike where a font lacks the character.
SUBSTITUTES = {0x21A: 0x162, 0x21B: 0x163, 0x17F: ord("s")}
DOSIS_SIZE, DOSIS_WEIGHT = 23, 700


def dosis(path):
    font = ImageFont.truetype(path, DOSIS_SIZE, layout_engine=ImageFont.Layout.BASIC)
    font.set_variation_by_axes([DOSIS_WEIGHT])
    missing = bytes(font.getmask("\uffff")), font.getlength("\uffff")
    glyphs = {}
    for code in CHARACTERS:
        character = chr(code)
        if (bytes(font.getmask(character)), font.getlength(character)) == missing:
            continue
        canvas = Image.new("L", (96, 96), 0)
        ImageDraw.Draw(canvas).text((32, 48), character, font=font, fill=255, anchor="ls")
        canvas = canvas.point(lambda value: (value + 8) // 17)
        box = canvas.getbbox() or (32, 48, 32, 48)
        glyphs[code] = (
            round(font.getlength(character)), box[0] - 32, 48 - box[1],
            box[2] - box[0], box[3] - box[1], canvas.crop(box).tobytes(),
        )
    return glyphs


def bdf(path):
    glyphs, code, rows = {}, None, None
    for line in open(path, encoding="latin1"):
        word, *rest = line.split() or [""]
        if word == "ENCODING":
            code = int(rest[0])
        elif word == "DWIDTH":
            advance = int(rest[0])
        elif word == "BBX":
            width, height, left, bottom = map(int, rest)
        elif word == "BITMAP":
            rows = []
        elif word == "ENDCHAR":
            if code in CHARACTERS:
                pixels = bytes(
                    15 * (int(row, 16) >> (len(row) * 4 - 1 - x) & 1)
                    for row in rows for x in range(width)
                )
                glyphs[code] = (advance, left, bottom + height, width, height, pixels)
            rows = None
        elif rows is not None:
            rows.append(word)
    return glyphs


def write(path, glyphs):
    for code, other in SUBSTITUTES.items():
        if code not in glyphs and other in glyphs:
            glyphs[code] = glyphs[other]
    index, data = b"", bytearray()
    for code, (advance, left, top, width, height, pixels) in sorted(glyphs.items()):
        index += struct.pack("<HBbbBBBI", code, advance, left, top, width, height, 0, len(data))
        for start in range(0, width * height, width or 1):
            row = pixels[start:start + width] + bytes(width % 2)
            data += bytes(row[x] << 4 | row[x + 1] for x in range(0, len(row), 2))
    ascent = max(glyph[2] for glyph in glyphs.values())
    descent = max(glyph[4] - glyph[2] for glyph in glyphs.values())
    path.write_bytes(struct.pack("<BBH", ascent, descent, len(glyphs)) + index + data)
    lacking = [chr(code) for code in CHARACTERS if code not in glyphs]
    print(path, path.stat().st_size, "bytes, lacks", lacking, "ascent", ascent, "descent", descent)


if __name__ == "__main__":
    output = pathlib.Path(sys.argv[4])
    write(output / "large.font", dosis(sys.argv[1]))
    write(output / "medium.font", bdf(sys.argv[2]))
    write(output / "small.font", bdf(sys.argv[3]))
