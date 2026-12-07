#!/usr/bin/env python3
"""Generate viewer/src/font_previews.zip: a 3x-retina alpha-mask atlas of '漢字' for all 17 catalog fonts."""

from __future__ import annotations

import struct
import urllib.request
import zipfile
from pathlib import Path

from PIL import Image, ImageDraw, ImageFont

GOOGLE_FONTS_COMMIT = "4662aa00aa3cbe69de11428b65ead922c2ab9683"

CATALOG = [
    ("shippori-mincho", "ofl/shipporimincho/ShipporiMincho-Regular.ttf"),
    ("biz-udpgothic", "ofl/bizudpgothic/BIZUDPGothic-Regular.ttf"),
    ("biz-udpmincho", "ofl/bizudpmincho/BIZUDPMincho-Regular.ttf"),
    ("zen-maru-gothic", "ofl/zenmarugothic/ZenMaruGothic-Regular.ttf"),
    ("klee-one", "ofl/kleeone/KleeOne-Regular.ttf"),
    ("kiwi-maru", "ofl/kiwimaru/KiwiMaru-Regular.ttf"),
    ("kaisei-decol", "ofl/kaiseidecol/KaiseiDecol-Regular.ttf"),
    ("zen-kurenaido", "ofl/zenkurenaido/ZenKurenaido-Regular.ttf"),
    ("yomogi", "ofl/yomogi/Yomogi-Regular.ttf"),
    ("hachi-maru-pop", "ofl/hachimarupop/HachiMaruPop-Regular.ttf"),
    ("yuji-syuku", "ofl/yujisyuku/YujiSyuku-Regular.ttf"),
    ("yuji-boku", "ofl/yujiboku/YujiBoku-Regular.ttf"),
    ("yuji-mai", "ofl/yujimai/YujiMai-Regular.ttf"),
    ("new-tegomin", "ofl/newtegomin/NewTegomin-Regular.ttf"),
    ("dotgothic16", "ofl/dotgothic16/DotGothic16-Regular.ttf"),
    ("dela-gothic-one", "ofl/delagothicone/DelaGothicOne-Regular.ttf"),
    ("reggae-one", "ofl/reggaeone/ReggaeOne-Regular.ttf"),
]

SAMPLE_TEXT = "漢字"
CELL_W = 96
CELL_H = 48


def render_cell(ttf_path: Path) -> bytes:
    font_size = 38
    font = ImageFont.truetype(str(ttf_path), font_size)
    while font_size > 12:
        bbox = font.getbbox(SAMPLE_TEXT)
        if (bbox[2] - bbox[0]) <= 90 and (bbox[3] - bbox[1]) <= 42:
            break
        font_size -= 1
        font = ImageFont.truetype(str(ttf_path), font_size)

    img = Image.new("L", (CELL_W, CELL_H), 0)
    draw = ImageDraw.Draw(img)
    bbox = font.getbbox(SAMPLE_TEXT)
    w = bbox[2] - bbox[0]
    h = bbox[3] - bbox[1]
    x = (CELL_W - w) / 2.0 - bbox[0]
    y = (CELL_H - h) / 2.0 - bbox[1]
    draw.text((x, y), SAMPLE_TEXT, fill=255, font=font)
    data = img.tobytes()
    if max(data) == 0:
        raise RuntimeError(f"Empty glyph rendering for {ttf_path.name}")
    return data


def main() -> int:
    root = Path(__file__).resolve().parent.parent
    cache_dir = root / "target" / "font-preview-cache"
    cache_dir.mkdir(parents=True, exist_ok=True)
    out_zip = root / "viewer" / "src" / "font_previews.zip"

    rows = bytearray()
    for font_id, repo_path in CATALOG:
        ttf_path = cache_dir / f"{font_id}.ttf"
        if not ttf_path.is_file():
            url = f"https://raw.githubusercontent.com/google/fonts/{GOOGLE_FONTS_COMMIT}/{repo_path}"
            print(f"Downloading {font_id} from {url}...")
            with urllib.request.urlopen(url, timeout=30) as resp:
                ttf_path.write_bytes(resp.read())
        cell = render_cell(ttf_path)
        assert len(cell) == CELL_W * CELL_H
        rows.extend(cell)

    header = struct.pack("<4sHHHH4s", b"JPFP", 1, CELL_W, CELL_H, len(CATALOG), b"\x00\x00\x00\x00")
    payload = header + bytes(rows)

    with zipfile.ZipFile(out_zip, "w", compression=zipfile.ZIP_DEFLATED, compresslevel=9) as zf:
        info = zipfile.ZipInfo("previews.bin", date_time=(2026, 12, 7, 0, 0, 0))
        info.compress_type = zipfile.ZIP_DEFLATED
        zf.writestr(info, payload)

    print(f"Wrote {out_zip} ({out_zip.stat().st_size} bytes, {len(CATALOG)} fonts @ {CELL_W}x{CELL_H})")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
