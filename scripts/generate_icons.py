#!/usr/bin/env python3
"""
Generate all IterLit brand icons (SVG, PNGs, ICO) for:
  - Desktop app (`assets/logo.svg`, `assets/icon.png`, `assets/icon.ico`)
  - Microsoft Word Add-in (`word_addin/assets/icon-{16,32,64,80,128,300}.png`)
  - Browser Extension (`browser_extension/icons/icon{16,48,128}.png`)

Design: "Iterated Page" — a crisp folded-corner document page framed by twin
circular iteration arrows on IterLit's indigo-to-teal squircle backdrop.
"""

from __future__ import annotations

import math
from pathlib import Path
from PIL import Image, ImageDraw

ROOT = Path(__file__).resolve().parent.parent


def lerp(a: float, b: float, t: float) -> float:
    return a + (b - a) * t


def make_gradient_squircle(size: int, radius_frac: float = 0.22) -> Image.Image:
    """Create a smooth indigo -> cobalt -> teal diagonal gradient rounded square."""
    img = Image.new("RGBA", (size, size), (0, 0, 0, 0))
    px = img.load()
    c0 = (79, 70, 229)   # #4F46E5 (Indigo)
    c1 = (37, 99, 235)   # #2563EB (Cobalt)
    c2 = (13, 148, 136)  # #0D9488 (Teal)
    denom = 2.0 * max(1, size - 1)
    for y in range(size):
        for x in range(size):
            t = (x + y) / denom
            if t < 0.5:
                u = t * 2.0
                r = int(lerp(c0[0], c1[0], u))
                g = int(lerp(c0[1], c1[1], u))
                b = int(lerp(c0[2], c1[2], u))
            else:
                u = (t - 0.5) * 2.0
                r = int(lerp(c1[0], c2[0], u))
                g = int(lerp(c1[1], c2[1], u))
                b = int(lerp(c1[2], c2[2], u))
            px[x, y] = (r, g, b, 255)

    mask = Image.new("L", (size, size), 0)
    mdraw = ImageDraw.Draw(mask)
    rad = int(round(size * radius_frac))
    mdraw.rounded_rectangle([0, 0, size - 1, size - 1], radius=rad, fill=255)
    img.putalpha(mask)
    return img


def draw_thick_arc(
    draw: ImageDraw.ImageDraw,
    cx: float,
    cy: float,
    r: float,
    start_deg: float,
    end_deg: float,
    width: float,
    color: tuple[int, int, int, int],
    round_start: bool = True,
    round_end: bool = False,
    steps: int = 128,
) -> None:
    pts_outer = []
    pts_inner = []
    r_out = r + width / 2.0
    r_in = max(0.0, r - width / 2.0)
    for i in range(steps + 1):
        ang = math.radians(lerp(start_deg, end_deg, i / steps))
        ca, sa = math.cos(ang), math.sin(ang)
        pts_outer.append((cx + r_out * ca, cy + r_out * sa))
        pts_inner.append((cx + r_in * ca, cy + r_in * sa))
    draw.polygon(pts_outer + list(reversed(pts_inner)), fill=color)
    cr = width / 2.0
    if round_start:
        ang = math.radians(start_deg)
        ex, ey = cx + r * math.cos(ang), cy + r * math.sin(ang)
        draw.ellipse([ex - cr, ey - cr, ex + cr, ey + cr], fill=color)
    if round_end:
        ang = math.radians(end_deg)
        ex, ey = cx + r * math.cos(ang), cy + r * math.sin(ang)
        draw.ellipse([ex - cr, ey - cr, ex + cr, ey + cr], fill=color)


def draw_curved_arrowhead(
    draw: ImageDraw.ImageDraw,
    cx: float,
    cy: float,
    r: float,
    end_deg: float,
    arc_width: float,
    tip_advance_deg: float,
    wing_span: float,
    color: tuple[int, int, int, int],
) -> None:
    """Draw a sleek geometric arrowhead seamlessly aligned to the clockwise arc end."""
    # Tip lies slightly ahead on the circle (with tiny inward visual balance)
    tip_ang = math.radians(end_deg + tip_advance_deg)
    tip = (cx + r * math.cos(tip_ang), cy + r * math.sin(tip_ang))

    # Base sits slightly behind end_deg so there is zero seam gap
    base_ang = math.radians(end_deg - 4.0)
    bx, by = cx + r * math.cos(base_ang), cy + r * math.sin(base_ang)
    # Radial unit vector at base
    rx, ry = math.cos(base_ang), math.sin(base_ang)
    # Outer and inner wing tips
    p_outer = (bx + rx * (wing_span * 1.05), by + ry * (wing_span * 1.05))
    p_inner = (bx - rx * (wing_span * 0.95), by - ry * (wing_span * 0.95))
    draw.polygon([tip, p_outer, p_inner], fill=color)


def draw_rounded_folded_page(
    draw: ImageDraw.ImageDraw,
    x0: float,
    y0: float,
    x1: float,
    y1: float,
    rad: float,
    fold: float,
    fill: tuple[int, int, int, int],
    fold_fill: tuple[int, int, int, int],
) -> None:
    """Draw a crisp document sheet with truly rounded corners and a folded top-right dog-ear."""
    # Build smooth polygon with circular corner arcs for TL, BL, BR and crisp fold at TR
    pts: list[tuple[float, float]] = []

    def add_arc(acx: float, acy: float, a0: float, a1: float, n: int = 16) -> None:
        for i in range(n + 1):
            ang = lerp(a0, a1, i / n)
            pts.append((acx + rad * math.cos(ang), acy + rad * math.sin(ang)))

    # Top-left corner (180 -> 270 deg)
    add_arc(x0 + rad, y0 + rad, math.pi, 1.5 * math.pi)
    # Top edge to fold start
    pts.append((x1 - fold, y0))
    # Fold diagonal to right edge
    pts.append((x1, y0 + fold))
    # Bottom-right corner (0 -> 90 deg)
    add_arc(x1 - rad, y1 - rad, 0.0, 0.5 * math.pi)
    # Bottom-left corner (90 -> 180 deg)
    add_arc(x0 + rad, y1 - rad, 0.5 * math.pi, math.pi)

    draw.polygon(pts, fill=fill)

    # Folded dog-ear inner flap
    draw.polygon(
        [(x1 - fold, y0), (x1 - fold, y0 + fold), (x1, y0 + fold)],
        fill=fold_fill,
    )


def render_iterlit_icon(size: int = 1024) -> Image.Image:
    """Render the IterLit icon at `size`x`size` pixels."""
    S = float(size)
    img = make_gradient_squircle(size, 0.22)
    draw = ImageDraw.Draw(img, "RGBA")
    cx, cy = S * 0.50, S * 0.50

    # Twin orbiting circular iteration arrows (clockwise)
    arc_r = S * 0.365
    arc_w = S * 0.068
    arc_col = (255, 255, 255, 245)
    wing = S * 0.088

    # Top arc: left -> top -> right-top (196 deg -> 316 deg)
    draw_thick_arc(draw, cx, cy, arc_r, 196.0, 316.0, arc_w, arc_col, round_start=True, round_end=False)
    draw_curved_arrowhead(draw, cx, cy, arc_r, 316.0, arc_w, 19.0, wing, (255, 255, 255, 255))

    # Bottom arc: right -> bottom -> left-bottom (16 deg -> 136 deg)
    draw_thick_arc(draw, cx, cy, arc_r, 16.0, 136.0, arc_w, arc_col, round_start=True, round_end=False)
    draw_curved_arrowhead(draw, cx, cy, arc_r, 136.0, arc_w, 19.0, wing, (255, 255, 255, 255))

    # Center document page with folded corner
    pw, ph = S * 0.315, S * 0.395
    x0, y0 = cx - pw / 2.0, cy - ph / 2.0
    x1, y1 = cx + pw / 2.0, cy + ph / 2.0
    fold = S * 0.095
    rad = S * 0.036

    draw_rounded_folded_page(
        draw,
        x0,
        y0,
        x1,
        y1,
        rad=rad,
        fold=fold,
        fill=(255, 255, 255, 255),
        fold_fill=(44, 108, 214, 175),
    )

    # Two bold, clean content bars inside the page
    bar_h = S * 0.037
    bar_r = bar_h / 2.0
    bx0 = x0 + pw * 0.175
    by1 = y0 + ph * 0.45
    draw.rounded_rectangle([bx0, by1, x1 - pw * 0.175, by1 + bar_h], radius=bar_r, fill=(44, 96, 218, 240))
    by2 = y0 + ph * 0.645
    draw.rounded_rectangle([bx0, by2, x1 - pw * 0.32, by2 + bar_h], radius=bar_r, fill=(16, 140, 144, 240))

    return img


def build_svg_source() -> str:
    """Return a clean, scalable 512x512 master SVG matching the IterLit pictogram."""
    cx, cy, r = 256.0, 256.0, 187.0

    def pt(deg: float, rad: float = r) -> tuple[float, float]:
        a = math.radians(deg)
        return (cx + rad * math.cos(a), cy + rad * math.sin(a))

    def arrow_poly(end_deg: float) -> str:
        t = pt(end_deg + 19.0, r)
        b_ang = math.radians(end_deg - 4.0)
        bx, by = cx + r * math.cos(b_ang), cy + r * math.sin(b_ang)
        rx, ry = math.cos(b_ang), math.sin(b_ang)
        w = 45.0
        po = (bx + rx * (w * 1.05), by + ry * (w * 1.05))
        pi = (bx - rx * (w * 0.95), by - ry * (w * 0.95))
        return f"{t[0]:.1f},{t[1]:.1f} {po[0]:.1f},{po[1]:.1f} {pi[0]:.1f},{pi[1]:.1f}"

    t1s, t1e = pt(196.0), pt(316.0)
    t2s, t2e = pt(16.0), pt(136.0)
    a1 = arrow_poly(316.0)
    a2 = arrow_poly(136.0)

    return f"""<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 512 512" width="512" height="512" role="img" aria-label="IterLit logo">
  <defs>
    <linearGradient id="iterlit-bg" x1="0%" y1="0%" x2="100%" y2="100%">
      <stop offset="0%" stop-color="#4F46E5"/>
      <stop offset="50%" stop-color="#2563EB"/>
      <stop offset="100%" stop-color="#0D9488"/>
    </linearGradient>
  </defs>
  <rect x="0" y="0" width="512" height="512" rx="112" fill="url(#iterlit-bg)"/>
  <!-- Twin orbiting iteration arrows -->
  <path d="M {t1s[0]:.1f} {t1s[1]:.1f} A {r:.1f} {r:.1f} 0 0 1 {t1e[0]:.1f} {t1e[1]:.1f}"
        fill="none" stroke="#FFFFFF" stroke-width="35" stroke-linecap="round" opacity="0.96"/>
  <polygon points="{a1}" fill="#FFFFFF"/>
  <path d="M {t2s[0]:.1f} {t2s[1]:.1f} A {r:.1f} {r:.1f} 0 0 1 {t2e[0]:.1f} {t2e[1]:.1f}"
        fill="none" stroke="#FFFFFF" stroke-width="35" stroke-linecap="round" opacity="0.96"/>
  <polygon points="{a2}" fill="#FFFFFF"/>
  <!-- Folded-corner paper page -->
  <path d="M 193 155 L 288 155 L 337 204 L 337 339 A 18 18 0 0 1 319 357 L 193 357 A 18 18 0 0 1 175 339 L 175 173 A 18 18 0 0 1 193 155 Z"
        fill="#FFFFFF"/>
  <polygon points="288,155 288,204 337,204" fill="#2C6CD6" opacity="0.68"/>
  <!-- Document lines -->
  <rect x="203" y="246" width="106" height="19" rx="9.5" fill="#2C60DA" opacity="0.94"/>
  <rect x="203" y="285" width="82" height="19" rx="9.5" fill="#108C90" opacity="0.94"/>
</svg>
"""


def main() -> None:
    master = render_iterlit_icon(1024)

    # 1. Desktop app assets
    assets_dir = ROOT / "assets"
    assets_dir.mkdir(parents=True, exist_ok=True)
    (assets_dir / "logo.svg").write_text(build_svg_source(), encoding="utf-8")
    master.resize((512, 512), Image.Resampling.LANCZOS).save(assets_dir / "icon.png")

    # Multi-resolution Windows .ico (16..256)
    ico_sizes = [(16, 16), (24, 24), (32, 32), (48, 48), (64, 64), (128, 128), (256, 256)]
    master.resize((256, 256), Image.Resampling.LANCZOS).save(
        assets_dir / "icon.ico",
        format="ICO",
        sizes=ico_sizes,
    )

    # 2. Word Add-in assets (16, 32, 64, 80, 128, 300)
    word_assets = ROOT / "word_addin" / "assets"
    word_assets.mkdir(parents=True, exist_ok=True)
    for px in (16, 32, 64, 80, 128, 300):
        master.resize((px, px), Image.Resampling.LANCZOS).save(word_assets / f"icon-{px}.png")

    # 3. Browser Extension icons (16, 48, 128)
    ext_icons = ROOT / "browser_extension" / "icons"
    ext_icons.mkdir(parents=True, exist_ok=True)
    for px in (16, 48, 128):
        master.resize((px, px), Image.Resampling.LANCZOS).save(ext_icons / f"icon{px}.png")

    print("Generated IterLit SVG, PNG, and ICO icons across assets/, word_addin/assets/, and browser_extension/icons/.")


if __name__ == "__main__":
    main()
