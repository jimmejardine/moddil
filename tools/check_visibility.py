#!/usr/bin/env python3
"""Finds the functions of the crates that are more visible than their use.

A function marked `pub`, `pub(crate)` or `pub(super)` that nothing names outside its own module
(its file, and the files of the modules within it, which see what is private to it) is private:
what a module offers is then what is used of it. Rust's `unreachable_pub` and `dead_code` do not
see these, since a marked function that is called is neither.

A name is looked for as a word in the sources without their comments and strings, so a function
that shares its name with another is let be: what is reported is never used elsewhere.
`python tools/check_visibility.py --fix` takes the marks away.

What is meant for a caller that is not in these sources is marked where it is declared, with a
comment above it that has `(kept visible)`.
"""
import re
import sys
from collections import defaultdict
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
DECLARED = re.compile(
    r"^(?P<indent>[ \t]*)(?P<vis>pub(?:\((?:crate|super)\))? )"
    r"(?=(?:const )?(?:async )?(?:unsafe )?(?:extern +)?fn (?P<name>\w+))",
    re.M,
)
# A comment, a string, or a character that could be taken for the start of one.
SKIPPED = re.compile(
    r"//[^\n]*|/\*.*?\*/|r(#+)\".*?\"\1|r\"[^\"]*\"|\"(?:\\.|[^\"\\])*\"|'(?:\\.|[^\\'])'", re.S
)
WORD = re.compile(r"[A-Za-z_]\w*")
KEPT = "(kept visible)"


INLINE = re.compile(r"^[ \t]*(?:pub(?:\([^)]*\))? )?mod \w+ \{", re.M)


def inline_modules(code):
    """The modules written within a file, each from its name to its closing brace."""
    spans = []
    for m in INLINE.finditer(code):
        depth = 0
        for b in re.finditer(r"[{}]", code[m.start():]):
            depth += 1 if b[0] == "{" else -1
            if depth == 0:
                spans.append((m.start(), m.start() + b.end()))
                break
    return spans


def own_dir(path):
    """The directory of the modules within the file's module."""
    return path.parent if path.name in ("lib.rs", "main.rs", "mod.rs") else path.with_suffix("")


def main():
    fix = "--fix" in sys.argv
    files = {p: p.read_bytes().decode("utf-8") for p in ROOT.glob("crates/**/*.rs")}
    # The code alone, each skipped part as blanks, so a place in it is one in the file.
    code = {
        p: SKIPPED.sub(lambda m: re.sub(r"[^\n]", " ", m[0]), t) for p, t in files.items()
    }
    used = defaultdict(set)
    for path, text in code.items():
        for word in set(WORD.findall(text)):
            used[word].add(path)
    found = 0
    for path, text in sorted(files.items()):
        within = own_dir(path)
        marks, lines = [], text.split("\n")
        modules = inline_modules(code[path])
        for m in DECLARED.finditer(code[path]):
            # In a module within the file, what the rest of the file uses is not its own.
            around = [(a, b) for a, b in modules if a < m.start() < b]
            if around:
                a, b = max(around)
                rest = code[path][:a] + code[path][b:]
                if re.search(r"\b{}\b".format(m["name"]), rest):
                    continue
            # The attributes and comments on it, upwards.
            above, at = [], text.count("\n", 0, m.start()) - 1
            while at >= 0 and re.match(r"\s*(#\[|//)", lines[at]):
                above.append(lines[at])
                at -= 1
            # What C or compiled code calls is not called here.
            exported = any("export_name" in a or "no_mangle" in a for a in above)
            if exported or any(KEPT in a for a in above):
                continue
            if all(p == path or within in p.parents for p in used[m["name"]]):
                marks.append(m)
        found += len(marks)
        for m in marks:
            line = text.count("\n", 0, m.start()) + 1
            shown = path.relative_to(ROOT).as_posix()
            print("{}:{}: `{}` is `{}`, and only its own module uses it".format(
                shown, line, m["name"], m["vis"].strip()))
        if fix and marks:
            for m in reversed(marks):
                text = text[: m.start("vis")] + text[m.end("vis"):]
            path.write_bytes(text.encode("utf-8"))
    done = ", made private" if fix and found else ""
    print("functions more visible than their use: {}{}".format(found, done))
    return 1 if found and not fix else 0


if __name__ == "__main__":
    sys.exit(main())
