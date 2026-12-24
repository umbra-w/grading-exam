"""StarPaper 应用图标 · AI 位图版生成器（2026-12 定稿）。

源：rust/tools/assets/icon-mark.png —— 用户提供的 Gemini 高精星猫 mark
（深色主体 + 白眼/对勾嘴 + 蓝色纸折角，2048×2048，外部白底）。

为什么不用全局颜色键抠白：眼/嘴也是白色，全局"亮白即透明"会把它们一起挖空。
这里改用**边缘连通泛洪**：只把与画布四边连通的近白背景填成品红键再转透明；
黑色星猫轮廓是屏障，轮廓内部的白眼、白嘴、蓝折角与折页阴影都和外部白底不连通，
因此完整保留。

去背后的透明 mark 合成到：
  - 白色/极浅圆角主 tile（还原 Gemini 原图的浅底黑星，深浅任务栏都醒目）-> 主 ICO/PNG；
  - indigo/azure/violet 三主题淡彩渐变 tile -> 侧栏 logo-{name}（沿用旧 STYLES 与
    Slint 按 Theme.style 切换 logo 的契约）。
ICO 打包、多尺寸、embedded SVG、目录与文件名全部复用 make_mark_icons，
rust/assets、rust/ui/icons、build/ 与 build.rs(windres)、app.slint 引用零改动。

运行：python rust/tools/make_icon_bitmap.py
依赖：Pillow + numpy。
"""

from __future__ import annotations

import sys
from pathlib import Path

import numpy as np
from PIL import Image, ImageDraw

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

from make_mark_icons import (  # noqa: E402
    ROOT, ICON_DIR, ASSET_DIR, BUILD_ICON_DIR, STYLES, ICON_SIZES, MASTER,
    make_tile, write_ico, png_bytes, embedded_svg,
)

SRC = ROOT / "tools" / "assets" / "icon-mark.png"
KEY = (255, 0, 255)
FLOOD_THRESH = 42
MARK_HEIGHT_FRAC = 0.80


def load_cutout() -> Image.Image:
    im = Image.open(SRC).convert("RGBA")
    w, h = im.size
    rgb = im.convert("RGB")

    # 从四边种子泛洪填充连通的近白背景为品红键；黑/蓝主体是屏障，泛洪进不到内部眼嘴。
    seeds = [
        (2, 2), (w - 3, 2), (2, h - 3), (w - 3, h - 3),
        (w // 2, 2), (w // 2, h - 3), (2, h // 2), (w - 3, h // 2),
    ]
    for s in seeds:
        ImageDraw.floodfill(rgb, s, KEY, thresh=FLOOD_THRESH)

    arr_rgb = np.asarray(rgb)
    is_key = (arr_rgb[:, :, 0] > 235) & (arr_rgb[:, :, 1] < 40) & (arr_rgb[:, :, 2] > 235)

    rgba = np.asarray(im).copy()
    rgba[is_key, 3] = 0
    out = Image.fromarray(rgba, "RGBA")

    bbox = out.getchannel("A").getbbox()
    if bbox:
        out = out.crop(bbox)
    return out


def fit_height(mark: Image.Image, target_h: int) -> Image.Image:
    w, h = mark.size
    r = target_h / h
    return mark.resize((max(1, round(w * r)), target_h), Image.LANCZOS)


def centered_layer(mark: Image.Image) -> Image.Image:
    m = fit_height(mark, int(MASTER * MARK_HEIGHT_FRAC))
    layer = Image.new("RGBA", (MASTER, MASTER), (0, 0, 0, 0))
    layer.alpha_composite(m, ((MASTER - m.width) // 2, (MASTER - m.height) // 2))
    return layer


def main() -> None:
    if not SRC.exists():
        raise SystemExit(f"缺少图标源图：{SRC}")

    mark = load_cutout()
    layer = centered_layer(mark)

    # 1) 主应用图标：浅白/极浅灰圆角 tile + 深色星猫（Gemini 原图观感，深浅任务栏通用）
    main_tile = make_tile("#ffffff", "#e9edf4", layer, rim_alpha=0.30, glow=0.10)

    frames = {s: main_tile.resize((s, s), Image.LANCZOS) for s in ICON_SIZES}
    png_map = {s: png_bytes(frames[s]) for s in ICON_SIZES}
    write_ico(ASSET_DIR / "icon.ico", png_map)
    write_ico(BUILD_ICON_DIR / "icon.ico", png_map)

    png256 = png_bytes(frames[256])
    frames[256].save(ASSET_DIR / "icon.png", "PNG")
    frames[256].save(BUILD_ICON_DIR / "icon.png", "PNG")
    (ASSET_DIR / "icon.svg").write_text(embedded_svg(png256, 256), encoding="utf-8")

    # 2) 三主题侧栏 logo：淡彩渐变 tile + 同一深色 mark（沿用旧 STYLES / Slint 契约）
    for name, (c0, c1) in STYLES.items():
        logo_tile = make_tile(c0, c1, layer, rim_alpha=0.45, glow=0.16)
        logo = logo_tile.resize((128, 128), Image.LANCZOS)
        lb = png_bytes(logo)
        (ICON_DIR / f"logo-{name}.png").write_bytes(lb)
        (ICON_DIR / f"logo-{name}.svg").write_text(embedded_svg(lb, 128), encoding="utf-8")

    print("OK bitmap icons from", SRC.name)
    print("  cutout size:", mark.size)
    for p in (ASSET_DIR / "icon.ico", ASSET_DIR / "icon.png", BUILD_ICON_DIR / "icon.ico"):
        print("  ", p)
    for name in STYLES:
        print("  ", ICON_DIR / f"logo-{name}.png")


if __name__ == "__main__":
    main()
