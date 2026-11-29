#!/usr/bin/env python3
"""Generate every Remote.rs app icon from one geometry definition.

The icon is a luminous light sky-blue squircle with two screens: a frosted
"host" display behind and a solid white "viewer" display in front, carrying
stream chevrons. All platform assets are derived from the same primitives:

  packaging/icons/remoters.svg            scalable master (full-bleed)
  packaging/icons/remoters-macos.svg      macOS Big Sur grid (824/1024 body + shadow)
  packaging/icons/remoters.icns           macOS bundle icon (iconutil, 16-1024 @1x/@2x)
  packaging/icons/remoters.ico            Windows icon (16-256, PNG-compressed)
  packaging/icons/remoters-1024.png       master raster
  packaging/icons/hicolor/<s>x<s>/apps/remoters.png, hicolor/scalable/apps/remoters.svg
  web/public/icon.svg                     PWA / favicon (copied to web/dist on build)
  android/app/src/main/res/...            adaptive icon (+ monochrome) and raster fallbacks

Rasterization uses packaging/icons/render (resvg, builds with `cargo --offline`).
Small sizes (<= 32 px) use a simplified, pixel-aligned "small" drawing.

Usage: python3 scripts/generate-icons.py [--preview OUT.png]
"""

from __future__ import annotations

import argparse
import os
import shutil
import struct
import subprocess
import sys
import tempfile
import zlib
from dataclasses import dataclass
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
ICONS = ROOT / "packaging" / "icons"
ANDROID_RES = ROOT / "android" / "app" / "src" / "main" / "res"

# ---------------------------------------------------------------- palette
BG_STOPS = [(0.0, "#8ADAFE", 1.0), (0.5, "#45BCF8", 1.0), (1.0, "#2290F1", 1.0)]
GLOW_STOPS = [(0.0, "#FFFFFF", 0.42), (1.0, "#FFFFFF", 0.0)]
SCREEN_STOPS = [(0.0, "#F2FBFF", 1.0), (1.0, "#BCE6FE", 1.0)]
CHEVRON_STOPS = [(0.0, "#3FBDF9", 1.0), (1.0, "#1A7EEB", 1.0)]
SHADOW_COLOR = "#0A4C99"
WHITE = "#FFFFFF"


# ---------------------------------------------------------------- geometry
@dataclass(frozen=True)
class Box:
    """Maps the 1024-unit design space onto a target square."""

    x: float
    y: float
    size: float

    @property
    def s(self) -> float:
        return self.size / 1024.0

    def p(self, x: float, y: float) -> tuple[float, float]:
        return self.x + x * self.s, self.y + y * self.s

    def v(self, value: float) -> float:
        return value * self.s


def fmt(value: float) -> str:
    text = f"{value:.2f}".rstrip("0").rstrip(".")
    return "0" if text in ("-0", "") else text


def rrect(box: Box, x, y, w, h, r, ccw=False) -> str:
    (x0, y0), (x1, y1) = box.p(x, y), box.p(x + w, y + h)
    r = box.v(r)
    f = fmt
    if not ccw:
        return (
            f"M{f(x0 + r)},{f(y0)}H{f(x1 - r)}A{f(r)},{f(r)} 0 0 1 {f(x1)},{f(y0 + r)}"
            f"V{f(y1 - r)}A{f(r)},{f(r)} 0 0 1 {f(x1 - r)},{f(y1)}"
            f"H{f(x0 + r)}A{f(r)},{f(r)} 0 0 1 {f(x0)},{f(y1 - r)}"
            f"V{f(y0 + r)}A{f(r)},{f(r)} 0 0 1 {f(x0 + r)},{f(y0)}Z"
        )
    return (
        f"M{f(x0 + r)},{f(y0)}A{f(r)},{f(r)} 0 0 0 {f(x0)},{f(y0 + r)}"
        f"V{f(y1 - r)}A{f(r)},{f(r)} 0 0 0 {f(x0 + r)},{f(y1)}"
        f"H{f(x1 - r)}A{f(r)},{f(r)} 0 0 0 {f(x1)},{f(y1 - r)}"
        f"V{f(y0 + r)}A{f(r)},{f(r)} 0 0 0 {f(x1 - r)},{f(y0)}Z"
    )


def polyline(box: Box, points) -> str:
    out = []
    for i, (x, y) in enumerate(points):
        px, py = box.p(x, y)
        out.append(f"{'M' if i == 0 else 'L'}{fmt(px)},{fmt(py)}")
    return "".join(out)


def squircle(box: Box, n: float = 5.0, steps: int = 240) -> str:
    """Superellipse |x|^n + |y|^n = 1 filling the box (macOS-style continuous corners)."""
    import math

    pts = []
    for i in range(steps):
        t = 2 * math.pi * i / steps
        c, s = math.cos(t), math.sin(t)
        x = math.copysign(abs(c) ** (2 / n), c)
        y = math.copysign(abs(s) ** (2 / n), s)
        pts.append((512 + 512 * x, 512 + 512 * y))
    return polyline(box, pts) + "Z"


def circle(box: Box) -> str:
    (cx, cy), r = box.p(512, 512), box.v(512)
    return (
        f"M{fmt(cx - r)},{fmt(cy)}A{fmt(r)},{fmt(r)} 0 1 1 {fmt(cx + r)},{fmt(cy)}"
        f"A{fmt(r)},{fmt(r)} 0 1 1 {fmt(cx - r)},{fmt(cy)}Z"
    )


@dataclass(frozen=True)
class Layout:
    back: tuple  # x, y, w, h, radius, bezel
    front: tuple
    neck: tuple | None  # x, y, w, h
    base: tuple | None  # x, y, w, h, radius
    chevrons: tuple  # tuple of (points, opacity)
    chevron_width: float
    inner_radius: float


FULL = Layout(
    back=(168, 216, 472, 324, 46, 24),
    front=(352, 372, 504, 340, 48, 28),
    neck=(576, 700, 56, 76),
    base=(472, 768, 264, 38, 19),
    chevrons=(
        (((530, 476), (596, 542), (530, 608)), 0.5),
        (((614, 476), (680, 542), (614, 608)), 1.0),
    ),
    chevron_width=42,
    inner_radius=22,
)

# Pixel-aligned at 16 px (64 units) and 32 px (32 units).
SMALL = Layout(
    back=(128, 160, 512, 352, 64, 64),
    front=(384, 384, 512, 352, 64, 64),
    neck=(608, 720, 64, 80),
    base=(480, 800, 320, 64, 32),
    chevrons=((((608, 480), (672, 560), (608, 640)), 1.0),),
    chevron_width=64,
    inner_radius=12,
)


def layout_for(px: int) -> Layout:
    return SMALL if px <= 32 else FULL


# ---------------------------------------------------------------- SVG output
class Svg:
    def __init__(self, prefix: str):
        self.prefix = prefix
        self.defs: list[str] = []
        self.body: list[str] = []
        self.count = 0

    def uid(self, name: str) -> str:
        self.count += 1
        return f"{self.prefix}{name}{self.count}"

    def linear(self, x1, y1, x2, y2, stops) -> str:
        gid = self.uid("g")
        stop_xml = "".join(
            f'<stop offset="{fmt(o)}" stop-color="{c}"'
            + (f' stop-opacity="{fmt(a)}"' if a < 1 else "")
            + "/>"
            for o, c, a in stops
        )
        self.defs.append(
            f'<linearGradient id="{gid}" gradientUnits="userSpaceOnUse" x1="{fmt(x1)}" y1="{fmt(y1)}" '
            f'x2="{fmt(x2)}" y2="{fmt(y2)}">{stop_xml}</linearGradient>'
        )
        return f"url(#{gid})"

    def radial(self, cx, cy, r, stops) -> str:
        gid = self.uid("r")
        stop_xml = "".join(
            f'<stop offset="{fmt(o)}" stop-color="{c}" stop-opacity="{fmt(a)}"/>' for o, c, a in stops
        )
        self.defs.append(
            f'<radialGradient id="{gid}" gradientUnits="userSpaceOnUse" cx="{fmt(cx)}" cy="{fmt(cy)}" '
            f'r="{fmt(r)}">{stop_xml}</radialGradient>'
        )
        return f"url(#{gid})"

    def shadow(self, dy, blur, color, opacity) -> str:
        fid = self.uid("f")
        self.defs.append(
            f'<filter id="{fid}" x="-30%" y="-30%" width="160%" height="170%">'
            f'<feDropShadow dx="0" dy="{fmt(dy)}" stdDeviation="{fmt(blur)}" flood-color="{color}" '
            f'flood-opacity="{fmt(opacity)}"/></filter>'
        )
        return f"url(#{fid})"

    def clip(self, d: str) -> str:
        cid = self.uid("c")
        self.defs.append(f'<clipPath id="{cid}"><path d="{d}"/></clipPath>')
        return f"url(#{cid})"

    def path(self, d, fill=None, opacity=1.0, stroke=None, width=0.0, extra="") -> None:
        attrs = [f'd="{d}"', f'fill="{fill or "none"}"']
        if opacity < 1:
            attrs.append(f'opacity="{fmt(opacity)}"')
        if stroke:
            attrs.append(
                f'stroke="{stroke}" stroke-width="{fmt(width)}" stroke-linecap="round" stroke-linejoin="round"'
            )
        if extra:
            attrs.append(extra)
        self.body.append(f"<path {' '.join(attrs)}/>")

    def inner(self) -> str:
        return f"<defs>{''.join(self.defs)}</defs>{''.join(self.body)}"


def draw_background(svg: Svg, box: Box, shape: str, px: int, mac_shadow: bool) -> str:
    d = {"squircle": squircle, "circle": circle}[shape](box)
    if mac_shadow:
        svg.path(d, fill="#000000", extra=f'filter="{svg.shadow(box.v(14), box.v(14), "#000000", 0.30)}"')
    (x0, y0), (x1, y1) = box.p(0, 0), box.p(1024, 1024)
    svg.path(d, fill=svg.linear(x0, y0, x1, y1, BG_STOPS))
    gx, gy = box.p(300, 60)
    svg.path(d, fill=svg.radial(gx, gy, box.v(860), GLOW_STOPS))
    if px > 32:
        # Crisp top specular rim, fading out by mid-height (inner half of a clipped stroke).
        rim = svg.linear(x0, y0, x0, y0 + box.v(420), [(0, WHITE, 0.75), (1, WHITE, 0.0)])
        svg.path(d, stroke=rim, width=box.v(14), extra=f'clip-path="{svg.clip(d)}"')
    return d


def draw_screens(svg: Svg, box: Box, lay: Layout, px: int) -> None:
    bx, by, bw, bh, br, bb = lay.back
    # Host screen: frosted glass panel with a crisp white bezel.
    svg.path(rrect(box, bx + bb, by + bb, bw - 2 * bb, bh - 2 * bb, lay.inner_radius), fill=WHITE, opacity=0.34)
    svg.path(
        rrect(box, bx, by, bw, bh, br)
        + rrect(box, bx + bb, by + bb, bw - 2 * bb, bh - 2 * bb, lay.inner_radius, ccw=True),
        fill=WHITE,
        opacity=0.96,
    )

    fx, fy, fw, fh, fr, fb = lay.front
    solid = [rrect(box, fx, fy, fw, fh, fr)]
    if lay.neck:
        nx, ny, nw, nh = lay.neck
        solid.append(rrect(box, nx, ny, nw, nh, 0.01))
    if lay.base:
        ax, ay, aw, ah, ar = lay.base
        solid.append(rrect(box, ax, ay, aw, ah, ar))
    extra = ""
    if px > 32:
        extra = f'filter="{svg.shadow(box.v(18), box.v(22), SHADOW_COLOR, 0.32)}"'
    svg.path("".join(solid), fill=WHITE, extra=extra)

    ix, iy, iw, ih = fx + fb, fy + fb, fw - 2 * fb, fh - 2 * fb
    (sx0, sy0), (sx1, sy1) = box.p(ix, iy), box.p(ix + iw, iy + ih)
    svg.path(rrect(box, ix, iy, iw, ih, lay.inner_radius), fill=svg.linear(sx0, sy0, sx1, sy1, SCREEN_STOPS))

    (cx0, _), (cx1, _) = box.p(ix + iw * 0.25, 0), box.p(ix + iw * 0.8, 0)
    chev = svg.linear(cx0, 0, cx1, 0, CHEVRON_STOPS)
    for points, opacity in lay.chevrons:
        svg.path(polyline(box, points), stroke=chev, width=box.v(lay.chevron_width), opacity=opacity)


def icon_inner(prefix: str, px: int, shape="squircle", body: Box = Box(0, 0, 1024),
               content: Box | None = None, mac_shadow=False) -> str:
    svg = Svg(prefix)
    draw_background(svg, body, shape, px, mac_shadow)
    draw_screens(svg, content or body, layout_for(px), px)
    return svg.inner()


MAC_BODY = Box(100, 100, 824)


def icon_svg(px: int, variant: str) -> str:
    if variant == "full":
        inner = icon_inner("i", px)
    elif variant == "macos":
        inner = icon_inner("i", px, body=MAC_BODY, mac_shadow=True)
    elif variant == "legacy":  # Android pre-adaptive square launcher
        inner = icon_inner("i", px, body=Box(64, 64, 896))
    elif variant == "round":  # Android pre-adaptive round launcher
        inner = icon_inner("i", px, shape="circle", body=Box(40, 40, 944), content=Box(112, 112, 800))
    else:
        raise ValueError(variant)
    return (
        '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1024 1024" width="1024" height="1024">'
        f"{inner}</svg>\n"
    )


# ---------------------------------------------------------------- Android vectors
# Adaptive layers are 108dp; the 66dp safe zone keeps the dual screens clear of any launcher mask.
ADAPTIVE = Box(21, 21, 66)
AAPT = 'xmlns:aapt="http://schemas.android.com/aapt"'


def argb(color: str, alpha: float) -> str:
    return f"#{round(alpha * 255):02X}{color[1:]}"


def a_gradient(attr: str, kind: str, coords: dict, stops) -> str:
    coord_xml = " ".join(f'android:{k}="{fmt(v)}"' for k, v in coords.items())
    items = "".join(f'<item android:offset="{fmt(o)}" android:color="{argb(c, a)}"/>' for o, c, a in stops)
    return (
        f'<aapt:attr name="android:{attr}"><gradient android:type="{kind}" {coord_xml}>'
        f"{items}</gradient></aapt:attr>"
    )


def a_path(d: str, fill: str | None = None, alpha=1.0, gradient: str = "", stroke: str | None = None,
           width=0.0) -> str:
    attrs = [f'android:pathData="{d}"']
    if fill:
        attrs.append(f'android:fillColor="{fill}"')
    if alpha < 1:
        attrs.append(f'android:{"strokeAlpha" if stroke else "fillAlpha"}="{fmt(alpha)}"')
    if stroke:
        attrs += [
            f'android:strokeColor="{stroke}"',
            f'android:strokeWidth="{fmt(width)}"',
            'android:strokeLineCap="round"',
            'android:strokeLineJoin="round"',
        ]
    inner = f">{gradient}</path>" if gradient else "/>"
    return f"<path {' '.join(attrs)}{inner}"


def vector(body: str, aapt: bool = False) -> str:
    ns = f" {AAPT}" if aapt else ""
    return (
        '<?xml version="1.0" encoding="utf-8"?>\n'
        "<!-- Generated by scripts/generate-icons.py; do not edit by hand. -->\n"
        f'<vector xmlns:android="http://schemas.android.com/apk/res/android"{ns}\n'
        '    android:width="108dp" android:height="108dp"\n'
        '    android:viewportWidth="108" android:viewportHeight="108">\n'
        + "".join(f"    {line}\n" for line in body)
        + "</vector>\n"
    )


def android_background() -> str:
    full = "M0,0H108V108H0Z"
    return vector(
        [
            a_path(full, gradient=a_gradient("fillColor", "linear",
                                             {"startX": 18, "startY": 18, "endX": 90, "endY": 90}, BG_STOPS)),
            a_path(full, gradient=a_gradient("fillColor", "radial",
                                             {"centerX": 39, "centerY": 22, "gradientRadius": 64}, GLOW_STOPS)),
        ],
        aapt=True,
    )


def android_foreground() -> str:
    box, lay = ADAPTIVE, FULL
    bx, by, bw, bh, br, bb = lay.back
    fx, fy, fw, fh, fr, fb = lay.front
    nx, ny, nw, nh = lay.neck
    ax, ay, aw, ah, ar = lay.base
    ix, iy, iw, ih = fx + fb, fy + fb, fw - 2 * fb, fh - 2 * fb
    lines = [
        a_path(rrect(box, bx + bb, by + bb, bw - 2 * bb, bh - 2 * bb, lay.inner_radius), WHITE, 0.34),
        a_path(rrect(box, bx, by, bw, bh, br)
               + rrect(box, bx + bb, by + bb, bw - 2 * bb, bh - 2 * bb, lay.inner_radius, ccw=True), WHITE, 0.96),
    ]
    # Soft shadow approximation (vectors have no blur): stacked translucent offsets.
    for grow, alpha in ((22, 0.05), (14, 0.06), (7, 0.08)):
        lines.append(a_path(rrect(box, fx - grow, fy - grow + 18, fw + 2 * grow, fh + 2 * grow, fr + grow),
                            SHADOW_COLOR, alpha))
    lines.append(a_path(rrect(box, fx, fy, fw, fh, fr) + rrect(box, nx, ny, nw, nh, 0.01)
                        + rrect(box, ax, ay, aw, ah, ar), WHITE))
    (sx0, sy0), (sx1, sy1) = box.p(ix, iy), box.p(ix + iw, iy + ih)
    lines.append(a_path(rrect(box, ix, iy, iw, ih, lay.inner_radius), gradient=a_gradient(
        "fillColor", "linear", {"startX": sx0, "startY": sy0, "endX": sx1, "endY": sy1}, SCREEN_STOPS)))
    (cx0, _), (cx1, _) = box.p(ix + iw * 0.25, 0), box.p(ix + iw * 0.8, 0)
    for points, opacity in lay.chevrons:
        lines.append(
            f'<path android:pathData="{polyline(box, points)}" android:strokeWidth="{fmt(box.v(lay.chevron_width))}" '
            f'android:strokeLineCap="round" android:strokeLineJoin="round"'
            + (f' android:strokeAlpha="{fmt(opacity)}"' if opacity < 1 else "")
            + ">"
            + a_gradient("strokeColor", "linear", {"startX": cx0, "startY": 0, "endX": cx1, "endY": 0},
                         CHEVRON_STOPS)
            + "</path>"
        )
    return vector(lines, aapt=True)


def mono_paths(box: Box, lay: Layout) -> tuple[str, str, str]:
    """Return `(clip_hole, back_frame, front_frame)` paths for monochrome silhouette."""
    bx, by, bw, bh, br, bb = lay.back
    fx, fy, fw, fh, fr, fb = lay.front
    nx, ny, nw, nh = lay.neck
    ax, ay, aw, ah, ar = lay.base
    gap = 26  # keep a clean gap between the host bezel and the viewer screen
    hole = "M0,0H108V108H0Z" + rrect(box, fx - gap, fy - gap, fw + 2 * gap, fh + 2 * gap, fr + gap, ccw=True)
    back = rrect(box, bx, by, bw, bh, br) + rrect(
        box, bx + bb, by + bb, bw - 2 * bb, bh - 2 * bb, lay.inner_radius, ccw=True
    )
    front = (
        rrect(box, fx, fy, fw, fh, fr)
        + rrect(box, fx + fb, fy + fb, fw - 2 * fb, fh - 2 * fb, lay.inner_radius, ccw=True)
        + rrect(box, nx, ny + 12, nw, nh - 12, 0.01)
        + rrect(box, ax, ay, aw, ah, ar)
    )
    return hole, back, front


def android_monochrome() -> str:
    """Single-colour silhouette for Android 13+ themed icons (alpha is what matters)."""
    box, lay = ADAPTIVE, FULL
    hole, back, front = mono_paths(box, lay)
    lines = [
        '<group>',
        f'    <clip-path android:pathData="{hole}"/>',
        "    " + a_path(back, WHITE),
        "</group>",
        a_path(front, WHITE),
    ]
    for points, opacity in lay.chevrons:
        lines.append(a_path(polyline(box, points), stroke=WHITE, width=box.v(lay.chevron_width), alpha=opacity))
    return vector(lines)


ADAPTIVE_XML = """<?xml version="1.0" encoding="utf-8"?>
<!-- Generated by scripts/generate-icons.py; do not edit by hand. -->
<adaptive-icon xmlns:android="http://schemas.android.com/apk/res/android">
    <background android:drawable="@drawable/ic_launcher_background" />
    <foreground android:drawable="@drawable/ic_launcher_foreground" />
    <monochrome android:drawable="@drawable/ic_launcher_monochrome" />
</adaptive-icon>
"""

ANDROID_DENSITIES = {"mdpi": 48, "hdpi": 72, "xhdpi": 96, "xxhdpi": 144, "xxxhdpi": 192}


# ---------------------------------------------------------------- rasterizing
def renderer() -> list[str]:
    for env in ("REMOTERS_ICON_RENDER",):
        if os.environ.get(env):
            return [os.environ[env]]
    target = ROOT / "target" / "icon-render"
    exe = target / "release" / ("remoters-icon-render" + (".exe" if os.name == "nt" else ""))
    subprocess.run(
        ["cargo", "build", "--release", "--offline", "--quiet", "--manifest-path",
         str(ICONS / "render" / "Cargo.toml")],
        check=True,
        env={**os.environ, "CARGO_TARGET_DIR": str(target)},
    )
    return [str(exe)]


class Rasterizer:
    def __init__(self, tmp: Path):
        self.cmd = renderer()
        self.tmp = tmp
        self.n = 0

    def png(self, svg: str, size: str | int, out: Path) -> Path:
        self.n += 1
        src = self.tmp / f"r{self.n}.svg"
        src.write_text(svg)
        out.parent.mkdir(parents=True, exist_ok=True)
        subprocess.run(self.cmd + [str(src), str(out), str(size)], check=True)
        return out


def write_ico(pngs: list[tuple[int, bytes]], out: Path) -> None:
    header = struct.pack("<HHH", 0, 1, len(pngs))
    offset = 6 + 16 * len(pngs)
    entries, blobs = b"", b""
    for size, data in pngs:
        dim = 0 if size >= 256 else size
        entries += struct.pack("<BBBBHHII", dim, dim, 0, 0, 1, 32, len(data), offset)
        offset += len(data)
        blobs += data
    out.write_bytes(header + entries + blobs)


def decode_png(data: bytes):
    """Minimal decoder for the 8-bit RGBA PNGs our renderer writes."""
    assert data[:8] == b"\x89PNG\r\n\x1a\n"
    pos, idat, width, height = 8, b"", 0, 0
    while pos < len(data):
        length, kind = struct.unpack(">I4s", data[pos:pos + 8])
        chunk = data[pos + 8:pos + 8 + length]
        if kind == b"IHDR":
            width, height, depth, ctype = struct.unpack(">IIBB", chunk[:10])
            assert depth == 8 and ctype == 6, "expected RGBA8"
        elif kind == b"IDAT":
            idat += chunk
        pos += 12 + length
    raw, stride, bpp = zlib.decompress(idat), width * 4, 4
    rows, prev, i = [], bytearray(stride), 0
    for _ in range(height):
        ftype, line = raw[i], bytearray(raw[i + 1:i + 1 + stride])
        i += 1 + stride
        for x in range(stride):
            a = line[x - bpp] if x >= bpp else 0
            b = prev[x]
            c = prev[x - bpp] if x >= bpp else 0
            if ftype == 1:
                line[x] = (line[x] + a) & 255
            elif ftype == 2:
                line[x] = (line[x] + b) & 255
            elif ftype == 3:
                line[x] = (line[x] + (a + b) // 2) & 255
            elif ftype == 4:
                p = a + b - c
                pa, pb, pc = abs(p - a), abs(p - b), abs(p - c)
                line[x] = (line[x] + (a if pa <= pb and pa <= pc else b if pb <= pc else c)) & 255
        rows.append(bytes(line))
        prev = line
    return width, height, rows


# ---------------------------------------------------------------- preview sheet
def pixels_svg(png: Path, x: int, y: int, zoom: int = 1) -> str:
    w, h, rows = decode_png(png.read_bytes())
    out = [f'<g shape-rendering="crispEdges" transform="translate({x},{y}) scale({zoom})">']
    for j, row in enumerate(rows):
        for i in range(w):
            r, g, b, a = row[4 * i:4 * i + 4]
            if a:
                op = "" if a == 255 else f' fill-opacity="{a / 255:.3f}"'
                out.append(f'<rect x="{i}" y="{j}" width="1" height="1" fill="#{r:02x}{g:02x}{b:02x}"{op}/>')
    out.append("</g>")
    return "".join(out)


def nested(inner: str, x, y, size, view="0 0 1024 1024") -> str:
    return f'<svg x="{x}" y="{y}" width="{size}" height="{size}" viewBox="{view}">{inner}</svg>'


def adaptive_preview(prefix: str, x, y, size, mask: str, mono=False) -> str:
    """Render the Android adaptive layers (same geometry as the XML vectors) under a launcher mask."""
    svg = Svg(prefix)
    full = "M0,0H108V108H0Z"
    if mono:
        svg.path(full, fill="#1F3550")
    else:
        svg.path(full, fill=svg.linear(18, 18, 90, 90, BG_STOPS))
        svg.path(full, fill=svg.radial(39, 22, 64, GLOW_STOPS))
    if mono:
        box, lay = ADAPTIVE, FULL
        hole, back, front = mono_paths(box, lay)
        tint = "#A8D6FF"
        svg.path(back, fill=tint, extra=f'clip-path="{svg.clip(hole)}"')
        svg.path(front, fill=tint)
        for points, opacity in lay.chevrons:
            svg.path(polyline(box, points), stroke=tint, width=box.v(lay.chevron_width), opacity=opacity)
    else:
        draw_screens(svg, ADAPTIVE, FULL, 512)
    masks = {
        "circle": "M18,54A36,36 0 1 1 90,54A36,36 0 1 1 18,54Z",
        "squircle": squircle(Box(18, 18, 72)),
        "rounded": rrect(Box(18, 18, 72), 0, 0, 1024, 1024, 180),
        "teardrop": "M54,18A36,36 0 0 1 90,54V82A8,8 0 0 1 82,90H54A36,36 0 0 1 54,18Z",
    }
    clip = svg.clip(masks[mask])
    return nested(f'<defs>{"".join(svg.defs)}</defs><g clip-path="{clip}">{"".join(svg.body)}</g>',
                  x, y, size, view="18 18 72 72")


def text(x, y, value, size=15, color="#4B5563", weight=500, anchor="start") -> str:
    return (
        f'<text x="{x}" y="{y}" font-family="Helvetica Neue, Helvetica, Arial, sans-serif" font-size="{size}" '
        f'font-weight="{weight}" fill="{color}" text-anchor="{anchor}">{value}</text>'
    )


def preview_sheet(raster: Rasterizer, files: dict[str, Path], out: Path) -> None:
    W, H = 1720, 1120
    parts = [f'<svg xmlns="http://www.w3.org/2000/svg" width="{W}" height="{H}" viewBox="0 0 {W} {H}">',
             f'<rect width="{W}" height="{H}" fill="#F4F6F9"/>',
             text(48, 58, "Remote.rs app icon — light sky-blue dual-screen streaming", 28, "#0F172A", 700),
             text(48, 86, "Every asset below is rendered by scripts/generate-icons.py from one geometry "
                          "source. Small tiles are the exact shipped pixels.", 15, "#64748B")]
    # Hero
    parts.append('<rect x="48" y="112" width="600" height="600" rx="28" fill="#FFFFFF" stroke="#E2E8F0"/>')
    parts.append(nested(icon_inner("h", 1024, body=MAC_BODY, mac_shadow=True), 92, 156, 512))
    parts.append(text(348, 740, "macOS .icns master · 512 pt", 15, "#475569", 600, "middle"))

    def strip(y, label, bg, fg, dark):
        res = [f'<rect x="688" y="{y}" width="984" height="268" rx="24" fill="{bg}"/>',
               text(716, y + 38, label, 17, fg, 700)]
        dock_bg = "#FFFFFF" if not dark else "#2B2B2E"
        res.append(f'<rect x="716" y="{y + 62}" width="430" height="150" rx="30" fill="{dock_bg}" '
                   f'fill-opacity="{0.72 if not dark else 0.9}" stroke="{"#D7DCE3" if not dark else "#3A3A3F"}"/>')
        res.append(nested(icon_inner(f"d{y}", 1024, body=MAC_BODY, mac_shadow=True), 736, y + 73, 128))
        res.append(pixels_svg(files["mac64"], 888, y + 105))
        res.append(pixels_svg(files["mac32"], 980, y + 121))
        res.append(pixels_svg(files["mac16"], 1040, y + 129))
        res.append(text(800, y + 238, "128", 13, fg, 500, "middle"))
        res.append(text(920, y + 238, "64", 13, fg, 500, "middle"))
        res.append(text(996, y + 238, "32", 13, fg, 500, "middle"))
        res.append(text(1048, y + 238, "16", 13, fg, 500, "middle"))
        res.append(text(1100, y + 238, "macOS Dock", 13, fg, 600, "middle"))
        bar = "#F3F3F3" if not dark else "#202020"
        res.append(f'<rect x="1176" y="{y + 62}" width="468" height="150" rx="16" fill="{bar}" '
                   f'stroke="{"#D7DCE3" if not dark else "#333"}"/>')
        xs = [(1196, "win48", 48), (1272, "win32", 32), (1332, "win24", 24), (1384, "win16", 16)]
        for x, key, s in xs:
            res.append(pixels_svg(files[key], x, y + 113 - s // 2 + 8))
            res.append(text(x + s // 2, y + 238, str(s), 13, fg, 500, "middle"))
        res.append(pixels_svg(files["lin64"], 1440, y + 89))
        res.append(text(1472, y + 238, "64", 13, fg, 500, "middle"))
        res.append(pixels_svg(files["web32"], 1540, y + 105))
        res.append(text(1556, y + 238, "PWA 32", 13, fg, 500, "middle"))
        res.append(text(1410, y + 196, "Windows .ico · Linux hicolor · Web", 13, fg, 600, "middle"))
        return res

    parts += strip(112, "Light mode", "#E9EEF4", "#334155", False)
    parts += strip(444, "Dark mode", "#111214", "#CBD5E1", True)

    # Android row
    y = 760
    parts.append(f'<rect x="48" y="{y}" width="1624" height="320" rx="24" fill="#FFFFFF" stroke="#E2E8F0"/>')
    parts.append(text(76, y + 40, "Android adaptive icon (background + foreground vectors) · themed · legacy",
                      17, "#334155", 700))
    for i, mask in enumerate(["circle", "squircle", "rounded", "teardrop"]):
        x = 84 + i * 210
        parts.append(adaptive_preview(f"a{i}", x, y + 74, 168, mask))
        parts.append(text(x + 84, y + 278, mask, 14, "#475569", 500, "middle"))
    parts.append(f'<rect x="926" y="{y + 64}" width="380" height="196" rx="20" fill="#0F1C2E"/>')
    parts.append(adaptive_preview("m1", 950, y + 86, 152, "circle", mono=True))
    parts.append(adaptive_preview("m2", 1128, y + 86, 152, "squircle", mono=True))
    parts.append(text(1116, y + 278, "Android 13+ themed (monochrome)", 14, "#475569", 500, "middle"))
    parts.append(pixels_svg(files["legacy192"], 1326, y + 66))
    parts.append(text(1422, y + 278, "legacy 192", 14, "#475569", 500, "middle"))
    parts.append(pixels_svg(files["round144"], 1518, y + 90, 1))
    parts.append(text(1590, y + 278, "round 144", 14, "#475569", 500, "middle"))
    parts.append("</svg>")
    raster.png("".join(parts), f"{W}x{H}", out)


# ---------------------------------------------------------------- main
def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--preview", type=Path, help="also write a review sheet PNG here")
    args = parser.parse_args()

    with tempfile.TemporaryDirectory() as tmp_name:
        tmp = Path(tmp_name)
        raster = Rasterizer(tmp)
        files: dict[str, Path] = {}

        # Scalable sources.
        master = icon_svg(1024, "full")
        (ICONS / "remoters.svg").write_text(master)
        (ICONS / "remoters-macos.svg").write_text(icon_svg(1024, "macos"))
        scalable = ICONS / "hicolor" / "scalable" / "apps"
        scalable.mkdir(parents=True, exist_ok=True)
        (scalable / "remoters.svg").write_text(master)
        (ROOT / "web" / "public" / "icon.svg").write_text(master)
        if (ROOT / "web" / "dist").is_dir():
            (ROOT / "web" / "dist" / "icon.svg").write_text(master)

        # Linux hicolor + master raster.
        for s in (16, 24, 32, 48, 64, 128, 256, 512):
            files[f"lin{s}"] = raster.png(icon_svg(s, "full"), s,
                                          ICONS / "hicolor" / f"{s}x{s}" / "apps" / "remoters.png")
        raster.png(master, 1024, ICONS / "remoters-1024.png")

        # Windows .ico.
        ico = []
        for s in (16, 24, 32, 48, 64, 128, 256):
            p = raster.png(icon_svg(s, "full"), s, tmp / f"win{s}.png")
            files[f"win{s}"] = p
            ico.append((s, p.read_bytes()))
        write_ico(ico, ICONS / "remoters.ico")

        # macOS .icns.
        iconset = tmp / "remoters.iconset"
        iconset.mkdir()
        for pt in (16, 32, 128, 256, 512):
            for scale in (1, 2):
                px = pt * scale
                name = f"icon_{pt}x{pt}{'@2x' if scale == 2 else ''}.png"
                raster.png(icon_svg(px, "macos"), px, iconset / name)
        for s in (16, 32, 64):
            files[f"mac{s}"] = raster.png(icon_svg(s, "macos"), s, tmp / f"mac{s}.png")
        if shutil.which("iconutil"):
            subprocess.run(["iconutil", "-c", "icns", str(iconset), "-o", str(ICONS / "remoters.icns")],
                           check=True)
        else:
            print("warning: iconutil not found (macOS only); remoters.icns left unchanged", file=sys.stderr)

        # Web previews.
        files["web32"] = raster.png(master, 32, tmp / "web32.png")

        # Android.
        drawable = ANDROID_RES / "drawable"
        drawable.mkdir(parents=True, exist_ok=True)
        (drawable / "ic_launcher_background.xml").write_text(android_background())
        (drawable / "ic_launcher_foreground.xml").write_text(android_foreground())
        (drawable / "ic_launcher_monochrome.xml").write_text(android_monochrome())
        anydpi = ANDROID_RES / "mipmap-anydpi-v26"
        anydpi.mkdir(parents=True, exist_ok=True)
        for name in ("ic_launcher.xml", "ic_launcher_round.xml"):
            (anydpi / name).write_text(ADAPTIVE_XML)
        for density, s in ANDROID_DENSITIES.items():
            d = ANDROID_RES / f"mipmap-{density}"
            files[f"legacy{s}"] = raster.png(icon_svg(s, "legacy"), s, d / "ic_launcher.png")
            files[f"round{s}"] = raster.png(icon_svg(s, "round"), s, d / "ic_launcher_round.png")

        if args.preview:
            preview_sheet(raster, files, args.preview)
            print(f"preview: {args.preview}")
    print("icons generated")


if __name__ == "__main__":
    main()
