"""StarPaper 星猫 mark 图标生成器（2026-12 重设计版）。

输入不再是旧的纸页+黄星手绘图稿（icon-art.png，镂空合成），而是重设计后选定的
扁平「星猫」mark：圆角六角星/猫耳轮廓 + 镂空眼与对勾嘴 + 右上蓝色纸折角，深浅自适应。

本脚本用 Pillow 在 4x 超采样图层上直接绘制 mark 图元（与 work_dir 里定稿的
mark-dark/light.svg 同一套几何），合成：
  - 深炭圆角主图标（winc 风 #2a2b30 -> #0b0b0d + 白 mark + 蓝折角）-> Windows/exe/任务栏；
  - 三主题侧栏 logo（indigo/azure/violet 渐变 tile + 同一白 mark），保持 Slint 按
    Theme.style 切换 logo-{indigo,azure,violet}.png 的既有契约。

输出文件名、目录、ICO 打包、embedded SVG 包装均对齐旧 make_icon.py，
rust/assets、rust/ui/icons、build/ 与 build.rs(windres)、app.slint 引用无需改动。
不重写 nav-*.svg（现有线性导航图标已与旧脚本产物一致，保留）。

运行：python rust/tools/make_mark_icons.py
依赖：Pillow + numpy（本机已验证 Pillow 12.2 / numpy）。
"""

from __future__ import annotations

import base64
import io
import struct
from pathlib import Path

import numpy as np
from PIL import Image, ImageChops, ImageDraw

ROOT = Path(__file__).resolve().parents[1]          # rust/
REPO = ROOT.parent                                  # StarPaper/
ICON_DIR = ROOT / "ui" / "icons"
ASSET_DIR = ROOT / "assets"
BUILD_ICON_DIR = REPO / "build"

for d in (ICON_DIR, ASSET_DIR, BUILD_ICON_DIR):
    d.mkdir(parents=True, exist_ok=True)

# 三主题侧栏 logo 渐变（沿用旧 STYLES，保持 Slint 三风格语义）
STYLES = {
    "indigo": ("#A8C0FF", "#9C98F3"),
    "azure": ("#9BD3FF", "#7AA9FF"),
    "violet": ("#D2B8FF", "#B396FF"),
}
# 主应用图标：克制的中性深炭（winc / 专业工具质感，深浅任务栏都稳）
DARK = ("#2a2b30", "#0b0b0d")

ICON_SIZES = (16, 20, 24, 32, 40, 48, 64, 96, 128, 256)
MASTER = 1024
LOGO_SIZE = 128
MARGIN = 40
RADIUS = 236

SS = 4                      # 超采样倍数
S = MASTER * SS             # 4096 绘制层
# mark 几何来自 mark-*.svg 的 64 viewBox；星本体高约 35 单位，目标在 1024 tile 中 ~600px
K = 17 * SS                 # 每 viewBox 单位的 4x 像素
CX = CY = S // 2            # 星中心单位 (32,33) 映射到 layer 中心

# 圆角六角星 / 猫耳轮廓（外尖 R=19 @0,60..；内凹 r=12.5 @30,90..；中心 32,33）
STAR = [
    (51, 33), (42.8, 26.75), (41.5, 16.55), (32, 20.5), (22.5, 16.55), (21.2, 26.75),
    (13, 33), (21.2, 39.25), (22.5, 49.45), (32, 45.5), (41.5, 49.45), (42.8, 39.25),
]
FOLD_BLUE = [(37.5, 12.5), (50, 12.5), (50, 28.8), (45.5, 25.5), (37.5, 20)]
FOLD_DARK = [(37.5, 20), (45.5, 25.5), (44.2, 27), (38.6, 21.9)]
FOLD_LINE = [(37.5, 20), (45.5, 25.5)]
EYES = [((25.5, 30.5), 3.0, 4.7), ((38.5, 30.5), 3.0, 4.7)]
MOUTH = [(30, 37.5), (32, 39.6), (35, 36.4)]

BLUE = (58, 102, 245, 255)
BLUE_DARK = (47, 86, 214, 255)
FOLD_STROKE = (8, 16, 40, 115)
WHITE_MARK = (245, 246, 248, 255)
DARK_CUT = (21, 22, 26, 255)      # 白 mark 的眼/嘴镂空深色


def P(x: float, y: float) -> tuple[float, float]:
    """viewBox 64 单位 -> 4x 绘制层像素（星中心 32,33 -> layer 中心）。"""
    return (CX + (x - 32) * K, CY + (y - 33) * K)


def Pts(seq):
    return [P(x, y) for x, y in seq]


def rounded_mask(size: int, box, radius: int) -> Image.Image:
    ss = 4
    big = Image.new("L", (size * ss, size * ss), 0)
    d = ImageDraw.Draw(big)
    x0, y0, x1, y1 = box
    d.rounded_rectangle([x0 * ss, y0 * ss, x1 * ss, y1 * ss], radius=radius * ss, fill=255)
    return big.resize((size, size), Image.LANCZOS)


def hex_rgb(h: str):
    h = h.lstrip("#")
    return np.array([int(h[i:i + 2], 16) for i in (0, 2, 4)], dtype=np.float32)


def gradient_bg(size: int, c0: str, c1: str, glow: float) -> Image.Image:
    a, b = hex_rgb(c0), hex_rgb(c1)
    yy, xx = np.mgrid[0:size, 0:size].astype(np.float32)
    t = (xx + yy) / (2.0 * (size - 1))
    bg = a[None, None, :] * (1 - t[:, :, None]) + b[None, None, :] * t[:, :, None]
    if glow > 0:
        ox, oy = size * 0.30, size * 0.18
        rad = size * 0.60
        dist = np.sqrt((xx - ox) ** 2 + (yy - oy) ** 2) / rad
        g = np.clip(1.0 - dist, 0.0, 1.0) ** 2 * glow
        bg = bg * (1 - g[:, :, None]) + 255.0 * g[:, :, None]
    return Image.fromarray(np.clip(bg, 0, 255).astype(np.uint8)).convert("RGBA")


def draw_star_mask_layer() -> Image.Image:
    """星猫轮廓的 L 蒙版（用于把折角裁在星内）。"""
    m = Image.new("L", (S, S), 0)
    d = ImageDraw.Draw(m)
    pts = Pts(STAR)
    d.polygon(pts, fill=255)
    d.line(pts + [pts[0]], fill=255, width=122, joint="curve")
    return m


def draw_mark(body, cut) -> Image.Image:
    """在 4x 透明层上画完整星猫 mark，缩回 1024 返回。"""
    layer = Image.new("RGBA", (S, S), (0, 0, 0, 0))
    d = ImageDraw.Draw(layer)
    pts = Pts(STAR)

    # 主体：填充 + 同色 curve 宽线，复刻 SVG fill + stroke-linejoin=round 的柔角
    d.polygon(pts, fill=body)
    d.line(pts + [pts[0]], fill=body, width=122, joint="curve")

    # 右上纸折角：先画在独立层，再用星轮廓蒙版裁到星内（等价 SVG clip-path）
    fold = Image.new("RGBA", (S, S), (0, 0, 0, 0))
    fd = ImageDraw.Draw(fold)
    # 干净的单一亮蓝折页：不画粗暗面与近黑折痕（放大后会叠成灰斜带显脏），
    # 折页的翻折感由折面斜置 + 星轮廓 clip 表达，和选定展示板一致。
    fd.polygon(Pts(FOLD_BLUE), fill=BLUE)
    star_mask = draw_star_mask_layer()
    fold.putalpha(ImageChops.multiply(fold.getchannel("A"), star_mask))
    layer.alpha_composite(fold)

    # 镂空眼（cut 色椭圆）
    for (cx, cy), rx, ry in EYES:
        x0, y0 = P(cx - rx, cy - ry)
        x1, y1 = P(cx + rx, cy + ry)
        d.ellipse([x0, y0, x1, y1], fill=cut)

    # 对勾嘴：圆头折线 + 两端圆
    mp = Pts(MOUTH)
    w = 170
    d.line(mp, fill=cut, width=w, joint="curve")
    r = w // 2
    for x, y in (mp[0], mp[-1]):
        d.ellipse([x - r, y - r, x + r, y + r], fill=cut)

    return layer.resize((MASTER, MASTER), Image.LANCZOS)


def make_tile(c0: str, c1: str, mark1024: Image.Image, rim_alpha: float, glow: float) -> Image.Image:
    tile = gradient_bg(MASTER, c0, c1, glow)
    mask = rounded_mask(MASTER, (MARGIN, MARGIN, MASTER - MARGIN, MASTER - MARGIN), RADIUS)
    tile.putalpha(mask)

    # 内描边高光（圆角边缘更精致），只保留底板内部
    ss = 4
    rim = Image.new("L", (MASTER * ss, MASTER * ss), 0)
    rd = ImageDraw.Draw(rim)
    inset = 4
    rd.rounded_rectangle(
        [(MARGIN + inset) * ss, (MARGIN + inset) * ss,
         (MASTER - MARGIN - inset) * ss, (MASTER - MARGIN - inset) * ss],
        radius=(RADIUS - inset) * ss, outline=255, width=4 * ss,
    )
    rim = rim.resize((MASTER, MASTER), Image.LANCZOS)
    rim_layer = Image.new("RGBA", (MASTER, MASTER), (255, 255, 255, 0))
    rim_layer.putalpha(rim.point(lambda v: int(v * rim_alpha)))
    rim_alpha = Image.composite(rim_layer.getchannel("A"), Image.new("L", (MASTER, MASTER), 0), mask)
    rim_layer.putalpha(rim_alpha)
    tile = Image.alpha_composite(tile, rim_layer)

    tile.alpha_composite(mark1024)
    return tile


def png_bytes(img: Image.Image) -> bytes:
    buf = io.BytesIO()
    img.save(buf, "PNG")
    return buf.getvalue()


def write_ico(path: Path, png_map: dict[int, bytes]) -> None:
    header = struct.pack("<HHH", 0, 1, len(png_map))
    data = bytearray()
    offset = 6 + 16 * len(png_map)
    for size, png in sorted(png_map.items()):
        header += struct.pack("<BBBBHHII", size % 256, size % 256, 0, 0, 1, 32, len(png), offset + len(data))
        data.extend(png)
    path.write_bytes(header + data)


def embedded_svg(png: bytes, size: int) -> str:
    b64 = base64.b64encode(png).decode("ascii")
    return (
        f'<svg xmlns="http://www.w3.org/2000/svg" width="{size}" height="{size}" viewBox="0 0 {size} {size}">'
        f'<image href="data:image/png;base64,{b64}" x="0" y="0" width="{size}" height="{size}"/></svg>\n'
    )


def main() -> None:
    # 白星猫 + 深色镂空眼嘴（深炭主 tile 与三主题淡彩 logo tile 通用）
    mark = draw_mark(WHITE_MARK, DARK_CUT)

    # 1) 主应用图标：深炭 winc 风
    main_tile = make_tile(*DARK, mark, rim_alpha=0.30, glow=0.06)
    frames = {s: main_tile.resize((s, s), Image.LANCZOS) for s in ICON_SIZES}
    png_map = {s: png_bytes(frames[s]) for s in ICON_SIZES}
    write_ico(ASSET_DIR / "icon.ico", png_map)
    write_ico(BUILD_ICON_DIR / "icon.ico", png_map)

    png256 = png_bytes(frames[256])
    frames[256].save(ASSET_DIR / "icon.png", "PNG")
    frames[256].save(BUILD_ICON_DIR / "icon.png", "PNG")
    (ASSET_DIR / "icon.svg").write_text(embedded_svg(png256, 256), encoding="utf-8")

    # 2) 三主题侧栏 logo（Slint 按 Theme.style 切换 logo-{indigo,azure,violet}）
    for name, (c0, c1) in STYLES.items():
        logo_tile = make_tile(c0, c1, mark, rim_alpha=0.45, glow=0.16)
        logo = logo_tile.resize((LOGO_SIZE, LOGO_SIZE), Image.LANCZOS)
        lb = png_bytes(logo)
        (ICON_DIR / f"logo-{name}.png").write_bytes(lb)
        (ICON_DIR / f"logo-{name}.svg").write_text(embedded_svg(lb, LOGO_SIZE), encoding="utf-8")

    print("OK mark icons generated:")
    print(" ", ASSET_DIR / "icon.ico")
    print(" ", ASSET_DIR / "icon.png")
    print(" ", ASSET_DIR / "icon.svg")
    print(" ", BUILD_ICON_DIR / "icon.ico")
    print(" ", BUILD_ICON_DIR / "icon.png")
    for name in STYLES:
        print(" ", ICON_DIR / f"logo-{name}.png")


if __name__ == "__main__":
    main()
