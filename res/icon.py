"""Draws app.ico: a two-tone coffee bean on a latte tile. PREVIEW=path also saves the largest size as a PNG."""
import struct, zlib, math, os
TILE, LIGHT, DARK = (0xF6, 0xE4, 0xC8), (0x6B, 0x3E, 0x26), (0x4A, 0x26, 0x18)
TURN = math.radians(35)
def draw(n):
    # Small sizes fill the whole square, and the smallest gets a bigger bean with a wider cut.
    pad = 0 if n <= 24 else .04
    wide, tall, bend, cut = (.275, .394, .05, .081) if n <= 16 else (.25, .36, .06, .055)
    cover = lambda d: max(0, min(1, .5 - d * n))  # how much of a pixel lies inside an edge d away
    def tile(x, y):
        r = .2; a, b = abs(x - .5) - .5 + pad + r, abs(y - .5) - .5 + pad + r
        return math.hypot(max(a, 0), max(b, 0)) + min(max(a, b), 0) - r
    def bean(x, y):
        x -= .5; y -= .5
        u, v = x * math.cos(TURN) + y * math.sin(TURN), y * math.cos(TURN) - x * math.sin(TURN)
        q, g = math.hypot(u / wide, v / tall), math.hypot(u / wide ** 2, v / tall ** 2)
        t = math.pi * v / tall
        side = (u - bend * math.sin(t)) / math.hypot(1, bend * math.pi / tall * math.cos(t))
        return q * (q - 1) / g if g else -wide, side
    out = bytearray()
    for py in range(n):
        out.append(0)
        for px in range(n):
            x, y = (px + .5) / n, (py + .5) / n
            edge, side = bean(x, y)
            c = TILE
            for color, d in ((LIGHT, cut / 2 + side), (DARK, cut / 2 - side)):
                m = cover(max(edge, d)); c = [p + (q - p) * m for p, q in zip(c, color)]
            out += bytes(round(v) for v in c) + bytes([round(255 * cover(tile(x, y)))])
    ch = lambda k, d: struct.pack('>I', len(d)) + k + d + struct.pack('>I', zlib.crc32(k + d))
    return b'\x89PNG\r\n\x1a\n' + ch(b'IHDR', struct.pack('>IIBBBBB', n, n, 8, 6, 0, 0, 0)) + ch(b'IDAT', zlib.compress(bytes(out), 9)) + ch(b'IEND', b'')
sizes = [16, 20, 24, 32, 40, 48, 64, 256]
pics = [draw(n) for n in sizes]
at, head = 6 + 16 * len(sizes), struct.pack('<HHH', 0, 1, len(sizes))
for n, p in zip(sizes, pics): head += struct.pack('<BBBBHHII', n % 256, n % 256, 0, 0, 1, 32, len(p), at); at += len(p)
here = os.path.dirname(os.path.abspath(__file__))
open(os.path.join(here, 'app.ico'), 'wb').write(head + b''.join(pics))
if os.environ.get('PREVIEW'): open(os.environ['PREVIEW'], 'wb').write(pics[-1])
