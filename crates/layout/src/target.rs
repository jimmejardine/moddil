//! What a build is for ([`TargetSpec`]): the one description the build, the lowering, the C
//! compiler and the linker read, so that the machine the compiler runs on is a value passed in
//! ([`TargetSpec::host`]) and not what each of them assumes.
//!
//! It wraps the language's [`Target`] (`comptime.target.1`: the OS, the architecture and
//! `debug`, what `if const` decides by, and what MIR is made for) with what only code generation
//! and linking need: the C library the triple names ([`Env`]) and the processor ([`Cpu`]). The
//! rest follows from those, so it is asked for, not stored: the triple, the word, the C ABI, the
//! object format, the linker's flavour and the names files have.
//!
//! **The baselines** ([`Cpu::Baseline`], `specs/targets.md`: Target names and tiers), which a
//! build is for unless it asks for the build machine's own processor ([`Cpu::Native`]):
//!
//! - **x86-64: `x86-64-v2`** (SSE3, SSSE3, SSE4.1, SSE4.2, POPCNT, CMPXCHG16B, LAHF/SAHF): every
//!   x86-64 processor since 2009 (Nehalem, Bulldozer, Jaguar). With it rounding (`floor`, `ceil`,
//!   `trunc`: SSE4.1's `roundsd`), counting bits (`popcnt`) and the 128-bit vectors' blends,
//!   shuffles and extensions are single instructions; without it they are calls or longer
//!   sequences. AVX, AVX2, FMA, BMI and LZCNT are not in it (they are `x86-64-v3`'s): code for
//!   the baseline encodes vectors without VEX and counts leading zeros with `bsr`. The runtime
//!   library is Rust's for `x86_64-*`, which needs SSE2 only, as the C compilers' default does.
//! - **AArch64 on Linux and Windows: ARMv8.0-A** (`generic`: NEON and floating point, which the
//!   architecture has always), as Rust's `aarch64-unknown-linux-gnu` and the C compilers'
//!   default are. No LSE: atomics are load-linked and store-conditional loops.
//! - **AArch64 on macOS: `apple-m1`**, the oldest Mac with the architecture (ARMv8.4-A: LSE
//!   atomics, half-precision floats, the dot product, pointer authentication), as Rust's
//!   `aarch64-apple-darwin` and Apple's clang default to.
//! - **wasm32: `generic` with `simd128`**, which the vectors compile to.

pub use moddil_syntax::target::{Arch, Os, Target};

use crate::{NATIVE_WORD, Scalar, WASM32_WORD, c_abi};

/// The C library and toolchain a target's code is linked against: the last part of its triple.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Env {
    /// Microsoft's C runtime and linker (Windows).
    Msvc,
    /// GNU's: glibc on Linux, MinGW on Windows.
    Gnu,
    /// musl (Linux).
    Musl,
    /// The OS's only one (macOS's `libSystem`), or none (WASM).
    None,
}

/// The processor a build's code may assume.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Cpu {
    /// The target's baseline ([`TargetSpec::cpu_name`]): it runs on every machine of the target.
    Baseline,
    /// The processor of the machine the compiler runs on, with every feature it detects there:
    /// the code may not run on another. Only for a build for that machine
    /// ([`TargetSpec::is_host`]), and what code run in process is compiled for.
    Native,
}

/// The format of a target's object files.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ObjectFormat {
    /// COFF (Windows).
    Coff,
    /// ELF (Linux).
    Elf,
    /// Mach-O (macOS).
    MachO,
    /// A WebAssembly module.
    Wasm,
}

/// The kind of linker (and archiver) a target's programs are linked with: what its command line
/// is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Linker {
    /// MSVC's `link.exe` and `lib.exe` (and `lld-link`): `/OUT:`, `/EXPORT:`, `name.lib`.
    Msvc,
    /// The C compiler as the driver of an ELF linker (`cc`, GNU `ld`, `lld`, `mold`), and `ar`.
    Gnu,
    /// The C compiler as the driver of Apple's linker, `libtool` and `dsymutil`.
    Darwin,
    /// None: the compiler writes a WebAssembly module itself.
    Wasm,
}

/// What a build is for. See the module's documentation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TargetSpec {
    /// The language's target: its OS, its architecture, and whether it is a debug build.
    pub target: Target,
    /// The C library its triple names.
    pub env: Env,
    /// The processor its code may assume.
    pub cpu: Cpu,
}

impl TargetSpec {
    /// The machine the compiler runs on, for its baseline processor: what `moddil build` builds
    /// for. This (through [`Target::host`]) is the one place that reads what the compiler itself
    /// was built for.
    #[must_use]
    pub fn host() -> TargetSpec {
        let target = Target::host();
        let env = match target.os {
            Os::Windows if cfg!(target_env = "gnu") => Env::Gnu,
            Os::Windows => Env::Msvc,
            Os::Linux if cfg!(target_env = "musl") => Env::Musl,
            Os::Linux => Env::Gnu,
            Os::Macos | Os::Browser => Env::None,
        };
        TargetSpec {
            target,
            env,
            cpu: Cpu::Baseline,
        }
    }

    /// WebAssembly in a JavaScript host ([`Target::WASM`]).
    pub const WASM: TargetSpec = TargetSpec {
        target: Target::WASM,
        env: Env::None,
        cpu: Cpu::Baseline,
    };

    /// The same target, for the processor of the machine the compiler runs on.
    #[must_use]
    pub fn native(self) -> TargetSpec {
        TargetSpec {
            cpu: Cpu::Native,
            ..self
        }
    }

    /// The same target, for a release build (`target.debug` is false).
    #[must_use]
    pub fn release(self) -> TargetSpec {
        TargetSpec {
            target: self.target.release(),
            ..self
        }
    }

    /// The target named `name` (`specs/targets.md`: Target names and tiers): `os-arch`
    /// (`linux-x86_64`, `windows-aarch64`, `macos-aarch64`), then `+native` for the build
    /// machine's processor in place of the baseline; or `native` alone, the machine the compiler
    /// runs on with its own processor. The host's own name gives the host, with its C library.
    ///
    /// # Errors
    ///
    /// A name that is not one, with the names there are.
    pub fn parse(name: &str) -> Result<TargetSpec, String> {
        let host = TargetSpec::host();
        if name == "native" {
            return Ok(host.native());
        }
        let bad = || {
            format!(
                "`{name}` is not a target: one is `os-arch` (`linux`, `windows` or `macos`, and \
                 `x86_64` or `aarch64`), then `+native` for this machine's processor, or \
                 `native` (this machine, {})",
                host.native().name()
            )
        };
        let (base, cpu) = match name.split_once('+') {
            None => (name, Cpu::Baseline),
            Some((base, "native")) => (base, Cpu::Native),
            Some((_, level)) => {
                return Err(format!(
                    "`+{level}` is not a processor moddil builds for yet: the target's baseline \
                     (no suffix), or `+native`"
                ));
            }
        };
        let (os, arch) = base.split_once('-').ok_or_else(bad)?;
        let os = match os {
            "linux" => Os::Linux,
            "windows" => Os::Windows,
            "macos" => Os::Macos,
            _ => return Err(bad()),
        };
        let arch = match arch {
            "x86_64" => Arch::X86_64,
            "aarch64" => Arch::Aarch64,
            _ => return Err(bad()),
        };
        let env = if (os, arch) == (host.target.os, host.target.arch) {
            host.env
        } else {
            match os {
                Os::Windows => Env::Msvc,
                Os::Linux => Env::Gnu,
                Os::Macos | Os::Browser => Env::None,
            }
        };
        Ok(TargetSpec {
            target: Target {
                os,
                arch,
                debug: true,
            },
            env,
            cpu,
        })
    }

    /// Its name, as [`TargetSpec::parse`] reads it: `windows-x86_64`, `linux-aarch64+native`.
    #[must_use]
    pub fn name(&self) -> String {
        let os = match self.target.os {
            Os::Linux => "linux",
            Os::Windows => "windows",
            Os::Macos => "macos",
            Os::Browser => "browser",
        };
        let arch = match self.target.arch {
            Arch::X86_64 => "x86_64",
            Arch::Aarch64 => "aarch64",
            Arch::Wasm32 => "wasm32",
        };
        // The specification's name for WebAssembly in a JavaScript host.
        let base = if self.target.arch == Arch::Wasm32 {
            format!("{arch}-{os}")
        } else {
            format!("{os}-{arch}")
        };
        match self.cpu {
            Cpu::Baseline => base,
            Cpu::Native => format!("{base}+native"),
        }
    }

    /// Whether it is the machine the compiler runs on (its OS, architecture and C library;
    /// whichever processor): the only target whose runtime library, C compiler and linker are
    /// at hand.
    #[must_use]
    pub fn is_host(&self) -> bool {
        let host = TargetSpec::host();
        (self.target.os, self.target.arch, self.env) == (host.target.os, host.target.arch, host.env)
    }

    /// Nothing, if it is the machine the compiler runs on.
    ///
    /// # Errors
    ///
    /// For another target, that `what` (the runtime library, a C compiler) for it is not here.
    pub fn host_only(&self, what: &str) -> Result<(), String> {
        if self.is_host() {
            return Ok(());
        }
        Err(format!(
            "{what} for {} is not here: moddil builds for the machine it runs on ({}) until it \
             carries each target's runtime library, C library and linker",
            self.name(),
            TargetSpec::host().name()
        ))
    }

    /// Its triple, as LLVM, Cranelift, Rust and the C compilers name it:
    /// `x86_64-pc-windows-msvc`, `aarch64-unknown-linux-gnu`, `aarch64-apple-darwin`,
    /// `wasm32-unknown-unknown`.
    #[must_use]
    pub fn triple(&self) -> String {
        let arch = match self.target.arch {
            Arch::X86_64 => "x86_64",
            Arch::Aarch64 => "aarch64",
            Arch::Wasm32 => return "wasm32-unknown-unknown".to_string(),
        };
        match (self.target.os, self.env) {
            (Os::Windows, Env::Gnu) => format!("{arch}-pc-windows-gnu"),
            (Os::Windows, _) => format!("{arch}-pc-windows-msvc"),
            (Os::Macos, _) => format!("{arch}-apple-darwin"),
            (Os::Linux | Os::Browser, Env::Musl) => format!("{arch}-unknown-linux-musl"),
            (Os::Linux | Os::Browser, _) => format!("{arch}-unknown-linux-gnu"),
        }
    }

    /// Its word: what a pointer, `usize` and `isize` are (`num.types.2`).
    #[must_use]
    pub fn word(&self) -> Scalar {
        match self.target.arch {
            Arch::X86_64 | Arch::Aarch64 => NATIVE_WORD,
            Arch::Wasm32 => WASM32_WORD,
        }
    }

    /// The C calling convention its C code follows ([`c_abi`]), or `None` where there are no
    /// rules for one here (WASM, whose programs call no C).
    #[must_use]
    pub fn c_abi(&self) -> Option<c_abi::Convention> {
        match (self.target.arch, self.target.os) {
            (Arch::Aarch64, _) => Some(c_abi::Convention::AArch64),
            (Arch::X86_64, Os::Windows) => Some(c_abi::Convention::Win64),
            (Arch::X86_64, _) => Some(c_abi::Convention::SysV),
            (Arch::Wasm32, _) => None,
        }
    }

    /// How its C passes a variadic function's further arguments, or `None` as [`Self::c_abi`].
    #[must_use]
    pub fn c_varargs(&self) -> Option<c_abi::VarArgs> {
        match (self.target.arch, self.target.os) {
            (Arch::Aarch64, Os::Macos) => Some(c_abi::VarArgs::Apple),
            (Arch::Aarch64, _) => Some(c_abi::VarArgs::AArch64),
            (Arch::X86_64, Os::Windows) => Some(c_abi::VarArgs::Win64),
            (Arch::X86_64, _) => Some(c_abi::VarArgs::SysV),
            (Arch::Wasm32, _) => None,
        }
    }

    /// The format of its object files.
    #[must_use]
    pub fn object_format(&self) -> ObjectFormat {
        match (self.target.arch, self.target.os) {
            (Arch::Wasm32, _) | (_, Os::Browser) => ObjectFormat::Wasm,
            (_, Os::Windows) => ObjectFormat::Coff,
            (_, Os::Macos) => ObjectFormat::MachO,
            (_, Os::Linux) => ObjectFormat::Elf,
        }
    }

    /// The kind of linker its programs are linked with.
    #[must_use]
    pub fn linker(&self) -> Linker {
        match self.object_format() {
            ObjectFormat::Coff => Linker::Msvc,
            ObjectFormat::Elf => Linker::Gnu,
            ObjectFormat::MachO => Linker::Darwin,
            ObjectFormat::Wasm => Linker::Wasm,
        }
    }

    /// The name of the processor its code is for, as LLVM and the C compilers name it:
    /// `x86-64-v2`, `generic`, `apple-m1`; `native` for the build machine's.
    #[must_use]
    pub fn cpu_name(&self) -> &'static str {
        match (self.cpu, self.target.arch, self.target.os) {
            (Cpu::Native, ..) => "native",
            (Cpu::Baseline, Arch::X86_64, _) => "x86-64-v2",
            (Cpu::Baseline, Arch::Aarch64, Os::Macos) => "apple-m1",
            (Cpu::Baseline, Arch::Aarch64 | Arch::Wasm32, _) => "generic",
        }
    }

    /// The features of its baseline processor beyond what its architecture always has (SSE2 on
    /// x86-64, NEON and floating point on AArch64), by LLVM's names: what a build for
    /// [`Cpu::Baseline`] may assume. One for [`Cpu::Native`] assumes what the build machine has
    /// instead, whatever that is.
    #[must_use]
    pub fn features(&self) -> &'static [&'static str] {
        match (self.target.arch, self.target.os) {
            (Arch::X86_64, _) => &[
                "cx16", "popcnt", "sahf", "sse3", "ssse3", "sse4.1", "sse4.2",
            ],
            (Arch::Aarch64, Os::Macos) => &[
                "aes", "crc", "dotprod", "fullfp16", "lse", "pauth", "rcpc", "rdm", "sha2", "sha3",
            ],
            (Arch::Aarch64, _) => &[],
            (Arch::Wasm32, _) => &["simd128"],
        }
    }

    /// The extension of its executables, with its dot: `.exe`, or none.
    #[must_use]
    pub fn exe_suffix(&self) -> &'static str {
        match self.object_format() {
            ObjectFormat::Coff => ".exe",
            ObjectFormat::Wasm => ".wasm",
            ObjectFormat::Elf | ObjectFormat::MachO => "",
        }
    }

    /// The extension of its object files, without a dot: `obj` or `o`.
    #[must_use]
    pub fn object_extension(&self) -> &'static str {
        match self.object_format() {
            ObjectFormat::Coff => "obj",
            _ => "o",
        }
    }

    /// The file name of its static library `name`: `name.lib`, or `libname.a`.
    #[must_use]
    pub fn static_lib(&self, name: &str) -> String {
        match self.object_format() {
            ObjectFormat::Coff => format!("{name}.lib"),
            _ => format!("lib{name}.a"),
        }
    }

    /// The file name of its shared library `name`: `name.dll`, `libname.dylib` or `libname.so`.
    #[must_use]
    pub fn shared_lib(&self, name: &str) -> String {
        match self.object_format() {
            ObjectFormat::Coff => format!("{name}.dll"),
            ObjectFormat::MachO => format!("lib{name}.dylib"),
            _ => format!("lib{name}.so"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(os: Os, arch: Arch) -> TargetSpec {
        TargetSpec::parse(&format!(
            "{}-{}",
            match os {
                Os::Linux => "linux",
                Os::Windows => "windows",
                _ => "macos",
            },
            if arch == Arch::X86_64 {
                "x86_64"
            } else {
                "aarch64"
            }
        ))
        .expect("a target")
    }

    /// The host is a target with a name, which reads back as it; its triple is the one the
    /// compiler was built for, which Cranelift and the C compiler took before.
    #[test]
    fn the_host_is_a_described_target() {
        let host = TargetSpec::host();
        assert_eq!(host.cpu, Cpu::Baseline);
        assert!(host.is_host());
        assert_eq!(TargetSpec::parse(&host.name()), Ok(host));
        assert_eq!(TargetSpec::parse("native"), Ok(host.native()));
        assert_eq!(TargetSpec::parse(&host.native().name()), Ok(host.native()));
        assert!(host.native().is_host());
        assert!(host.host_only("the runtime library").is_ok());
        assert_eq!(host.word(), NATIVE_WORD);
        assert!(!host.release().target.debug);
        let arch = std::env::consts::ARCH;
        assert!(host.triple().starts_with(arch), "{}", host.triple());
        let os = match std::env::consts::OS {
            "macos" => "apple-darwin",
            os => os,
        };
        assert!(host.triple().contains(os), "{}", host.triple());
        assert_eq!(
            host.exe_suffix(),
            std::env::consts::EXE_SUFFIX,
            "an executable's name"
        );
    }

    /// Each target's triple, C ABI, object format, linker, processor and file names.
    #[test]
    fn each_target_is_described() {
        let other = |t: TargetSpec, env| TargetSpec { env, ..t };
        let w = other(spec(Os::Windows, Arch::X86_64), Env::Msvc);
        assert_eq!(w.triple(), "x86_64-pc-windows-msvc");
        assert_eq!(w.c_abi(), Some(c_abi::Convention::Win64));
        assert_eq!(w.object_format(), ObjectFormat::Coff);
        assert_eq!(w.linker(), Linker::Msvc);
        assert_eq!(w.cpu_name(), "x86-64-v2");
        assert!(w.features().contains(&"sse4.2") && !w.features().contains(&"avx"));
        assert_eq!(
            (w.exe_suffix(), w.object_extension()),
            (".exe", "obj"),
            "Windows"
        );
        assert_eq!(
            (w.static_lib("m"), w.shared_lib("m")),
            ("m.lib".to_string(), "m.dll".to_string())
        );
        assert_eq!(w.native().cpu_name(), "native");
        assert_eq!(w.native().name(), "windows-x86_64+native");

        let l = other(spec(Os::Linux, Arch::X86_64), Env::Gnu);
        assert_eq!(l.triple(), "x86_64-unknown-linux-gnu");
        assert_eq!(
            other(l, Env::Musl).triple(),
            "x86_64-unknown-linux-musl",
            "musl"
        );
        assert_eq!(l.c_abi(), Some(c_abi::Convention::SysV));
        assert_eq!(l.object_format(), ObjectFormat::Elf);
        assert_eq!(l.linker(), Linker::Gnu);
        assert_eq!((l.exe_suffix(), l.object_extension()), ("", "o"), "Linux");
        assert_eq!(
            (l.static_lib("m"), l.shared_lib("m")),
            ("libm.a".to_string(), "libm.so".to_string())
        );

        let la = other(spec(Os::Linux, Arch::Aarch64), Env::Gnu);
        assert_eq!(la.triple(), "aarch64-unknown-linux-gnu");
        assert_eq!(la.c_abi(), Some(c_abi::Convention::AArch64));
        assert_eq!(la.cpu_name(), "generic");
        assert!(la.features().is_empty());

        let m = spec(Os::Macos, Arch::Aarch64);
        assert_eq!(m.triple(), "aarch64-apple-darwin");
        assert_eq!(m.object_format(), ObjectFormat::MachO);
        assert_eq!(m.linker(), Linker::Darwin);
        assert_eq!(m.cpu_name(), "apple-m1");
        assert!(m.features().contains(&"lse"));
        assert_eq!(m.shared_lib("m"), "libm.dylib");
        assert_eq!(spec(Os::Macos, Arch::X86_64).cpu_name(), "x86-64-v2");

        let wasm = TargetSpec::WASM;
        assert_eq!(wasm.triple(), "wasm32-unknown-unknown");
        assert_eq!(wasm.name(), "wasm32-browser");
        assert_eq!(wasm.word(), WASM32_WORD);
        assert_eq!(wasm.c_abi(), None);
        assert_eq!(wasm.object_format(), ObjectFormat::Wasm);
        assert_eq!(wasm.linker(), Linker::Wasm);
        assert!(!wasm.is_host());
    }

    /// A name that is not a target's says what one is, and another machine's target is one
    /// whose pieces are refused by name.
    #[test]
    fn names_are_checked_and_another_target_is_refused() {
        for bad in ["", "linux", "plan9-x86_64", "linux-riscv64", "x86_64-linux"] {
            let why = TargetSpec::parse(bad).expect_err(bad);
            assert!(why.contains("is not a target"), "{why}");
        }
        let why = TargetSpec::parse("linux-x86_64+v3").expect_err("a level");
        assert!(why.contains("`+v3` is not a processor"), "{why}");
        let host = TargetSpec::host();
        let other = if host.target.os == Os::Linux {
            spec(Os::Windows, host.target.arch)
        } else {
            spec(Os::Linux, host.target.arch)
        };
        assert!(!other.is_host());
        let why = other
            .host_only("the runtime library")
            .expect_err("another target");
        assert!(
            why.starts_with(&format!(
                "the runtime library for {} is not here",
                other.name()
            )) && why.contains(&host.name()),
            "{why}"
        );
    }
}
