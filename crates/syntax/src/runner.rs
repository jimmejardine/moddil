//! The ways a program, or its tests, are run.

use crate::target::Target;

/// A way a program is run, known by one name everywhere: a section of the conformance suite's
/// `skips.toml`, the suite's reports, and the command line's tests. Each gives the same values,
/// but for what a `// =>` line says of it ([`crate::Expected`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Runner {
    /// The MIR interpreter.
    Interp,
    /// Cranelift's code, in process, under the deterministic runtime.
    #[default]
    Native,
    /// The same under the parallel runtime, whose tasks run in whatever order
    /// (`task.runtime.1`).
    Parallel,
    /// Cranelift's code made for one thread (`main.threads.1`): atomics as plain reads and
    /// writes, and no safe points.
    OneThread,
    /// LLVM's code, as a release build has it.
    Llvm,
    /// WebAssembly, in Node.
    Wasm,
}

impl Runner {
    /// Every one.
    pub const ALL: [Runner; 6] = [
        Runner::Interp,
        Runner::Native,
        Runner::Parallel,
        Runner::OneThread,
        Runner::Llvm,
        Runner::Wasm,
    ];

    /// Its name.
    pub const fn name(self) -> &'static str {
        match self {
            Runner::Interp => "interp",
            Runner::Native => "native",
            Runner::Parallel => "parallel",
            Runner::OneThread => "one-thread",
            Runner::Llvm => "llvm",
            Runner::Wasm => "wasm",
        }
    }

    /// The one named `name`.
    pub fn named(name: &str) -> Option<Runner> {
        Runner::ALL.into_iter().find(|r| r.name() == name)
    }

    /// What it runs a program as: the machine this runs on, or WebAssembly, whose `usize` and
    /// `isize` are 32 bits wide.
    pub fn target(self) -> Target {
        match self {
            Runner::Wasm => Target::WASM,
            _ => Target::host(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_is_found_by_its_name() {
        for r in Runner::ALL {
            assert_eq!(Runner::named(r.name()), Some(r));
        }
        assert_eq!(Runner::named("native, parallel"), None);
    }
}
