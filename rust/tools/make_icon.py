"""生成 StarPaper 应用图标、三种主题的 Logo 与导航图标。

应用图标使用用户提供的图稿：rust/tools/assets/icon-art.png
（纸页折角 + 黄色星星的手绘风格图，已裁切、去外侧白底）。
为符合现代桌面图标的比例：外面加 1024×1024 圆角方形底板（四周留 10/256 透明边、圆角约 23%），
图稿缩放到 80% 高、水平居中。底板做成镂空：纸页内部的白色填充挖空为透明，
只保留墨线、黄色星星与细节；在浅色背景上纸页显出浅色线稿，在深色背景上透出深色底、星星更醒目。
三种主题只换底板渐变：靛墨（蓝紫）、黛蓝（天蓝）、绛紫（淡紫）。

运行：python rust/tools/make_icon.py
依赖：Python + Pillow + numpy。
"""

from __future__ import annotations

import base64
import io
import math
import struct
from pathlib import Path

import numpy as np
from PIL import Image, ImageChops, ImageDraw

ROOT = Path(__file__).resolve().parents[1]
REPO = ROOT.parent
ICON_DIR = ROOT / "ui" / "icons"
ASSET_DIR = ROOT / "assets"
BUILD_ICON_DIR = REPO / "build"
ART = ROOT / "tools" / "assets" / "icon-art.png"

for d in (ICON_DIR, ASSET_DIR, BUILD_ICON_DIR):
    d.mkdir(parents=True, exist_ok=True)

# 主题 → 圆角底板的渐变起止色（左上 → 右下）
STYLES = {
    "indigo": ("#A8C0FF", "#9C98F3"),
    "azure": ("#9BD3FF", "#7AA9FF"),
    "violet": ("#D2B8FF", "#B396FF"),
}
ICON_SIZES = (16, 20, 24, 32, 40, 48, 64, 96, 128, 256)
MASTER_SIZE = 1024
LOGO_SIZE = 128
# 构图标尺（按 1024 画布）
MARGIN = 40          # 底板四周透明边（折到 256 约 10px）
RADIUS = 236         # 底板圆角（约 23%）
ART_HEIGHT = 0.80    # 图稿高度占画布比例


def rounded_mask(size: int, box: tuple[int, int, int, int], radius: int) -> Image.Image:
    """用 4 倍超采样画圆角矩形蒙版并缩回，保证边缘平滑。"""
    ss = 4
    big = Image.new("L", (size * ss, size * ss), 0)
    d = ImageDraw.Draw(big)
    x0, y0, x1, y1 = box
    d.rounded_rectangle([x0 * ss, y0 * ss, x1 * ss, y1 * ss], radius=radius * ss, fill=255)
    return big.resize((size, size), Image.LANCZOS)


def smoothstep(x: np.ndarray, e0: float, e1: float) -> np.ndarray:
    t = np.clip((x - e0) / (e1 - e0), 0.0, 1.0)
    return t * t * (3.0 - 2.0 * t)


def artwork_layers() -> tuple[Image.Image, Image.Image, Image.Image]:
    """把图稿拆成：原始颜色、前景墨线/上色层 alpha、纸面镂空 alpha。

    白纸（低饱和、高亮度）变成镂空；墨线、黄色星星、青绿点缀保留为前景。
    处理在原始 948×1267 尺寸进行，之后统一缩放到 80% 高度。
    """
    art = Image.open(ART).convert("RGBA")
    arr = np.asarray(art).astype(np.float32)
    rgb = arr[:, :, :3]
    alpha = arr[:, :, 3] / 255.0
    lum = rgb.mean(axis=2)
    sat = rgb.max(axis=2) - rgb.min(axis=2)
    # 亮且低饱和 → 白纸；黄色/青色饱和 → 保留；深色 → 保留
    white_like = smoothstep(lum, 200.0, 236.0) * (1.0 - smoothstep(sat, 25.0, 55.0))
    fg_alpha = Image.fromarray(np.clip(alpha * (1.0 - white_like) * 255.0, 0, 255).astype(np.uint8)).convert("L")
    hole_alpha = Image.fromarray(np.clip(alpha * white_like * 255.0, 0, 255).astype(np.uint8)).convert("L")
    return art, fg_alpha, hole_alpha


def build_tile(name: str, size: int = MASTER_SIZE) -> Image.Image:
    """圆角渐变底板（纸面区域挖空）+ 居中的用户图稿墨线与上色层。"""
    g0, g1 = STYLES[name]
    c0 = np.array([int(g0[i:i + 2], 16) for i in (1, 3, 5)], dtype=np.float32)
    c1 = np.array([int(g1[i:i + 2], 16) for i in (1, 3, 5)], dtype=np.float32)

    # 对角渐变
    yy, xx = np.mgrid[0:size, 0:size].astype(np.float32)
    t = (xx + yy) / (2.0 * (size - 1))
    bg = c0[None, None, :] * (1 - t[:, :, None]) + c1[None, None, :] * t[:, :, None]

    # 左上角柔和受光
    ox, oy = size * 0.30, size * 0.20
    rad = size * 0.58
    dist = np.sqrt((xx - ox) ** 2 + (yy - oy) ** 2) / rad
    glow = np.clip(1.0 - dist, 0.0, 1.0) ** 2 * 0.16
    bg = bg * (1 - glow[:, :, None]) + 255.0 * glow[:, :, None]
    bg = np.clip(bg, 0, 255).astype(np.uint8)

    tile = Image.fromarray(bg).convert("RGBA")
    mask = rounded_mask(size, (MARGIN, MARGIN, size - MARGIN, size - MARGIN), RADIUS)
    tile.putalpha(mask)

    # 内描边高光（让圆角边缘更精致）
    ss = 4
    rim = Image.new("L", (size * ss, size * ss), 0)
    rd = ImageDraw.Draw(rim)
    inset = 4
    rd.rounded_rectangle(
        [(MARGIN + inset) * ss, (MARGIN + inset) * ss, (size - MARGIN - inset) * ss, (size - MARGIN - inset) * ss],
        radius=(RADIUS - inset) * ss,
        outline=255,
        width=4 * ss,
    )
    rim = rim.resize((size, size), Image.LANCZOS)
    rim_layer = Image.new("RGBA", (size, size), (255, 255, 255, 0))
    rim_layer.putalpha(rim.point(lambda v: int(v * 0.45)))
    # 只保留底板内部的描边
    rim_alpha = Image.composite(rim_layer.getchannel("A"), Image.new("L", (size, size), 0), mask)
    rim_layer.putalpha(rim_alpha)
    tile = Image.alpha_composite(tile, rim_layer)

    # 图稿分层：缩放到 80% 高并居中，不拉伸
    art, fg_alpha, hole_alpha = artwork_layers()
    target_h = int(size * ART_HEIGHT)
    ratio = target_h / art.height
    nw, nh = round(art.width * ratio), round(art.height * ratio)
    art_s = art.resize((nw, nh), Image.LANCZOS)
    fg_alpha_s = fg_alpha.resize((nw, nh), Image.LANCZOS)
    hole_alpha_s = hole_alpha.resize((nw, nh), Image.LANCZOS)
    ax, ay = (size - nw) // 2, (size - nh) // 2

    # 镂空：把白纸区域从底板 alpha 里减掉，让桌面/侧栏背景透出来
    holes = Image.new("L", (size, size), 0)
    holes.paste(hole_alpha_s, (ax, ay))
    cut_alpha = ImageChops.subtract(mask, holes)
    tile.putalpha(cut_alpha)

    # 前景：只画墨线、黄色星星与细节
    fg = art_s.copy()
    fg.putalpha(fg_alpha_s)
    tile.alpha_composite(fg, (ax, ay))
    return tile


def write_ico(path: Path, png_bytes: dict[int, bytes]) -> None:
    """PNG-in-ICO：6 字节头 + 每张 16 字节目录项 + PNG 数据。"""
    header = struct.pack("<HHH", 0, 1, len(png_bytes))
    data = bytearray()
    offset = 6 + 16 * len(png_bytes)
    for size, png in sorted(png_bytes.items()):
        header += struct.pack("<BBBBHHII", size % 256, size % 256, 0, 0, 1, 32, len(png), offset + len(data))
        data.extend(png)
    path.write_bytes(header + data)


def png_bytes(img: Image.Image) -> bytes:
    buf = io.BytesIO()
    img.save(buf, "PNG")
    return buf.getvalue()


def embedded_svg(png: bytes, size: int) -> str:
    b64 = base64.b64encode(png).decode("ascii")
    return (
        f'<svg xmlns="http://www.w3.org/2000/svg" width="{size}" height="{size}" viewBox="0 0 {size} {size}">'
        f'<image href="data:image/png;base64,{b64}" x="0" y="0" width="{size}" height="{size}"/></svg>\n'
    )


def nav_icon(name: str, body: str) -> None:
    svg = (
        '<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" '
        'fill="none" stroke="#000" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round">'
        f"{body}</svg>\n"
    )
    (ICON_DIR / f"nav-{name}.svg").write_text(svg, encoding="utf-8")


def main() -> None:
    if not ART.exists():
        raise SystemExit(f"缺少图标图稿：{ART}")

    # 三套主题：靛墨同时作为默认应用图标 + ICO
    masters: dict[str, Image.Image] = {}
    for name in STYLES:
        masters[name] = build_tile(name)
        logo = masters[name].resize((LOGO_SIZE, LOGO_SIZE), Image.LANCZOS)
        logo_bytes = png_bytes(logo)
        (ICON_DIR / f"logo-{name}.png").write_bytes(logo_bytes)
        (ICON_DIR / f"logo-{name}.svg").write_text(embedded_svg(logo_bytes, LOGO_SIZE), encoding="utf-8")

    master = masters["indigo"]
    frames = {s: master.resize((s, s), Image.LANCZOS) for s in sorted(set(ICON_SIZES) | {256})}

    # 应用主图标 + 旧版 Electron 构建图标
    frames[256].save(ASSET_DIR / "icon.png", "PNG")
    frames[256].save(BUILD_ICON_DIR / "icon.png", "PNG")
    (ASSET_DIR / "icon.svg").write_text(embedded_svg(png_bytes(frames[256]), 256), encoding="utf-8")
    png_map = {s: png_bytes(frames[s]) for s in ICON_SIZES}
    write_ico(ASSET_DIR / "icon.ico", png_map)
    write_ico(BUILD_ICON_DIR / "icon.ico", png_map)

    # 导航图标沿用 1.8px 线性风格
    nav_icon(
        "sheet",
        '<rect x="3.5" y="4" width="17" height="16" rx="3"/>'
        '<circle cx="8" cy="9" r="1" fill="#000" stroke="none"/><path d="M11.5 9h5.5"/>'
        '<circle cx="8" cy="13" r="1" fill="#000" stroke="none"/><path d="M11.5 13h5.5"/>'
        '<circle cx="8" cy="17" r="1" fill="#000" stroke="none"/><path d="M11.5 17h3.5"/>',
    )
    nav_icon(
        "paper",
        '<rect x="4" y="3" width="16" height="18" rx="3"/><path d="M8 8h8M8 12h5"/>'
        '<path d="M9.2 16.6l2.2 2.2 4.2-4.8"/>',
    )
    nav_icon(
        "exam",
        '<path d="M3.5 7.5a2.5 2.5 0 0 1 2.5-2.5h4l2 2.5h6a2.5 2.5 0 0 1 2.5 2.5v8a2.5 2.5 0 0 1-2.5 2.5H6a2.5 2.5 0 0 1-2.5-2.5z"/>',
    )
    nav_icon(
        "browser",
        '<rect x="3" y="4.5" width="18" height="15" rx="3"/><path d="M3 9h18"/>'
        '<circle cx="6.3" cy="6.8" r=".7" fill="#000" stroke="none"/>'
        '<circle cx="9" cy="6.8" r=".7" fill="#000" stroke="none"/>'
        '<path d="M10.5 12.2l5 2-2.3 1 1.5 2.7-1.6.9-1.5-2.8-1.9 1.7z" fill="#000" stroke="none"/>',
    )
    nav_icon(
        "single",
        '<path d="M4 20l1-4.2L16.6 4.2a2.1 2.1 0 0 1 3 0l.2.2a2.1 2.1 0 0 1 0 3L8.2 19z"/>'
        '<path d="M14.4 6.4l3.2 3.2"/>',
    )
    nav_icon("review", '<rect x="3.5" y="3.5" width="17" height="17" rx="4"/><path d="M8 12.3l2.7 2.7 5.3-5.8"/>')
    nav_icon("analysis", '<path d="M5 20v-6M10.5 20V5M16 20v-9"/><path d="M3 20h18"/>')
    nav_icon(
        "settings",
        '<circle cx="9.5" cy="7" r="2.4"/><path d="M4 7h3.1M12.6 7H20"/>'
        '<circle cx="15" cy="12" r="2.4"/><path d="M4 12h8.1M18.1 12H20"/>'
        '<circle cx="8.5" cy="17" r="2.4"/><path d="M4 17h2.1M11.6 17H20"/>',
    )
    print("图标已生成：", ASSET_DIR / "icon.ico", ASSET_DIR / "icon.png", ICON_DIR / "logo-*.png")


if __name__ == "__main__":
    main()
