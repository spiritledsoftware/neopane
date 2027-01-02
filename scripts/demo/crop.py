"""The filter that crops a window's title bar and fits it to 1920x996.

    python3 crop.py W H TITLE COLOR

COLOR is the background to fill the sides with, as `0xRRGGBB`.
"""

import sys

w, h, top = (float(a) for a in sys.argv[1:4])
color = sys.argv[4]
fit = f"scale=-2:996,pad=1920:996:(ow-iw)/2:0:color={color}"
if (h - top) / w < 996 / 1920:
    fit = f"scale=1920:-2,pad=1920:996:0:(oh-ih)/2:color={color}"
print(f"crop=iw:ih*{(h - top) / h:.5f}:0:ih*{top / h:.5f},{fit}")
