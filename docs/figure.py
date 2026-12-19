# -*- coding: utf-8 -*-
"""Drawing parts shared by the figures in docs/.

Each figure script appends SVG elements to `out` through these helpers,
then calls `write(path, height)`.
"""
import html

W = 800
FONT = "'Hiragino Sans','Hiragino Kaku Gothic ProN','Noto Sans JP','Yu Gothic',sans-serif"
INK, MUTED = "#1f2328", "#59636e"
GREEN = ("#d9efe1", "#2f855a")
BLUE = ("#dbe9fb", "#2b6cb0")
YELLOW = ("#fbf0bf", "#a8770b")
PURPLE = ("#eae1f8", "#6b46c1")
PAL = {
    "done": GREEN,
    "s7": BLUE,
    "s2": YELLOW,
    "s5": PURPLE,
    "core": GREEN,
    "host": BLUE,
    "ext": PURPLE,
    "box": ("#f5f6f7", "#8a9099"),
    "cell": ("#ffffff", "#c3c9d1"),
    "none": ("#ffffff", "#8a9099"),
}
L, R = 30, 770          # outer left and right
IL, IR = 46, 754        # inner left and right
out = []


def tw(s, fs):
    return sum(fs if ord(c) > 0x2E7F else fs * 0.58 for c in s)


def rect(x, y, w, h, kind, rx=8, sw=1.4):
    fill, stroke = PAL[kind]
    dash = ' stroke-dasharray="5 4"' if kind == "none" else ""
    out.append(f'<rect x="{x:.1f}" y="{y:.1f}" width="{w:.1f}" height="{h:.1f}" rx="{rx}" '
               f'fill="{fill}" stroke="{stroke}" stroke-width="{sw}"{dash}/>')


def text(x, y, s, fs=13, anchor="start", weight="normal", fill=INK):
    out.append(f'<text x="{x:.1f}" y="{y:.1f}" font-size="{fs}" text-anchor="{anchor}" '
               f'font-weight="{weight}" fill="{fill}">{html.escape(s)}</text>')


def labelled(x, y, w, h, s, kind, fs=12.5, weight="normal"):
    rect(x, y, w, h, kind)
    text(x + w / 2, y + h / 2 + fs * 0.36, s, fs, "middle", weight)


def chip(x, y, s, kind, fs=12.5, h=26, pad=10):
    w = tw(s, fs) + 2 * pad
    labelled(x, y, w, h, s, kind, fs)
    return w


def chips(x, y, items, gap=8, **kw):
    for s, kind in items:
        x += chip(x, y, s, kind, **kw) + gap
    return x - gap


def arrow(x1, y1, x2, y2, both=False, dash=False):
    extra = ' marker-start="url(#tail)"' if both else ""
    extra += ' stroke-dasharray="5 4"' if dash else ""
    out.append(f'<line x1="{x1:.1f}" y1="{y1:.1f}" x2="{x2:.1f}" y2="{y2:.1f}" stroke="{MUTED}" '
               f'stroke-width="1.6" marker-end="url(#head)"{extra}/>')


def llm_badge(x, y):
    """Marks a part that calls an LLM. (x, y) is the top-left corner; 34 x 16."""
    out.append(f'<rect x="{x:.1f}" y="{y:.1f}" width="34" height="16" rx="8" fill="{INK}"/>')
    text(x + 17, y + 11.6, "LLM", 10, "middle", "bold", "#ffffff")


def llm_corner(right, top):
    """Puts the badge on the top-right corner of a box."""
    llm_badge(right - 40, top - 11)


def write(path, height):
    head = (f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {W} {height}" width="{W}" height="{height}" '
            f'font-family="{FONT}">\n'
            '<defs>'
            f'<marker id="head" viewBox="0 0 10 10" refX="9" refY="5" markerWidth="7" markerHeight="7" orient="auto">'
            f'<path d="M0,0 L10,5 L0,10 z" fill="{MUTED}"/></marker>'
            f'<marker id="tail" viewBox="0 0 10 10" refX="1" refY="5" markerWidth="7" markerHeight="7" orient="auto">'
            f'<path d="M10,0 L0,5 L10,10 z" fill="{MUTED}"/></marker>'
            '</defs>\n'
            f'<rect x="0" y="0" width="{W}" height="{height}" fill="#ffffff"/>\n')
    open(path, "w", encoding="utf-8").write(head + "\n".join(out) + "\n</svg>\n")
    print("ok", W, height, len(out), "要素")
