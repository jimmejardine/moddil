#!/usr/bin/env python3
"""Checks each crate's README, and the map of the crates in `crates/README.md`.

A crate's README (`crates/<name>/README.md`) is what whoever changes the crate reads first. It
opens with five sections, in this order: what the crate is for, what it does not do, where to
start reading, what must stay true, how to check a change. It is also the crate's documentation
(`#![doc = include_str!("../README.md")]`), so `cargo doc` and the file are one text.

This fails for a crate with no README, for one without the five sections, for one whose
documentation is not its README, and for a file, a function or a type that "Where to start
reading" or "What must stay true" names and the repository does not have. `crates/README.md` has
a row for each crate and the graph of what depends on what, made from `cargo metadata`:
`python tools/check_crate_readmes.py --write` writes the graph.
"""
import json
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CRATES = ROOT / "crates"
SECTIONS = [
    "What it is for",
    "What it does not do",
    "Where to start reading",
    "What must stay true",
    "How to check a change",
]
# The sections whose names are checked against the source.
NAMED = {"Where to start reading", "What must stay true"}
START, END = "<!-- crate-graph:start -->", "<!-- crate-graph:end -->"
IDENT = re.compile(r"^[A-Za-z_][A-Za-z0-9_]*(::[A-Za-z_][A-Za-z0-9_]*)*(\(\))?$")
PATH = re.compile(r"^[A-Za-z0-9_./-]+$")


def sections(text):
    """The README's second-level sections, in order: (heading, body)."""
    out = []
    for part in re.split(r"^## ", text, flags=re.M)[1:]:
        head, _, body = part.partition("\n")
        out.append((head.strip(), body))
    return out


def words_of(crate):
    """Every identifier in the crate's Rust sources."""
    words = set()
    for f in crate.rglob("*.rs"):
        words.update(re.findall(r"[A-Za-z_][A-Za-z0-9_]*", f.read_text(encoding="utf-8")))
    return words


def check_crate(crate):
    problems = []
    readme = crate / "README.md"
    if not readme.exists():
        return [f"{crate.name}: no README.md"]
    text = readme.read_text(encoding="utf-8")
    secs = sections(text)
    heads = [h for h, _ in secs[: len(SECTIONS)]]
    if heads != SECTIONS:
        problems.append(f"{crate.name}: README.md opens with {heads}, not with {SECTIONS}")
    root = crate / "src" / "lib.rs"
    if not root.exists():
        root = crate / "src" / "main.rs"
    if '#![doc = include_str!("../README.md")]' not in root.read_text(encoding="utf-8"):
        problems.append(f"{crate.name}: {root.name} does not take its documentation from README.md")
    words = None
    for head, body in secs:
        if head not in NAMED:
            continue
        for span in re.findall(r"`([^`\n]+)`", body):
            if "/" in span or re.search(r"\.(rs|toml|mjs|cjs|md|ebnf)$", span):
                if PATH.match(span) and not ((crate / span).exists() or (ROOT / span).exists()):
                    problems.append(f"{crate.name}: README.md names `{span}`, which is not there")
            elif IDENT.match(span) and not span.startswith("moddil"):
                if words is None:
                    words = words_of(crate)
                name = span.removesuffix("()").split("::")[-1]
                if name not in words:
                    problems.append(
                        f"{crate.name}: README.md names `{span}`, which the crate's sources do not"
                    )
    return problems


def graph():
    """The crates' graph as text: each package and the workspace's packages it depends on."""
    meta = json.loads(
        subprocess.run(
            ["cargo", "metadata", "--no-deps", "--format-version", "1", "--offline"],
            cwd=ROOT, check=True, capture_output=True, text=True,
        ).stdout
    )
    names = {p["name"] for p in meta["packages"]}
    deps = {
        p["name"]: sorted(
            {d["name"] for d in p["dependencies"] if d["name"] in names and d["kind"] is None}
        )
        for p in meta["packages"]
    }
    depth = {}

    def depth_of(n):
        if n not in depth:
            depth[n] = 1 + max((depth_of(d) for d in deps[n]), default=-1)
        return depth[n]

    width = max(len(n) for n in names)
    lines = []
    for n in sorted(names, key=lambda n: (depth_of(n), n)):
        on = ", ".join(d.removeprefix("moddil-") for d in deps[n]) or "(no crate of the workspace)"
        lines.append(f"{n.ljust(width)}  {on}")
    return "```text\n" + "\n".join(lines) + "\n```"


def check_map(write):
    path = CRATES / "README.md"
    text = path.read_text(encoding="utf-8")
    problems = []
    for crate in sorted(p for p in CRATES.iterdir() if (p / "Cargo.toml").exists()):
        if f"({crate.name}/README.md)" not in text:
            problems.append(f"crates/README.md has no row linking to {crate.name}/README.md")
    if START not in text or END not in text:
        return problems + [f"crates/README.md has no {START} … {END} block"]
    before, rest = text.split(START, 1)
    old, after = rest.split(END, 1)
    new = "\n" + graph() + "\n"
    if old != new:
        if write:
            path.write_text(before + START + new + END + after, encoding="utf-8", newline="\n")
            print("crates/README.md: the graph is written")
        else:
            problems.append(
                "crates/README.md: the graph is not `cargo metadata`'s "
                "(python tools/check_crate_readmes.py --write)"
            )
    return problems


def main():
    problems = []
    for crate in sorted(p for p in CRATES.iterdir() if (p / "Cargo.toml").exists()):
        problems += check_crate(crate)
    problems += check_map("--write" in sys.argv)
    for p in problems:
        print(p)
    print(f"crate README problems: {len(problems)}")
    return 1 if problems else 0


if __name__ == "__main__":
    sys.exit(main())
