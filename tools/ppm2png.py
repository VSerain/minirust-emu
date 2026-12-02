#!/usr/bin/env python3
"""Convert a binary PPM from minirust-emu into a PNG, scaled up for viewing."""
import struct, sys, zlib
d = open(sys.argv[1], 'rb').read()
parts = d.split(b'\n', 3)
w, h = map(int, parts[1].split())
px = parts[3]
k = int(sys.argv[3]) if len(sys.argv) > 3 else 3
rows = []
for y in range(h):
    r = bytearray()
    for x in range(w):
        r += px[(y * w + x) * 3:(y * w + x) * 3 + 3] * k
    rows += [b'\0' + bytes(r)] * k
def ch(t, b):
    return struct.pack('>I', len(b)) + t + b + struct.pack('>I', zlib.crc32(t + b))
open(sys.argv[2], 'wb').write(b'\x89PNG\r\n\x1a\n' + ch(b'IHDR', struct.pack('>IIBBBBB', w * k, h * k, 8, 2, 0, 0, 0)) + ch(b'IDAT', zlib.compress(b''.join(rows))) + ch(b'IEND', b''))
