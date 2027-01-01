"""Measures which conformance areas each source file of the compiler reaches, for
`python tools/ci.py quick`, and writes it to `tools/reach.json`.

    python tools/reach.py

It builds the conformance suite with coverage, runs each area's tests, and reads which lines
they ran. A file reaches the areas whose tests run a line of it that few areas run (`FEW`), and
for a line more areas run, one of those at least, that which runs most of the file: a line every program runs is held by whichever
area runs. A file that reaches more than half the areas is left out, and a file left out reaches
every area; one that no area runs reaches none.

Run it again when files have been split or moved, or when `quick` runs every area for a file
it need not. It takes a few minutes. The build is in `coverage/` under Cargo's target directory,
which may be removed. What a change broke and this did not foresee is added by hand, to `REACH`
in `tools/ci.py`.

It needs `cargo install --locked cargo-llvm-cov`, and `rustup component add llvm-tools` or
`LLVM_COV` and `LLVM_PROFDATA` naming those two tools, of the version of LLVM that rustc has.
"""

import collections
import concurrent.futures
import json
import os
import re
import shutil
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
TABLE = ROOT / "tools" / "reach.json"
# The most areas that run a line which says something of each of them: a quarter.
FEW = 15
# The suite's tests of itself (`crates/conformance/tests/suite.rs`): no area.
NO_AREA = {"every_area_has_a_test", "every_reference_paragraph_is_cited",
           "the_skip_list_names_runners_and_tests"}


def output(*args, **more):
    return subprocess.run(list(args), stdout=subprocess.PIPE, check=True, encoding="utf-8",
                          cwd=str(ROOT), **more).stdout


def target_directory():
    meta = json.loads(output("cargo", "metadata", "--no-deps", "--format-version", "1"))
    return Path(meta["target_directory"])


def tool(variable, name):
    """The LLVM tool `name`: the one `variable` names, or the toolchain's component."""
    if os.environ.get(variable):
        return os.environ[variable]
    host = re.search(r"^host: (.*)$", output("rustc", "-vV"), re.M).group(1)
    at = Path(output("rustc", "--print", "sysroot").strip()) / "lib/rustlib" / host / "bin"
    found = shutil.which(name, path=str(at))
    if not found:
        sys.exit("no {}: rustup component add llvm-tools, or name it with {}"
                 .format(name, variable))
    return found


def build(target, env):
    """The suite's test executable, built with coverage of the workspace's crates."""
    env = dict(env, CARGO_TARGET_DIR=str(target))
    shown = output("cargo", "llvm-cov", "show-env", env=env)
    env.update(re.findall(r"^(\w+)='?(.*?)'?$", shown, re.M))
    # What is run, not where in the source: the debug information is most of the build's size.
    env.update(CARGO_PROFILE_DEV_DEBUG="0", CARGO_PROFILE_TEST_DEBUG="0")
    told = output("cargo", "test", "-p", "moddil-conformance", "--test", "suite", "--no-run",
                  "--message-format", "json", env=env)
    for line in told.splitlines():
        made = json.loads(line) if line.startswith("{") else {}
        if made.get("executable") and made["target"]["name"] == "suite":
            return made["executable"]
    sys.exit("the suite did not build")


def main():
    if not shutil.which("cargo-llvm-cov"):
        sys.exit("no cargo-llvm-cov: cargo install --locked cargo-llvm-cov")
    target = target_directory() / "coverage"
    cov, profdata = tool("LLVM_COV", "llvm-cov"), tool("LLVM_PROFDATA", "llvm-profdata")
    suite = build(target, dict(os.environ, LLVM_COV=cov, LLVM_PROFDATA=profdata))
    profiles = target / "profiles"
    shutil.rmtree(str(profiles), ignore_errors=True)
    profiles.mkdir(parents=True)
    env = dict(os.environ, LLVM_PROFILE_FILE=str(profiles / "list.profraw"))
    listed = output(suite, "--list", env=env).splitlines()
    tests = [t[:-len(": test")] for t in listed if t.endswith(": test")]
    tests = [t for t in tests if t not in NO_AREA]
    areas = collections.defaultdict(list)
    for test in tests:
        # An area is one test, or, a long one, a module of them (`main::part1`).
        areas[test.split("::")[0].replace("r#", "")].append(test)

    def run(job):
        area, test = job
        env = dict(os.environ, LLVM_PROFILE_FILE=str(profiles / (area + "-%p.profraw")))
        return test, subprocess.run([suite, "--exact", test], env=env, cwd=str(ROOT),
                                    stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                                    encoding="utf-8", errors="replace")

    def lines_run(area):
        """The lines of each of the compiler's files that `area`'s tests ran."""
        merged = profiles / (area + ".profdata")
        raw = [str(p) for p in profiles.glob(area + "-*.profraw")]
        output(profdata, "merge", "-sparse", *raw, "-o", str(merged))
        text = output(cov, "export", "--format=lcov", "--instr-profile=" + str(merged), suite)
        found, file = {}, None
        for line in text.splitlines():
            if line.startswith("SF:"):
                file = source(line[3:])
                found.setdefault(file, set())
            elif line.startswith("DA:"):
                number, count = line[3:].split(",")[:2]
                if count != "0":
                    found[file].add(int(number))
        return area, found

    with concurrent.futures.ThreadPoolExecutor(max(1, (os.cpu_count() or 2) // 2)) as pool:
        jobs = [(a, t) for a, ts in areas.items() for t in ts]
        for test, done in pool.map(run, jobs):
            if done.returncode:
                sys.exit("{} failed:\n{}".format(test, done.stdout[-2000:]))
        ran = dict(pool.map(lines_run, areas))
    shutil.rmtree(str(profiles))
    table = {}
    for file in sorted({f for found in ran.values() for f in found if f}):
        reached = reached_by({a: found.get(file, ()) for a, found in ran.items()})
        if len(reached) <= len(areas) // 2:
            table[file] = " ".join(sorted(reached))
    with open(str(TABLE), "w", encoding="utf-8", newline="\n") as out:
        out.write(json.dumps(table, indent=0) + "\n")
    print("{}: {} files".format(TABLE.relative_to(ROOT).as_posix(), len(table)))


def source(path):
    """The path from the repository's root of a source file of a crate the suite tests; `None`
    for another file."""
    try:
        parts = Path(path).resolve().relative_to(ROOT).parts
    except ValueError:
        return None
    if len(parts) < 4 or parts[0] != "crates" or parts[2] != "src" or parts[1] == "conformance":
        return None
    return "/".join(parts)


def reached_by(ran):
    """The areas a file reaches, by the lines of it that each area ran."""
    at = collections.defaultdict(set)
    for area, lines in ran.items():
        for line in lines:
            at[line].add(area)
    reached = set().union(*[areas for areas in at.values() if len(areas) <= FEW])
    for areas in sorted(at.values(), key=lambda areas: (len(areas), sorted(areas))):
        if not areas & reached:
            reached.add(min(areas, key=lambda area: (-len(ran[area]), area)))
    return reached


if __name__ == "__main__":
    main()
