"""生成 StarPaper 应用图标、三种主题的 Logo 与导航图标。

应用图标按 Freeicon 的 flat / two-color 图标合集思路制作：
纯色渐变的圆形底板 + 一个白色剪影。中心剪影取自 Freeicon「机器人 填充」
（作者 Dave Gandy，个人及商业用途免费），造型不改动，只反白显示。
三种主题只换圆形底板的渐变；导航图标沿用 1.8px 线性图标。

运行：python rust/tools/make_icon.py
依赖：Microsoft Edge 或 Google Chrome（无头渲染带渐变的 SVG）、Pillow。
"""

from __future__ import annotations

import base64
import io
import os
import shutil
import subprocess
import tempfile
from pathlib import Path

from PIL import Image

ROOT = Path(__file__).resolve().parents[1]
REPO = ROOT.parent
ICON_DIR = ROOT / "ui" / "icons"
ASSET_DIR = ROOT / "assets"
BUILD_ICON_DIR = REPO / "build"
GLYPH = ROOT / "tools" / "assets" / "robot-fill.png"

for d in (ICON_DIR, ASSET_DIR, BUILD_ICON_DIR):
    d.mkdir(parents=True, exist_ok=True)

# 三种主题：圆形底板的渐变起止色
STYLES = {
    "indigo": ("#6978FF", "#4B55E8", "#7B3FE4"),
    "azure": ("#5DB8FF", "#2B7BE8", "#1E55C8"),
    "violet": ("#C08CFF", "#8554EA", "#5C35C8"),
}
ICON_SIZES = (16, 20, 24, 32, 40, 48, 64, 96, 128, 256)
RENDER_SIZE = 1024
LOGO_SIZE = 128


def find_browser() -> Path:
    """图标生成用本机已有的 Chromium 浏览器渲染 SVG，找不到就报错。"""
    env = os.environ.get("STARPAPER_ICON_BROWSER") or os.environ.get("EDGE_PATH") or os.environ.get("CHROME_PATH")
    if env and Path(env).exists():
        return Path(env)
    for name in ("msedge", "msedge.exe", "chrome", "chrome.exe", "google-chrome", "chromium"):
        p = shutil.which(name)
        if p:
            return Path(p)
    candidates = [
        r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
        r"C:\Program Files\Microsoft\Edge\Application\msedge.exe",
        r"C:\Program Files\Google\Chrome\Application\chrome.exe",
        r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe",
    ]
    for c in candidates:
        if Path(c).exists():
            return Path(c)
    raise SystemExit("未找到 Microsoft Edge 或 Google Chrome，无法渲染图标。可用 STARPAPER_ICON_BROWSER 指定浏览器路径。")


def glyph_data_uri() -> str:
    """中心剪影的内嵌 PNG（白色 + alpha）。"""
    img = Image.open(GLYPH).convert("RGBA")
    alpha = img.getchannel("A")
    white = Image.new("RGBA", img.size, (255, 255, 255, 0))
    white.putalpha(alpha)
    buf = io.BytesIO()
    white.save(buf, "PNG")
    return "data:image/png;base64," + base64.b64encode(buf.getvalue()).decode()


def app_icon_svg(name: str, width: int = 256, height: int = 256) -> str:
    g0, g1, g2 = STYLES[name]
    uri = glyph_data_uri()
    return f'''<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="{height}" viewBox="0 0 256 256">
<defs>
  <linearGradient id="bg" x1="0.1" y1="0" x2="0.9" y2="1">
    <stop offset="0" stop-color="{g0}"/>
    <stop offset="0.52" stop-color="{g1}"/>
    <stop offset="1" stop-color="{g2}"/>
  </linearGradient>
  <radialGradient id="hi" cx="0.34" cy="0.24" r="0.75">
    <stop offset="0" stop-color="#FFFFFF" stop-opacity="0.28"/>
    <stop offset="0.55" stop-color="#FFFFFF" stop-opacity="0.04"/>
    <stop offset="1" stop-color="#FFFFFF" stop-opacity="0"/>
  </radialGradient>
  <filter id="sh" x="-30%" y="-30%" width="160%" height="160%">
    <feDropShadow dx="0" dy="5" stdDeviation="4.5" flood-color="#0A1040" flood-opacity="0.38"/>
  </filter>
</defs>
<circle cx="128" cy="128" r="116" fill="url(#bg)"/>
<circle cx="128" cy="128" r="116" fill="url(#hi)"/>
<circle cx="128" cy="128" r="114.2" fill="none" stroke="#FFFFFF" stroke-opacity="0.26" stroke-width="2.2"/>
<image href="{uri}" x="52" y="54" width="152" height="152" filter="url(#sh)"/>
</svg>
'''


def render_svg(svg: str, out_png: Path, size: int = RENDER_SIZE) -> None:
    """用无头浏览器把 SVG 渲染成透明背景 PNG。"""
    browser = find_browser()
    with tempfile.TemporaryDirectory(prefix="starpaper-icon-") as tmp:
        tmp_path = Path(tmp)
        svg_path = tmp_path / "icon.svg"
        svg_path.write_text(svg.replace('width="256" height="256"', f'width="{size}" height="{size}"', 1), encoding="utf-8")
        profile = tmp_path / "profile"
        shot = tmp_path / "shot.png"
        args = [
            str(browser),
            "--headless=new",
            "--disable-gpu",
            "--no-first-run",
            "--no-default-browser-check",
            "--hide-scrollbars",
            f"--user-data-dir={profile}",
            "--default-background-color=00000000",
            f"--window-size={size},{size}",
            "--force-device-scale-factor=1",
            f"--screenshot={shot}",
            svg_path.resolve().as_uri(),
        ]
        subprocess.run(args, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=90, check=False)
        if not shot.exists():
            raise SystemExit(f"浏览器没有生成图标截图：{out_png}")
        shutil.copyfile(shot, out_png)


def write_ico(path: Path, png_bytes: dict[int, bytes]) -> None:
    """PNG-in-ICO：6 字节头 + 每张 16 字节目录项 + PNG 数据。"""
    import struct

    header = struct.pack("<HHH", 0, 1, len(png_bytes))
    data = bytearray()
    offset = 6 + 16 * len(png_bytes)
    for size, png in sorted(png_bytes.items()):
        header += struct.pack("<BBBBHHII", size % 256, size % 256, 0, 0, 1, 32, len(png), offset + len(data))
        data.extend(png)
    path.write_bytes(header + data)


def nav_icon(name: str, body: str) -> None:
    svg = (
        '<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" '
        'fill="none" stroke="#000" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round">'
        f"{body}</svg>\n"
    )
    (ICON_DIR / f"nav-{name}.svg").write_text(svg, encoding="utf-8")


def main() -> None:
    if not GLYPH.exists():
        raise SystemExit(f"缺少中心剪影素材：{GLYPH}")

    # 三种主题的圆形 Logo（界面侧栏直接加载 PNG，避免 Slint 对 SVG 内嵌图片的支持差异）
    for name in STYLES:
        (ICON_DIR / f"logo-{name}.svg").write_text(app_icon_svg(name), encoding="utf-8")
        with tempfile.TemporaryDirectory(prefix="starpaper-logo-") as tmp:
            master = Path(tmp) / "logo.png"
            render_svg(app_icon_svg(name, RENDER_SIZE, RENDER_SIZE), master)
            Image.open(master).convert("RGBA").resize((LOGO_SIZE, LOGO_SIZE), Image.LANCZOS).save(ICON_DIR / f"logo-{name}.png", "PNG")

    # 应用主图标：一次渲染到 1024 再缩到各尺寸
    (ASSET_DIR / "icon.svg").write_text(app_icon_svg("indigo"), encoding="utf-8")
    with tempfile.TemporaryDirectory(prefix="starpaper-master-") as tmp:
        master = Path(tmp) / "master.png"
        render_svg(app_icon_svg("indigo", RENDER_SIZE, RENDER_SIZE), master)
        big = Image.open(master).convert("RGBA")
        if big.size != (RENDER_SIZE, RENDER_SIZE):
            big = big.resize((RENDER_SIZE, RENDER_SIZE), Image.LANCZOS)
        frames = {s: big.resize((s, s), Image.LANCZOS) for s in sorted(set(ICON_SIZES) | {256})}
        frames[256].save(ASSET_DIR / "icon.png", "PNG")
        frames[256].save(BUILD_ICON_DIR / "icon.png", "PNG")
        png_map = {}
        for s in ICON_SIZES:
            buf = io.BytesIO()
            frames[s].save(buf, "PNG")
            png_map[s] = buf.getvalue()
        write_ico(ASSET_DIR / "icon.ico", png_map)
        write_ico(BUILD_ICON_DIR / "icon.ico", png_map)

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
