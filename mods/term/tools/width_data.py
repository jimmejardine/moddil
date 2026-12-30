"""Writes `src/widths.moddil`: the characters that take no cell and those that take two, from
Python's `unicodedata`. Run as `python mods/term/tools/width_data.py mods/term/src/widths.moddil`,
then `moddil fmt` the file."""
import unicodedata, sys
def ranges(pred):
    out=[]; start=None
    for cp in range(0x110000):
        ok = pred(cp)
        if ok and start is None: start=cp
        if not ok and start is not None:
            out.append((start,cp-1)); start=None
    if start is not None: out.append((start,0x10FFFF))
    return out
def zero(cp):
    if 0xD800<=cp<=0xDFFF: return False
    c=chr(cp); cat=unicodedata.category(c)
    if cp==0xAD: return False
    if 0x1160<=cp<=0x11FF: return True
    return cat in ('Mn','Me','Cf')
def wide(cp):
    if 0xD800<=cp<=0xDFFF: return False
    return unicodedata.east_asian_width(chr(cp)) in ('W','F') and not zero(cp)
z=ranges(zero); w=ranges(wide)
def arr(name, doc, rs):
    flat=[]
    for a,b in rs: flat+= [a,b]
    lines=[]
    for i in range(0,len(flat),16):
        lines.append("    "+", ".join(str(x) for x in flat[i:i+16])+",")
    return f"/// {doc}\npub(mod) const {name}: [int; {len(flat)}] = [\n"+"\n".join(lines)+"\n];\n"
src=f"""//! Which characters take no cell and which take two, from Unicode {unicodedata.unidata_version}'s data, as Python's
//! `unicodedata` has it: written by `tools/width_data.py`, not by hand.
//! Each table is ranges in order, a first and a last code point each.

/// The version of Unicode the tables are of.
pub(mod) const VERSION: &str = "{unicodedata.unidata_version}";

"""
src+=arr("ZERO","The characters that take no cell: marks that combine (Mn, Me), format characters (Cf, but\n/// the soft hyphen) and the Hangul vowels and finals that join a syllable.",z)+"\n"
src+=arr("WIDE","The characters that take two cells: East_Asian_Width W and F.",w)
open(sys.argv[1],'w',encoding='utf-8').write(src)
print(len(z),len(w),unicodedata.unidata_version)
