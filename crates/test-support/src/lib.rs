//! What the workspace's tests share: where the repository is, directories and files to write
//! into, the Moddil sources and the grammar's corpus to walk, and the probes for the tools some
//! tests need (Node, Chrome, Python).
//!
//! A dev-dependency only, and of nothing itself: a helper that needed one of the workspace's
//! crates could not be used by that crate's own unit tests, nor by those of the crates under
//! it, without the crate being linked twice into the test.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

/// The repository's root.
pub fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// The directory at `path`, new and empty: what an earlier run left there is removed. A test's
/// own place to write, under its crate's `CARGO_TARGET_TMPDIR`.
pub fn fresh_dir(path: impl AsRef<Path>) -> PathBuf {
    let dir = path.as_ref().to_path_buf();
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("creating {}: {e}", dir.display()));
    dir
}

/// Writes `text` to the file `path`, making the directories it is in.
pub fn write(path: impl AsRef<Path>, text: &str) {
    let path = path.as_ref();
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).unwrap_or_else(|e| panic!("creating {}: {e}", dir.display()));
    }
    std::fs::write(path, text).unwrap_or_else(|e| panic!("writing {}: {e}", path.display()));
}

/// Every `.moddil` file under `dir`, in order of their paths; a `target` directory is a
/// build's, and is left out.
pub fn moddil_files(dir: &Path) -> Vec<PathBuf> {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        let mut entries: Vec<PathBuf> = entries.filter_map(|e| e.ok().map(|e| e.path())).collect();
        entries.sort();
        for path in entries {
            if path.is_dir() {
                if path.file_name().is_some_and(|n| n != "target") {
                    walk(&path, out);
                }
            } else if path.extension().is_some_and(|x| x == "moddil") {
                out.push(path);
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, &mut out);
    out
}

/// The cases of `file` of the grammar's corpus (`reference/grammar/tests/`): each the whole
/// text after a `// ---` line, up to the next.
pub fn corpus_cases(file: &str) -> Vec<String> {
    let path = repo().join("reference/grammar/tests").join(file);
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("{}: {e}", path.display()))
        .replace("\r\n", "\n");
    let mut cases: Vec<Vec<&str>> = Vec::new();
    for line in text.lines() {
        if line == "// ---" {
            cases.push(Vec::new());
        } else if let Some(case) = cases.last_mut() {
            case.push(line);
        }
    }
    cases.into_iter().map(|lines| lines.join("\n")).collect()
}

/// The Node that runs Moddil's WASM, if there is one: `MODDIL_NODE` or `node`. Asked once a
/// process.
///
/// # Panics
///
/// If the Node there is has no JSPI (it is older than 26), which Moddil's WASM needs: a test
/// that would run WASM fails there, where with no Node at all it is skipped.
pub fn node() -> Option<&'static str> {
    static NODE: OnceLock<Option<String>> = OnceLock::new();
    NODE.get_or_init(|| {
        let node = std::env::var("MODDIL_NODE").unwrap_or_else(|_| "node".to_string());
        let asked = Command::new(&node)
            .args([
                "-e",
                "process.exit(typeof WebAssembly.Suspending === 'function' ? 0 : 1)",
            ])
            .output()
            .ok()?;
        assert!(
            asked.status.success(),
            "`{node}` has no JSPI: Moddil's WASM needs Node 26 or later (`MODDIL_NODE` names \
             another)"
        );
        Some(node)
    })
    .as_deref()
}

/// Chrome, Chromium or Edge, if there is one: `MODDIL_CHROME`, one on the path, or one in
/// their usual places. Looked for once a process.
pub fn chrome() -> Option<&'static Path> {
    static CHROME: OnceLock<Option<PathBuf>> = OnceLock::new();
    CHROME
        .get_or_init(|| {
            if let Some(p) = std::env::var_os("MODDIL_CHROME") {
                return Some(PathBuf::from(p));
            }
            for name in [
                "google-chrome",
                "google-chrome-stable",
                "chromium",
                "chromium-browser",
                "chrome",
            ] {
                if Command::new(name)
                    .arg("--version")
                    .output()
                    .is_ok_and(|o| o.status.success())
                {
                    return Some(PathBuf::from(name));
                }
            }
            [
                r"C:\Program Files\Google\Chrome\Application\chrome.exe",
                r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe",
                "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
            ]
            .iter()
            .map(PathBuf::from)
            .find(|p| p.exists())
        })
        .as_deref()
}

/// A Python 3.11 or later, if there is one: `MODDIL_PYTHON`, `python3` or `python`. Asked once
/// a process.
pub fn python() -> Option<&'static str> {
    static PYTHON: OnceLock<Option<String>> = OnceLock::new();
    PYTHON
        .get_or_init(|| {
            std::env::var("MODDIL_PYTHON")
                .ok()
                .into_iter()
                .chain(["python3".to_string(), "python".to_string()])
                .find(|exe| {
                    Command::new(exe)
                        .args([
                            "-c",
                            "import sys; sys.exit(0 if sys.version_info >= (3, 11) else 1)",
                        ])
                        .status()
                        .is_ok_and(|s| s.success())
                })
        })
        .as_deref()
}
