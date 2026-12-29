"""Draws app.ico: an amber strip of frames running off the bottom of a graphite tile."""
import struct, zlib, os
def draw(n):
    # Small sizes get a simpler, heavier version of the mark.
    small = n <= 24
    ss = 4 if n > 64 else 8
    pad, rad = (0.0, 0.2) if small else (0.04, 0.2)
    w = 0.44 if small else 0.38
    top, gap = (0.17, 0.09) if small else (0.18, 0.055)
    frame = 0.27 if small else 0.25
    def tile(x, y):
        a, b = max(pad + rad - x, x - (1 - pad - rad), 0), max(pad + rad - y, y - (1 - pad - rad), 0)
        return pad <= x <= 1 - pad and pad <= y <= 1 - pad and a * a + b * b <= rad * rad
    def strip(x, y):
        if abs(x - .5) > w / 2 or y < top: return False
        k, r = divmod(y - top, frame + gap)
        if r > frame: return False
        c = .035 if not small else 0  # frame corners
        dx, dy = max(abs(x - .5) - (w / 2 - c), 0), max(abs(r - frame / 2) - (frame / 2 - c), 0)
        return dx * dx + dy * dy <= c * c + 1e-9
    out = bytearray()
    for py in range(n):
        out.append(0)
        for px in range(n):
            t = a = 0
            for i in range(ss):
                for j in range(ss):
                    x, y = (px + (i + .5) / ss) / n, (py + (j + .5) / ss) / n
                    if tile(x, y): t += 1; a += strip(x, y)
            if not t: out += b'\0\0\0\0'; continue
            m = a / t
            out += bytes(round(d + (l - d) * m) for d, l in zip((0x2B, 0x2C, 0x2F), (0xF0, 0xB4, 0x41))) + bytes([round(255 * t / ss / ss)])
    ch = lambda k, d: struct.pack('>I', len(d)) + k + d + struct.pack('>I', zlib.crc32(k + d))
    return b'\x89PNG\r\n\x1a\n' + ch(b'IHDR', struct.pack('>IIBBBBB', n, n, 8, 6, 0, 0, 0)) + ch(b'IDAT', zlib.compress(bytes(out), 9)) + ch(b'IEND', b'')
sizes = [16, 20, 24, 32, 40, 48, 64, 256]
pics = [draw(n) for n in sizes]
at, head = 6 + 16 * len(sizes), struct.pack('<HHH', 0, 1, len(sizes))
for n, p in zip(sizes, pics): head += struct.pack('<BBBBHHII', n % 256, n % 256, 0, 0, 1, 32, len(p), at); at += len(p)
here = os.path.dirname(os.path.abspath(__file__))
open(os.path.join(here, 'app.ico'), 'wb').write(head + b''.join(pics))
if os.environ.get('PREVIEW'): open(os.environ['PREVIEW'], 'wb').write(pics[-1])
