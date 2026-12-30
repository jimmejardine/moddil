# Makes the JPEG test files with Pillow (libjpeg-turbo), and the pixels Pillow reads from each.
import io, sys, random, zlib
from PIL import Image

def picture(w, h, mode, seed):
    rnd = random.Random(seed)
    im = Image.new(mode, (w, h))
    px = im.load()
    for y in range(h):
        for x in range(w):
            if mode == "L":
                v = (x * 255 // max(1, w - 1) + y * 3) % 256
                if (x // 5 + y // 4) % 3 == 0: v = 255 - v
                if (x * 7 + y * 3) % 13 == 0: v = rnd.randrange(256)
                px[x, y] = v
            else:
                c = [x * 255 // max(1, w - 1), y * 255 // max(1, h - 1), (x * 5 + y * 9) % 256]
                if (x // 6 + y // 5) % 2 == 0: c = [255 - c[2], c[0], c[1]]
                if (x * 7 + y * 3) % 13 == 0: c = [rnd.randrange(256) for _ in range(3)]
                px[x, y] = tuple(c)
    return im

cases = []
def case(name, what, w, h, mode, **kw):
    im = picture(w, h, mode, len(cases) + 7)
    b = io.BytesIO(); im.save(b, "JPEG", **kw); data = b.getvalue()
    back = Image.open(io.BytesIO(data)); back.load()
    assert back.mode == mode
    cases.append((name, what, data, w, h, back.tobytes(), mode))

case("BASELINE_GREY", "grey, baseline, quality 75", 33, 17, "L", quality=75)
case("BASELINE_444", "colour, baseline, chroma at full size (4:4:4), quality 90", 33, 17, "RGB", quality=90, subsampling=0)
case("BASELINE_422", "colour, baseline, chroma at half the width (4:2:2)", 33, 17, "RGB", quality=85, subsampling=1)
case("BASELINE_420", "colour, baseline, chroma at half the width and height (4:2:0)", 33, 17, "RGB", quality=85, subsampling=2)
case("BASELINE_420_Q20", "colour, 4:2:0, quality 20", 40, 24, "RGB", quality=20, subsampling=2)
case("OPTIMIZED_420", "colour, 4:2:0, Huffman tables made for the image", 33, 17, "RGB", quality=95, subsampling=2, optimize=True)
case("RESTART_420", "colour, 4:2:0, a restart marker after every 2 units", 33, 33, "RGB", quality=80, subsampling=2, restart_marker_blocks=2)
case("RESTART_GREY", "grey, a restart marker after every row of blocks", 33, 17, "L", quality=80, restart_marker_rows=1)
case("PROGRESSIVE_GREY", "grey, progressive", 33, 17, "L", quality=80, progressive=True)
case("PROGRESSIVE_444", "colour, progressive, 4:4:4", 33, 17, "RGB", quality=90, subsampling=0, progressive=True)
case("PROGRESSIVE_420", "colour, progressive, 4:2:0", 33, 17, "RGB", quality=85, subsampling=2, progressive=True)
case("PROGRESSIVE_422_RESTART", "colour, progressive, 4:2:2, a restart marker after every 3 units", 35, 19, "RGB", quality=60, subsampling=1, progressive=True, restart_marker_blocks=3)
case("PROGRESSIVE_BIG", "colour, progressive, 4:2:0, 80 x 56: runs of blocks with no coefficients", 80, 56, "RGB", quality=30, subsampling=2, progressive=True)
case("SMALL_420", "colour, 4:2:0, 3 x 2: chroma of two samples across is repeated, not filtered", 3, 2, "RGB", quality=90, subsampling=2)
case("ONE", "colour, 4:2:0, one pixel", 1, 1, "RGB", quality=90, subsampling=2)
case("QUALITY_100", "colour, 4:4:4, quality 100", 16, 16, "RGB", quality=100, subsampling=0)


# A baseline encoder of this script's own, for what Pillow does not write: other sampling
# factors, a scan for each component, quantization tables of 16 bits.
import math, struct
ZZ = [0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20, 13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59, 52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63]
DCC = [0, 1, 5, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0]; DCS = list(range(12))
ACC = [0, 2, 1, 3, 3, 2, 4, 3, 5, 5, 4, 4, 0, 0, 1, 125]
ACS = [1, 2, 3, 0, 4, 17, 5, 18, 33, 49, 65, 6, 19, 81, 97, 7, 34, 113, 20, 50, 129, 145, 161, 8, 35, 66, 177, 193, 21, 82, 209, 240, 36, 51, 98, 114, 130, 9, 10, 22, 23, 24, 25, 26, 37, 38, 39, 40, 41, 42, 52, 53, 54, 55, 56, 57, 58, 67, 68, 69, 70, 71, 72, 73, 74, 83, 84, 85, 86, 87, 88, 89, 90, 99, 100, 101, 102, 103, 104, 105, 106, 115, 116, 117, 118, 119, 120, 121, 122, 131, 132, 133, 134, 135, 136, 137, 138, 146, 147, 148, 149, 150, 151, 152, 153, 154, 162, 163, 164, 165, 166, 167, 168, 169, 170, 178, 179, 180, 181, 182, 183, 184, 185, 186, 194, 195, 196, 197, 198, 199, 200, 201, 202, 210, 211, 212, 213, 214, 215, 216, 217, 218, 225, 226, 227, 228, 229, 230, 231, 232, 233, 234, 241, 242, 243, 244, 245, 246, 247, 248, 249, 250]
def codes(counts, syms):
    out = {}; code = 0; k = 0
    for ln in range(1, 17):
        for _ in range(counts[ln - 1]): out[syms[k]] = (code, ln); code += 1; k += 1
        code <<= 1
    return out
DC, AC = codes(DCC, DCS), codes(ACC, ACS)
COS = [[math.cos((2 * x + 1) * u * math.pi / 16) for x in range(8)] for u in range(8)]
def seg(m, body): return bytes([255, m]) + struct.pack(">H", len(body) + 2) + body
def own_jpeg(w, h, factors, seed, one_scan=True, wide=False, q=6):
    rnd = random.Random(seed)
    hmax = max(f[0] for f in factors); vmax = max(f[1] for f in factors)
    ux, uy = -(-w // (8 * hmax)), -(-h // (8 * vmax))
    blocks = []     # for each component, {(bx, by): 64 quantized coefficients in zigzag order}
    for ci, (H, V) in enumerate(factors):
        bw, bh = ux * H, uy * V
        plane = [[0] * (bw * 8) for _ in range(bh * 8)]
        for y in range(bh * 8):
            for x in range(bw * 8):
                v = 128 + 90 * math.sin(x / (2.0 + ci) + y / 5.0) + (rnd.randrange(-20, 21) if (x + 2 * y) % 5 == 0 else 0)
                plane[y][x] = max(0, min(255, int(v)))
        comp = {}
        for by in range(bh):
            for bx in range(bw):
                co = []
                for k in range(64):
                    v_, u_ = divmod(ZZ[k], 8)
                    t = sum((plane[by * 8 + y][bx * 8 + x] - 128) * COS[u_][x] * COS[v_][y] for y in range(8) for x in range(8))
                    t *= 0.25 * (0.7071067811865476 if u_ == 0 else 1) * (0.7071067811865476 if v_ == 0 else 1)
                    co.append(int(round(t / (q + k // 8))))
                comp[(bx, by)] = co
        blocks.append((comp, bw, bh))
    out = b"\xff\xd8" + seg(0xE0, b"JFIF\x00\x01\x01\x00\x00\x01\x00\x01\x00\x00")
    qt = [q + k // 8 for k in range(64)]
    out += seg(0xDB, (b"\x10" + b"".join(struct.pack(">H", v) for v in qt)) if wide else bytes([0] + qt))
    out += seg(0xC0, struct.pack(">BHHB", 8, h, w, len(factors)) + b"".join(bytes([i + 1, H * 16 + V, 0]) for i, (H, V) in enumerate(factors)))
    out += seg(0xC4, bytes([0] + DCC + DCS)) + seg(0xC4, bytes([0x10] + ACC + ACS))
    def scan(which):
        bits = []
        def put(v, n):
            for i in range(n - 1, -1, -1): bits.append((v >> i) & 1)
        def num(v, s): put(v if v >= 0 else v + (1 << s) - 1, s)
        pred = {c: 0 for c in which}
        def block(c, bx, by):
            co = blocks[c][0][(bx, by)]
            d = co[0] - pred[c]; pred[c] = co[0]; s = abs(d).bit_length(); put(*DC[s]); num(d, s)
            run = 0
            for k in range(1, 64):
                if co[k] == 0: run += 1; continue
                while run > 15: put(*AC[0xF0]); run -= 16
                s = abs(co[k]).bit_length(); put(*AC[run * 16 + s]); num(co[k], s); run = 0
            if run: put(*AC[0])
        if len(which) == 1:
            c = which[0]; H, V = factors[c]
            cw, ch = -(-w * H // hmax), -(-h * V // vmax)
            for by in range(-(-ch // 8)):
                for bx in range(-(-cw // 8)): block(c, bx, by)
        else:
            for y in range(uy):
                for x in range(ux):
                    for c in which:
                        H, V = factors[c]
                        for v in range(V):
                            for hh in range(H): block(c, x * H + hh, y * V + v)
        while len(bits) % 8: bits.append(1)
        data = bytearray()
        for i in range(0, len(bits), 8):
            b = int("".join(map(str, bits[i:i + 8])), 2); data.append(b)
            if b == 255: data.append(0)
        return seg(0xDA, bytes([len(which)]) + b"".join(bytes([c + 1, 0]) for c in which) + b"\x00\x3f\x00") + bytes(data)
    if one_scan: out += scan(list(range(len(factors))))
    else:
        for c in range(len(factors)): out += scan([c])
    return out + b"\xff\xd9"
def own(name, comment, w, h, factors, **kw):
    data = own_jpeg(w, h, factors, len(cases) + 3, **kw)
    back = Image.open(io.BytesIO(data)); back.load()
    cases.append((name, comment, data, w, h, back.tobytes(), back.mode))
own("S440", "colour, chroma at half the height (4:4:0), by this script's own encoder, as are the next five", 19, 21, [(1, 2), (1, 1), (1, 1)])
own("S410", "colour, chroma at a quarter of the width and half the height: samples repeated", 37, 19, [(4, 2), (1, 1), (1, 1)])
own("MIXED", "colour, its two colour components at different sizes (factors 2x2, 2x1 and 1x2)", 21, 19, [(2, 2), (2, 1), (1, 2)])
own("THREE_SCANS", "colour, 4:2:0, a scan for each component: not interleaved, so each has its own blocks only", 35, 21, [(2, 2), (1, 1), (1, 1)], one_scan=False)
own("WIDE_QUANT", "grey, its quantization table of 16 bits a divisor", 13, 11, [(1, 1)], wide=True)
own("GREY_FACTORS", "grey, with sampling factors 2x2, which mean nothing for one component", 21, 19, [(2, 2)])
case("RGB", "red, green and blue as they are, not YCbCr: an Adobe marker says so", 16, 9, "RGB", quality=90, keep_rgb=True)
case("EXIF", "grey, with EXIF and a comment before the image", 9, 9, "L", quality=85, exif=b"Exif\x00\x00MM\x00\x2a\x00\x00\x00\x08\x00\x00\x00\x00\x00\x00", comment=b"a test")
case("TINY", "grey, 8 x 8, quality 50", 8, 8, "L", quality=50)
# Extended sequential: a baseline file whose frame header says so (libjpeg reads both alike).
name, comment, data, w, h, want, mode = cases[1]
i = data.index(b"\xff\xc0")
ext = data[:i] + b"\xff\xc1" + data[i + 2:]
assert Image.open(io.BytesIO(ext)).tobytes() == want
cases.append(("EXTENDED_444", "colour, extended sequential (SOF1), 4:4:4: BASELINE_444 with its frame header's marker changed", ext, w, h, want, mode))
# Files this mod refuses.
bad = []
im = picture(8, 8, "RGB", 1).convert("CMYK"); b = io.BytesIO(); im.save(b, "JPEG"); bad.append(("CMYK", "four components (CMYK)", b.getvalue()))
tiny = cases[-2][2]; assert cases[-2][0] == "TINY" and cases[7][0] == "RESTART_GREY" and cases[1][0] == "BASELINE_444"
i = tiny.index(b"\xff\xc0")
bad.append(("ARITHMETIC", "TINY with its frame header's marker changed to arithmetic coding's (SOF9)", tiny[:i] + b"\xff\xc9" + tiny[i + 2:]))
bad.append(("TWELVE", "TINY with its frame header saying 12 bits a sample", tiny[:i + 4] + b"\x0c" + tiny[i + 5:]))
bad.append(("HUGE", "TINY with its frame header saying 65535 x 65535", tiny[:i + 5] + b"\xff\xff\xff\xff" + tiny[i + 9:]))
j = tiny.index(b"\xff\xc4")
bad.append(("NO_TABLE", "TINY without its first Huffman table", tiny[:j] + tiny[j + 2 + tiny[j + 2] * 256 + tiny[j + 3]:]))
j = tiny.index(b"\xff\xdb")
bad.append(("NO_QUANT", "TINY without its quantization table", tiny[:j] + tiny[j + 2 + tiny[j + 2] * 256 + tiny[j + 3]:]))
k = tiny.index(b"\xff\xda")
bad.append(("NO_SCAN", "TINY without its scan", tiny[:k] + b"\xff\xd9"))
bad.append(("SHORT_SCAN", "TINY with its scan's data cut to 3 bytes", tiny[:k + 2 + tiny[k + 3] + 3] + b"\xff\xd9"))
r = cases[7][2]; k = r.index(b"\xff\xd0")
bad.append(("WRONG_RESTART", "RESTART_GREY with its first restart marker the second's", r[:k] + b"\xff\xd1" + r[k + 2:]))

def markers(d):
    out = []; i = 2
    while i < len(d):
        if d[i] == 0xFF and d[i+1] not in (0, 0xFF):
            out.append("%02X" % d[i+1])
            if 0xD0 <= d[i+1] <= 0xD9: i += 2
            else: i += 2 + d[i+2]*256 + d[i+3]
        else: i += 1
    return out
with open(sys.argv[1] + "/jpeg_files.moddil", "w", newline="\n") as f:
    f.write("//! JPEG files for the tests, as hex, each with the pixels Pillow 12.2 (libjpeg-turbo 3.1) reads\n//! from it. Pillow made the files, from gradients with blocks and some noise.\n\n")
    for name, comment, data, w, h, want, mode in cases:
        f.write(f"/// {comment[0].upper() + comment[1:]}.\npub const {name}: &str = \"{data.hex()}\";\n\npub const {name}_PIXELS: &str = \"{want.hex()}\";\n\n")
    f.write("// Files that are not read.\n\n")
    for name, comment, data in bad:
        f.write(f"/// {comment[0].upper() + comment[1:]}.\npub const {name}: &str = \"{data.hex()}\";\n\n")
with open(sys.argv[1] + "/jpeg_cases.txt", "w", newline="\n") as f:
    for name, comment, data, w, h, want, mode in cases:
        fm = "Grey" if mode == "L" else "Rgb"
        f.write(f"    against(jpeg_files::{name}, jpeg_files::{name}_PIXELS)  // => \"{w} x {h} Format::{fm}, 0 off\"\n    ;\n")
for c in cases: print(c[0], len(c[2]), len(c[5]), " ".join(markers(c[2]))[:150])
