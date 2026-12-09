"""Checks a screenshot of Vertika against the chapter's original files.

Use with Settings > Width > "Original pixels (1:1)" (or any width where the
strip is drawn at the images' own width). The script finds where the strip
sits in the screenshot, rebuilds the same stretch of the chapter straight
from the files on disk, and compares them pixel by pixel. Rows that differ
noticeably (for example a black line inside an image) are reported.

JPEG decoders differ slightly, so small differences on JPEG pages are
normal; the script reports exact matches and "noticeable" rows separately.

usage: python verify_screenshot.py CHAPTER_FOLDER_OR_CBZ SCREENSHOT.png
requires: pip install pillow numpy
"""
import io
import re
import sys
import zipfile
from pathlib import Path

import numpy as np
from PIL import Image

EXTS = {".jpg", ".jpeg", ".png", ".webp", ".gif", ".bmp"}
NOTICEABLE = 10  # mean absolute difference per row, 0-255 scale


def natural_key(s):
    return [(0, int(t), len(t)) if t.isdigit() else (1, t.lower(), 0) for t in re.split(r"(\d+)", s)]


def load_pages(src):
    src = Path(src)
    if src.is_dir():
        files = sorted((f for f in src.iterdir() if f.suffix.lower() in EXTS), key=lambda f: natural_key(str(f)))
        return [np.asarray(Image.open(f).convert("RGB")) for f in files]
    with zipfile.ZipFile(src) as z:
        names = sorted((n for n in z.namelist() if Path(n).suffix.lower() in EXTS), key=natural_key)
        return [np.asarray(Image.open(io.BytesIO(z.read(n))).convert("RGB")) for n in names]


def main():
    pages = load_pages(sys.argv[1])
    width = max(set(p.shape[1] for p in pages), key=[p.shape[1] for p in pages].count)
    pages = [p for p in pages if p.shape[1] == width]
    strip = np.concatenate(pages)
    shot = np.asarray(Image.open(sys.argv[2]).convert("RGB"))
    sh, sw, _ = shot.shape

    # Index every strip row by its bytes, then look for a screenshot row that
    # matches one of them at some x offset.
    index = {}
    for y in range(strip.shape[0]):
        index.setdefault(strip[y].tobytes(), y)
    found = None
    for sy in range(sh // 3, sh, max(1, sh // 40)):
        for x in range(0, sw - width + 1):
            y = index.get(shot[sy, x : x + width].tobytes())
            if y is not None:
                found = (x, sy - y)
                break
        if found:
            break
    if not found:
        sys.exit("Could not find an exactly matching row. Is the strip at 1:1 (original pixels) and unscaled?")
    x, offset = found
    top = max(0, offset)
    bottom = min(sh, offset + strip.shape[0])
    got = shot[top:bottom, x : x + width].astype(np.int16)
    want = strip[top - offset : bottom - offset].astype(np.int16)
    diff = np.abs(got - want)
    row_mean = diff.mean(axis=(1, 2))
    # The screenshot may include more than the reader window. Keep the run of
    # rows around the match, ending where 8+ consecutive rows stop matching.
    anchor = sy - top
    lo = anchor
    while lo > 0 and not (row_mean[max(0, lo - 8) : lo] > NOTICEABLE).all():
        lo -= 1
    hi = anchor
    while hi < len(row_mean) - 1 and not (row_mean[hi + 1 : hi + 9] > NOTICEABLE).all():
        hi += 1
    while lo < anchor and row_mean[lo] > NOTICEABLE:
        lo += 1
    while hi > anchor and row_mean[hi] > NOTICEABLE:
        hi -= 1
    top, bottom = top + lo, top + hi + 1
    diff, row_mean = diff[lo : hi + 1], row_mean[lo : hi + 1]
    exact = int((diff.max(axis=(1, 2)) == 0).sum())
    bad = np.nonzero(row_mean > NOTICEABLE)[0]
    print(f"strip found at x={x}, strip row {top - offset} is screen row {top}")
    print(f"compared {bottom - top} rows x {width} px: {exact} rows identical, max channel diff {diff.max()}")
    if len(bad):
        print(f"{len(bad)} rows differ noticeably (screen rows): {list(map(int, bad[:20] + top))}")
        sys.exit(1)
    print("no noticeable differences")


if __name__ == "__main__":
    main()
