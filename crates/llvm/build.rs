//! Builds the unwinder's fixtures for the tests (`tests/unwind.rs`): LLVM IR
//! (`tests/eh/frames.ll`) compiled for each machine whose objects [`eh::frames`] reads, by the
//! `clang` of the LLVM in `MODDIL_LLVM_DIR` or of the default install. Their objects are read
//! by the tests on any machine; on x86-64 this machine's is linked into the tests, with the
//! table of its frames ([`eh::table`]), and thrown through.
//!
//! A machine without a `clang` takes the objects another compiled from the directory
//! `MODDIL_LLVM_FIXTURES` names (`frames-<triple>.o`); with neither, nothing is built and the
//! tests say they are skipped.

use std::path::{Path, PathBuf};
use std::process::Command;

#[allow(dead_code, unreachable_pub)]
#[path = "src/eh.rs"]
mod eh;

/// The machines [`eh::frames`] reads an object of.
const TRIPLES: [&str; 3] = [
    "x86_64-unknown-linux-gnu",
    "x86_64-pc-windows-msvc",
    "aarch64-unknown-linux-gnu",
];

/// The `clang` to compile with, if one is installed.
fn clang() -> Option<PathBuf> {
    let name = if cfg!(windows) { "clang.exe" } else { "clang" };
    let mut dirs: Vec<PathBuf> = std::env::var_os("MODDIL_LLVM_DIR")
        .into_iter()
        .map(PathBuf::from)
        .collect();
    dirs.extend(
        [
            "C:/Program Files/LLVM",
            "/usr/lib/llvm-22",
            "/usr",
            "/usr/local",
            "/opt/homebrew/opt/llvm",
        ]
        .map(PathBuf::from),
    );
    dirs.into_iter()
        .map(|d| d.join("bin").join(name))
        .find(|p| p.is_file())
}

fn object(dir: &Path, triple: &str) -> PathBuf {
    dir.join(format!("frames-{triple}.o"))
}

/// The directory the fixtures' objects are in: compiled into `out`, or as another machine
/// compiled them.
fn objects(out: &Path) -> Result<PathBuf, String> {
    if let Some(clang) = clang() {
        for triple in TRIPLES {
            let status = Command::new(&clang)
                .args(["-c", "-O2", "-Wno-override-module", "tests/eh/frames.ll"])
                .arg(format!("--target={triple}"))
                .arg("-o")
                .arg(object(out, triple))
                .status()
                .map_err(|e| format!("{}: {e}", clang.display()))?;
            if !status.success() {
                return Err(format!("{} failed for {triple}", clang.display()));
            }
        }
        return Ok(out.to_path_buf());
    }
    let dir = std::env::var_os("MODDIL_LLVM_FIXTURES").ok_or("no clang")?;
    let dir = PathBuf::from(dir);
    println!("cargo::rerun-if-changed={}", dir.display());
    match TRIPLES.iter().find(|t| !object(&dir, t).is_file()) {
        Some(triple) => Err(format!("no fixtures for {triple} in {}", dir.display())),
        None => Ok(dir),
    }
}

fn main() {
    println!("cargo::rustc-check-cfg=cfg(llvm_fixtures)");
    println!("cargo::rustc-check-cfg=cfg(llvm_objects)");
    println!("cargo::rerun-if-changed=tests/eh/frames.ll");
    println!("cargo::rerun-if-changed=src/eh.rs");
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rerun-if-env-changed=MODDIL_LLVM_DIR");
    println!("cargo::rerun-if-env-changed=MODDIL_LLVM_FIXTURES");
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("cargo's OUT_DIR"));
    let dir = match objects(&out) {
        Ok(dir) => dir,
        Err(why) => {
            println!("cargo::warning=the unwinder's fixtures were not built: {why}");
            return;
        }
    };
    println!("cargo::rustc-env=MODDIL_LLVM_OBJECTS={}", dir.display());
    println!("cargo::rustc-cfg=llvm_objects");
    // This machine's, linked into the tests with its table: the runtime lands on x86-64.
    let target = std::env::var("TARGET").unwrap_or_default();
    let host = std::env::var("HOST").is_ok_and(|h| h == target);
    if !(host && target.starts_with("x86_64") && TRIPLES.contains(&target.as_str())) {
        return;
    }
    let code = object(&dir, &target);
    let table = out.join("frames_table.o");
    let written = std::fs::read(&code)
        .map_err(|e| e.to_string())
        .and_then(|bytes| eh::table(&bytes, "fx_frames"))
        .and_then(|bytes| std::fs::write(&table, bytes).map_err(|e| e.to_string()));
    match written {
        Ok(()) => {
            for o in [code, table] {
                println!("cargo::rustc-link-arg-tests={}", o.display());
            }
            println!("cargo::rustc-cfg=llvm_fixtures");
        }
        Err(why) => println!("cargo::warning=the table of the fixtures' frames: {why}"),
    }
}
