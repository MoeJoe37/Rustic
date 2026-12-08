#!/usr/bin/env python3
"""Convert a Windows .ico file (32-bit DIB BMP or PNG frame) into a square RGBA PNG.

Pure Python 3.11+ standard library; used by Linux AppImage/deb and macOS .icns
release packaging so every desktop bundle embeds `assets/icons/rustic.ico`.
"""

from __future__ import annotations

import struct
import sys
import zlib
from pathlib import Path


def _png_chunk(kind: bytes, payload: bytes) -> bytes:
    crc = zlib.crc32(kind + payload) & 0xFFFFFFFF
    return struct.pack(">I", len(payload)) + kind + payload + struct.pack(">I", crc)


def encode_rgba_png(width: int, height: int, rgba: bytes) -> bytes:
    """Encode raw top-down RGBA bytes into a valid 8-bit RGBA PNG."""
    stride = width * 4
    rows = bytearray()
    for y in range(height):
        rows.append(0)  # Filter type 0 (None)
        start = y * stride
        rows.extend(rgba[start : start + stride])
    ihdr = struct.pack(">IIBBBBB", width, height, 8, 6, 0, 0, 0)
    idat = zlib.compress(bytes(rows), level=9)
    return (
        b"\x89PNG\r\n\x1a\n"
        + _png_chunk(b"IHDR", ihdr)
        + _png_chunk(b"IDAT", idat)
        + _png_chunk(b"IEND", b"")
    )


def ico_to_square_png(ico_bytes: bytes) -> bytes:
    """Extract the largest frame from an .ico and return a square RGBA PNG."""
    reserved, img_type, count = struct.unpack_from("<HHH", ico_bytes, 0)
    if reserved != 0 or img_type != 1 or count == 0:
        raise ValueError("input is not a valid ICO file")

    best = None
    for idx in range(count):
        w, h, _cc, _res, _planes, bpp, size, offset = struct.unpack_from(
            "<BBBBHHII", ico_bytes, 6 + idx * 16
        )
        width = w or 256
        height = h or 256
        score = (width * height, bpp)
        if best is None or score > best[0]:
            best = (score, width, height, size, offset)

    assert best is not None
    _, entry_w, entry_h, size, offset = best
    payload = ico_bytes[offset : offset + size]
    if payload.startswith(b"\x89PNG\r\n\x1a\n"):
        return payload

    # Standard 40-byte BITMAPINFOHEADER DIB (32-bit BGRA bottom-up + AND mask).
    header_size, bmp_w, bmp_h_doubled, _planes, bpp = struct.unpack_from("<IiiHH", payload, 0)
    if bpp != 32:
        raise ValueError(f"unsupported ICO DIB bit depth: {bpp} (expected 32)")
    width = bmp_w if bmp_w > 0 else entry_w
    # ICO DIB height encodes XOR + AND masks combined (2 * height).
    height = abs(bmp_h_doubled) // 2 if bmp_h_doubled != 0 else entry_h
    top_down = bmp_h_doubled < 0
    pixel_offset = header_size

    side = max(width, height)
    pad_x = (side - width) // 2
    pad_y = (side - height) // 2
    canvas = bytearray(side * side * 4)

    row_bytes = width * 4
    for y in range(height):
        src_y = y if top_down else (height - 1 - y)
        src_row = payload[pixel_offset + src_y * row_bytes : pixel_offset + (src_y + 1) * row_bytes]
        dst_y = pad_y + y
        for x in range(width):
            b = src_row[x * 4]
            g = src_row[x * 4 + 1]
            r = src_row[x * 4 + 2]
            a = src_row[x * 4 + 3]
            dst = ((dst_y * side) + (pad_x + x)) * 4
            canvas[dst] = r
            canvas[dst + 1] = g
            canvas[dst + 2] = b
            canvas[dst + 3] = a

    return encode_rgba_png(side, side, bytes(canvas))


def main(argv: list[str]) -> int:
    if len(argv) != 3:
        print(f"Usage: {argv[0]} <input.ico> <output.png>", file=sys.stderr)
        return 2
    src = Path(argv[1])
    dst = Path(argv[2])
    png = ico_to_square_png(src.read_bytes())
    dst.parent.mkdir(parents=True, exist_ok=True)
    dst.write_bytes(png)
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
