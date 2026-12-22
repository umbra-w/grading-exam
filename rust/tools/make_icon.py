"""生成应用图标与导航图标。

应用图标走"填充剪影"路线：一张答卷卡片（三道题）加右下角的勾徽章，
16px 下仍能认出"批改完成"。底板色随主题风格各备一份， exe 图标用默认风格。

运行：python rust/tools/make_icon.py
依赖：PyMuPDF（把 SVG 栅格化成 PNG，再手工拼成多尺寸 ICO）。
"""

from pathlib import Path
import struct
import fitz  # PyMuPDF

ROOT = Path(__file__).resolve().parents[1]
ICON_DIR = ROOT / "ui" / "icons"
ASSET_DIR = ROOT / "assets"
ICON_DIR.mkdir(parents=True, exist_ok=True)
ASSET_DIR.mkdir(parents=True, exist_ok=True)

STYLES = {"indigo": "#3554c9", "azure": "#1f6fd6", "violet": "#7a45d6"}
SIZES = (16, 20, 24, 32, 40, 48, 64, 96, 128, 256)


def app_icon_svg(accent: str, outlined: bool = False) -> str:
    """答卷卡片 + 勾徽章。outlined=True 时给整幅图形加浅色描边，便于在深浅两种任务栏上都能看清。"""
    outline = 'stroke="#F6F4EF" stroke-width="5" stroke-linejoin="round" ' if outlined else ""
    return f'''<svg xmlns="http://www.w3.org/2000/svg" width="256" height="256" viewBox="0 0 100 100">
<rect {outline}x="3" y="3" width="94" height="94" rx="23" fill="{accent}"/>
<rect x="21" y="17" width="50" height="62" rx="7" fill="#fff"/>
<rect x="28" y="26" width="9" height="9" rx="2.4" fill="{accent}"/>
<rect x="42" y="28.2" width="22" height="4.6" rx="2.3" fill="{accent}" opacity=".5"/>
<rect x="28" y="43" width="9" height="9" rx="2.4" fill="{accent}"/>
<rect x="42" y="45.2" width="22" height="4.6" rx="2.3" fill="{accent}" opacity=".5"/>
<rect x="28" y="60" width="9" height="9" rx="2.4" fill="{accent}"/>
<rect x="42" y="62.2" width="15" height="4.6" rx="2.3" fill="{accent}" opacity=".5"/>
<circle cx="71" cy="73" r="18" fill="#fff" stroke="{accent}" stroke-width="4.5"/>
<path d="M62.2 73.4 L68.2 79.2 L80.4 66.6" fill="none" stroke="{accent}" stroke-width="6.4"
      stroke-linecap="round" stroke-linejoin="round"/>
</svg>
'''


def render(svg: str, size: int) -> bytes:
    with fitz.open(stream=svg.encode(), filetype="svg") as doc:
        scale = size / doc[0].rect.width
        return doc[0].get_pixmap(matrix=fitz.Matrix(scale, scale), alpha=True).tobytes("png")


def write_ico(path: Path, frames: dict[int, bytes]) -> None:
    header = struct.pack("<HHH", 0, 1, len(frames))
    data = bytearray()
    offset = 6 + 16 * len(frames)
    for size, png in sorted(frames.items()):
        header += struct.pack("<BBBBHHII", size % 256, size % 256, 0, 0, 1, 32, len(png), offset + len(data))
        data.extend(png)
    path.write_bytes(header + data)


def nav_icon(name: str, body: str) -> None:
    svg = f'''<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24"
 fill="none" stroke="#000" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round">{body}</svg>
'''
    (ICON_DIR / f"nav-{name}.svg").write_text(svg, encoding="utf-8")


def main() -> None:
    for name, accent in STYLES.items():
        (ICON_DIR / f"logo-{name}.svg").write_text(app_icon_svg(accent), encoding="utf-8")
    (ASSET_DIR / "icon.svg").write_text(app_icon_svg(STYLES["indigo"]), encoding="utf-8")
    (ASSET_DIR / "icon.png").write_bytes(render(app_icon_svg(STYLES["indigo"]), 256))
    # 静态的 exe 图标要在深色与浅色任务栏上都看得清，所以带一圈浅色描边。
    write_ico(ASSET_DIR / "icon.ico", {s: render(app_icon_svg(STYLES["indigo"], outlined=True), s) for s in SIZES})

    nav_icon("sheet", '<rect x="3.5" y="4" width="17" height="16" rx="3"/>'
              '<circle cx="8" cy="9" r="1" fill="#000" stroke="none"/><path d="M11.5 9h5.5"/>'
              '<circle cx="8" cy="13" r="1" fill="#000" stroke="none"/><path d="M11.5 13h5.5"/>'
              '<circle cx="8" cy="17" r="1" fill="#000" stroke="none"/><path d="M11.5 17h3.5"/>')
    nav_icon("paper", '<rect x="4" y="3" width="16" height="18" rx="3"/><path d="M8 8h8M8 12h5"/>'
                      '<path d="M9.2 16.6l2.2 2.2 4.2-4.8"/>')
    nav_icon("exam", '<path d="M3.5 7.5a2.5 2.5 0 0 1 2.5-2.5h4l2 2.5h6a2.5 2.5 0 0 1 2.5 2.5v8a2.5 2.5 0 0 1-2.5 2.5H6a2.5 2.5 0 0 1-2.5-2.5z"/>')
    nav_icon("browser", '<rect x="3" y="4.5" width="18" height="15" rx="3"/><path d="M3 9h18"/>'
                        '<circle cx="6.3" cy="6.8" r=".7" fill="#000" stroke="none"/>'
                        '<circle cx="9" cy="6.8" r=".7" fill="#000" stroke="none"/>'
                        '<path d="M10.5 12.2l5 2-2.3 1 1.5 2.7-1.6.9-1.5-2.8-1.9 1.7z" fill="#000" stroke="none"/>')
    nav_icon("single", '<path d="M4 20l1-4.2L16.6 4.2a2.1 2.1 0 0 1 3 0l.2.2a2.1 2.1 0 0 1 0 3L8.2 19z"/>'
                       '<path d="M14.4 6.4l3.2 3.2"/>')
    nav_icon("review", '<rect x="3.5" y="3.5" width="17" height="17" rx="4"/><path d="M8 12.3l2.7 2.7 5.3-5.8"/>')
    nav_icon("analysis", '<path d="M5 20v-6M10.5 20V5M16 20v-9"/><path d="M3 20h18"/>')
    nav_icon("settings", '<circle cx="9.5" cy="7" r="2.4"/><path d="M4 7h3.1M12.6 7H20"/>'
                         '<circle cx="15" cy="12" r="2.4"/><path d="M4 12h8.1M18.1 12H20"/>'
                         '<circle cx="8.5" cy="17" r="2.4"/><path d="M4 17h2.1M11.6 17H20"/>')
    print("图标已生成：", ICON_DIR, ASSET_DIR / "icon.ico")


if __name__ == "__main__":
    main()
