# Makes the PNG test files: written by hand with zlib and struct (Pillow writes neither
# interlaced files nor every bit depth), each read back by Pillow where its modes can say.
import zlib, struct, io, sys, random
from PIL import Image

def chunk(name, body):
    return struct.pack(">I", len(body)) + name + body + struct.pack(">I", zlib.crc32(name + body))

def paeth(a, b, c):
    p = a + b - c
    pa, pb, pc = abs(p - a), abs(p - b), abs(p - c)
    return a if pa <= pb and pa <= pc else b if pb <= pc else c

def pack_row(samples, depth):
    if depth == 8: return bytes(samples)
    if depth == 16: return b"".join(struct.pack(">H", s) for s in samples)
    out = bytearray((len(samples) * depth + 7) // 8)
    for i, s in enumerate(samples):
        bit = i * depth
        out[bit // 8] |= s << (8 - depth - bit % 8)
    return bytes(out)

def filt(rows, bpp, first_kind):
    out = bytearray()
    prev = bytes(len(rows[0])) if rows else b""
    for r, row in enumerate(rows):
        kind = (first_kind + r) % 5
        out.append(kind)
        for i, x in enumerate(row):
            a = row[i - bpp] if i >= bpp else 0
            b = prev[i]
            c = prev[i - bpp] if i >= bpp else 0
            p = [0, a, b, (a + b) // 2, paeth(a, b, c)][kind]
            out.append((x - p) & 255)
        prev = row
    return bytes(out)

NS = {0: 1, 2: 3, 3: 1, 4: 2, 6: 4}
PX = [0, 4, 0, 2, 0, 1, 0]; PDX = [8, 8, 4, 4, 2, 2, 1]; PY = [0, 0, 4, 0, 2, 0, 1]; PDY = [8, 8, 8, 4, 4, 2, 2]

def write(w, h, kind, depth, interlace, px, plte=None, trns=None, extra=b"", split=0):
    """px[y][x] is a tuple of samples."""
    ns = NS[kind]
    bpp = max(1, ns * depth // 8)
    raw = b""
    if interlace:
        for p in range(7):
            rows = []
            for y in range(PY[p], h, PDY[p]):
                s = [v for x in range(PX[p], w, PDX[p]) for v in px[y][x]]
                if s: rows.append(pack_row(s, depth))
            raw += filt(rows, bpp, p)
    else:
        raw = filt([pack_row([v for x in range(w) for v in px[y][x]], depth) for y in range(h)], bpp, 0)
    z = zlib.compress(raw, 9)
    out = b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, depth, kind, 0, 0, interlace))
    out += extra
    if plte: out += chunk(b"PLTE", bytes(v for c in plte for v in c))
    if trns is not None: out += chunk(b"tRNS", trns)
    if split:
        cut = len(z) // 3
        out += chunk(b"IDAT", z[:cut]) + chunk(b"IDAT", b"") + chunk(b"IDAT", z[cut:])
    else:
        out += chunk(b"IDAT", z)
    return out + chunk(b"IEND", b"")

def expected(w, h, kind, depth, px, plte=None, trns=None):
    """The bytes this mod's decoder is to give, and how many channels."""
    scale = {1: lambda v: v * 255, 2: lambda v: v * 85, 4: lambda v: v * 17, 8: lambda v: v, 16: lambda v: v >> 8}[depth]
    out = bytearray()
    for y in range(h):
        for x in range(w):
            s = px[y][x]
            if kind == 3:
                out += bytes(plte[s[0]])
                if trns is not None: out.append(trns[s[0]] if s[0] < len(trns) else 255)
            else:
                out += bytes(scale(v) for v in s)
                if trns is not None:
                    named = all(v == struct.unpack(">H", trns[2 * i:2 * i + 2])[0] for i, v in enumerate(s))
                    out.append(0 if named else 255)
    ch = {0: 1, 2: 3, 3: 3, 4: 2, 6: 4}[kind] + (1 if trns is not None and kind in (0, 2, 3) else 0)
    return bytes(out), ch

def picture(w, h, kind, depth, seed, plte_n=0):
    rnd = random.Random(seed)
    top = (1 << depth) - 1
    px = []
    for y in range(h):
        row = []
        for x in range(w):
            if kind == 3:
                row.append(((x * 3 + y * 5 + (rnd.randrange(3) if (x + y) % 4 == 0 else 0)) % plte_n,))
            else:
                s = []
                for c in range(NS[kind]):
                    g = (x * (c + 2) * top // max(1, w + 3) + y * (5 - c) * top // max(1, h * 4)) & top
                    if (x * 7 + y * 3 + c) % 11 == 0: g = rnd.randrange(top + 1)
                    s.append(g)
                row.append(tuple(s))
        px.append(row)
    return px

MODE = {1: "L", 2: "LA", 3: "RGB", 4: "RGBA"}
cases = []   # (name, comment, file bytes, w, h, channels, crc)
def case(name, comment, w, h, kind, depth, interlace, trns=None, plte_n=0, **kw):
    plte = [((i * 37) % 256, (i * 91 + 13) % 256, (255 - i * 53) % 256) for i in range(plte_n)] if kind == 3 else None
    px = picture(w, h, kind, depth, len(cases) + 1, plte_n)
    if trns == "pick":   # the colour of a pixel of the image, so one is clear
        s = px[h // 2][w // 2]
        trns = b"".join(struct.pack(">H", v) for v in s)
    f = write(w, h, kind, depth, interlace, px, plte, trns, **kw)
    want, ch = expected(w, h, kind, depth, px, plte, trns)
    # Pillow, where it gives 8 bits a channel as this mod does.
    if depth <= 8:
        im = Image.open(io.BytesIO(f)); im.load()
        if trns is not None:
            rgba = im.convert("RGBA").tobytes()
            got = rgba if ch == 4 else bytes(v for i in range(0, len(rgba), 4) for v in (rgba[i], rgba[i + 3]))
        else:
            got = im.convert(MODE[ch]).tobytes()
        if got != want: print("Pillow differs:", name, im.mode, im.info.get("transparency"), sum(a != b for a, b in zip(got, want)))
    elif kind == 0 and trns is None:
        im = Image.open(io.BytesIO(f)); im.load()
        assert im.mode.startswith("I;16"), im.mode
        vals = list(im.getdata()) if not hasattr(im, "get_flattened_data") else list(im.get_flattened_data())
        assert bytes(v >> 8 for v in vals) == want, name
    else:
        im = Image.open(io.BytesIO(f)); im.load()   # it reads, at least
    cases.append((name, comment, f, w, h, ch, zlib.crc32(want)))

for inter in (0, 1):
    tag = "_ADAM7" if inter else ""
    said = ", interlaced" if inter else ""
    for d in (1, 2, 4, 8, 16):
        case(f"GREY{d}{tag}", f"grey, {d} bit{"s" if d > 1 else ""}{said}", 33, 17, 0, d, inter)
    for d in (8, 16):
        case(f"RGB{d}{tag}", f"colour, {d} bit{"s" if d > 1 else ""}{said}", 33, 17, 2, d, inter)
    for d in (1, 2, 4, 8):
        case(f"PALETTE{d}{tag}", f"a palette of {min(1 << d, 200)}, {d} bit{"s" if d > 1 else ""}{said}", 33, 17, 3, d, inter, plte_n=min(1 << d, 200))
    for d in (8, 16):
        case(f"GREY_ALPHA{d}{tag}", f"grey with alpha, {d} bit{"s" if d > 1 else ""}{said}", 33, 17, 4, d, inter)
    for d in (8, 16):
        case(f"RGBA{d}{tag}", f"colour with alpha, {d} bit{"s" if d > 1 else ""}{said}", 33, 17, 6, d, inter)
case("GREY2_CLEAR", "grey, 2 bits, one shade clear (tRNS)", 9, 6, 0, 2, 0, trns="pick")
case("GREY16_CLEAR", "grey, 16 bits, one shade clear", 9, 6, 0, 16, 1, trns="pick")
case("RGB8_CLEAR", "colour, 8 bits, one colour clear", 9, 6, 2, 8, 0, trns="pick")
case("RGB16_CLEAR", "colour, 16 bits, one colour clear", 9, 6, 2, 16, 0, trns="pick")
case("PALETTE4_CLEAR", "a palette of 11, 4 bits, its first 5 colours with alpha", 9, 6, 3, 4, 1, trns=bytes([0, 64, 128, 200, 254]), plte_n=11)
case("ONE", "one pixel, interlaced: six of the seven passes are empty", 1, 1, 2, 8, 1)
case("NARROW", "3 x 5, interlaced: passes with no pixels across", 3, 5, 6, 8, 1)
case("WIDE", "70 x 2 of 1 bit, interlaced", 70, 2, 0, 1, 1)
case("CHUNKS", "text and gamma chunks before the pixels, which are in three IDAT chunks, one empty", 8, 8, 2, 8, 0,
     extra=chunk(b"gAMA", struct.pack(">I", 45455)) + chunk(b"tEXt", b"Title\x00a test") + chunk(b"zzZz", b"private"), split=1)

bad = []
def raw_png(w, h, kind, depth, raw, plte=None, sizes=None):
    out = b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", sizes[0] if sizes else w, sizes[1] if sizes else h, depth, kind, 0, 0, 0))
    if plte: out += chunk(b"PLTE", plte)
    return out + chunk(b"IDAT", zlib.compress(raw)) + chunk(b"IEND", b"")
rows = b"".join(b"\x00" + bytes([10 * y + x for x in range(4)]) for y in range(4))
good = raw_png(4, 4, 0, 8, rows)
assert Image.open(io.BytesIO(good)).tobytes() == bytes(10 * y + x for y in range(4) for x in range(4))
bad.append(("PLAIN", "4 x 4 of grey, 8 bits, read as it is: the files below are it with one thing wrong", good))
bad.append(("BAD_FILTER", "a row whose filter is 5", raw_png(4, 4, 0, 8, rows[:5] + b"\x05" + rows[6:])))
bad.append(("SHORT_DATA", "pixel data of three rows", raw_png(4, 4, 0, 8, rows[:15])))
bad.append(("LONG_DATA", "pixel data of five rows", raw_png(4, 4, 0, 8, rows + rows[:5])))
bad.append(("BAD_INDEX", "a palette of two colours, and a pixel of the third", raw_png(4, 4, 3, 8, rows[:5] + b"\x00\x00\x01\x02\x00" + rows[10:15] * 2, plte=bytes(6))))
bad.append(("NO_PALETTE", "a palette image with no palette", raw_png(4, 4, 3, 8, rows)))
bad.append(("HUGE", "a header that says 60000 x 60000", raw_png(4, 4, 0, 8, rows, sizes=(60000, 60000))))
bad.append(("BAD_DEPTH", "colour of 4 bits a sample", raw_png(4, 4, 2, 4, rows)))
i = good.index(b"IDAT") - 4
bad.append(("CRITICAL", "a chunk named `ABCD` (one a reader must understand) before the pixels", good[:i] + chunk(b"ABCD", b"?") + good[i:]))
bad.append(("NO_END", "no IEND chunk", good[:-12]))
bad.append(("NOT_ZLIB", "pixel data that is no zlib stream", good[:i] + chunk(b"IDAT", b"\x00\x01\x02\x03\x04\x05") + chunk(b"IEND", b"")))

names = {1: "Grey", 2: "GreyAlpha", 3: "Rgb", 4: "Rgba"}
with open(sys.argv[1] + "/png_files.moddil", "w", newline="\n") as f:
    f.write("//! PNG files for the tests, as hex. Each was written by hand with Python's `zlib` and `struct`\n//! (33 x 17 unless it says: gradients with some noise, its rows' filters each of the five in\n//! turn). The tests expect the CRC-32 of each one's pixels, which are what Pillow 12.2 reads\n//! from it where Pillow gives 8 bits a channel; of the 16-bit files they are the samples' high\n//! bytes, and of `GREY2_CLEAR` what the standard says (Pillow compares its clear shade wrongly).\n\n")
    for name, comment, data, w, h, ch, crc in cases:
        f.write(f"/// {comment[0].upper() + comment[1:]}.\npub const {name}: &str = \"{data.hex()}\";\n\n")
    f.write("// Files that are not PNGs, but for `PLAIN`.\n\n")
    for name, comment, data in bad:
        f.write(f"/// {comment[0].upper() + comment[1:]}.\npub const {name}: &str = \"{data.hex()}\";\n\n")
with open(sys.argv[1] + "/png_cases.txt", "w", newline="\n") as f:
    for name, comment, data, w, h, ch, crc in cases:
        f.write(f"    seen(png::decode(bytes_of(png_files::{name}).as_slice())?)  // => \"{w} x {h} {names[ch]} {crc}\"\n    ;\n")
print(len(cases), sum(len(c[2]) for c in cases))
