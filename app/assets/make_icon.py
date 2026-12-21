"""Talaria's icon: a 32x32 pixel-art girl (black bob, straight bangs, white headband) glancing to
the side on a dark rounded tile with a crisp light-grey outline matching the in-chat animations.
Placed by hand, row by row. Big sizes are whole-pixel upscales; small ones are reduced and snapped
back to the palette, so nothing blurs. Also writes icon-48.png (Linux) and Android's status-bar
icon from the same grid. Run from the repo root: python assets/make_icon.py"""
import sys
from PIL import Image

N = 32
BG, INK, PAPER, GREY, RIM, BORDER = ".", "#", "P", "+", "R", "B"


def grid(fill=BG):
    return [[fill] * N for _ in range(N)]


def spans(g, rows, ch, oy=0):
    for y, segs in rows.items():
        yy = y + oy
        if 0 <= yy < N:
            for x0, x1 in segs:
                for x in range(x0, x1 + 1):
                    if 0 <= x < N:
                        g[yy][x] = ch


def dots(g, pts, ch, oy=0):
    for x, y in pts:
        yy = y + oy
        if 0 <= x < N and 0 <= yy < N:
            g[yy][x] = ch


def clothes(g, neck=(13, 18), collar=True, skin=PAPER, oy=1):
    a, b = neck
    spans(g, {27: [(9, 26)], 28: [(7, 28)], 29: [(5, 29)], 30: [(4, 30)]}, INK, oy=oy)
    if collar:
        spans(g, {27: [(a, b)], 28: [(a + 1, b - 1)], 29: [(a + 2, b - 2)]}, skin, oy=oy)


def glance(shade, skin=PAPER, outline=True, oy=1):
    """The girl; ``skin`` paints what is drawn light on purpose (face, neck, headband, collar)."""
    g = grid(BG)
    hair = {1: [(12, 19)], 2: [(10, 21)], 3: [(8, 23)], 4: [(7, 24)], 5: [(6, 25)], 6: [(5, 26)], 7: [(5, 26)]}
    for y in range(8, 24):
        hair[y] = [(4, 27)]
    hair.update({24: [(3, 9), (22, 28)], 25: [(3, 7), (24, 28)], 26: [(3, 5), (26, 28)]})
    spans(g, hair, INK, oy=oy)
    clothes(g, neck=(13, 18), collar=False, skin=skin, oy=oy)

    if outline:
        snap = [row[:] for row in g]
        for y in range(N):
            for x in range(N):
                if snap[y][x] != BG:
                    continue
                if any(0 <= x + dx < N and 0 <= y + dy < N and snap[y + dy][x + dx] == INK
                       for dx, dy in ((-1, 0), (1, 0), (0, -1), (0, 1))):
                    g[y][x] = RIM

    dots(g, [(6, 7), (7, 6), (8, 5), (9, 5), (10, 4), (11, 4)] + [(x, 3) for x in range(12, 20)]
         + [(20, 4), (21, 4), (22, 5), (23, 5), (24, 6), (25, 7)], skin, oy=oy)
    face = {12: [(8, 23)], 13: [(8, 23)], 14: [(8, 23)], 15: [(8, 23)], 16: [(8, 23)], 17: [(8, 23)],
            18: [(9, 22)], 19: [(9, 22)], 20: [(10, 21)], 21: [(11, 20)], 22: [(13, 18)], 23: [(14, 17)]}
    spans(g, face, skin, oy=oy)
    dots(g, [(9, 12), (13, 12), (18, 12), (22, 12)], INK, oy=oy)
    # Eyes looking to our left
    spans(g, {14: [(10, 13), (18, 21)], 15: [(10, 11), (18, 19)], 16: [(10, 11), (18, 19)]}, INK, oy=oy)
    if shade:
        spans(g, {15: [(12, 13), (20, 21)]}, GREY, oy=oy)
    dots(g, [(14, 20), (15, 20)], INK, oy=oy)
    spans(g, {24: [(13, 18)], 25: [(13, 18)], 26: [(13, 18)]}, skin, oy=oy)
    spans(g, {27: [(13, 18)], 28: [(14, 17)], 29: [(15, 16)]}, skin, oy=oy)
    if shade:
        dots(g, [(23, 13), (23, 14), (23, 15), (22, 18), (22, 19), (21, 20), (20, 21)], GREY, oy=oy)
        spans(g, {24: [(14, 17)]}, GREY, oy=oy)
        dots(g, [(21, 6), (22, 7), (23, 8), (24, 9)], GREY, oy=oy)
    return g


COLOURS = {
    BG: (24, 24, 29),       # #18181D dark tile matching Talaria's dark theme
    INK: (14, 13, 19),      # #0E0D13 deep ink hair & clothes
    PAPER: (246, 244, 238), # #F6F4EE warm off-white face & headband
    GREY: (150, 148, 144),  # #969490 classic shading
    RIM: (136, 134, 144),   # #888690 crisp 1px outline matching chat animations
    BORDER: (64, 62, 74),   # #403E4A subtle outer tile border
}


def inside_tile(x, y, r=5):
    if not (0 <= x < N and 0 <= y < N):
        return False
    dx = max(r - 1 - x, x - (N - r), 0)
    dy = max(r - 1 - y, y - (N - r), 0)
    return dx * dx + dy * dy <= (r - 0.5) ** 2


def sprite():
    g = glance(True, outline=True, oy=1)
    im = Image.new("RGBA", (N, N), (0, 0, 0, 0))
    for y in range(N):
        for x in range(N):
            if not inside_tile(x, y):
                continue
            ch = g[y][x]
            if ch == BG and any(not inside_tile(x + dx, y + dy) for dx, dy in ((-1, 0), (1, 0), (0, -1), (0, 1))):
                ch = BORDER
            im.putpixel((x, y), (*COLOURS[ch], 255))
    return im


def reduced(im, size):
    """A smaller copy snapped to the palette (and clear or opaque), so it stays crisp."""
    small = im.resize((size, size), Image.BOX)
    out = Image.new("RGBA", (size, size), (0, 0, 0, 0))
    for y in range(size):
        for x in range(size):
            r, g, b, a = small.getpixel((x, y))
            if a < 128:
                continue
            nearest = min(COLOURS.values(), key=lambda c: sum((p - q) ** 2 for p, q in zip(c, (r, g, b))))
            out.putpixel((x, y), (*nearest, 255))
    return out


def build(root):
    base = sprite()
    up = lambda k: base.resize((N * k, N * k), Image.NEAREST)
    sizes = {16: reduced(base, 16), 20: reduced(base, 20), 24: reduced(base, 24), 32: base,
             40: reduced(up(2), 40), 48: reduced(up(2), 48), 64: up(2), 96: up(3), 128: up(4), 256: up(8)}
    sizes[256].save(f"{root}/assets/icon.png")
    sizes[48].save(f"{root}/assets/icon-48.png")
    order = sorted(sizes, reverse=True)
    sizes[256].save(f"{root}/assets/icon.ico", format="ICO", bitmap_format="bmp",
                    sizes=[(s, s) for s in order],
                    append_images=[sizes[s] for s in order[1:]])
    return sizes


def status_icon(root):
    """Android's notification (status-bar) icon from the same grid."""
    skin = "s"
    g = glance(False, skin=skin, outline=False, oy=1)
    ink = lambda x, y: 0 <= x < N and 0 <= y < N and g[y][x] == INK
    around = [(dx, dy) for dx in (-1, 0, 1) for dy in (-1, 0, 1) if dx or dy]
    solid = [[g[y][x] == skin or (g[y][x] == BG and any(ink(x + dx, y + dy) for dx, dy in around))
              for x in range(N)] for y in range(N)]
    runs = []
    for y in range(N):
        x = 0
        while x < N:
            if not solid[y][x]:
                x += 1
                continue
            x0 = x
            while x < N and solid[y][x]:
                x += 1
            runs.append(f"M{x0},{y}h{x - x0}v1h-{x - x0}z")
    path = "".join(runs)
    xml = f"""<?xml version="1.0" encoding="utf-8"?>
<!-- Status-bar icon: the app icon's girl, light face and outlined hair (assets/make_icon.py writes this file). Android draws only its alpha. -->
<vector xmlns:android="http://schemas.android.com/apk/res/android"
    android:width="24dp"
    android:height="24dp"
    android:viewportWidth="{N}"
    android:viewportHeight="{N}">
    <path
        android:fillColor="#FFFFFFFF"
        android:pathData="{path}" />
</vector>
"""
    with open(f"{root}/android/res/drawable/ic_stat_talaria.xml", "w", encoding="utf-8", newline="\n") as f:
        f.write(xml)


if __name__ == "__main__":
    root = sys.argv[1] if len(sys.argv) > 1 else "."
    build(root)
    status_icon(root)
