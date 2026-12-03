"""Regenerates the icon files from the geometry of curve.svg (needs Pillow).

    python assets/icon/make_icons.py

Writes curve.png (window icon), curve.ico (Windows) and curve.icns (macOS) next to
this script. The drawing is redone at each size instead of scaled down, so the
strokes can be thickened at small sizes where they would otherwise vanish.
"""
from pathlib import Path

from PIL import Image, ImageDraw

HERE = Path(__file__).parent
BG, FG = (14, 14, 15, 255), (226, 226, 229, 255)
SS = 4  # supersampling factor


def bezier(p0, p1, p2, p3, n=120):
    pts = []
    for i in range(n + 1):
        t = i / n
        u = 1 - t
        pts.append(tuple(u**3 * a + 3 * u * u * t * b + 3 * u * t * t * c + t**3 * d for a, b, c, d in zip(p0, p1, p2, p3)))
    return pts


def draw(size, plate=1.0):
    """The icon at `size` px. `plate` < 1 leaves a transparent margin (macOS convention)."""
    n = size * SS
    img = Image.new("RGBA", (n, n), (0, 0, 0, 0))
    d = ImageDraw.Draw(img)
    k = n * plate / 512  # design units (512 grid) to pixels
    o = n * (1 - plate) / 2

    def p(x, y):
        return (o + x * k, o + y * k)

    # strokes drawn heavier on small icons
    boost = 2.2 if size <= 24 else 1.6 if size <= 48 else 1.0
    frame, curve = 10 * boost * k, 14 * boost * k

    d.rounded_rectangle([p(0, 0), p(512, 512)], radius=116 * k, fill=BG)
    d.rounded_rectangle([p(113, 113), p(399, 399)], radius=26 * k, outline=FG, width=round(frame))

    pts = bezier((161, 353), (221, 343), (241, 291), (256, 256))
    pts += bezier((256, 256), (271, 221), (301, 181), (353, 161))
    r = curve / 2
    for x, y in pts:
        cx, cy = p(x, y)
        d.ellipse([cx - r, cy - r, cx + r, cy + r], fill=FG)
    return img.resize((size, size), Image.LANCZOS)


if __name__ == "__main__":
    draw(256).save(HERE / "curve.png")
    sizes = [16, 24, 32, 48, 64, 128, 256]
    imgs = [draw(s) for s in sizes]
    imgs[-1].save(HERE / "curve.ico", sizes=[(s, s) for s in sizes], append_images=imgs[:-1])
    # macOS: the plate takes about 80 % of the canvas
    mac = [draw(s, plate=0.805) for s in (1024, 512, 256, 128, 64, 32, 16)]
    mac[0].save(HERE / "curve.icns", append_images=mac[1:])
    print("ok")
