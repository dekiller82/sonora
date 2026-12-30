"""Prints small copies of the pictures in a folder, so that a log is enough to see them."""
import base64, io, pathlib, sys

from PIL import Image

for f in sorted(pathlib.Path(sys.argv[1]).glob("*.png")):
    i = Image.open(f).convert("RGB")
    i.thumbnail((1000, 1000))
    b = io.BytesIO()
    i.save(b, "JPEG", quality=70)
    print(f"PICTURE {f.stem} {base64.b64encode(b.getvalue()).decode()}")
