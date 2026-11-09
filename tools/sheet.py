#!/usr/bin/env python3
"""Builds a contact sheet from explorer screens. usage: sheet.py DIR FIRST LAST OUT.png"""
import struct, sys, zlib
d, a, b, out = sys.argv[1], int(sys.argv[2]), int(sys.argv[3]), sys.argv[4]
W, H, COLS, G = 320, 170, 3, 4
frames = [open(f'{d}/{i:03d}.ppm', 'rb').read().split(b'\n', 3)[3] for i in range(a, b + 1)]
rows = (len(frames) + COLS - 1) // COLS
buf = bytearray()
blank = b'\x20\x20\x30' * (W * H)
for r in range(rows):
    line = [frames[r * COLS + c] if r * COLS + c < len(frames) else blank for c in range(COLS)]
    for y in range(H):
        row = b'\0'
        for f in line:
            row += f[y * W * 3:(y + 1) * W * 3] + b'\xff\0\0' * G
        buf += row
    buf += (b'\0' + b'\xff\0\0' * (COLS * (W + G))) * G
def ch(t, x):
    return struct.pack('>I', len(x)) + t + x + struct.pack('>I', zlib.crc32(t + x))
w, h = COLS * (W + G), rows * (H + G)
open(out, 'wb').write(b'\x89PNG\r\n\x1a\n' + ch(b'IHDR', struct.pack('>IIBBBBB', w, h, 8, 2, 0, 0, 0)) + ch(b'IDAT', zlib.compress(bytes(buf))) + ch(b'IEND', b''))
