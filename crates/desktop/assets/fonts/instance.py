"""Cut static instances from the variable brand fonts.

GPUI's text systems pick faces by family and weight and do not set variation
axes, so each weight ships as its own static file.
"""

import shutil
import sys
from pathlib import Path

from fontTools.ttLib import TTFont
from fontTools.varLib import instancer

src = Path(sys.argv[1])
out = Path(sys.argv[2])
out.mkdir(parents=True, exist_ok=True)

STYLE = {400: "Regular", 500: "Medium", 600: "SemiBold", 700: "Bold"}


def rename(font: TTFont, family: str, weight: int) -> None:
    style = STYLE[weight]
    name = font["name"]
    # Drop typographic and variation names left from the variable font.
    for rec in list(name.names):
        if rec.nameID in (16, 17, 21, 22, 25) or rec.nameID >= 256:
            name.removeNames(nameID=rec.nameID)
    ribbi = style if style in ("Regular", "Bold") else "Regular"
    legacy_family = family if style in ("Regular", "Bold") else f"{family} {style}"
    name.setName(legacy_family, 1, 3, 1, 0x409)
    name.setName(ribbi, 2, 3, 1, 0x409)
    name.setName(f"{family} {style}", 4, 3, 1, 0x409)
    name.setName(f"{family.replace(' ', '')}-{style}", 6, 3, 1, 0x409)
    name.setName(family, 16, 3, 1, 0x409)
    name.setName(style, 17, 3, 1, 0x409)
    name.removeNames(platformID=1)
    font["OS/2"].usWeightClass = weight
    if "STAT" in font:
        del font["STAT"]


def cut(path: Path, family: str, weight: int, axes: dict[str, float]) -> None:
    font = TTFont(path)
    static = instancer.instantiateVariableFont(font, {**axes, "wght": weight})
    rename(static, family, weight)
    dest = out / f"{family.replace(' ', '')}-{STYLE[weight]}.ttf"
    static.save(dest)
    print(dest, dest.stat().st_size)


for w in (600, 700):
    cut(src / "bricolage.ttf", "Bricolage Grotesque", w, {"opsz": 24, "wdth": 100})
for w in (400, 500, 600):
    cut(src / "gabarito.ttf", "Gabarito", w, {})
for style in ("Regular", "Medium"):
    shutil.copy(src / f"jbm-{style}.ttf", out / f"JetBrainsMono-{style}.ttf")
