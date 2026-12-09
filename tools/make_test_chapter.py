"""Generates a synthetic test chapter of lossless PNG pages filled with
random noise (any resampling, seam or shifted row is visible in a pixel
diff), plus the same pages as a CBZ.

usage: python make_test_chapter.py OUT_DIR
"""
import sys, zipfile
from pathlib import Path

import numpy as np
from PIL import Image

HEIGHTS = [1280, 1283, 20000, 777, 1600, 3001]  # 20000 exercises tiling

out = Path(sys.argv[1])
folder = out / "Test Series" / "Chapter 001"
folder.mkdir(parents=True, exist_ok=True)
rng = np.random.default_rng(1)
for i, h in enumerate(HEIGHTS, 1):
    px = rng.integers(0, 256, size=(h, 800, 3), dtype=np.uint8)
    Image.fromarray(px).save(folder / f"{i:03}.png", compress_level=1)
with zipfile.ZipFile(out / "Test Series" / "Chapter 002.cbz", "w", zipfile.ZIP_STORED) as z:
    for f in sorted(folder.glob("*.png")):
        z.write(f, f.name)
print(folder)
