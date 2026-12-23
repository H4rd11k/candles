import math
import os
import struct
import zlib


def write_png(path: str, width: int, height: int, pixels: bytes) -> None:
    def chunk(tag: bytes, data: bytes) -> bytes:
        return (
            struct.pack(">I", len(data))
            + tag
            + data
            + struct.pack(">I", zlib.crc32(tag + data) & 0xFFFFFFFF)
        )

    raw = bytearray()
    stride = width * 4
    for y in range(height):
        raw.append(0)
        raw.extend(pixels[y * stride : (y + 1) * stride])

    ihdr = struct.pack(">IIBBBBB", width, height, 8, 6, 0, 0, 0)
    idat = zlib.compress(bytes(raw), 9)
    png = b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", ihdr) + chunk(b"IDAT", idat) + chunk(b"IEND", b"")
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "wb") as f:
        f.write(png)


def render_icon(size: int, maskable: bool = False) -> bytes:
    """Render QuantPulse Soft Light Glass OLED icon.
    When maskable=True, artwork stays strictly inside the central 64% safe circle
    so Xiaomi HyperOS 4 adaptive squircle/circle masks never clip the waveform.
    """
    buf = bytearray(size * size * 4)
    cx = size / 2.0
    cy = size / 2.0
    scale = 0.72 if maskable else 1.0
    wave_limit = 0.74 * scale
    glow_limit = 0.78 * scale
    ring_r = 0.84 * scale

    for y in range(size):
        ny = (y - cy) / (size * 0.5)
        for x in range(size):
            nx = (x - cx) / (size * 0.5)
            # Deep HyperOS OLED obsidian-sapphire background
            t = (x + y) / (2.0 * size)
            r = int(6 + 13 * t)
            g = int(10 + 18 * t)
            b = int(20 + 34 * t)
            a = 255

            # Soft Light Glass radial bloom
            dist = math.hypot(nx, ny)
            if dist < glow_limit:
                glow = (glow_limit - dist) / glow_limit
                glow2 = glow * glow
                r = min(255, int(r + 14 * glow2))
                g = min(255, int(g + 46 * glow2))
                b = min(255, int(b + 82 * glow2))

            # Subtle specular inner rim for non-maskable & maskable badge depth
            ring_dist = abs(dist - ring_r)
            if ring_dist < 0.022 * scale:
                alpha_ring = (1.0 - ring_dist / (0.022 * scale)) * 0.28
                r = min(255, int(r * (1 - alpha_ring) + 120 * alpha_ring))
                g = min(255, int(g * (1 - alpha_ring) + 215 * alpha_ring))
                b = min(255, int(b * (1 - alpha_ring) + 255 * alpha_ring))

            # Crisp quant pulse waveform strictly within safe zone
            if abs(nx) < wave_limit:
                wx = nx / scale
                env = math.exp(-((wx * 2.55) ** 2))
                wave_y = -0.27 * scale * env * math.sin(wx * 11.0)
                dy = abs(ny - wave_y)
                thickness = 0.052 * scale
                if dy < thickness:
                    alpha_w = 1.0 - (dy / thickness) ** 2
                    # Cyan-to-mint institutional gradient along waveform
                    wt = (wx + 0.74) / 1.48
                    wr = int(46 + 10 * wt)
                    wg = int(229 - 14 * wt)
                    wb = int(141 + 110 * wt)
                    r = int(r * (1 - alpha_w) + wr * alpha_w)
                    g = int(g * (1 - alpha_w) + wg * alpha_w)
                    b = int(b * (1 - alpha_w) + wb * alpha_w)

            idx = (y * size + x) * 4
            buf[idx] = r
            buf[idx + 1] = g
            buf[idx + 2] = b
            buf[idx + 3] = a
    return bytes(buf)


def main() -> None:
    out_dir = "web/public/icons"
    specs = [
        ("apple-touch-icon.png", 180, False),
        ("icon-192.png", 192, False),
        ("icon-512.png", 512, False),
        ("icon-maskable-192.png", 192, True),
        ("icon-maskable-512.png", 512, True),
    ]
    for name, sz, maskable in specs:
        write_png(os.path.join(out_dir, name), sz, sz, render_icon(sz, maskable=maskable))
    print("Generated standard + Android adaptive maskable PWA icons in web/public/icons/")


if __name__ == "__main__":
    main()
