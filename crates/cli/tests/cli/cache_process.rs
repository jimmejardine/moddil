//! `moddil run`, `build` and `test` with a cache process running (`moddil cache start`): each
//! asks it to check a program the cache of checked mods does not have as it is, reads what it
//! kept there, and shows and does what it does alone.

use std::path::{Path, PathBuf};
use std::process::Command;

use moddil_test_support::{fresh_dir, write};

/// A cache directory of a test's own, and so a cache process of its own, stopped when the
/// test ends, however it ends: on Windows a cache process holds the `moddil` it was started
/// from, which the next build of it would fail to write.
struct Cache {
    /// Where the commands run, and the cache is.
    root: PathBuf,
}

/// What a command gave: its exit code, its standard output, and its standard error without
/// what `--timings` said and with it.
#[derive(Debug)]
struct Gave {
    code: Option<i32>,
    out: String,
    err: String,
    timings: String,
}

impl Gave {
    /// What a command shows whoever checked the program.
    fn shown(&self) -> (Option<i32>, &str, &str) {
        (self.code, &self.out, &self.err)
    }

    /// Whether the command had the cache process check the program.
    fn asked(&self) -> bool {
        self.timings.contains("by the cache process, which ")
    }
}

impl Cache {
    fn new(name: &str) -> Cache {
        let root = fresh_dir(Path::new(env!("CARGO_TARGET_TMPDIR")).join(name));
        Cache { root }
    }

    /// `moddil args`, with the cache process if `process`; without it, with no cache of
    /// checked mods either, so the command checks and generates everything itself.
    fn moddil(&self, args: &[&str], process: bool) -> Gave {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_moddil"));
        cmd.arg("--timings")
            .args(args)
            .current_dir(&self.root)
            .env("MODDIL_CACHE", self.root.join("cache"))
            // One a test that was killed leaves behind ends by itself.
            .env("MODDIL_CACHE_DAEMON_IDLE", "120")
            .env("MODDIL_CACHE_DAEMON", if process { "on" } else { "off" });
        if process {
            cmd.env_remove("MODDIL_CACHE_CHECKED");
        } else {
            cmd.env("MODDIL_CACHE_CHECKED", "off");
        }
        let out = cmd.output().expect("moddil runs");
        let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
        let stderr = text(&out.stderr);
        let (timings, err): (Vec<&str>, Vec<&str>) =
            stderr.lines().partition(|l| l.starts_with("timings: "));
        Gave {
            code: out.status.code(),
            out: text(&out.stdout),
            err: err.join("\n"),
            timings: timings.join("\n"),
        }
    }

    fn start(&self) {
        let started = self.moddil(&["cache", "start"], true);
        assert!(
            started.code == Some(0) && started.out.contains("the cache process runs"),
            "{started:?}"
        );
    }
}

impl Drop for Cache {
    fn drop(&mut self) {
        let _ = self.moddil(&["cache", "stop"], true);
    }
}

/// A program of two mods, `app` on `dep`, whose function `two` is `two`; `mark` is a comment
/// in it, which makes it a program the cache has not seen.
fn program(root: &Path, two: &str, mark: &str) {
    write(
        root.join("dep/moddil.toml"),
        "[mod]\nname = \"dep\"\nedition = \"2027\"\n",
    );
    // An arm no value reaches: a warning, which every command shows.
    write(
        root.join("dep/src/lib.moddil"),
        "pub fn one(b: bool) -> int {\n    match b {\n        _ => 1,\n        true => 2,\n    }\n}\n",
    );
    write(
        root.join("app/moddil.toml"),
        "[mod]\nname = \"app\"\nedition = \"2027\"\n\n[[exe]]\nmain = \"src/main.moddil\"\n\n\
         [dependencies]\ndep = { path = \"../dep\" }\n",
    );
    write(
        root.join("app/src/main.moddil"),
        "fn main() -> int { mod::two() }\n",
    );
    write(
        root.join("app/src/lib.moddil"),
        &format!(
            "pub fn two() -> int {{ {two} }}\n\ntest \"two\" {{\n    two()  // => 2\n}}\n// {mark}\n"
        ),
    );
}

/// The states of the program: one that passes, one that does not check, one that traps, and
/// the first after an edit (its test then sees another value).
const STATES: [(&str, &str); 4] = [
    ("passes", "dep::one(true) + 1"),
    ("has an error", "dep::one(true) + true"),
    (
        "traps",
        "if dep::one(true) == 1 { unreachable(\"never here\") } else { 2 }",
    ),
    ("was edited", "dep::one(true) + 2"),
];

/// Each of `commands` on each state of the program, with the cache process and alone: the
/// same exit code, output and diagnostics, and the cache process was asked each time, the
/// program being new to the cache. `after` is given what both gave, for what else is the same.
fn same_with_and_without(
    name: &str,
    commands: &[&[&str]],
    after: impl Fn(&Cache, &Gave) -> String,
) {
    let cache = Cache::new(name);
    program(&cache.root, STATES[0].1, "first");
    // Alone first: no cache process is started by a command.
    let alone = cache.moddil(commands[0], true);
    assert!(!alone.asked(), "{alone:?}");
    assert!(
        cache
            .moddil(&["cache", "status"], true)
            .out
            .contains("no cache process runs"),
        "a command started a cache process"
    );
    cache.start();
    for (c, command) in commands.iter().enumerate() {
        for (state, two) in STATES {
            program(&cache.root, two, &format!("{c} {state}"));
            let with = cache.moddil(command, true);
            let with_did = after(&cache, &with);
            let without = cache.moddil(command, false);
            let without_did = after(&cache, &without);
            assert!(with.asked(), "{command:?}, {state}: {with:?}");
            assert!(!without.asked(), "{command:?}, {state}: {without:?}");
            assert_eq!(with.shown(), without.shown(), "{command:?}, {state}");
            assert_eq!(with_did, without_did, "{command:?}, {state}");
            // What each state is, whoever checked it.
            let (code, err) = (with.code, with.err.as_str());
            match state {
                "has an error" => {
                    assert!(code == Some(1) && err.contains("E0201"), "{with:?}");
                    let last = err.lines().last().unwrap_or_default();
                    assert!(last.starts_with("moddil: "), "{with:?}");
                }
                _ => assert!(err.contains("W0201") && !err.contains("E0"), "{with:?}"),
            }
            // The program as it is now is in the cache, unless it has errors: nothing is
            // asked for it again, and the same is shown.
            if state != "has an error" {
                let again = cache.moddil(command, true);
                assert!(!again.asked(), "{command:?}, {state}: {again:?}");
                assert_eq!(again.shown(), with.shown(), "{command:?}, {state}");
            }
        }
    }
    let status = cache.moddil(&["cache", "status"], true);
    assert!(status.out.contains("keeping 1 program"), "{status:?}");
}

#[test]
fn run_asks_the_cache_process_and_shows_the_same() {
    let commands: [&[&str]; 2] = [&["run", "app"], &["run", "--interp", "app"]];
    same_with_and_without("cache-process-run", &commands, |_, gave| {
        // The exit codes of a program that ran, and of one that trapped.
        if gave.err.contains("never here") {
            assert_eq!(gave.code, Some(70), "{gave:?}");
        } else if gave.code == Some(0) {
            assert!(gave.out == "2\n" || gave.out == "3\n", "{gave:?}");
        }
        String::new()
    });
}

/// The parent asks the cache process; the processes it runs the tests in read the cache.
#[test]
fn test_asks_the_cache_process_and_shows_the_same() {
    let commands: [&[&str]; 1] = [&["test", "--hash-seed", "1", "app"]];
    same_with_and_without("cache-process-test", &commands, |_, gave| {
        if gave.code == Some(0) {
            assert!(gave.out.contains("1 passed, 0 failed"), "{gave:?}");
        } else if !gave.err.contains("E0201") {
            assert!(gave.out.contains("0 passed, 1 failed"), "{gave:?}");
        }
        String::new()
    });
}

#[test]
fn build_asks_the_cache_process_and_builds_the_same() {
    super::ensure_runtime();
    let exe = format!("built{}", std::env::consts::EXE_SUFFIX);
    let commands: [&[&str]; 1] = [&["build", "app", "-o", &exe]];
    same_with_and_without("cache-process-build", &commands, |cache, gave| {
        if gave.code != Some(0) {
            return String::new();
        }
        // What the program built does.
        let ran = Command::new(cache.root.join(&exe))
            .output()
            .expect("the built program runs");
        format!("{ran:?}")
    });
}
