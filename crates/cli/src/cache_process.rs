//! The compiler's cache process (layer 1 of `specs/build-times.md`: Cached builds): a process that
//! keeps the programs it checked, so `moddil check` of one of them again finds what did not
//! change already known.
//!
//! It runs only when asked for: `moddil cache start` starts one, `moddil cache stop` ends
//! it, and it ends by itself after [`IDLE`] without a command, or when the `moddil` it was
//! started from is another file than it was. `moddil check` asks a running one, and checks
//! by itself where none runs (or with `MODDIL_CACHE_DAEMON=off`). `moddil run`, `build` and `test`
//! ask it the same when the program is not in the cache of checked mods as it is
//! ([`checked`]): it checks, they read what it kept there and go on by themselves, so a
//! program's input and output, its arguments, its environment, its directory and its exit
//! code are the command's. It learns of an edit by reading
//! the program's files again for each command: the files that differ get their new text in
//! the database it kept, and the queries that depend on them run again.
//!
//! A command reaches it over a named pipe (Windows) or a Unix socket (in the user's runtime
//! directory, or the temporary one), named for the user, this compiler and the cache
//! directory: another `moddil` has another cache process.
//! A request is one line of JSON and so is its answer.

use std::io::{BufRead, BufReader, IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use clap::Subcommand;
use moddil_project::Project;
use moddil_sema::{Checks, Database, FileId, Severity};
use moddil_syntax::target::Target;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::{cache, program, report};

/// How long a cache process no command asks anything of keeps running.
const IDLE: Duration = Duration::from_secs(30 * 60);
/// How many programs a cache process keeps: the ones asked for last.
const KEPT: usize = 4;

/// `moddil cache`'s commands: the cache process's.
#[derive(Subcommand)]
pub(crate) enum What {
    /// Starts the cache process, if none runs: `moddil check`, `run`, `build` and `test` ask it
    /// from then on.
    Start,
    /// Ends the cache process.
    Stop,
    /// Says whether a cache process runs, and how many programs it keeps.
    Status,
    /// Shows what the per-user cache holds: its directory, and for each part (the checked
    /// mods, the fetched sources, the built C code) how many entries, how large and how long
    /// since one was read, and the same of each mod.
    Show,
    /// Removes what the cache holds: all of it, or the parts named, or of those only the
    /// entries nothing wrote or read for `--older-than` days. All of it is made again when
    /// it is needed.
    Clean {
        /// The parts to clean: `checked` (the checked mods), `src` (the fetched sources),
        /// `c` (the built C code). By default, all.
        #[arg(value_parser = cache::PARTS.map(|(name, _)| name))]
        parts: Vec<String>,
        /// Only the entries nothing read for at least this many days.
        #[arg(long, value_name = "DAYS")]
        older_than: Option<u64>,
    },
    /// The cache process itself, as `start` runs it.
    #[command(hide = true)]
    Run,
}

/// What a command and the cache process talk over.
trait Stream: Read + Write {}
impl<T: Read + Write> Stream for T {}

/// What names this user's cache process of this compiler, over this cache.
fn id() -> String {
    let user = std::env::var("USERNAME")
        .or_else(|_| std::env::var("USER"))
        .unwrap_or_default();
    // And for the cache it reads and fills: a command with another asks another cache process.
    let cache = moddil_project::cache_dir();
    let hash = Sha256::digest(format!(
        "{user}\n{}\n{}",
        moddil_check::cache::compiler(),
        cache.display()
    ));
    hash.iter().take(8).map(|b| format!("{b:02x}")).collect()
}

// The named pipe is the OS's to make and to wait at: `std` opens one, and makes none.
#[cfg(windows)]
#[allow(unsafe_code)]
mod os {
    use std::os::windows::io::{AsRawHandle, FromRawHandle};
    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_PIPE_CONNECTED, GetLastError, HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE,
        SetHandleInformation,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_FIRST_PIPE_INSTANCE, FlushFileBuffers, PIPE_ACCESS_DUPLEX,
    };
    use windows_sys::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE,
        PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
    };

    use super::Stream;

    fn address() -> String {
        format!(r"\\.\pipe\moddil-cache-{}", super::id())
    }

    /// A connection to the cache process, if one runs.
    pub(super) fn connect() -> Option<Box<dyn Stream>> {
        // The pipe is busy between two commands, for a moment.
        const BUSY: i32 = 231;
        for _ in 0..100 {
            let pipe = std::fs::File::options()
                .read(true)
                .write(true)
                .open(address());
            match pipe {
                Ok(f) => return Some(Box::new(f)),
                Err(e) if e.raw_os_error() == Some(BUSY) => {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                Err(_) => return None,
            }
        }
        None
    }

    /// Serves each command that connects with `each`, one at a time, for ever.
    ///
    /// # Errors
    ///
    /// That the pipe could not be made: another cache process has it.
    pub(super) fn serve(mut each: impl FnMut(&mut dyn Stream)) -> std::io::Result<()> {
        let name: Vec<u16> = address().encode_utf16().chain([0]).collect();
        let mut first = FILE_FLAG_FIRST_PIPE_INSTANCE;
        loop {
            // SAFETY: the name is a string that ends with a zero, and the rest are numbers.
            let pipe = unsafe {
                CreateNamedPipeW(
                    name.as_ptr(),
                    PIPE_ACCESS_DUPLEX | first,
                    PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                    PIPE_UNLIMITED_INSTANCES,
                    1 << 16,
                    1 << 16,
                    0,
                    std::ptr::null(),
                )
            };
            if pipe == INVALID_HANDLE_VALUE {
                return Err(std::io::Error::last_os_error());
            }
            first = 0;
            // SAFETY: the pipe is one this made, and it waits without an overlapped
            // structure.
            let connected = unsafe { ConnectNamedPipe(pipe, std::ptr::null_mut()) } != 0
                || unsafe { GetLastError() } == ERROR_PIPE_CONNECTED;
            if !connected {
                // SAFETY: the handle is this function's, and nothing else has it.
                unsafe { CloseHandle(pipe) };
                continue;
            }
            // SAFETY: the handle is an open pipe that nothing else owns; the file closes it.
            let mut file = unsafe { std::fs::File::from_raw_handle(pipe) };
            each(&mut file);
            // SAFETY: the handle is open until the file is dropped, below.
            unsafe {
                FlushFileBuffers(pipe);
                DisconnectNamedPipe(pipe);
            }
        }
    }

    /// Nothing is left behind by a cache process that ends.
    pub(super) fn leave() {}

    /// Has `command` run apart from the console that started it.
    pub(super) fn detach(command: &mut std::process::Command) {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x8;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x200;
        command.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
        // What this command reads and writes is not the cache process's to keep open: whoever
        // waits for this command's output to end would wait for the cache process's.
        for stream in [
            std::io::stdin().as_raw_handle(),
            std::io::stdout().as_raw_handle(),
            std::io::stderr().as_raw_handle(),
        ] {
            // SAFETY: the handle is one of this process's own, open while it runs, or
            // none, which the call refuses.
            unsafe { SetHandleInformation(stream, HANDLE_FLAG_INHERIT, 0) };
        }
    }
}

#[cfg(unix)]
mod os {
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::path::PathBuf;

    use super::Stream;

    /// In the user's runtime directory, or the temporary one: a socket's path is short.
    fn address() -> PathBuf {
        let dir = std::env::var_os("XDG_RUNTIME_DIR")
            .filter(|d| !d.is_empty())
            .map_or_else(std::env::temp_dir, PathBuf::from);
        dir.join(format!("moddil-cache-{}.sock", super::id()))
    }

    /// A connection to the cache process, if one runs.
    pub(super) fn connect() -> Option<Box<dyn Stream>> {
        Some(Box::new(UnixStream::connect(address()).ok()?))
    }

    /// Serves each command that connects with `each`, one at a time, for ever.
    ///
    /// # Errors
    ///
    /// That the socket could not be made, or that another cache process has it.
    pub(super) fn serve(mut each: impl FnMut(&mut dyn Stream)) -> std::io::Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let address = address();
        if UnixStream::connect(&address).is_ok() {
            return Err(std::io::Error::other("a cache process runs already"));
        }
        // A socket nothing answers at is one a cache process that was killed left.
        let _ = std::fs::remove_file(&address);
        if let Some(dir) = address.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let listener = UnixListener::bind(&address)?;
        std::fs::set_permissions(&address, std::fs::Permissions::from_mode(0o600))?;
        for stream in listener.incoming() {
            if let Ok(mut stream) = stream {
                each(&mut stream);
            }
        }
        Ok(())
    }

    /// Removes the socket of a cache process that ends.
    pub(super) fn leave() {
        let _ = std::fs::remove_file(address());
    }

    /// Has `command` run apart from the terminal's process group.
    pub(super) fn detach(command: &mut std::process::Command) {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
}

/// The cache process's answer to `request`, or `None` if none runs (or answers).
fn ask(request: &Value) -> Option<Value> {
    ask_on(os::connect()?, request)
}

/// The answer to `request` of the cache process at the other end of `stream`.
fn ask_on(mut stream: Box<dyn Stream>, request: &Value) -> Option<Value> {
    stream.write_all(format!("{request}\n").as_bytes()).ok()?;
    stream.flush().ok()?;
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).ok()?;
    serde_json::from_str(&line).ok()
}

/// Whether this command asks a cache process: not with `MODDIL_CACHE_DAEMON=off`.
fn asks() -> bool {
    !moddil_env::CACHE_DAEMON.is("off")
}

/// What asks for a check of the program at `file`, as this command was told to read it, and
/// for what a command that goes on to run or build it for `reach` reads of it besides
/// (`"host"` for this machine, `"wasm"`), if any.
fn check_request(file: &Path, reach: Option<&str>) -> Option<Value> {
    let dir = std::env::current_dir().ok()?;
    Some(json!({
        "do": "check",
        "reach": reach,
        "dir": dir.to_str()?,
        "file": file.to_str()?,
        "configuration": program::CONFIGURATION.get().cloned().flatten(),
        "timings": program::TIMINGS.get() == Some(&true),
        "colour": std::io::stderr().is_terminal(),
    }))
}

/// `moddil check file`, by the cache process: `None` if none runs, or if it leaves the check to
/// the command (a program it cannot read, which the command reports).
///
/// # Errors
///
/// How many diagnostics the program has, each shown, if any is an error.
pub(crate) fn check(file: &Path) -> Option<Result<ExitCode, String>> {
    if !asks() {
        return None;
    }
    let answer = ask(&check_request(file, None)?)?;
    let shown = answer.get("shown")?.as_str()?;
    eprint!("{shown}");
    Some(match answer.get("error").and_then(Value::as_str) {
        Some(why) => Err(why.to_string()),
        None => Ok(ExitCode::SUCCESS),
    })
}

/// Has the cache process, if one runs, check the program at `file` for a command that goes
/// on to run, build or test it, when `anew` says the command would have to check it: the
/// process checks it in the database it kept, and what it found is in the cache of checked
/// mods after, the program whole, where the command reads it as it reads any program checked
/// before, and with it the C functions the program reaches as it is for this machine, or
/// for WebAssembly if `wasm` ([`program::reached_c`]), which the command reads next. So the
/// command shows the warnings itself, and loads and runs the program itself.
/// Nothing is asked of a program the cache has already, and `anew` is not called with no
/// cache process: a command pays for neither.
///
/// # Errors
///
/// How many diagnostics the program has, each shown as the command would show it, if any is
/// an error: nothing is in the cache then.
pub(crate) fn checked(file: &Path, wasm: bool, anew: impl FnOnce() -> bool) -> Result<(), String> {
    if !asks() {
        return Ok(());
    }
    let Some(stream) = os::connect() else {
        return Ok(());
    };
    if !anew() {
        return Ok(());
    }
    let started = Instant::now();
    let reach = if wasm { "wasm" } else { "host" };
    let answer = check_request(file, Some(reach)).and_then(|request| ask_on(stream, &request));
    // No answer, or one that leaves the check to the command.
    let Some(answer) = answer else { return Ok(()) };
    let Some(shown) = answer.get("shown").and_then(Value::as_str) else {
        return Ok(());
    };
    if let Some(why) = answer.get("error").and_then(Value::as_str) {
        eprint!("{shown}");
        return Err(why.to_string());
    }
    if program::TIMINGS.get() == Some(&true) {
        eprintln!(
            "timings: checked by the cache process, which {} the program, in {}",
            knew(answer["knew"] == true),
            program::took(started.elapsed())
        );
    }
    Ok(())
}

/// What `--timings` says of a cache process that had the program already, or had not.
fn knew(known: bool) -> &'static str {
    if known { "knew" } else { "did not know" }
}

/// `moddil cache`.
///
/// # Errors
///
/// That the cache process did not start, or that another has its place.
pub(crate) fn command(what: &What) -> Result<ExitCode, String> {
    let status = || ask(&json!({"do": "status"}));
    let says = |s: &Value| {
        format!(
            "the cache process runs (process {}), keeping {} program(s)",
            s["process"], s["programs"]
        )
    };
    match what {
        What::Show => cache::show(),
        What::Clean { parts, older_than } => cache::clean(parts, *older_than),
        What::Run => {
            serve().map_err(|e| format!("the cache process: {e}"))?;
        }
        What::Status => match status() {
            Some(s) => println!("moddil: {}", says(&s)),
            None => println!("moddil: no cache process runs"),
        },
        What::Stop => match ask(&json!({"do": "stop"})) {
            Some(_) => println!("moddil: the cache process is stopped"),
            None => println!("moddil: no cache process runs"),
        },
        What::Start => {
            if let Some(s) = status() {
                println!("moddil: {}", says(&s));
                return Ok(ExitCode::SUCCESS);
            }
            let exe = std::env::current_exe().map_err(|e| format!("the cache process: {e}"))?;
            let mut run = std::process::Command::new(exe);
            run.args(["cache", "run"])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null());
            os::detach(&mut run);
            run.spawn().map_err(|e| format!("the cache process: {e}"))?;
            let started = Instant::now();
            let s = loop {
                if let Some(s) = status() {
                    break s;
                }
                if started.elapsed() > Duration::from_secs(10) {
                    return Err("the cache process did not start".to_string());
                }
                std::thread::sleep(Duration::from_millis(20));
            };
            println!(
                "moddil: {}; it stops after {} minutes without a command, or by `moddil cache \
                 stop`",
                says(&s),
                idle().as_secs() / 60
            );
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// [`IDLE`], or the seconds `MODDIL_CACHE_DAEMON_IDLE` gives.
fn idle() -> Duration {
    moddil_env::CACHE_DAEMON_IDLE
        .text()
        .and_then(|s| s.parse().ok())
        .map_or(IDLE, Duration::from_secs)
}

/// A program the cache process keeps.
struct Warm {
    /// What was asked for: where, which file or directory, in which configuration.
    asked: (PathBuf, PathBuf, Option<String>),
    /// The project as it was read last, without its files' texts, and the texts.
    shape: Project,
    texts: Vec<String>,
    db: Database,
    checks: Checks,
    used: Instant,
}

/// `project` without its files' texts, and the texts.
fn shape(mut project: Project) -> (Project, Vec<String>) {
    let texts = project
        .files
        .iter_mut()
        .map(|f| std::mem::take(&mut f.text))
        .collect();
    (project, texts)
}

/// The cache process: answers each command until it is stopped or idle.
fn serve() -> std::io::Result<()> {
    static ASKED: AtomicU64 = AtomicU64::new(0);
    let began = Instant::now();
    let compiler = moddil_check::cache::identity();
    // Away from any directory a command was run in: none is kept from being removed.
    let home = moddil_project::cache_dir();
    let _ = std::fs::create_dir_all(&home);
    let _ = std::env::set_current_dir(&home);
    let idle = idle();
    std::thread::spawn(move || {
        loop {
            std::thread::sleep(Duration::from_secs(1).min(idle));
            let since = began.elapsed().as_secs() - ASKED.load(Ordering::Relaxed);
            // The compiler it is was replaced: its answers would be an old compiler's.
            if since >= idle.as_secs() || moddil_check::cache::identity() != compiler {
                os::leave();
                std::process::exit(0);
            }
        }
    });
    let mut warm: Vec<Warm> = Vec::new();
    os::serve(|stream| {
        ASKED.store(began.elapsed().as_secs(), Ordering::Relaxed);
        let mut line = String::new();
        // A reader of its own for the line: the answer is written to the stream after.
        let mut bytes = Vec::new();
        let mut byte = [0u8];
        while let Ok(1) = stream.read(&mut byte) {
            if byte[0] == b'\n' {
                break;
            }
            bytes.push(byte[0]);
        }
        line.push_str(&String::from_utf8_lossy(&bytes));
        let Ok(request) = serde_json::from_str::<Value>(&line) else {
            return;
        };
        let answer = match request["do"].as_str() {
            Some("status") => json!({"process": std::process::id(), "programs": warm.len()}),
            Some("stop") => {
                let _ = stream.write_all(b"{}\n");
                let _ = stream.flush();
                os::leave();
                std::process::exit(0);
            }
            Some("check") => {
                // A check that panics is the command's to make, and to show the panic of.
                let checked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    check_in(&mut warm, &request)
                }));
                let _ = std::env::set_current_dir(&home);
                match checked {
                    Ok(Some(answer)) => answer,
                    Ok(None) => json!({}),
                    Err(_) => {
                        warm.clear();
                        json!({})
                    }
                }
            }
            _ => json!({}),
        };
        let _ = stream.write_all(format!("{answer}\n").as_bytes());
        let _ = stream.flush();
        ASKED.store(began.elapsed().as_secs(), Ordering::Relaxed);
    })
}

/// The answer to a `check`: what the command shows, and its error if the program has any.
/// `None` leaves the check to the command.
fn check_in(warm: &mut Vec<Warm>, request: &Value) -> Option<Value> {
    let started = Instant::now();
    let dir = PathBuf::from(request["dir"].as_str()?);
    let file = PathBuf::from(request["file"].as_str()?);
    let configuration = request["configuration"].as_str().map(str::to_string);
    // The program is read as the command would read it: its files are named from there.
    std::env::set_current_dir(&dir).ok()?;
    let mut project = moddil_project::load(&file).ok()?;
    if let Some(name) = &configuration {
        project.configure(name).ok()?;
    }
    let read = started.elapsed();
    let files: Vec<(String, String)> = project
        .files
        .iter()
        .map(|f| (f.display.clone(), f.text.clone()))
        .collect();
    let (now, texts) = shape(project.clone());
    let asked = (dir, file, configuration);
    // The program kept is the one read now if only texts differ, and none of those decides
    // which settings the project is checked in.
    let settles = |text: &str| text.contains("if const");
    let kept = warm.iter().position(|w| w.asked == asked);
    let same = kept.is_some_and(|k| {
        let w = &warm[k];
        w.shape == now
            && w.texts
                .iter()
                .zip(&texts)
                .all(|(a, b)| a == b || !(settles(a) || settles(b)))
    });
    let known = match kept {
        Some(k) if same => {
            let w = &mut warm[k];
            let program = w.checks.program();
            for (f, text) in texts.iter().enumerate() {
                if w.texts[f] != *text {
                    program.retext(&mut w.db, FileId::new(f), text.clone());
                }
            }
            w.texts = texts;
            true
        }
        _ => {
            if let Some(k) = kept {
                warm.remove(k);
            }
            if warm.len() >= KEPT
                && let Some(oldest) = (0..warm.len()).min_by_key(|k| warm[*k].used)
            {
                warm.remove(oldest);
            }
            let db = moddil_check::database();
            let checks = Checks::of(&db, &project);
            warm.push(Warm {
                asked,
                shape: now,
                texts,
                db,
                checks,
                used: Instant::now(),
            });
            false
        }
    };
    let w = match kept {
        Some(k) if same => &mut warm[k],
        _ => warm.last_mut()?,
    };
    w.used = Instant::now();
    let (all, cached) = moddil_check::cache::diagnostics(&mut w.db, &w.checks);
    let mut shown: Vec<u8> = Vec::new();
    if request["timings"] == true {
        for line in program::timings(read, started.elapsed(), &cached) {
            let _ = writeln!(shown, "{line}");
        }
        let _ = writeln!(
            shown,
            "timings: by the cache process, which {} the program",
            knew(known)
        );
    }
    let colour = request["colour"] == true;
    for d in &all {
        let (name, text) = &files[d.file.index()];
        report::diagnostic_to(&mut shown, colour, name, text, d);
    }
    let error = all
        .iter()
        .any(|d| d.severity == Severity::Error)
        .then(|| report::errors(all.len()));
    // What a command that runs or builds the program reads next, found where its bodies are
    // known already.
    let target = match request["reach"].as_str() {
        Some("host") => Some(Target::host()),
        Some("wasm") => Some(Target::WASM),
        _ => None,
    };
    if let Some(target) = target.filter(|_| error.is_none()) {
        program::reached_c(&w.db, w.checks.program_for(&project, target), target);
    }
    Some(json!({"shown": String::from_utf8_lossy(&shown), "error": error, "knew": known}))
}
