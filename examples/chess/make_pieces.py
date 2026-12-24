#!/usr/bin/env python3
"""Draws the chess pieces and writes them to pieces.h.

A square of the board is 56 pixels, seven bytes of video memory a row. Every
piece has two pictures of that size: its body, and the body with an outline
around it. --preview FILE also writes a picture of all of them.
"""
import math
import struct
import sys
import zlib

SIZE = 56
FINE = 4                    # samples per pixel each way
OUTLINE = 2.0


def polygon(*points):
    def inside(x, y):
        odd = False
        for (x0, y0), (x1, y1) in zip(points, points[1:] + points[:1]):
            if (y0 > y) != (y1 > y) and x < (x1 - x0) * (y - y0) / (y1 - y0) + x0:
                odd = not odd
        return odd
    return inside


def ellipse(cx, cy, rx, ry=None):
    ry = ry or rx
    return lambda x, y: ((x - cx) / rx) ** 2 + ((y - cy) / ry) ** 2 <= 1


def box(x0, y0, x1, y1):
    return lambda x, y: x0 <= x <= x1 and y0 <= y <= y1


def stroke(x0, y0, x1, y1, width):
    def inside(x, y):
        length = (x1 - x0) ** 2 + (y1 - y0) ** 2
        t = max(0, min(1, ((x - x0) * (x1 - x0) + (y - y0) * (y1 - y0)) / length))
        return math.hypot(x - x0 - t * (x1 - x0), y - y0 - t * (y1 - y0)) <= width / 2
    return inside


BASE = [box(13, 44, 43, 49), box(16, 39.5, 40, 42)]

# name: shapes that make the body, shapes cut out of it
PIECES = {
    "PAWN": ([ellipse(28, 18, 7), box(20, 25.5, 36, 28), polygon((24, 28), (32, 28), (36, 39), (20, 39))] + BASE, []),
    "KNIGHT": ([polygon((18, 39), (20, 31), (27, 25), (20, 27), (15, 31), (11, 27), (15, 19), (22, 11), (23, 6), (28, 10),
                        (35, 13), (40, 21), (41, 31), (39, 39))] + BASE,
               [ellipse(23, 17, 1.6)]),
    "BISHOP": ([ellipse(28, 8.5, 3), polygon((28, 10), (36, 20), (36.5, 26), (33, 31), (23, 31), (19.5, 26), (20, 20)),
                box(20, 32.5, 36, 35), polygon((24, 35), (32, 35), (35, 39), (21, 39))] + BASE,
               [stroke(29, 23, 35, 15, 2)]),
    "ROOK": ([box(14, 8, 20, 18), box(25, 8, 31, 18), box(36, 8, 42, 18), box(14, 13, 42, 18),
              polygon((18, 20), (38, 20), (36, 39), (20, 39))] + BASE, []),
    "QUEEN": ([ellipse(10, 15, 3), ellipse(19, 10, 3), ellipse(28, 8, 3), ellipse(37, 10, 3), ellipse(46, 15, 3),
               polygon((10, 16), (18, 27), (19, 11), (25, 25), (28, 9), (31, 25), (37, 11), (38, 27), (46, 16), (39, 36),
                       (17, 36))] + [box(13, 44, 43, 49), box(16, 38, 40, 42)], []),
    "KING": ([box(26.2, 4, 29.8, 16), box(22.5, 7.2, 33.5, 10.8), ellipse(18, 24, 9, 8), ellipse(38, 24, 9, 8),
              polygon((28, 13), (33, 18), (32, 36), (24, 36), (23, 18)), polygon((10, 27), (46, 27), (39, 36), (17, 36))]
             + [box(13, 44, 43, 49), box(16, 38, 40, 42)], [stroke(28, 21, 28, 32, 2)]),
}


def draw(shapes, holes):
    """The body and the body with its outline, as rows of booleans."""
    n = SIZE * FINE
    fine = [[any(s((x + .5) / FINE, (y + .5) / FINE) for s in shapes) for x in range(n)] for y in range(n)]

    def sampled(test):
        return [[sum(test(x * FINE + i, y * FINE + j) for i in range(FINE) for j in range(FINE)) * 2 >= FINE * FINE
                 for x in range(SIZE)] for y in range(SIZE)]

    solid = sampled(lambda x, y: fine[y][x])
    reach = math.ceil(OUTLINE)
    near = [(i, j) for i in range(-reach, reach + 1) for j in range(-reach, reach + 1) if math.hypot(i, j) <= OUTLINE + .3]
    outlined = [[any(0 <= x + i < SIZE and 0 <= y + j < SIZE and solid[y + j][x + i] for i, j in near)
                 for x in range(SIZE)] for y in range(SIZE)]
    body = [[solid[y][x] and not any(h(x + .5, y + .5) for h in holes) for x in range(SIZE)] for y in range(SIZE)]
    return body, outlined


def rows(picture):
    for row in picture:
        value = sum(bit << (SIZE - 1 - x) for x, bit in enumerate(row))
        yield "{ " + ", ".join(f"0x{byte:02X}" for byte in value.to_bytes(SIZE // 8, "big")) + " }"


def png(path, pixels):
    raw = b"".join(b"\0" + bytes(row) for row in pixels)
    chunk = lambda kind, data: struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data))
    with open(path, "wb") as out:
        out.write(b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", len(pixels[0]), len(pixels), 8, 0, 0, 0, 0))
                  + chunk(b"IDAT", zlib.compress(raw)) + chunk(b"IEND", b""))


def main():
    pictures = {name: draw(*parts) for name, parts in PIECES.items()}
    with open("pieces.h", "w") as out:
        out.write("/* Drawn by make_pieces.py: change the shapes there, not this file. */\n")
        out.write("#include <stdint.h>\n\nenum { NONE, " + ", ".join(PIECES) + " };\n")
        for index, what in enumerate(("piece_body", "piece_outline")):
            out.write(f"\nstatic const uint8_t {what}[7][{SIZE}][{SIZE // 8}] = {{\n")
            for name, both in pictures.items():
                out.write(f"    [{name}] = {{\n")
                out.writelines(f"        {row},\n" for row in rows(both[index]))
                out.write("    },\n")
            out.write("};\n")
    if len(sys.argv) == 3 and sys.argv[1] == "--preview":
        zoom, lines = 2, []
        for line in range(4):
            white, square = line < 2, 255 if line % 2 else 0
            for y in range(SIZE * zoom):
                row = []
                for column, (body, outlined) in enumerate(pictures.values()):
                    for x in range(SIZE * zoom):
                        i, j = y // zoom, x // zoom
                        ground = 255 - square if column % 2 else square
                        ink = 255 if body[i][j] == white else 0
                        row.append(ink if outlined[i][j] else ground)
                lines.append(row)
        png(sys.argv[2], lines)


main()
