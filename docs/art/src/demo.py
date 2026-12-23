"""Joins the frames screens.mjs recorded into a looping animated WebP: demo.py <frames dir> <out.webp>"""
import json
import sys
from pathlib import Path

from PIL import Image

FPS = 12
src, out = Path(sys.argv[1]), Path(sys.argv[2])
times = json.loads((src / "times.json").read_text())
files = sorted(src.glob("*.png"))
start, end = times[0], times[-1]
picked, durations, at = [], [], 0
for step in range(int((end - start) * FPS) + 1):
    now = start + step / FPS
    while at + 1 < len(times) and times[at + 1] <= now:
        at += 1
    if picked and picked[-1] == at:
        durations[-1] += 1000 // FPS
    else:
        picked.append(at)
        durations.append(1000 // FPS)
durations[-1] += 1500
images = [Image.open(files[i]).convert("RGB") for i in picked]
images[0].save(out, save_all=True, append_images=images[1:], duration=durations, loop=0, quality=72, method=4)
print(f"wrote {out.name}: {sum(durations) / 1000:.1f} s, {len(images)} frames, {out.stat().st_size / 1e6:.1f} MB")
