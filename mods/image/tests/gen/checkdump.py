import sys, io, re
from PIL import Image
text = open(sys.argv[1], encoding="utf-8").read()
body = text[text.index('found "') + 7:]
body = body[:body.index('"')]
MODE = {"Format::Grey": "L", "Format::GreyAlpha": "LA", "Format::Rgb": "RGB", "Format::Rgba": "RGBA"}
src = {}
for line in body.split("\\n"):
    p = line.split(" ")
    if p[0] == "SRC": src[p[1]] = bytes.fromhex(p[2])
    elif p[0] == "PNG":
        im = Image.open(io.BytesIO(bytes.fromhex(p[2]))); im.load()
        print("PNG", p[1], len(p[2]) // 2, im.size, im.mode, im.mode == MODE[p[1]] and im.tobytes() == src[p[1]])
    elif p[0] == "JPEG":
        d = bytes.fromhex(p[4]); im = Image.open(io.BytesIO(d)); im.load()
        s = Image.frombytes(MODE[p[1]], (19, 11), src[p[1]]).convert(im.mode)
        a, b = im.tobytes(), s.tobytes()
        diff = [abs(x - y) for x, y in zip(a, b)]
        print("JPEG", p[1], p[2], p[3], len(d), im.size, im.mode, "max", max(diff), "mean %.2f" % (sum(diff) / len(diff)))
    elif p[0] == "SRC1": one = bytes.fromhex(p[1])
    elif p[0] == "JPEG1":
        im = Image.open(io.BytesIO(bytes.fromhex(p[1]))); im.load(); print("JPEG1", im.size, im.mode, im.tobytes().hex(), one.hex())
    elif p[0] == "PNG1":
        im = Image.open(io.BytesIO(bytes.fromhex(p[1]))); im.load(); print("PNG1", im.size, im.mode, im.tobytes() == one)
# what Pillow itself makes of the same picture, for size and error
for f in ("Format::Grey", "Format::Rgb"):
    s = Image.frombytes(MODE[f], (19, 11), src[f])
    for q in (1, 30, 75, 100):
        for sub in (0, 2):
            b = io.BytesIO(); s.save(b, "JPEG", quality=q, subsampling=sub); im = Image.open(io.BytesIO(b.getvalue())); im.load()
            diff = [abs(x - y) for x, y in zip(im.tobytes(), s.tobytes())]
            print("  Pillow's own", f, q, sub, len(b.getvalue()), "max", max(diff), "mean %.2f" % (sum(diff) / len(diff)))
