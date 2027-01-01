"""The single definition of CI for this repository.

The GitHub workflows in .github/workflows/ (checks.yml and test-*.yml) call this script step by
step, and the same script runs locally, so the two cannot drift.

    python tools/ci.py                 every step, here
    python tools/ci.py clippy test     chosen steps, here
    python tools/ci.py quick [AREA...] the quick check, while working: what the changes affect
    python tools/ci.py --wsl           every step inside WSL (Linux), on this same checkout
    python tools/ci.py --all           here, then inside WSL

Steps: fmt, clippy, deny, test, verify, tour, examples, links, grammars. Compatible with Python 3.8 (WSL's Ubuntu 20.04).

`verify` runs the tests that run compiled code (the conformance suite, and the native and WASM
back ends' own) with `MODDIL_VERIFY_ELIDED` set, in a debug build: each check the compiler
proved and would leave out is kept, and traps as a bug in moddil if it fails
(`crates/mir/README.md`: Checks a condition proves). The other crates' tests are not run so:
they run no compiled code, or (`moddil-mir`'s) show the bodies the pass leaves, which differ
by design when the checks are kept.

Four more run only when named: `loom`, the runtime's protocols between threads (each module's
`model` tests) checked under `loom` (every order) and `shuttle` (random orders); `tsan`, the
runtime's and scheduler's tests and the stress suite's parallel runs (tasks on the workers, their
compiled code instrumented too) under ThreadSanitizer, on Linux with a nightly toolchain
(`ci.py --wsl tsan`); `bench`, the runtime's benchmarks, what each operation costs under each
runtime, failing one past its ceiling in crates/bench/benches/runtime/budgets.toml, then the
compiled code's, what each kernel's operation costs and what compiling it took with each backend
(a column a backend, and each other backend's cost as a ratio of the first's), every run's
result checked, failing one past its ceiling in crates/bench/benches/compiled/budgets.toml
twice running (the tables are left in target/bench.csv and target/bench-compiled.csv); and
`scaling`, the benchmarks whose work spreads over the workers under the parallel runtime with
2, 4, 8 ... workers up to one a core, written to target/bench-scaling.csv.

`quick` is not one of them: it checks what the uncommitted changes (`git status`) affect. It
runs `cargo fmt`, the layout check on the changed `.moddil` files, the tests of each changed
crate, and the conformance areas the changes reach (on every implementation): those whose
files changed, those the table `REACH` below gives a changed file of the compiler (every
area, for a file it has no line for, and for the prelude and the core mods), and those with a
test that depends on a changed mod. For a changed mod, example or the tour it runs the CLI's
tests of its projects too. It says what it chose; name more areas, or a package, after it:
`ci.py quick borrows comparison moddil-mir`. It leaves out the CLI's other tests (its
commands, the projects of what did not change, the browser and Python tests), `random_edits`,
clippy, deny, links, `tour`, `examples` and `grammars`: run the steps themselves before
committing.

The `test` step checks the standard mods once with the `moddil` it built before the tests
start (`prime`), so the tests' `moddil` processes find them in its cache of checked mods.

There are no doc tests: the examples in the crates' documentation are text, not Rust.
This script never installs anything; when a tool is missing it says how to install it.
"""

import hashlib
import json
import os
import re
import shutil
import socket
import subprocess
import sys
import tempfile
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
TOOLCHAIN = "1.100.0"  # keep in step with rust-toolchain.toml
WSL_DISTRO = os.environ.get("MODDIL_WSL_DISTRO", "Ubuntu-20.04")
IN_CI = os.environ.get("CI") == "true"


class Skip(Exception):
    """A step that cannot run here; fatal on CI, a warning locally."""


def run(*args, env=None):
    print("$ " + " ".join(args), flush=True)
    full_env = dict(os.environ, **env) if env else None
    return subprocess.call(list(args), cwd=str(ROOT), env=full_env) == 0


def captured(*args):
    """As `run`, with what the command printed kept, not shown: the finished process."""
    print("$ " + " ".join(args), flush=True)
    return subprocess.run(list(args), cwd=str(ROOT), stdout=subprocess.PIPE,
                          stderr=subprocess.PIPE, universal_newlines=True)


def has_cargo_tool(name):
    return shutil.which("cargo-" + name) is not None


def nextest():
    """Whether cargo-nextest is here; if not, says so, and that `cargo test` runs instead."""
    if has_cargo_tool("nextest"):
        return True
    print("(cargo-nextest not installed; using cargo test. "
          "Install it with: cargo install --locked cargo-nextest)")
    return False


def toolchains():
    """The installed toolchains' names. Asked outside the repository: inside it,
    rust-toolchain.toml makes rustup install the pinned one, and nothing here installs."""
    return subprocess.run(["rustup", "toolchain", "list"], stdout=subprocess.PIPE,
                          universal_newlines=True, cwd=str(Path.home())).stdout.splitlines()


_cli = []


def cli_path():
    """Where Cargo puts the `moddil` command it builds."""
    meta = subprocess.run(["cargo", "metadata", "--no-deps", "--format-version", "1"],
                          stdout=subprocess.PIPE, universal_newlines=True, cwd=str(ROOT)).stdout
    exe = "moddil.exe" if os.name == "nt" else "moddil"
    return Path(json.loads(meta)["target_directory"]) / "debug" / exe


def moddil(*args):
    """The command line of the `moddil` command with `args`, the CLI built first (once)."""
    if not _cli:
        if not run("cargo", "build", "-q", "-p", "moddil"):
            sys.exit("the `moddil` command did not build")
        _cli.append(str(cli_path()))
    return [_cli[0], *args]


# The repository's Moddil sources kept in `moddil fmt`'s layout. The grammar's corpus
# (`reference/grammar/tests/`) is left as written: its cases are the grammar's, layout and all.
LAID_OUT = [
    "reference/2027/prelude",
    "reference/2027/core",
    "mods",
    "tour",
    "examples",
    "conformance",
    "crates/bench/benches",
]


def moddil_layout(paths):
    """Whether the `.moddil` files `paths` name (files, or directories walked for them) are in
    `moddil fmt`'s layout. By the formatter's own example, which is `moddil fmt`: the CLI, with
    both backends, is not built for it."""
    return run("cargo", "run", "-q", "-p", "moddil-fmt", "--example", "fmt", "--",
               "--check", *paths)


def step_fmt():
    # The code's layout, and then what neither formatter touches: how wide a comment and the
    # specs' prose are.
    return (run("cargo", "fmt", "--all", "--check") and moddil_layout(LAID_OUT)
            and run(sys.executable, "-X", "utf8", "tools/check_width.py"))


def step_clippy():
    return run("cargo", "clippy", "--workspace", "--all-targets", "--", "-D", "warnings")


def step_deny():
    if not has_cargo_tool("deny"):
        raise Skip("cargo-deny is not installed: cargo install --locked cargo-deny")
    return run("cargo", "deny", "check")


def step_doc():
    # The crates' documentation builds, with no link in it that leads nowhere.
    return run("cargo", "doc", "--workspace", "--no-deps", env={"RUSTDOCFLAGS": "-D warnings"})


def step_machete():
    # No crate names a dependency it does not use.
    if not has_cargo_tool("machete"):
        raise Skip("cargo-machete is not installed: cargo install --locked cargo-machete")
    return run("cargo", "machete")


def step_typos():
    # Spelling, of the sources and the documents: `_typos.toml` lists the words that are right.
    if shutil.which("typos") is None:
        raise Skip("typos is not installed: cargo install --locked typos-cli")
    return run("typos")


# The mods the CLI's tests' programs depend on, each checked once before the tests start:
# the umbrella of the standard mods, and the mods it does not have.
PRIMED = ["mods/moddil", "mods/remote", "mods/prop"]


def prime():
    """Checks the standard mods with the `moddil` the tests run, so its cache of checked mods
    has them before the tests start. The cache is a compiler's own (`crates/interp`:
    `checked`), so a `moddil` built again starts with none, and each of the tests that run at
    once, a `moddil` process on a program of the standard mods, checked all of them itself:
    ten seconds alone, near thirty beside the others. The tests' `moddil` is the one the
    workspace's tests are built with, not `cargo build -p moddil`'s (their features differ),
    so it is run where the tests' build left it. A check that fails here fails in the tests."""
    exe = cli_path()
    if exe.is_file():
        for mod in PRIMED:
            run(str(exe), "check", mod)


def step_test():
    # The runtime library `moddil build` links with, which nothing else builds (its tests are
    # the CLI's).
    if not run("cargo", "build", "-q", "-p", "moddil-rt-main"):
        return False
    if nextest():
        tests = ["cargo", "nextest", "run", "--workspace"]
    else:
        # The tests, not the benchmark `--all-targets` would run with them.
        tests = ["cargo", "test", "--workspace", "--lib", "--bins", "--tests"]
    if not run(*tests, "--no-run"):
        return False
    prime()
    return run(*tests)


# The packages whose tests run compiled code, for `verify`.
VERIFIED = ["moddil-conformance", "moddil-native", "moddil-wasm"]


def step_verify():
    packages = [arg for p in VERIFIED for arg in ("-p", p)]
    env = {"MODDIL_VERIFY_ELIDED": "1"}
    if nextest():
        return run("cargo", "nextest", "run", *packages, env=env)
    return run("cargo", "test", *packages, "--lib", "--bins", "--tests", env=env)


# The crates every program goes through: a change to the sources of one reaches every
# conformance area, unless `REACH` says which.
COMPILER = {"moddil-syntax", "moddil-sema", "moddil-mir", "moddil-layout", "moddil-lower",
            "moddil-interp", "moddil-native", "moddil-wasm", "moddil-llvm", "moddil-rt"}
EVERY_AREA = "*"
# What a change reaches, for `quick`: the conformance areas that hold what is under a path
# (a file, or a directory with all beneath it) to the reference. A changed file runs the
# areas of every line it is under; a source file of a `COMPILER` crate under no line, every
# area, as do the prelude and the core mods, which every program is built on. `quick` prints
# what it chose. A line is a claim that a change there cannot break another area: add one
# when that is known, and add an area to one when a change there broke it.
REACH = {
    "crates/mir/src/ownership": "borrows boxes closures iteration linear ownership rc "
                                "refinements slices views",
    "crates/mir/src/ownership.rs": "borrows boxes closures iteration linear ownership rc "
                                   "refinements slices views",
    "crates/mir/src/linear.rs": "linear ownership",
    "crates/mir/src/effects.rs": "alloc concurrency effects",
    "crates/mir/src/lengths.rs": "arrays comptime generics",
    "crates/sema/src/exhaust.rs": "enums match patterns",
    "crates/sema/src/units.rs": "numbers units",
    "crates/sema/src/check/units.rs": "numbers units",
    "crates/sema/src/collect/units.rs": "numbers units",
    "crates/sema/src/derive.rs": "comptime derive",
    "crates/sema/src/collect/templates.rs": "comptime derive",
    "crates/sema/src/lower/templates.rs": "comptime derive",
    "crates/sema/src/reflect.rs": "comptime derive",
    "crates/sema/src/components.rs": "components",
    "crates/sema/src/constfold.rs": "arrays comptime literals numbers",
    "crates/sema/src/constvalue.rs": "arrays comptime literals numbers",
    "crates/sema/src/check/comptime.rs": "arrays comptime literals numbers",
    "crates/sema/src/collect/tags.rs": "comptime literals",
    "crates/sema/src/collect/attrs.rs": "attributes",
    "crates/sema/src/check/closures.rs": "closures",
    "crates/sema/src/check/contracts.rs": "contracts refinements",
    "crates/sema/src/check/errors.rs": "errors",
    "crates/sema/src/check/linear.rs": "linear",
    "crates/sema/src/check/lent.rs": "borrows views",
    "crates/sema/src/check/operators.rs": "arithmetic bitwise comparison logic numbers operators",
    "crates/sema/src/check/patterns.rs": "match patterns",
    "crates/sema/src/lower/patterns.rs": "match patterns",
    "crates/sema/src/check/placement.rs": "alloc boxes",
    "crates/sema/src/modules.rs": "modules names",
    "crates/sema/src/validate/modules.rs": "modules names",
    "crates/sema/src/validate/effects.rs": "effects",
    "crates/sema/src/validate/entry.rs": "items main",
    "crates/sema/src/wrap.rs": "wrappers",
    "crates/sema/src/lower/wrappers.rs": "wrappers",
    "crates/sema/src/lower/property.rs": "items",
    "crates/interp/src/natives/simd.rs": "simd",
    "crates/interp/src/natives/text.rs": "text",
    "crates/interp/src/machine/tasks.rs": "concurrency",
    "crates/interp/src/machine/ffi.rs": "ffi",
    "crates/wasm/src/clif_simd.rs": "simd",
    "crates/layout/src/c_abi.rs": "ffi",
    "crates/rt/src/channels.rs": "concurrency gpu main os",
    "crates/rt/src/os_calls.rs": "concurrency gpu main os",
    "crates/rt/src/gpu_calls.rs": "gpu",
    "crates/gpu/src": "gpu",
    "crates/ffi/src": "ffi",
    "crates/sched/src": "concurrency",
    "crates/os/src": "main os",
    "reference/2027/prelude": EVERY_AREA,
    "reference/2027/core": EVERY_AREA,
}
# The CLI's tests of the projects, which name each project's test for its directory.
PROJECTS = ROOT / "crates" / "moddil" / "tests" / "projects.rs"
# Files every package depends on: a change to one runs every package's tests.
WORKSPACE_FILES = {"Cargo.toml", "Cargo.lock", "rust-toolchain.toml"}
SUITE = ROOT / "conformance" / "2027"
# The suite's checks of itself (`crates/conformance/tests/suite.rs`).
AREA_LIST_TEST = "every_area_has_a_test"
SKIP_LIST_TEST = "the_skip_list_names_runners_and_tests"
SKIP_LIST = "conformance/2027/skips.toml"
COVERAGE_TEST = "every_reference_paragraph_is_cited"


def packages():
    """Each crate's directory under crates/, and its package name."""
    found = {}
    for toml in sorted((ROOT / "crates").glob("*/Cargo.toml")):
        m = re.search(r'^name\s*=\s*"([^"]+)"', toml.read_text(encoding="utf-8"), re.M)
        if m:
            found[toml.parent.name] = m.group(1)
    return found


def areas():
    return sorted(p.name for p in SUITE.iterdir() if p.is_dir())


def reach(path, crates):
    """The conformance areas a change to `path` reaches by `REACH`, and why: `None` for a
    path that is no source of the compiler and that `REACH` has no line for."""
    under = [at for at in REACH if path == at or path.startswith(at + "/")]
    if under:
        found = set()
        for at in under:
            found |= set(areas()) if REACH[at] == EVERY_AREA else set(REACH[at].split())
        return found, "`REACH` has {}".format(", ".join(sorted(under)))
    parts = path.split("/")
    source = (len(parts) > 3 and parts[0] == "crates" and parts[2] == "src"
              and parts[-1] != "tests.rs" and "snapshots" not in parts)
    if source and crates.get(parts[1]) in COMPILER:
        return set(areas()), "`REACH` has no line for it"
    return None


def mod_users(mod):
    """The conformance areas with a test that depends on the standard mod `mod`: by its
    manifest, or through the umbrella `mods/moddil` if that has the mod."""
    names = [mod]
    umbrella = (ROOT / "mods" / "moddil" / "moddil.toml").read_text(encoding="utf-8")
    if '"../{}"'.format(mod) in umbrella:
        names.append("moddil")
    found = set()
    for manifest in SUITE.glob("*/**/moddil.toml"):
        text = manifest.read_text(encoding="utf-8")
        if any('mods/{}"'.format(n) in text for n in names):
            found.add(manifest.relative_to(SUITE).parts[0])
    return found


def project_tests(path):
    """The CLI's tests (`PROJECTS`) of the projects in the directory `path` is in: that of
    a mod, an example or the tour."""
    top = "/".join(path.split("/")[:2]) + "/"
    listed = re.findall(r'(\w+) => "([^"]+)"', PROJECTS.read_text(encoding="utf-8"))
    return {name for name, at in listed if (at + "/").startswith(top)}


def changed_paths():
    """The paths `git status` lists, both sides of a rename, with forward slashes."""
    out = subprocess.run(["git", "status", "--porcelain", "-uall"], stdout=subprocess.PIPE,
                         universal_newlines=True, cwd=str(ROOT)).stdout
    paths = []
    for line in out.splitlines():
        for part in line[3:].split(" -> "):
            paths.append(part.strip().strip('"'))
    return paths


def affected(paths, targets):
    """What `quick` runs for the changed `paths` and the named `targets`: the packages whose
    tests run, the conformance areas, the suite's own checks, the changed `.moddil` files, the
    CLI's tests of the changed projects, and notes: what reached which areas, and what it
    leaves to other steps."""
    crates = packages()
    names = set(crates.values())
    pkgs, run_areas, meta, moddil_files, notes = set(), set(), set(), set(), set()
    projects = set()
    for path in paths:
        parts = path.split("/")
        reached = reach(path, crates)
        if reached:
            found, why = reached
            run_areas |= found
            every = len(found) == len(areas())
            notes.add("{} reaches {} ({})".format(
                path, "every area" if every else ", ".join(sorted(found)), why))
        if path.endswith(".moddil") and any(path.startswith(src + "/") for src in LAID_OUT):
            if (ROOT / path).is_file():
                moddil_files.add(path)
        if path in WORKSPACE_FILES or parts[0] == ".config":
            pkgs |= names - {"moddil"}
        elif parts[0] == "crates" and len(parts) > 2 and parts[1] in crates:
            name = crates[parts[1]]
            if name == "moddil":
                notes.add("the CLI changed: its tests run in the `test` step")
            else:
                pkgs.add(name)
        elif path == SKIP_LIST:
            meta.add(SKIP_LIST_TEST)
            notes.add("the skip list changed: name the areas of its tests, "
                      "e.g. `ci.py quick simd`")
        elif parts[:2] == ["conformance", "2027"] and len(parts) > 3:
            if (SUITE / parts[2]).is_dir():
                run_areas.add(parts[2])
            meta.add(AREA_LIST_TEST)
        elif parts[:2] == ["reference", "grammar"]:
            pkgs |= {"moddil-grammar", "moddil-syntax"}
        elif parts[:2] == ["reference", "2027"] and path.endswith(".md"):
            meta.add(COVERAGE_TEST)
        elif parts[0] in ("mods", "tour", "examples") and len(parts) > 2:
            # Its own projects' tests, with the CLI, and the areas whose tests depend on it.
            mine = project_tests(path)
            users = mod_users(parts[1]) if parts[0] == "mods" else set()
            projects |= mine
            run_areas |= users
            notes.add("{}/{} changed: {} ran; what else depends on it runs in the `test`, "
                      "`tour` and `examples` steps".format(
                          parts[0], parts[1],
                          ", ".join(["the CLI's tests " + t + "::" for t in sorted(mine)]
                                    + ["area " + a for a in sorted(users)]) or "nothing"))
    for t in targets:
        if t in names:
            pkgs.add(t)
        else:
            run_areas.add(t)
    return pkgs, run_areas, meta, sorted(moddil_files), sorted(projects), sorted(notes)


def bad_targets(targets):
    names = set(packages().values())
    known = set(areas())
    return [t for t in targets if t not in names and t not in known]


def step_quick(targets=()):
    # The CLI (`crates/moddil`) is built only for a change to a mod, an example or the tour,
    # whose projects' tests it runs: its other tests build and run whole projects, in
    # browsers and Python too, and the layout check uses the formatter's example instead.
    pkgs, run_areas, meta, moddil_files, projects, notes = affected(changed_paths(), targets)
    ok = run("cargo", "fmt", "--all", "--check")
    if moddil_files:
        ok = moddil_layout(moddil_files) and ok
    suite = sorted(run_areas) + sorted(meta)
    if len(run_areas) == len(areas()):
        print("quick: every conformance area")
    elif run_areas:
        print("quick: the conformance areas " + ", ".join(sorted(run_areas)))
    if projects:
        # The runtime library the projects' native tests link with.
        ok = run("cargo", "build", "-q", "-p", "moddil-rt-main") and ok
    if not pkgs and not suite and not projects:
        print("nothing the changes affect has tests here")
    elif nextest():
        filters = ["package({})".format(p) for p in sorted(pkgs)]
        if projects:
            filters.append("(package(moddil) & binary(projects) & test(/^({})::/))"
                           .format("|".join(projects)))
            pkgs = pkgs | {"moddil"}
        if suite:
            # An area is one test, or, a long one, a module of them (`main::part1`).
            filters.append("(package(moddil-conformance) & test(/^(r#)?({})(::.*)?$/))"
                           .format("|".join(suite)))
        selected = sorted(pkgs | ({"moddil-conformance"} if suite else set()))
        args = ["cargo", "nextest", "run"]
        for p in selected:
            args += ["-p", p]
        expr = "({}) & not test(random_edits)".format(" | ".join(filters))
        ok = run(*args, "-E", expr) and ok
    else:
        # `random_edits` included: `cargo test` has no filter to leave it out with.
        for p in sorted(pkgs):
            ok = run("cargo", "test", "-p", p, "--lib", "--bins", "--tests") and ok
        if suite:
            # By a part of their names, as a long area is several tests (`main::part1`): an
            # area whose name has another's in it runs with it.
            ok = run("cargo", "test", "-p", "moddil-conformance", "--test", "suite", "--",
                     *suite) and ok
        if projects:
            ok = run("cargo", "test", "-p", "moddil", "--test", "projects", "--",
                     *[name + "::" for name in projects]) and ok
    for n in notes:
        print("note: " + n)
    return ok


def step_tour():
    # The standard mods check together through the umbrella mod
    # mods/moddil, which nothing else checks as a whole. The tour itself, tour/shorty, is checked
    # and its tests run in the test step (crates/moddil/tests/projects.rs).
    return run(*moddil("check", "mods/moddil"))


def gives(what, out, value):
    """Whether the finished process `out` succeeded and printed `value`, after what the program
    itself wrote to standard output; if not, says what `what` gave instead."""
    printed = out.stdout.strip()
    if out.returncode == 0 and printed.splitlines()[-1:] == [value]:
        return True
    print("{} gave {!r} (exit {}), not {}".format(what, printed, out.returncode, value))
    print(out.stderr)
    return False


def mandelbulb():
    # The Mandelbulb's CPU preview (specs/examples/mandelbulb.md) lights the same 386 pixels on
    # every platform (floats are IEEE 754, their functions from libm). Its tests run in the test
    # step (crates/moddil/tests/projects.rs).
    return gives("the preview", captured(*moddil("run", "examples/mandelbulb")), "386")


def fmsynth():
    # The FM synthesizer, a voice at a time and in `Simd` lanes (examples/fmsynth): its demo's
    # WAV, written natively and in WASM, the same bytes, and its sample sum the expected one.
    with tempfile.TemporaryDirectory() as tmp:
        wavs = []
        for runner in ([], ["--wasm"]):
            wav = os.path.join(tmp, "demo{}.wav".format(len(wavs)))
            out = captured(*moddil("run", *runner, "examples/fmsynth", "--",
                                   "--out", wav, "--buffers", "40"))
            if not gives("the synthesizer", out, "43254"):
                return False
            for line in out.stdout.splitlines()[-11:-1]:
                print(line)
            wavs.append(Path(wav).read_bytes())
    if wavs[0] != wavs[1]:
        print("the synthesizer's WAV differs between native and WASM")
        return False
    return True


def rewrite(path, change):
    """The file at `path` with its text replaced by `change` of it."""
    path.write_text(change(path.read_text(encoding="utf-8")), encoding="utf-8")


def free_port():
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def orders():
    # The distributed example (examples/orders) under each of its topologies: every component in
    # one process, in a simulated network, and a process each over HTTP. The receipts and their
    # total are the same under all three.
    with tempfile.TemporaryDirectory() as work:
        # The processes listen on free ports, not the fixed ones topology.toml gives, as another
        # run on the machine may hold those: a copy of the example with them rewritten.
        copy = Path(work) / "orders"
        shutil.copytree(str(ROOT / "examples" / "orders"), str(copy))
        mods = (ROOT / "mods").as_posix()
        rewrite(copy / "moddil.toml", lambda t: t.replace('"../../mods/', '"' + mods + "/"))
        for fixed in ["47811", "47812"]:
            free = "127.0.0.1:{}".format(free_port())
            rewrite(copy / "topology.toml", lambda t: t.replace("127.0.0.1:" + fixed, free))
        outputs = []
        for topology in ["dev", "sim", "local"]:
            out = captured(*moddil("run", "--topology", topology, str(copy)))
            if not gives("the orders under `{}`".format(topology), out, "3336"):
                return False
            outputs.append([l for l in out.stdout.splitlines()
                            if " x " in l or l.startswith("refused")])
    if not outputs[0] or any(o != outputs[0] for o in outputs):
        print("the orders' receipts differ between topologies:", outputs)
        return False
    return True


def step_examples():
    # Each runs whatever the others did.
    return all([mandelbulb(), fmsynth(), orders()])


def step_links():
    # The documents' links, then each crate's README and the map of the crates.
    links = run(sys.executable, "-X", "utf8", "tools/check_spec_links.py")
    readmes = run(sys.executable, "-X", "utf8", "tools/check_crate_readmes.py")
    return links and readmes


def step_grammars():
    # The files generated from reference/grammar/moddil.ebnf are current; Lark and tree-sitter
    # accept every corpus case and sample (tools/check_grammars.py); and the hand-written parser
    # agrees with the grammar's recogniser on 10000 random edits of the corpus.
    current = run("cargo", "run", "--release", "-q", "-p", "moddil-grammar", "--", "generate", "--check")
    tools = run(sys.executable, "-X", "utf8", "tools/check_grammars.py")
    parser = run("cargo", "test", "--release", "-q", "-p", "moddil-syntax", "--test", "corpus",
                 "random_edits", env={"MODDIL_EDITS": "10000"})
    return current and tools and parser


def step_loom():
    # Each its own build, as the `cfg` changes what the runtime is built from.
    ok = True
    for tool in ["loom", "shuttle"]:
        ok = run("cargo", "test", "-q", "-p", "moddil-rt", "--lib", "model",
                 "--target-dir", str(ROOT / "target" / tool),
                 env={"RUSTFLAGS": "--cfg moddil_" + tool, "RUST_MIN_STACK": "16777216"}) and ok
    return ok


def step_tsan():
    if not sys.platform.startswith("linux"):
        raise Skip("ThreadSanitizer runs on Linux here: `ci.py --wsl tsan`")
    if not any(name.startswith("nightly-") for name in toolchains()):
        raise Skip("ThreadSanitizer needs a nightly toolchain: rustup toolchain install nightly "
                   "--profile minimal --component rust-src; rustup target add "
                   "wasm32-unknown-unknown --toolchain nightly")
    # The sanitizer for the host's code only: the WASM runtime the build script makes has none.
    # The runtime tells it of the switches between tasks' stacks (`moddil_tsan`); it keeps no
    # calls' stack across them, so it is built without its function entries and exits, and a
    # report gives each access's function alone. The JIT's code tells it of its accesses too
    # (`moddil_tsan`: crates/native/src/tsan.rs), but has no symbols: a report gives its
    # functions' addresses.
    target = Path(os.environ.get("CARGO_TARGET_DIR", str(ROOT / "target"))) / "tsan"
    env = {"CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS":
           "-Zsanitizer=thread -Cllvm-args=-tsan-instrument-func-entry-exit=0 --cfg moddil_tsan",
           "TSAN_OPTIONS": "halt_on_error=1"}
    common = ["cargo", "+nightly", "test", "-q", "-Zbuild-std", "--target",
              "x86_64-unknown-linux-gnu", "--target-dir", str(target)]
    own = run(*common, "-p", "moddil-rt", "-p", "moddil-sched", "--lib", env=env)
    # Tasks on the parallel runtime's workers: the stress suite's trees and spinning tasks.
    tasks = run(*common, "-p", "moddil-conformance", "--test", "stress", "in_parallel",
                env=dict(env, MODDIL_STRESS_TREES="6", MODDIL_STRESS_SEEDS="150"))
    return own and tasks


BENCHES = ROOT / "crates" / "bench" / "benches"
# The row of the runtime's table that is the machine's measure (`HANDOFF` in benches/runtime.rs).
HANDOFF = "a thread's hand-off by the OS"


def budgets():
    """The ceilings of the runtime's `budgets.toml`: each benchmark's (sim, parallel), in ns an
    operation, and how many of the machine's thread hand-offs an operation may cost under the
    parallel runtime instead (0 for a benchmark that names none)."""
    out = {}
    for line in (BENCHES / "runtime" / "budgets.toml").read_text(encoding="utf-8").splitlines():
        m = re.match(r'^"(.+)" = \[([0-9.]+), ([0-9.]+)(?:, ([0-9.]+))?\]$', line.strip())
        if m:
            out[m.group(1)] = (float(m.group(2)), float(m.group(3)), float(m.group(4) or 0))
    return out


def compiled_budgets():
    """The ceilings of the compiled code's `budgets.toml`: for each backend with a section,
    each kernel's (ns an operation, ms to compile it)."""
    out = {}
    backend = None
    for line in (BENCHES / "compiled" / "budgets.toml").read_text(encoding="utf-8").splitlines():
        section = re.match(r'^\[([a-z0-9_-]+)\]$', line.strip())
        m = re.match(r'^"(.+)" = \[([0-9.]+), ([0-9.]+)\]$', line.strip())
        if section:
            backend = out.setdefault(section.group(1), {})
        elif m and backend is not None:
            backend[m.group(1)] = (float(m.group(2)), float(m.group(3)))
    return out


def bench_runtime():
    csv = ROOT / "target" / "bench.csv"
    csv.parent.mkdir(exist_ok=True)
    if not run("cargo", "bench", "-q", "-p", "moddil-bench", "--bench", "runtime", "--",
               "--csv=" + str(csv)):
        return False
    ceilings = budgets()
    rows = [line.rsplit(",", 2) for line in csv.read_text(encoding="utf-8").splitlines()[1:]
            if line]
    # The machine's own measure, not a benchmark: what a thread's hand-off costs on it.
    handoff = next((float(sim) for name, sim, _ in rows if name == HANDOFF), 0.0)
    ok = True
    for name, sim, parallel in rows:
        if name == HANDOFF:
            continue
        if name not in ceilings:
            print("bench: `{}` has no ceiling in budgets.toml".format(name))
            ok = False
            continue
        sim_ceiling, parallel_ceiling, handoffs = ceilings[name]
        # Tasks that hand off between workers cost the machine's hand-offs, whatever they are.
        parallel_ceiling = max(parallel_ceiling, handoffs * handoff)
        for runtime, got, ceiling in (("sim", float(sim), sim_ceiling),
                                      ("parallel", float(parallel), parallel_ceiling)):
            if got > ceiling:
                print("bench: `{}` under {} cost {} ns, past its ceiling of {}".format(
                    name, runtime, got, ceiling))
                ok = False
    return ok


def compiled_costs(backends=None):
    """Runs the compiled code's benchmarks (those of `backends`, if given) and reads the table
    they leave: each (backend, kernel)'s cost in ns an operation and its compile time in ms
    (`None` for a backend that does not compile). `None` if the run failed."""
    csv = ROOT / "target" / "bench-compiled.csv"
    csv.parent.mkdir(exist_ok=True)
    args = ["--csv=" + str(csv)]
    if backends:
        args.append("--backends=" + ",".join(backends))
    if not run("cargo", "bench", "-q", "-p", "moddil-bench", "--bench", "compiled", "--", *args):
        return None
    costs = {}
    for line in csv.read_text(encoding="utf-8").splitlines()[1:]:
        if line:
            name, backend, ns, _median, _most, compile_ms = line.rsplit(",", 5)
            costs[(backend, name)] = (float(ns), float(compile_ms) if compile_ms else None)
    return costs


def past_ceilings(costs, ceilings):
    """What of `costs` is past its ceiling: (backend, kernel, which cost, the cost, its
    ceiling)."""
    past = []
    for (backend, name), got in costs.items():
        for what, cost, ceiling in zip(("cost {} ns an operation", "took {} ms to compile"), got,
                                       ceilings.get(backend, {}).get(name, ())):
            if cost is not None and cost > ceiling:
                past.append((backend, name, what, cost, ceiling))
    return past


def bench_compiled():
    # The benchmark itself fails a kernel a backend refuses, or whose result is not the one its
    # `// =>` line gives. Here: its costs against the ceilings of each backend that has some
    # (the MIR interpreter, a column for comparison, has none).
    costs = compiled_costs()
    if costs is None:
        return False
    ceilings = compiled_budgets()
    ok = True
    for backend, name in costs:
        if backend in ceilings and name not in ceilings[backend]:
            print("bench: `{}` has no ceiling for {} in compiled/budgets.toml".format(
                name, backend))
            ok = False
    # A ceiling for a kernel that is gone, or for a backend that did not run, holds nothing.
    for backend, kernels in ceilings.items():
        for name in kernels:
            if (backend, name) not in costs:
                print("bench: compiled/budgets.toml has a ceiling for `{}` with {}, which did "
                      "not run".format(name, backend))
                ok = False
    past = past_ceilings(costs, ceilings)
    if past:
        # Other work on the machine can cost a run several times over: what is past its
        # ceiling fails only if it is past it again.
        print("bench: {} past their ceilings; the backends with ceilings run once more".format(
            len(past)))
        again = compiled_costs(sorted({backend for backend, _, _, _, _ in past}))
        if again is None:
            return False
        twice = {(backend, name, what) for backend, name, what, _, _ in
                 past_ceilings(again, ceilings)}
        for backend, name, what, cost, ceiling in past:
            if (backend, name, what) in twice:
                print(("bench: `{}` with {} " + what + ", past its ceiling of {}").format(
                    name, backend, cost, ceiling))
                ok = False
    return ok


def step_bench():
    # Each runs whatever the other did.
    return all([bench_runtime(), bench_compiled()])


def step_scaling():
    csv = ROOT / "target" / "bench-scaling.csv"
    csv.parent.mkdir(exist_ok=True)
    ok = run("cargo", "bench", "-q", "-p", "moddil-bench", "--bench", "runtime", "--",
             "--scaling", "--csv=" + str(csv))
    if ok:
        print("scaling: written to {}".format(csv))
    return ok


STEPS = {
    "fmt": step_fmt,
    "clippy": step_clippy,
    "deny": step_deny,
    "doc": step_doc,
    "machete": step_machete,
    "typos": step_typos,
    "test": step_test,
    "verify": step_verify,
    "tour": step_tour,
    "examples": step_examples,
    "links": step_links,
    "grammars": step_grammars,
    "quick": step_quick,
    "loom": step_loom,
    "tsan": step_tsan,
    "bench": step_bench,
    "scaling": step_scaling,
}

# The steps run when none are named: all but `quick`, a subset for working, and `loom`, `tsan`,
# `bench` and `scaling`, run when asked.
DEFAULT = [name for name in STEPS if name not in ("quick", "loom", "tsan", "bench", "scaling")]


def check_toolchain():
    if shutil.which("rustup") is None or shutil.which("cargo") is None:
        sys.exit("rustup and cargo are needed: https://rustup.rs")
    if not any(name.startswith(TOOLCHAIN + "-") for name in toolchains()):
        sys.exit("The pinned toolchain {0} is not installed. Install it with:\n"
                 "  rustup toolchain install {0} --profile minimal "
                 "--component rustfmt clippy".format(TOOLCHAIN))


def run_here(steps, targets=()):
    check_toolchain()
    results = []
    for name in steps:
        print("\n=== {} ===".format(name), flush=True)
        start = time.time()
        try:
            done = STEPS[name](targets) if name == "quick" else STEPS[name]()
            status = "ok" if done else "FAILED"
        except Skip as e:
            status = "FAILED" if IN_CI else "skipped"
            print("{}: {}".format(status, e))
        results.append((name, status, time.time() - start))
    print("\n=== summary ({}) ===".format(sys.platform))
    for name, status, secs in results:
        print("  {:<7} {:<8} {:5.1f}s".format(name, status, secs))
    return all(status != "FAILED" for _, status, _ in results)


def wsl_path(path):
    drive, rest = os.path.splitdrive(str(path))
    return "/mnt/{}{}".format(drive.rstrip(":").lower(), rest.replace("\\", "/"))


def wsl_target_name(root):
    """The name of a checkout's target directory in WSL: its directory's name, and a hash of
    its whole path, so that two checkouts of one name do not share one."""
    path = str(Path(root).resolve())
    digest = hashlib.sha256(os.path.normcase(path).encode("utf-8")).hexdigest()[:8]
    name = re.sub(r"[^A-Za-z0-9_.-]", "-", Path(path).name) or "checkout"
    return "{}-{}".format(name, digest)


def run_in_wsl(steps, targets=()):
    if os.name != "nt":
        sys.exit("--wsl runs from Windows")
    # A separate target directory on the Linux file system: Windows and Linux builds never share
    # target/, and builds avoid the slow /mnt/ file system. One a checkout, named by its path:
    # in a directory several shared, Cargo took a crate built for another checkout (a worktree
    # since removed, say) as fresh, with that checkout's paths in it.
    script = ("cd '{}' && CARGO_TARGET_DIR=\"$HOME/.cache/moddil-target/{}\" "
              "python3 tools/ci.py {}").format(wsl_path(ROOT), wsl_target_name(ROOT),
                                               " ".join(list(steps) + list(targets)))
    print("\n##### WSL ({}) #####".format(WSL_DISTRO), flush=True)
    return subprocess.call(["wsl", "-d", WSL_DISTRO, "--", "bash", "-lc", script]) == 0


def main(argv):
    flags = {a for a in argv if a.startswith("--")}
    words = [a for a in argv if not a.startswith("--")]
    # The words after `quick` that are not steps are its targets: areas or packages.
    targets = []
    if "quick" in words:
        after = words[words.index("quick") + 1:]
        targets = [w for w in after if w not in STEPS]
        words = [w for w in words if w not in targets]
        bad = bad_targets(targets)
        if bad:
            sys.exit("not an area or a package: {}\n\nareas: {}".format(
                ", ".join(bad), ", ".join(areas())))
    steps = words or DEFAULT
    unknown = [s for s in steps if s not in STEPS] + sorted(flags - {"--wsl", "--all"})
    if unknown:
        sys.exit("unknown: {}\n\n{}".format(", ".join(unknown), __doc__))
    ok = True
    if "--wsl" not in flags:
        ok = run_here(steps, targets)
    if "--wsl" in flags or "--all" in flags:
        ok = run_in_wsl(steps, targets) and ok
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
