//! Files, pipes and the terminal, as a program's root capabilities give them.

use std::process::Stdio;

use moddil_test_support::all;

use super::*;

/// Its `main` reads the real time through `Clock`, so exiting with 0 says the clock is the
/// system's, in each runner (`os.clock.1`).
fn a_main_with_root_capabilities_runs(how: &[&str], _: &str) {
    ensure_runtime();
    let out = ran(how, &repo().join("conformance/2027/main/roots"));
    assert!(out.ok(), "{how:?}: {}", out.stderr);
}

each_way!(a_main_with_root_capabilities_runs, run);

/// Built, it does as it does run (`os.clock.1`).
#[test]
fn a_main_with_root_capabilities_builds() {
    let dir = repo().join("conformance/2027/main/roots");
    let exe = tmp("cli/roots").with_extension(std::env::consts::EXE_EXTENSION);
    let Some(out) = build(&dir, &exe, &[]) else {
        return;
    };
    assert!(out.ok(), "{}", out.stderr);
    assert!(Command::new(&exe).ran().ok());
}

/// Its `main` makes, reads, lists, renames and removes files through `FsRoot`, narrowed to
/// `out`, and checks the errors; it leaves `out/done.txt`. Each runner works in a directory of
/// its own (`os.file.1`).
fn a_main_reads_and_writes_files_through_fs_root(how: &[&str], way: &str) {
    let project = repo().join("conformance/2027/main/files");
    if !can_run(how) {
        return;
    }
    let dir = fresh(format!("cli/files-{way}"));
    std::fs::create_dir_all(dir.join("out")).expect("a temporary directory");
    let out = moddil().args(how).arg(&project).current_dir(&dir).ran();
    assert!(out.ok(), "{how:?}: {}", out.stderr);
    let left: Vec<String> = std::fs::read_dir(dir.join("out"))
        .expect("the directory is there")
        .map(|e| {
            e.expect("an entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    assert_eq!(left, ["done.txt"], "{how:?}");
    assert_eq!(
        std::fs::read_to_string(dir.join("out/done.txt")).expect("it was written"),
        "done"
    );
}

each_way!(a_main_reads_and_writes_files_through_fs_root, run);

/// A pipe nothing has written to, by its path, and the end of it this test writes to: a FIFO,
/// open to read and write so that its opening for reading does not wait, or on Windows a named
/// pipe's server.
struct Pipe {
    path: String,
    far: std::fs::File,
}

#[cfg(unix)]
fn pipe(dir: &Path, name: &str) -> Pipe {
    let path = dir.join(name);
    let made = Command::new("mkfifo").arg(&path).status();
    assert!(made.is_ok_and(|s| s.success()), "mkfifo");
    let far = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&path)
        .expect("the pipe's far end");
    Pipe {
        path: path.to_string_lossy().into_owned(),
        far,
    }
}

#[cfg(windows)]
#[allow(unsafe_code)]
fn pipe(_: &Path, name: &str) -> Pipe {
    use std::os::windows::io::FromRawHandle;
    use windows_sys::Win32::Storage::FileSystem::PIPE_ACCESS_OUTBOUND;
    use windows_sys::Win32::System::Pipes::CreateNamedPipeW;
    let path = format!(r"\\.\pipe\moddil-cli-{}-{name}", std::process::id());
    let wide: Vec<u16> = path.encode_utf16().chain([0]).collect();
    // SAFETY: a new pipe's server end, with one instance, which `far` owns.
    let h = unsafe {
        CreateNamedPipeW(
            wide.as_ptr(),
            PIPE_ACCESS_OUTBOUND,
            0,
            1,
            4096,
            4096,
            0,
            std::ptr::null(),
        )
    };
    assert!(h as isize != -1, "a pipe");
    // SAFETY: the server's handle, just made.
    let far = unsafe { std::fs::File::from_raw_handle(h as _) };
    Pipe { path, far }
}

/// A task that is cancelled ends at its next file function (`os.file.cancel.1`), on each
/// runner: its `main` checks what a task cancelled before it ran is given, and exits with 0.
/// Under the parallel runtime its tasks also wait for a read of a pipe nothing has written to,
/// and are cancelled there by `timeout`, a lost `race` and their scope's failure
/// (`os.file.cancel.2`), one after its file's number was closed (`os.file.cancel.3`): were one
/// not, its scope would wait for it for ever, and the program is stopped after a while.
/// Then, told to on standard error, this writes to the pipe what the program's next read is
/// given: the cancelled reads took nothing. The parallel runtime runs twice: with the OS
/// doing the file I/O itself where it does (`io_uring`, a completion port), its operation
/// cancelled there, and with the blocking executor doing it (`MODDIL_FILE_IO=threads`), as
/// where the OS has none of its own, the call of its thread interrupted.
fn a_cancelled_task_ends_its_file_operation_everywhere(how: &[&str], way: &str) {
    use std::io::{BufRead, Read, Write};
    ensure_runtime();
    let project = repo().join("conformance/2027/main/cancelled");
    eprintln!("file I/O: {}", moddil_host::aio::backend());
    let parallel = &["run", "--runtime", "parallel"][..];
    let threads = way == "parallel_threads";
    if !can_run(how) {
        return;
    }
    let dir = fresh(format!("cli/cancelled-{way}"));
    std::fs::create_dir_all(dir.join("out")).expect("a temporary directory");
    let waits = how == parallel;
    let mut read = waits.then(|| pipe(&dir, "cancelled"));
    let closed = waits.then(|| pipe(&dir, "closed"));
    let mut run = moddil();
    run.args(how).arg(&project).current_dir(&dir);
    if threads {
        run.env("MODDIL_FILE_IO", "threads");
    }
    if let (Some(p), Some(o)) = (&read, &closed) {
        run.args(["--", "--pipe", &p.path, "--other", &o.path]);
    }
    // A program whose task was not cancelled waits for ever: it is ended, and fails the test.
    let program = Running::start(run.stdout(Stdio::null()).stderr(Stdio::piped()));
    let mut said = std::io::BufReader::new(program.pipes().2.expect("its standard error"));
    if let Some(p) = &mut read {
        let mut line = String::new();
        said.read_line(&mut line).expect("a line");
        assert_eq!(
            line.trim(),
            "write",
            "{how:?}: a task waiting for the pipe was not cancelled"
        );
        p.far.write_all(b"pipe").expect("written");
    }
    let mut rest = String::new();
    let _ = said.read_to_string(&mut rest);
    assert_eq!(program.end(), Some(0), "{how:?}: {rest}");
    drop(closed);
    let left = std::fs::read_dir(dir.join("out"))
        .expect("the directory is there")
        .count();
    assert_eq!(left, 0, "{how:?}: a cancelled task's files were made");
}

each_way!(a_cancelled_task_ends_its_file_operation_everywhere:
    native => &["run"],
    parallel => &["run", "--runtime", "parallel"],
    parallel_threads => &["run", "--runtime", "parallel"],
    interp => &["run", "--interp"],
    wasm => &["run", "--wasm"],
);

/// A trap ends a run one of whose tasks waits for a read of a pipe nothing writes to
/// (`os.file.5`): the run ends, trapped, and does not wait for the read, whether the OS does
/// the file I/O itself or the blocking executor does. Were the read not ended, the program
/// would be stopped after a while.
fn a_trap_ends_a_run_whose_task_waits_for_a_read(how: &[&str], way: &str) {
    ensure_runtime();
    let project = repo().join("conformance/2027/main/cancelled");
    let dir = fresh(format!("cli/trapped-{way}"));
    std::fs::create_dir_all(dir.join("out")).expect("a temporary directory");
    let p = pipe(&dir, &format!("trapped-{way}"));
    let mut run = moddil();
    run.args(how).arg(&project).current_dir(&dir);
    if way == "threads" {
        run.env("MODDIL_FILE_IO", "threads");
    }
    run.args(["--", "--trap", &p.path]);
    let out = Running::start(run.stdout(Stdio::null()).stderr(Stdio::piped())).finish();
    assert_eq!(out.code, Some(70), "{how:?}: {}", out.stderr);
    assert!(out.stderr.contains("assertion failed"), "{}", out.stderr);
}

each_way!(a_trap_ends_a_run_whose_task_waits_for_a_read:
    by_os => &["run", "--runtime", "parallel"],
    threads => &["run", "--runtime", "parallel"],
);

/// What `program` (a `moddil` or a Node command) writes to standard output when given `input`
/// on standard input, which is then closed, and its exit code.
fn piped(program: &mut Command, input: &str) -> (String, Option<i32>) {
    use std::io::Write;
    let running = Running::start(
        program
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped()),
    );
    let (stdin, stdout, stderr) = running.pipes();
    let (stdout, _stderr) = (all(stdout), all(stderr));
    (stdin.expect("a pipe").write_all(input.as_bytes())).expect("the input goes");
    let code = running.end();
    (stdout.join().expect("its standard output"), code)
}

/// The terminal is a connection (`os.term.1`), on each runner: what standard input brings
/// arrives on it and what is sent to it goes to standard output, in order; a pipe has no size
/// and no raw mode; and standard input ending ends the connection's arrivals. As WASM the
/// program is a built package run by Node, whose standard input is the program's.
#[test]
fn a_program_reads_and_writes_its_terminal() {
    let project = repo().join("conformance/2027/main/terminal");
    let runners: [&[&str]; 3] = [&[], &["--interp"], &["--runtime", "parallel"]];
    for how in runners {
        let run = || {
            let mut c = moddil();
            c.arg("run").args(how).arg(&project);
            c
        };
        let (out, code) = piped(&mut run(), "hi!q zz");
        assert_eq!(
            (out.as_str(), code),
            ("raw -1 size 0\nHI!\n3 written\n", Some(0)),
            "{how:?}"
        );
        let (out, code) = piped(&mut run(), "abc");
        assert_eq!(
            (out.as_str(), code),
            ("raw -1 size 0\nABC", Some(70)),
            "{how:?}"
        );
    }
    let Some(node) = node() else {
        return;
    };
    let dir = fresh("terminal");
    let built = moddil()
        .args(["build", "--wasm"])
        .arg(&project)
        .arg("-o")
        .arg(dir.join("terminal.mjs"))
        .ran();
    assert!(built.ok(), "{}", built.stderr);
    let mut run = Command::new(node);
    run.arg(dir.join("terminal.mjs"));
    let (out, code) = piped(&mut run, "hi!q zz");
    assert_eq!(
        (out.as_str(), code),
        ("raw -1 size 0\nHI!\n3 written\n", Some(0)),
        "as WASM"
    );
}
