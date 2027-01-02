#![doc = include_str!("../README.md")]

use std::ffi::OsString;
use std::path::PathBuf;

/// Who a variable is for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Audience {
    /// Anyone who runs `moddil` or a program it built.
    Users,
    /// Whoever looks for a fault in moddil, or measures one way of doing a thing against another.
    Developers,
    /// The tests and the tools of moddil's own repository.
    Tests,
}

/// An environment variable moddil reads.
#[derive(Clone, Copy, Debug)]
pub struct Var {
    name: &'static str,
    audience: Audience,
    about: &'static str,
}

impl Var {
    /// Its name, as it is set: `MODDIL_CACHE`.
    #[must_use]
    pub const fn name(&self) -> &'static str {
        self.name
    }

    /// What it does, in Markdown.
    #[must_use]
    pub fn about(&self) -> String {
        let lines: Vec<&str> = self.about.lines().map(str::trim).collect();
        lines.join("\n").trim().to_string()
    }

    /// What it is set to. One set to nothing is as one that is not set.
    #[must_use]
    pub fn get(&self) -> Option<OsString> {
        std::env::var_os(self.name).filter(|v| !v.is_empty())
    }

    /// The same, as a path.
    #[must_use]
    pub fn path(&self) -> Option<PathBuf> {
        self.get().map(PathBuf::from)
    }

    /// The same, as text: `None` too if it is not Unicode.
    #[must_use]
    pub fn text(&self) -> Option<String> {
        self.get()?.into_string().ok()
    }

    /// Whether it is set.
    #[must_use]
    pub fn is_set(&self) -> bool {
        self.get().is_some()
    }

    /// Whether it is set to `value`.
    #[must_use]
    pub fn is(&self, value: &str) -> bool {
        self.get().is_some_and(|v| v == value)
    }
}

macro_rules! vars {
    ($($(#[doc = $about:literal])+ $name:ident: $audience:ident;)+) => {
        $(
            $(#[doc = $about])+
            pub const $name: Var = Var {
                name: concat!("MODDIL_", stringify!($name)),
                audience: Audience::$audience,
                about: concat!($($about, "\n"),+),
            };
        )+

        /// Every variable, in the order the page lists them.
        pub const ALL: &[Var] = &[$($name),+];
    };
}

vars! {
    /// The directory of the per-user cache: fetched sources, built C code, checked mods and
    /// compiled code. Without it: `%LOCALAPPDATA%\moddil\cache` on Windows,
    /// `$XDG_CACHE_HOME/moddil` or `~/.cache/moddil` elsewhere.
    CACHE: Users;
    /// `off`: nothing checked or compiled is read from the cache or kept in it.
    CACHE_CHECKED: Users;
    /// `off`: no command asks the cache process: each checks the program itself.
    CACHE_DAEMON: Users;
    /// How many seconds the cache process waits for work before it ends.
    CACHE_DAEMON_IDLE: Users;
    /// The directory LLVM is installed in, for release builds, looked in before the usual
    /// places. `none`: no LLVM is used, though one is installed.
    LLVM_DIR: Users;
    /// The Node that runs WebAssembly, in place of the `node` on the path.
    NODE: Users;
    /// The Python a wheel is built for, looked for before `python3` and `python`.
    PYTHON: Users;
    /// The runtime library built programs are linked with, in place of the one beside the
    /// `moddil` executable.
    RT_LIB: Users;
    /// `threads`: file reads, writes and syncs are done by threads, not by the operating
    /// system's own completions (`io_uring`, I/O completion ports). A built program reads it
    /// too.
    FILE_IO: Users;
    /// `epoll`: connections wait for readiness on Linux, and not for `io_uring`'s completions. A
    /// built program reads it too.
    NET_IO: Users;

    /// `off`: a program's code is compiled and kept as one object, not an object a mod.
    CODE_PARTS: Developers;
    /// `off`: a program is collected whole, not over the collected mods beneath it.
    LAYERS: Developers;
    /// Set to anything: the LLVM IR of each module is written to standard error before LLVM
    /// optimises it.
    LLVM_IR: Developers;
    /// Set to anything, for a debug build of moddil: the checks the compiler proves are kept in
    /// the code, so a run traps where a proof was wrong.
    VERIFY_ELIDED: Developers;

    /// The Chrome, Chromium or Edge the browser tests run, looked for before the usual places.
    CHROME: Tests;
    /// How many random edits of the grammar's corpus the parser is tried on.
    EDITS: Tests;
    /// The seed those edits are made from.
    SEED: Tests;
    /// How many seeds each stress test runs with.
    STRESS_SEEDS: Tests;
    /// How many random trees of tasks the stress tests run.
    STRESS_TREES: Tests;
    /// Set by a stress test for the process it starts, which is the one that races.
    STRESS_RACE: Tests;
    /// Set by the test of a console for the process it starts, which has the console.
    TEST_CONSOLE: Tests;
    /// Set by the test of what a panic of moddil's own looks like for the `moddil` it starts,
    /// which then panics.
    TEST_PANIC: Tests;
    /// Set by a test of what the cache trusts for the process it starts: the cache's directory.
    TEST_TRUST: Tests;
    /// Set by a test of the runtime's files for the process it starts.
    RT_FILES_CHILD: Tests;
    /// A directory with the unwinder's fixtures as another machine compiled them, for a machine
    /// without a `clang`.
    LLVM_FIXTURES: Tests;
    /// Set by the build script of the LLVM backend for its tests: where the unwinder's fixtures
    /// are.
    LLVM_OBJECTS: Tests;
    /// Set to anything where LLVM is to be found, as on the runners CI installs it on: a test
    /// fails if it is not, or if the unwinder's fixtures were not built.
    LLVM_REQUIRED: Tests;
    /// Set by moddil for the Node it starts: what the program writes to standard output comes
    /// at each line, as for a terminal.
    STDOUT_LINES: Tests;
    /// The WSL distribution `tools/ci.py --wsl` runs the checks in.
    WSL_DISTRO: Tests;
}

/// The page of the reference that lists the variables (`reference/2027/environment.md`).
#[must_use]
pub fn page() -> String {
    let mut out = String::from(
        "# Environment variables\n\n\
         The environment variables `moddil` reads, and the programs it builds. One set to nothing \
         is as one\nthat is not set.\n\n\
         This page is made from [`crates/env`](../../crates/env/README.md), which names each \
         variable and reads\nit: `cargo run -p moddil-env` writes it.\n",
    );
    for (audience, title) in [
        (Audience::Users, "For running `moddil` and its programs"),
        (Audience::Developers, "For finding faults in `moddil`"),
        (Audience::Tests, "For `moddil`'s own tests and tools"),
    ] {
        out += &format!("\n## {title}\n\n");
        for v in ALL.iter().filter(|v| v.audience == audience) {
            out += &format!("- **`{}`**: {}\n", v.name, v.about().replace('\n', "\n  "));
        }
    }
    out
}

#[cfg(test)]
mod tests;
