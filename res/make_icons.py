# Draws the icons: a small bridge with two towers. Run: py make_icons.py   (needs Pillow)
# Every size is drawn on its own, with edges on whole pixels, so 16 px stays sharp.
import os
from PIL import Image, ImageDraw

HERE = os.path.dirname(os.path.abspath(__file__))
ORANGE, GREY, NAVY = (240, 98, 48, 255), (128, 139, 147, 255), (18, 32, 43, 255)
S = 16  # drawn this much bigger, then made smaller


def bridge(size, colour, whole=True, box=None):
    """The bridge alone, on a clear background. box = (left, top, right, bottom) in pixels."""
    img = Image.new("RGBA", (size * S, size * S))
    d = ImageDraw.Draw(img)
    left, top, right, bottom = box or (0, round(size * 0.12), size, size - round(size * 0.12))
    w = right - left
    tower = max(2, round(w * 0.14))
    deck = max(2, round(w * 0.12))
    inset = round(w * 0.16)
    line = max(1.4, w * 0.085)
    x1, x2 = left + inset, right - inset - tower
    under = bottom - max(1, round(w * 0.09))      # bottom of the deck; the towers stand a little lower
    def rect(a, b, c, e):
        d.rectangle([a * S, b * S, c * S - 1, e * S - 1], fill=colour)
    rect(x1, top, x1 + tower, bottom)
    rect(x2, top, x2 + tower, bottom)
    if whole:
        rect(left, under - deck, right, under)
    else:
        gap = max(3, round(w * 0.22))
        mid = (left + right) / 2
        rect(left, under - deck, round(mid - gap / 2), under)
        rect(round(mid + gap / 2), under - deck, right, under)
    a, b = x1 + tower / 2, x2 + tower / 2
    y0, low = top + line / 2, under - deck - line * 0.9
    def cable(t0, t1):
        n = 60
        pts = []
        for i in range(n + 1):
            t = t0 + (t1 - t0) * i / n
            x = a + (b - a) * t
            pts.append((x, low - (low - y0) * (2 * t - 1) ** 2))
        for x, y in pts:
            r = line / 2
            d.ellipse([(x - r) * S, (y - r) * S, (x + r) * S, (y + r) * S], fill=colour)
    if whole:
        cable(0, 1)
        # Outer cables
        for x, way in ((a, -1), (b, 1)):
            end = left if way < 0 else right
            for i in range(41):
                t = i / 40
                px, py = x + (end - x) * t, y0 + (under - deck - y0) * (1 - (1 - t) ** 2) * 0.8
                r = line / 2
                d.ellipse([(px - r) * S, (py - r) * S, (px + r) * S, (py + r) * S], fill=colour)
    else:
        cable(0, 0.24)
        cable(0.76, 1)
    return img.resize((size, size), Image.BOX)


def app(size):
    """The bridge on a dark tile, for the file and the title bar."""
    big = Image.new("RGBA", (size * S, size * S))
    ImageDraw.Draw(big).rounded_rectangle([0, 0, size * S - 1, size * S - 1], radius=int(size * S * 0.2), fill=NAVY)
    img = big.resize((size, size), Image.BOX)
    pad = 1 if size <= 24 else round(size * 0.1)
    top = round(size * 0.2)
    art = bridge(size, ORANGE, True, (pad, top, size - pad, size - top))
    return Image.alpha_composite(img, art)


def paused(size):
    img = bridge(size, GREY)
    d = size * 0.62
    big = Image.new("RGBA", (size * S, size * S))
    p = ImageDraw.Draw(big)
    x = y = size - d
    ring = max(1, size / 16)
    hole = Image.new("L", big.size, 0)
    ImageDraw.Draw(hole).ellipse([(x - ring) * S, (y - ring) * S, size * S + ring * S, size * S + ring * S], fill=255)
    # The tower behind the disc goes too, or its top would float above it as a speck.
    ImageDraw.Draw(hole).rectangle([round(x + ring) * S, 0, size * S, size * S], fill=255)
    img.paste((0, 0, 0, 0), mask=hole.resize((size, size), Image.BOX).point(lambda v: 255 if v > 127 else 0))
    p.ellipse([x * S, y * S, size * S - 1, size * S - 1], fill=ORANGE)
    bar, high = max(1, round(size * 0.1)), max(4, round(d * 0.46))
    cx, cy = round(x + d / 2), round(y + d / 2 - high / 2)
    half = max(1, round(size * 0.05))
    for left in (cx - half - bar, cx + half):
        p.rectangle([left * S, cy * S, (left + bar) * S - 1, (cy + high) * S - 1], fill=(255, 255, 255, 255))
    return Image.alpha_composite(img, big.resize((size, size), Image.BOX))


def save(name, draw, sizes):
    pics = [draw(s) for s in sizes]
    pics[-1].save(os.path.join(HERE, name), format="ICO", sizes=[(s, s) for s in sizes], append_images=pics[:-1])
    return pics


TRAY = [16, 20, 24, 28, 32, 40, 48]
if __name__ == "__main__":
    save("app.ico", app, [16, 20, 24, 32, 40, 48, 64, 128, 256])
    save("tray_on.ico", lambda s: bridge(s, ORANGE), TRAY)
    save("tray_off.ico", lambda s: bridge(s, GREY, False), TRAY)
    save("tray_paused.ico", paused, TRAY)
