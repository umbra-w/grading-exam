"""生成 StarPaper 应用图标、三种主题的 Logo 与导航图标。

应用图标直接使用用户提供的图稿：rust/tools/assets/icon-art.png
（纸页折角 + 黄色星星的手绘风格图，已裁切、去外侧白底，内容不做改动）。
本脚本只做：按高度铺满放入 1024×1024 透明方形母版、缩放到各尺寸、拼多尺寸 ICO；
同时导出三套主题的侧栏 Logo（同一图稿）与八个线性导航图标。

运行：python rust/tools/make_icon.py
依赖：Pillow。无需浏览器或外部渲染器。
"""

from __future__ import annotations

import base64
import io
import struct
from pathlib import Path

from PIL import Image

ROOT = Path(__file__).resolve().parents[1]
REPO = ROOT.parent
ICON_DIR = ROOT / "ui" / "icons"
ASSET_DIR = ROOT / "assets"
BUILD_ICON_DIR = REPO / "build"
ART = ROOT / "tools" / "assets" / "icon-art.png"

for d in (ICON_DIR, ASSET_DIR, BUILD_ICON_DIR):
    d.mkdir(parents=True, exist_ok=True)

STYLES = ("indigo", "azure", "violet")
ICON_SIZES = (16, 20, 24, 32, 40, 48, 64, 96, 128, 256)
MASTER_SIZE = 1024
LOGO_SIZE = 128


def build_master() -> Image.Image:
    """把图稿按高度放进透明方形母版（左右保留空白，不拉伸变形）。"""
    art = Image.open(ART).convert("RGBA")
    margin = 20
    ratio = min((MASTER_SIZE - 2 * margin) / art.width, (MASTER_SIZE - 2 * margin) / art.height)
    nw, nh = round(art.width * ratio), round(art.height * ratio)
    resized = art.resize((nw, nh), Image.LANCZOS)
    master = Image.new("RGBA", (MASTER_SIZE, MASTER_SIZE), (0, 0, 0, 0))
    master.alpha_composite(resized, ((MASTER_SIZE - nw) // 2, (MASTER_SIZE - nh) // 2))
    return master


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

    master = build_master()
    frames = {s: master.resize((s, s), Image.LANCZOS) for s in sorted(set(ICON_SIZES) | {256})}

    # 应用主图标 + 旧版 Electron 构建图标
    frames[256].save(ASSET_DIR / "icon.png", "PNG")
    frames[256].save(BUILD_ICON_DIR / "icon.png", "PNG")
    (ASSET_DIR / "icon.svg").write_text(embedded_svg(png_bytes(frames[256]), 256), encoding="utf-8")
    png_map = {s: png_bytes(frames[s]) for s in ICON_SIZES}
    write_ico(ASSET_DIR / "icon.ico", png_map)
    write_ico(BUILD_ICON_DIR / "icon.ico", png_map)

    # 三套主题的侧栏 Logo：图稿本身配色独立于主题，三份保持一致（PNG 供 Slint 直接加载）
    logo = master.resize((LOGO_SIZE, LOGO_SIZE), Image.LANCZOS)
    logo_bytes = png_bytes(logo)
    logo_svg = embedded_svg(logo_bytes, LOGO_SIZE)
    for name in STYLES:
        (ICON_DIR / f"logo-{name}.png").write_bytes(logo_bytes)
        (ICON_DIR / f"logo-{name}.svg").write_text(logo_svg, encoding="utf-8")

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
