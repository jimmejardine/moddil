"""Checks that comments and the specs' prose are within the width the code is: 100 columns.
`rustfmt` and `moddil fmt` leave a comment as it is written.

Checked: each line that is a comment, in the Rust and the Moddil sources, and the prose of
`specs/*.md`. Not a table, a heading, a code block, an expectation of a test (`// =>`, `//~`), or
a line with nowhere to break it (a long address).

    python tools/check_width.py            # lists the lines that are wider
    python tools/check_width.py --write    # breaks them, and the rest of their paragraphs
"""

import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
WIDTH = 100
SOURCES = ["crates", "mods", "tour", "examples", "conformance", "reference/2027"]

# A comment's marker, and the space before it.
MARK = re.compile(r"(\s*//[/!]?)(?=\s|$)")
# What starts an item of a list, which the lines after it are indented past.
ITEM = re.compile(r"(\s*)((?:[-*+]|\d+[.)])\s+)?")
COVERS = " covers: "
# What would be read as something else at the start of a line.
STARTS = re.compile(r"([-*+>|=~]|#+|\d+[.)])$|[`~]{3}|[|]|=>|~")


def lines_of(path):
    """The lines of the file, each `(mark, text)`: for a source, a comment's marker and what
    follows it (`None` for a line that is no comment); for a document, no marker."""
    source = path.suffix != ".md"
    out = []
    for line in path.read_text(encoding="utf-8").split("\n"):
        if not source:
            out.append(("", line))
            continue
        m = MARK.match(line)
        out.append((m.group(1), line[m.end():]) if m else (None, line))
    return out


def prose(lines):
    """For each line, whether it is prose: not code, a table, a heading or an expectation."""
    fenced = False
    before = None
    out = []
    for mark, text in lines:
        if mark is None or mark != before:
            fenced = False
        before = mark
        bare = text.strip()
        if mark is not None and bare.startswith(("```", "~~~")):
            fenced = not fenced
            out.append(False)
            continue
        out.append(mark is not None and not fenced and bare != ""
                   and not bare.startswith(("|", "#", "=>", "<!--")))
    return out


def breakable(text, room):
    """Whether `text` has a space to break it at with its first part within `room`."""
    start = ITEM.match(text).end()
    return " " in text[start:room + 1].strip() or text.startswith(COVERS)


def wide(mark, text):
    return len(mark + text) > WIDTH and breakable(text, WIDTH - len(mark))


def wrapped(words, first, rest, room):
    """`words` in lines of at most `room` columns, the first after `first`, the others after
    `rest`. No line starts with a word that would make it an item or a heading."""
    out = []
    line = []
    lead = first
    for w in words:
        if line and len(lead + " ".join(line + [w])) > room:
            carry = [w]
            while STARTS.match(carry[0]) and len(line) > 1:
                carry.insert(0, line.pop())
            out.append(lead + " ".join(line))
            line = carry
            lead = rest
        else:
            line.append(w)
    out.append(lead + " ".join(line))
    return out


def rewritten(lines):
    """The lines with each wide one broken, and its paragraph after it."""
    is_prose = prose(lines)
    out = []
    i = 0
    while i < len(lines):
        mark, text = lines[i]
        if not (is_prose[i] and wide(mark, text)):
            out.append((mark, text))
            i += 1
            continue
        room = WIDTH - len(mark)
        if text.startswith(COVERS):
            ids = [w.rstrip(",") for w in text[len(COVERS):].split()]
            row = []
            for n in ids:
                if row and len(COVERS + ", ".join(row + [n])) > room:
                    out.append((mark, COVERS + ", ".join(row)))
                    row = []
                row.append(n)
            out.append((mark, COVERS + ", ".join(row)))
            i += 1
            continue
        m = ITEM.match(text)
        first = m.group(0)
        rest = " " * len(first)
        words = text[m.end():].split()
        j = i + 1
        # The rest of the paragraph: up to another item, another indentation or what is no
        # prose, or a line ended on purpose by two spaces.
        while (j < len(lines) and is_prose[j] and lines[j][0] == mark
               and not lines[j - 1][1].endswith("  ")
               and not ITEM.match(lines[j][1]).group(2)
               and ITEM.match(lines[j][1]).group(1) == rest):
            words += lines[j][1].split()
            j += 1
        new = wrapped(words, first, rest, room)
        new[-1] += "  " if lines[j - 1][1].endswith("  ") else ""
        out += [(mark, t) for t in new]
        i = j
    return out


def files():
    listed = subprocess.run(["git", "ls-files", "--cached", "--others", "--exclude-standard",
                             *SOURCES], cwd=ROOT, capture_output=True, text=True,
                            encoding="utf-8", check=True).stdout.split("\n")
    sources = (ROOT / p for p in listed if p.endswith((".rs", ".moddil")))
    return [p for p in sources if p.is_file()] + sorted((ROOT / "specs").glob("*.md"))


def main():
    write = "--write" in sys.argv[1:]
    found = 0
    for path in files():
        lines = lines_of(path)
        at = [i for i, p in enumerate(prose(lines)) if p and wide(*lines[i])]
        if not at:
            continue
        if write:
            crlf = b"\r\n" in path.read_bytes()
            text = "\n".join((mark or "") + t for mark, t in rewritten(lines))
            path.write_text(text, encoding="utf-8", newline="\r\n" if crlf else "\n")
            continue
        for i in at:
            print("{}:{}: {} columns".format(path.relative_to(ROOT).as_posix(), i + 1,
                                             len("".join(lines[i]))))
        found += len(at)
    print("lines over {} columns: {}".format(WIDTH, found))
    if found:
        print("`python tools/check_width.py --write` breaks them")
    return 1 if found else 0


if __name__ == "__main__":
    sys.exit(main())
