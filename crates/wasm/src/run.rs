//! Running a compiled module in Node ([`host.cjs`](host.cjs)), as the JIT runner runs native
//! code: each entry's result or error shown, its result dropped, its allocations counted, its
//! trap reported where the interpreter reports it, and the values it observes shown.
//!
//! A value is shown here, from its bytes in the module's memory ([`Remote`]). The host is told
//! which values are shown from their own bytes alone (most are: numbers, and structs, enums,
//! tuples and arrays of them), and sends those bytes with the observation, and a result's with
//! the run's status, having dropped it and counted what is left; so a run is then one exchange.
//! A value that points elsewhere (a `String`, a `Vec`, a borrow) is read while the host waits,
//! a page at a time. The exchange is described at the top of [`host.cjs`](host.cjs).
//!
//! [`Hosts`] runs the programs: a host (a Node process, with the runtime compiled) is kept from
//! one program's tests to the next's, each program in instances and a memory of its own. A
//! program that has the OS (`main`, or a test that takes root capabilities) and a host an engine
//! stopped a run in are the exceptions: what they leave in the process (open files and sockets,
//! timers, a stack the engine unwound) is not the next program's to find, so such a host runs
//! that program only.

use moddil_cast::Low;
use moddil_mir::CompileError;
use std::cell::RefCell;
use std::collections::HashMap;
use std::io::{BufRead, BufReader, IsTerminal, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use moddil_backend::show::{Memory, Show};
use moddil_mir::Site;
use moddil_mir::TrapClass;
use moddil_sema::{AdtId, Database, Db, FileId, FnId, Item, Program, TestId};
use moddil_syntax::TextRange;

use crate::compile::{Compiled, compile, compile_kept};
use crate::module::RECORD_WORDS;

/// Why a run gave no result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Wasm {
    /// Something the program reaches is not compiled to WASM yet: what.
    Unsupported(CompileError),
    /// A check failed: its class, where (the file, by index, and its source), and, for a failed
    /// `assert`, each part of its condition with its value if it was evaluated; and, for a
    /// deadlock, what each task waits for. Last, the reason the trap is written with.
    Trap(
        TrapClass,
        FileId,
        TextRange,
        Vec<(TextRange, Option<String>)>,
        Option<String>,
        Option<String>,
    ),
    /// A run that returned left this many allocations unfreed: a bug in the backend.
    Leak(i64),
    /// An error left the run: where it was raised, the error as Moddil source, its trace
    /// (`err.trace.1`), and the types of the errors suppressed with it (`err.suppressed.1`).
    Failed(
        FileId,
        TextRange,
        String,
        Vec<moddil_backend::TraceStep>,
        Vec<String>,
    ),
    /// There is no host to run it in (Node): why.
    NoHost(String),
    /// The Node there is cannot run it: it has no JSPI, which Node has from version 26.
    OldHost(String),
    /// The engine stopped it (a bug in the backend): how.
    Crash(String),
    /// It ran past its time limit ([`TestPlan::timeout`]), and its host was ended.
    TimedOut,
}

/// An observed `// =>` value: the file, the expression and its value as Moddil source.
pub type Observed = (FileId, TextRange, String);

/// What a run of tests gives: each test's values observed, and how it ended.
pub type TestRuns = Vec<(Vec<Observed>, Result<(), Wasm>)>;

/// One line the host wrote: its fields, as text or numbers.
type Line = HashMap<String, Value>;

#[derive(Debug, Clone)]
enum Value {
    Num(i64),
    Str(String),
}

impl Value {
    fn num(&self) -> i64 {
        match self {
            Value::Num(n) => *n,
            Value::Str(_) => 0,
        }
    }
    fn str(&self) -> &str {
        match self {
            Value::Str(s) => s,
            Value::Num(_) => "",
        }
    }
}

/// Parses a flat JSON object of strings and integers, as the host writes them.
fn parse(line: &str) -> Option<Line> {
    let mut out = HashMap::new();
    let mut cs = line.trim().chars().peekable();
    let string = |cs: &mut std::iter::Peekable<std::str::Chars<'_>>| -> Option<String> {
        if cs.next()? != '"' {
            return None;
        }
        let mut s = String::new();
        loop {
            match cs.next()? {
                '"' => return Some(s),
                '\\' => match cs.next()? {
                    'n' => s.push('\n'),
                    't' => s.push('\t'),
                    'u' => {
                        let h: String = (0..4).filter_map(|_| cs.next()).collect();
                        s.push(char::from_u32(u32::from_str_radix(&h, 16).ok()?)?);
                    }
                    c => s.push(c),
                },
                c => s.push(c),
            }
        }
    };
    if cs.next()? != '{' {
        return None;
    }
    loop {
        match cs.peek()? {
            '}' => return Some(out),
            ',' => {
                cs.next();
            }
            _ => {
                let key = string(&mut cs)?;
                if cs.next()? != ':' {
                    return None;
                }
                let v = if *cs.peek()? == '"' {
                    Value::Str(string(&mut cs)?)
                } else {
                    let mut n = String::new();
                    while let Some(&c) = cs.peek() {
                        if c == ',' || c == '}' {
                            break;
                        }
                        n.push(c);
                        cs.next();
                    }
                    Value::Num(n.trim().parse().ok()?)
                };
                out.insert(key, v);
            }
        }
    }
}

fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(2 * bytes.len());
    for b in bytes {
        s.push(char::from(DIGITS[usize::from(b >> 4)]));
        s.push(char::from(DIGITS[usize::from(b & 15)]));
    }
    s
}

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len() / 2)
        .filter_map(|k| u8::from_str_radix(&s[2 * k..2 * k + 2], 16).ok())
        .collect()
}

/// The Node to run modules with: `MODDIL_NODE`, or `node` on the path.
fn node() -> String {
    moddil_env::NODE
        .text()
        .unwrap_or_else(|| "node".to_string())
}

/// Whether there is a Node to run modules with.
pub fn host_available() -> bool {
    Command::new(node())
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
}

/// What every host runs from, in a directory of their own: the host and the core it imports,
/// the runtime and the shim.
struct Files {
    dir: PathBuf,
}

impl Files {
    fn write() -> std::io::Result<Files> {
        static N: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "moddil-wasm-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir)?;
        let files = Files { dir };
        std::fs::write(files.host(), include_str!("host.cjs"))?;
        std::fs::write(files.dir.join("core.mjs"), crate::js::core())?;
        std::fs::write(files.runtime(), crate::runtime::BYTES)?;
        std::fs::write(files.shim(), crate::module::shim())?;
        // A run whose standard output takes no more ends this process where it is
        // (`os.stdio.1`), and drops nothing: they are removed first.
        let dir = files.dir.clone();
        moddil_host::when_gone(move || {
            let _ = std::fs::remove_dir_all(dir);
        });
        Ok(files)
    }

    fn host(&self) -> PathBuf {
        self.dir.join("host.cjs")
    }

    fn runtime(&self) -> PathBuf {
        self.dir.join("runtime.wasm")
    }

    fn shim(&self) -> PathBuf {
        self.dir.join("shim.wasm")
    }
}

impl Drop for Files {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// A host: a Node process that has the runtime compiled, and runs the program last loaded.
struct Host {
    /// Shared, so a watchdog can end it when a test runs past its time limit.
    child: Arc<Mutex<Child>>,
    /// Shared, so a run of `main` can be sent signals while it goes on; taken (closed) when the
    /// host ends, so its pending read of it ends.
    stdin: Arc<Mutex<Option<ChildStdin>>>,
    stdout: BufReader<ChildStdout>,
    /// What the run of `main` wants of this process's standard input, and what tells who
    /// reads it of a change.
    wants: Arc<(Mutex<Wants>, std::sync::Condvar)>,
    /// Whether a thread reads this process's standard input for it ([`forward_stdin`]).
    forwards: bool,
    /// Whether the run has asked for standard input.
    asked: bool,
}

impl Host {
    /// A new host, with no program yet.
    fn start(files: &Files) -> Result<Host, Wasm> {
        let mut child = Command::new(node())
            .arg(files.host())
            .arg(files.runtime())
            .arg(files.shim())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .envs(
                // What a run writes to standard output comes at each line, for a terminal.
                std::io::stdout()
                    .is_terminal()
                    .then_some((moddil_env::STDOUT_LINES.name(), "1")),
            )
            .spawn()
            .map_err(|e| Wasm::NoHost(format!("running {}: {e}", node())))?;
        let stdin = child
            .stdin
            .take()
            .ok_or(Wasm::NoHost("no pipe".to_string()))?;
        let stdout = BufReader::new(
            child
                .stdout
                .take()
                .ok_or(Wasm::NoHost("no pipe".to_string()))?,
        );
        let mut h = Host {
            child: Arc::new(Mutex::new(child)),
            stdin: Arc::new(Mutex::new(Some(stdin))),
            stdout,
            wants: Arc::default(),
            forwards: false,
            asked: false,
        };
        let l = h.line()?;
        if !l.contains_key("ready") {
            return Err(Wasm::Crash(format!("the host did not start: {l:?}")));
        }
        // Tasks, the OS and files suspend through JSPI.
        if l.get("jspi").map_or(0, Value::num) == 0 {
            return Err(Wasm::OldHost(format!(
                "`{}` has no JSPI: Node 26 or later is needed (`MODDIL_NODE` names another)",
                node()
            )));
        }
        Ok(h)
    }

    /// Loads `c`, in place of the program it had: instantiated afresh, in a memory of its own,
    /// its maps' order from `hash_seed` (`coll.hash.2`), or from a seed its runtime draws.
    fn load(&mut self, c: &Compiled<'_>, hash_seed: Option<u64>) -> Result<(), Wasm> {
        let l = c.layout;
        let layout = [
            l.pages,
            l.table,
            l.out,
            l.err,
            l.record,
            RECORD_WORDS,
            l.data.0,
            l.data.1,
            l.sites.0,
            l.sites.1,
            l.sites.2,
            u32::from(l.tasks),
        ]
        .map(|n| n.to_string())
        .join(",");
        let seed = hash_seed.map_or_else(|| "-".to_string(), |s| s.to_string());
        // The observations shown from their own bytes: each one's site and how many those are.
        let mut show = Show::new(c.items, &c.dyn_types, moddil_layout::WASM32_WORD);
        let in_place: Vec<String> = c
            .sites
            .iter()
            .enumerate()
            .filter_map(|(k, site)| {
                let n = match site {
                    Site::Observe(_, _, ty) | Site::Part(_, Some(ty), _) => show.in_place(ty)?,
                    // A part that was not evaluated has no value.
                    Site::Part(_, None, _) => 0,
                    _ => return None,
                };
                Some(format!("{k}:{n}"))
            })
            .collect();
        let in_place = if in_place.is_empty() {
            "-".to_string()
        } else {
            in_place.join(",")
        };
        self.ask(&format!(
            "load {layout} {seed} {in_place} {}",
            hex(&c.bytes)
        ))?;
        Ok(())
    }

    fn send(&mut self, cmd: &str) -> Result<(), Wasm> {
        let mut stdin = self.stdin.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(stdin) = stdin.as_mut() else {
            return Err(Wasm::Crash("the host has ended".to_string()));
        };
        // One write: the host reads a line at a time, and a lone newline is an empty command.
        stdin
            .write_all(format!("{cmd}\n").as_bytes())
            .and_then(|()| stdin.flush())
            .map_err(|e| Wasm::Crash(format!("the host stopped: {e}")))
    }

    /// The next line the host writes; [`Wasm::Crash`] if it says the host or the engine stopped.
    fn line(&mut self) -> Result<Line, Wasm> {
        let mut s = String::new();
        loop {
            s.clear();
            let n = self
                .stdout
                .read_line(&mut s)
                .map_err(|e| Wasm::Crash(e.to_string()))?;
            if n == 0 {
                return Err(Wasm::Crash("the host stopped".to_string()));
            }
            if let Some(l) = parse(&s) {
                if let Some(why) = l.get("fatal").or_else(|| l.get("crash")) {
                    return Err(Wasm::Crash(why.str().to_string()));
                }
                // What the run wrote to standard output or standard error (`os.stdio.1`):
                // written to this process's, in the order it comes.
                if let Some(text) = l.get("p") {
                    moddil_host::write_stdout(&String::from_utf8_lossy(&unhex(text.str())));
                    // The host sends it before the run waits with standard input open: it
                    // may be what the run asks, to be seen before it is answered.
                    if self.asked {
                        moddil_host::flush_stdout();
                    }
                    continue;
                }
                if let Some(text) = l.get("e") {
                    moddil_host::write_stderr(&String::from_utf8_lossy(&unhex(text.str())));
                    continue;
                }
                // The run has taken what it was given of standard input, and asks for more.
                // It gives it up (0) if it has closed it meanwhile.
                if let Some(n) = l.get("in") {
                    self.asked = true;
                    let (wants, more) = &*self.wants;
                    wants.lock().unwrap_or_else(PoisonError::into_inner).more = n.num() != 0;
                    more.notify_all();
                    continue;
                }
                // The run watches for signals: a `stop` line is one.
                if l.contains_key("sig") {
                    let (wants, more) = &*self.wants;
                    wants.lock().unwrap_or_else(PoisonError::into_inner).signals = true;
                    more.notify_all();
                    continue;
                }
                // An answer: the run it is of has written what it will.
                moddil_host::flush_stdout();
                return Ok(l);
            }
        }
    }

    /// Sends `cmd` and gives the answer.
    fn ask(&mut self, cmd: &str) -> Result<Line, Wasm> {
        self.send(cmd)?;
        self.line()
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        let _ = self.send("quit");
        // Closed, so a read of it the host has pending ends.
        drop(
            self.stdin
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take(),
        );
        let _ = self
            .child
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .wait();
    }
}

/// What a run of `main` wants of the runner's standard input.
#[derive(Default)]
struct Wants {
    /// More of it, for the program (`os.stdio.3`): it has taken what it was given.
    more: bool,
    /// Its `stop` lines, as interrupts (`os.1`): the program watches for signals.
    signals: bool,
}

/// Reads this process's standard input for a run of `main` in the host whose standard input
/// is `host`, as `wants` says: nothing while the run wants nothing of it. A read the run asked
/// for is sent as `stdin` and the bytes in hex, or `stdin end`, one read each time it asks;
/// while it asks for none and watches for signals, a `stop` line is an interrupt for it. What
/// a read brings once the run has stopped asking (a console's line, whose read began when it
/// asked) is kept, and is what it is sent when it asks next.
fn forward_stdin(host: &Mutex<Option<ChildStdin>>, wants: &(Mutex<Wants>, std::sync::Condvar)) {
    let say = |text: &str| {
        let mut s = host.lock().unwrap_or_else(PoisonError::into_inner);
        s.as_mut()
            .is_some_and(|s| writeln!(s, "{text}").and_then(|()| s.flush()).is_ok())
    };
    let wanted = || {
        let w = wants.0.lock().unwrap_or_else(PoisonError::into_inner);
        w.more || w.signals
    };
    let mut buf = vec![0u8; 1 << 14];
    // What was read and the program has not been sent: the bytes of a line not yet ended,
    // read while lines were watched for `stop`, and what a read brought after the program
    // stopped asking.
    let mut line: Vec<u8> = Vec::new();
    // Standard input has ended, which the program has not been told.
    let mut ended = false;
    // Sends the program what is kept, or that standard input has ended: whether to go on.
    let send = |line: &mut Vec<u8>| {
        let sent = if line.is_empty() {
            say("stdin end")
        } else {
            let hex: String = line.iter().map(|b| format!("{b:02x}")).collect();
            say(&format!("stdin {hex}"))
        };
        let on = sent && !line.is_empty();
        line.clear();
        on
    };
    loop {
        let kept = {
            let mut w = wants.0.lock().unwrap_or_else(PoisonError::into_inner);
            while !(w.more || (w.signals && !ended)) {
                w = wants.1.wait(w).unwrap_or_else(PoisonError::into_inner);
            }
            // It asks, and there is something read already: that, with no read.
            (ended || !line.is_empty()) && std::mem::take(&mut w.more)
        };
        if kept {
            if !send(&mut line) {
                return;
            }
            continue;
        }
        if ended {
            return;
        }
        let Some(n) = moddil_host::read_stdin_when_ready(&mut buf, wanted) else {
            continue;
        };
        let (more, signals) = {
            let mut w = wants.0.lock().unwrap_or_else(PoisonError::into_inner);
            (std::mem::take(&mut w.more), w.signals)
        };
        if more {
            // The program's, with what was read of a line before it asked.
            line.extend_from_slice(&buf[..n]);
            if !send(&mut line) {
                return;
            }
            continue;
        }
        if n == 0 {
            if signals {
                return;
            }
            ended = true;
            continue;
        }
        if !signals {
            // Read for a program that asked and no longer does: its, when it asks again.
            line.extend_from_slice(&buf[..n]);
            continue;
        }
        for &b in &buf[..n] {
            if b != b'\n' {
                line.push(b);
                continue;
            }
            if String::from_utf8_lossy(&line).trim() == "stop" && !say("signal 1") {
                return;
            }
            line.clear();
        }
    }
}

/// How much of memory is read at a time.
const PAGE: u64 = 4096;

/// The module's memory, as far as the host shows it: the bytes it sent of a value, and, while
/// it waits, the rest, read over the pipe a page at a time. What it does not show reads as 0.
struct Remote<'h> {
    /// Where the bytes the host sent are, and those bytes.
    sent: (u64, Vec<u8>),
    /// The host, while it answers reads.
    host: Option<RefCell<&'h mut Host>>,
    pages: RefCell<HashMap<u64, Vec<u8>>>,
}

impl<'h> Remote<'h> {
    /// The memory of a value at `addr`, as `line` gives it: its bytes (`v`), if the host sent
    /// them (it then does not wait); if not, what `host` reads.
    fn of(line: &Line, addr: u64, host: &'h mut Host) -> Self {
        match line.get("v") {
            Some(v) => Remote {
                sent: (addr, unhex(v.str())),
                host: None,
                pages: RefCell::default(),
            },
            None => Remote::read_by(host),
        }
    }

    /// The memory `host` reads, which waits.
    fn read_by(host: &'h mut Host) -> Self {
        Remote {
            sent: (0, Vec::new()),
            host: Some(RefCell::new(host)),
            pages: RefCell::default(),
        }
    }

    /// Whether the host waits while this is read.
    fn waited_for(&self) -> bool {
        self.host.is_some()
    }

    fn byte(&self, addr: u64) -> u8 {
        let (at, sent) = &self.sent;
        if let Some(b) = addr
            .checked_sub(*at)
            .and_then(|k| sent.get(usize::try_from(k).ok()?))
        {
            return *b;
        }
        let Some(host) = &self.host else { return 0 };
        let page = addr / PAGE;
        let mut pages = self.pages.borrow_mut();
        let p = pages.entry(page).or_insert_with(|| {
            let mut h = host.borrow_mut();
            h.ask(&format!("read {} {PAGE}", page * PAGE))
                .map(|l| unhex(l.get("hex").map_or("", Value::str)))
                .unwrap_or_default()
        });
        p.get((addr % PAGE) as usize).copied().unwrap_or(0)
    }
}

impl Memory for Remote<'_> {
    fn bits(&self, addr: u64, n: u32) -> u128 {
        let mut out = [0u8; 16];
        for (k, b) in out.iter_mut().enumerate().take(n as usize) {
            *b = self.byte(addr + k as u64);
        }
        u128::from_le_bytes(out)
    }

    fn bytes(&self, addr: u64, n: usize) -> Vec<u8> {
        (0..n as u64).map(|k| self.byte(addr + k)).collect()
    }
}

/// What an entry gave: the values it observed, and its result (as Moddil source, with the exit
/// code for an `ExitCode`), or why there is none.
type Ran = (Vec<Observed>, Result<(String, Option<u8>), Wasm>);

/// Runs entry `k` of `c` in `host`, as the JIT runs one: as `main`, with the OS and the
/// program's arguments `main` (a JSON array), if there are any.
fn run_entry(c: &Compiled<'_>, host: &mut Host, k: usize, main: Option<&str>) -> Ran {
    let mut show = Show::new(c.items, &c.dyn_types, moddil_layout::WASM32_WORD);
    let mut observed = Vec::new();
    let mut parts: Vec<(TextRange, Option<String>)> = Vec::new();
    let entry = &c.entries[k];
    // A result shown from its own bytes comes with the status, dropped; any other is read,
    // and then dropped.
    let result = show
        .in_place(&entry.0)
        .map_or_else(|| "-".to_string(), |n| n.to_string());
    let cmd = match main {
        None => format!("run {k} {result}"),
        Some(args) => format!("main {k} {result} {args}"),
    };
    let ended = (|| -> Result<Ended, Wasm> {
        host.send(&cmd)?;
        let mut end = loop {
            let l = host.line()?;
            let Some(site) = l.get("o") else { break l };
            let addr = l.get("a").map_or(0, Value::num).cast_unsigned();
            let mem = Remote::of(&l, addr, host);
            match c.sites.get(site.num().low::<usize>()) {
                Some(Site::Observe(file, range, ty)) => {
                    let text = show.render(&mem, ty, addr);
                    observed.push((*file, *range, text));
                }
                Some(Site::Part(range, ty, first)) => {
                    if *first {
                        parts.clear();
                    }
                    let text = ty.as_ref().map(|t| show.render(&mem, t, addr));
                    parts.push((*range, text));
                }
                _ => {}
            }
            let waited = mem.waited_for();
            drop(mem);
            if waited {
                host.send("go")?;
            }
        };
        let status = |l: &Line| l.get("s").map_or(-1, Value::num);
        let out = u64::from(c.layout.out);
        let mut shown = None;
        if end.contains_key("v") || status(&end) == 0 {
            // It returned: its result is shown, and dropped once it is.
            let mem = Remote::of(&end, out, host);
            let text = show.render(&mem, &entry.0, out);
            let exit = show.exit_code(&mem, &entry.0, out);
            let waited = mem.waited_for();
            drop(mem);
            if waited {
                end = host.ask(&format!("drop {k}"))?;
            }
            shown = Some((text, exit));
        }
        let error = (status(&end) == 2).then(|| {
            let mem = Remote::read_by(host);
            show.error(&mem, &entry.1, u64::from(c.layout.err))
        });
        let record = record(end.get("w").map_or("", Value::str));
        // The errors suppressed with an error that left the run, shown from the module's
        // memory while they are still there, then let go (`err.suppressed.1`).
        let suppressed: Vec<String> = {
            let mem = Remote::read_by(host);
            record
                .suppressed
                .iter()
                .map(|&(adt, at)| {
                    moddil_backend::show_error(
                        c.items,
                        &mut show,
                        &mem,
                        AdtId::new(adt as usize),
                        at as usize,
                    )
                })
                .collect()
        };
        if !suppressed.is_empty() {
            host.ask("release")?;
        }
        Ok(Ended {
            status: status(&end),
            shown,
            leaked: end.get("n").map_or(0, Value::num),
            error,
            record,
            suppressed,
        })
    })();
    let end = match ended {
        Ok(end) => end,
        Err(e) => return (observed, Err(e)),
    };
    let result = match (end.status, end.shown, end.error, end.record) {
        // A run that returned has freed everything, once its result is dropped.
        (0, Some(_), _, _) if end.leaked != 0 => Err(Wasm::Leak(end.leaked)),
        (0, Some(shown), _, _) => Ok(shown),
        (
            2,
            _,
            Some(error),
            Record {
                failed: Some(f),
                trace,
                ..
            },
        ) => match c.sites.get(f as usize) {
            Some(Site::Fail(file, range)) => Err(Wasm::Failed(
                *file,
                *range,
                error,
                moddil_backend::trace_steps(&c.sites, &trace),
                end.suppressed,
            )),
            _ => Err(Wasm::Unsupported(CompileError::internal(
                "an error without a site",
            ))),
        },
        (
            _,
            _,
            _,
            Record {
                trap: Some(t),
                waits,
                ..
            },
        ) => Err(trap_of(&c.sites, &t, parts, waits)),
        (status, ..) => Err(Wasm::Crash(format!(
            "a run that ended with status {status}"
        ))),
    };
    (observed, result)
}

/// How a run ended, with its result dropped if it gave one.
struct Ended {
    /// The run's status, or, if it returned, its result's drop's.
    status: i64,
    /// Its result as Moddil source, and the exit code if it is an `ExitCode`: if it returned.
    shown: Option<(String, Option<u8>)>,
    /// How many allocations are not freed, if the result was dropped.
    leaked: i64,
    /// The error that left it, as Moddil source: with status 2.
    error: Option<String>,
    /// What it recorded: with a status other than 0.
    record: Record,
    /// The errors suppressed with the one that left it, as Moddil source.
    suppressed: Vec<String>,
}

/// What a run recorded.
#[derive(Default)]
struct Record {
    trap: Option<moddil_rt::Trapped>,
    /// The last `fail`'s site.
    failed: Option<u32>,
    /// Its error's trace: each step's site and note.
    trace: Vec<(u32, Option<String>)>,
    /// The errors suppressed with it: each one's type and where its value is.
    suppressed: Vec<(u32, u32)>,
    /// For a deadlock: what each task waits for.
    waits: Option<String>,
}

/// What a run recorded, from the record's words as the host writes them (`moddil_wasm_record`):
/// nothing, from none.
fn record(words: &str) -> Record {
    let w: Vec<u32> = words.split(',').filter_map(|x| x.parse().ok()).collect();
    if w.is_empty() {
        return Record::default();
    }
    let at = |k: usize| w.get(k).copied().unwrap_or(0);
    let trap = (at(0) == 1).then(|| moddil_rt::Trapped {
        site: at(1),
        tracked: at(2) == 1,
        stack: w.iter().skip(6).take(at(5) as usize).copied().collect(),
        // What was noted of it comes with the record's waits, as a note is written.
        note: None,
    });
    let failed = (at(3) == 1).then(|| at(4));
    // After the stack: the trace's length and its sites.
    let t = 6 + at(5) as usize;
    let mut trace = Vec::new();
    let mut k = t + 1;
    for _ in 0..at(t) {
        let site = at(k);
        let n = at(k + 1) as usize;
        k += 2;
        let note = (n > 0).then(|| {
            let len = n - 1;
            let words = len.div_ceil(4);
            let bytes: Vec<u8> = (0..words)
                .flat_map(|j| at(k + j).to_le_bytes())
                .take(len)
                .collect();
            k += words;
            String::from_utf8_lossy(&bytes).into_owned()
        });
        trace.push((site, note));
    }
    // After the trace: the suppressed errors' types.
    let u = k;
    let suppressed: Vec<(u32, u32)> = (0..at(u) as usize)
        .map(|j| (at(u + 1 + 2 * j), at(u + 2 + 2 * j)))
        .collect();
    // After them: a deadlock's waits, as a note is written.
    let v = u + 1 + 2 * suppressed.len();
    let waits = (at(v) > 0).then(|| {
        let len = at(v) as usize - 1;
        let bytes: Vec<u8> = (0..len.div_ceil(4))
            .flat_map(|j| at(v + 1 + j).to_le_bytes())
            .take(len)
            .collect();
        String::from_utf8_lossy(&bytes).into_owned()
    });
    Record {
        trap,
        failed,
        trace,
        waits,
        suppressed,
    }
}

/// The trap as the interpreter reports it, with a failed `assert`'s parts if it is reported
/// where it happened.
fn trap_of(
    sites: &[Site],
    t: &moddil_rt::Trapped,
    parts: Vec<(TextRange, Option<String>)>,
    waits: Option<String>,
) -> Wasm {
    match moddil_backend::reported(sites, t) {
        moddil_backend::Native::Trap(class, file, range, _, _, reason) => {
            let here = t.reported_at(|_| false) == t.site && !t.tracked;
            let parts = if here { parts } else { Vec::new() };
            Wasm::Trap(class, file, range, parts, waits, reason)
        }
        moddil_backend::Native::Unsupported(why) => Wasm::Unsupported(why),
        other => Wasm::Crash(format!("{other:?}")),
    }
}

/// Ends a host whose test runs past its time limit.
struct Watchdog {
    /// Dropped when the test ends, which stops the watch.
    done: std::sync::mpsc::Sender<()>,
    thread: std::thread::JoinHandle<bool>,
}

impl Watchdog {
    /// Watches `child` for `limit`, from now.
    fn start(child: &Arc<Mutex<Child>>, limit: std::time::Duration) -> Watchdog {
        let (done, ended) = std::sync::mpsc::channel::<()>();
        let child = Arc::clone(child);
        let thread = std::thread::spawn(move || match ended.recv_timeout(limit) {
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                let _ = child.lock().unwrap_or_else(PoisonError::into_inner).kill();
                true
            }
            _ => false,
        });
        Watchdog { done, thread }
    }

    /// Stops the watch: whether it ended the host first.
    fn fired(self) -> bool {
        drop(self.done);
        self.thread.join().unwrap_or(false)
    }
}

/// The hosts programs run in, and the files they run from, written for the first of them and
/// removed with this.
#[derive(Default)]
pub struct Hosts {
    /// The hosts no program is running in, each fit for another.
    idle: Mutex<Vec<Host>>,
    /// What the hosts run from, once the first needs it, or why it could not be written.
    /// Dropped after `idle`: removed once the hosts have ended.
    files: OnceLock<Result<Files, String>>,
    /// What the run's properties are told (`test.property.5`): `__test_setting`'s numbers.
    settings: Vec<i64>,
}

/// Which of a program's tests to run, and how.
#[derive(Clone, Copy, Debug)]
pub struct TestPlan<'a> {
    /// The tests, by their places among the program's.
    pub tests: &'a [TestId],
    /// What each test is run under in turn: the order its ready tasks take their turns in
    /// (`task.runtime.1`).
    pub seeds: &'a [u64],
    /// What the order of the tests' hash maps is drawn from.
    pub hash_seed: u64,
    /// How long a test may run.
    pub timeout: Option<std::time::Duration>,
}

impl Hosts {
    /// No host yet: the first program run starts one.
    pub fn new() -> Hosts {
        Hosts::default()
    }

    /// As [`Hosts::new`], for a run of tests whose properties are told `settings`
    /// (`test.property.5`).
    pub fn with_settings(settings: &[i64]) -> Hosts {
        Hosts {
            settings: settings.to_vec(),
            ..Hosts::default()
        }
    }

    /// Loads `c` into `host`, as [`Host::load`] does, and tells it the run's settings.
    fn load(&self, host: &mut Host, c: &Compiled<'_>, hash_seed: Option<u64>) -> Result<(), Wasm> {
        host.load(c, hash_seed)?;
        if !self.settings.is_empty() {
            let all: Vec<String> = self.settings.iter().map(i64::to_string).collect();
            host.send(&format!("settings {}", all.join(",")))?;
        }
        Ok(())
    }

    /// A new host running `c` with `hash_seed`, as [`Host::load`] loads it.
    fn start(&self, c: &Compiled<'_>, hash_seed: Option<u64>) -> Result<Host, Wasm> {
        let files = self
            .files
            .get_or_init(|| Files::write().map_err(|e| e.to_string()))
            .as_ref()
            .map_err(|e| Wasm::NoHost(e.clone()))?;
        let mut host = Host::start(files)?;
        self.load(&mut host, c, hash_seed)?;
        Ok(host)
    }

    /// A host running `c` with `hash_seed`: one kept from the programs before, if there is one.
    fn take(&self, c: &Compiled<'_>, hash_seed: Option<u64>) -> Result<Host, Wasm> {
        let kept = self
            .idle
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop();
        let Some(mut host) = kept else {
            return self.start(c, hash_seed);
        };
        self.load(&mut host, c, hash_seed)?;
        Ok(host)
    }

    /// Keeps `host` for the next program.
    fn keep(&self, host: Host) {
        self.idle
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(host);
    }

    /// Runs tests `tests` of `program` in Node, all in one module: what each observed and how
    /// it ended.
    ///
    /// # Errors
    ///
    /// [`Wasm::Unsupported`] if any of them reaches code not compiled to WASM yet, and
    /// [`Wasm::NoHost`] if there is no Node to run them in.
    pub fn run_tests(
        &self,
        db: &dyn Db,
        program: Program,
        tests: &[TestId],
        hash_seed: u64,
    ) -> Result<TestRuns, Wasm> {
        let mut out = Vec::new();
        let plan = TestPlan {
            tests,
            seeds: &[0],
            hash_seed,
            timeout: None,
        };
        self.run_tests_within(db, program, &plan, |_, _, o, r| {
            out.push((o, r));
            true
        })?;
        Ok(out)
    }

    /// [`Hosts::run_tests`], each test run under each of `plan`'s seeds in turn (`task.runtime.1`:
    /// the order its ready tasks take their turns in) and stopped after its `timeout`: one that
    /// runs past it ends its host, and is [`Wasm::TimedOut`]; the next runs in a new host.
    /// `ran` is given each run as it ends (the test's place in the plan's, the seed, what it
    /// observed and how it ended) and says whether the test goes on to its next seed.
    ///
    /// # Errors
    ///
    /// As [`Hosts::run_tests`].
    fn run_tests_within(
        &self,
        db: &dyn Db,
        program: Program,
        plan: &TestPlan<'_>,
        ran: impl FnMut(usize, u64, Vec<Observed>, Result<(), Wasm>) -> bool,
    ) -> Result<(), Wasm> {
        let items: Vec<Item> = plan.tests.iter().map(|t| Item::Test(*t)).collect();
        let c = compile(db, program, &items).map_err(Wasm::Unsupported)?;
        self.run_compiled(db, program, &c, plan, ran)
    }

    /// [`Hosts::run_tests`], each test run under each of `plan`'s seeds in turn (`task.runtime.1`:
    /// the order its ready tasks take their turns in) and stopped after its `timeout`: one that
    /// runs past it ends its host, and is [`Wasm::TimedOut`]; the next runs in a new host.
    /// `ran` is given each run as it ends (the test's place in the plan's, the seed, what it
    /// observed and how it ended) and says whether the test goes on to its next seed.
    ///
    /// The module is kept ([`compile_kept`]): the next run of these tests of the program as it
    /// is generates nothing. `ready` is told, once the module
    /// is there to run, whether it was read from the cache.
    ///
    /// # Errors
    ///
    /// As [`Hosts::run_tests`].
    pub fn run_tests_kept(
        &self,
        db: &Database,
        program: Program,
        plan: &TestPlan<'_>,
        ready: &dyn Fn(bool),
        ran: impl FnMut(usize, u64, Vec<Observed>, Result<(), Wasm>) -> bool,
    ) -> Result<(), Wasm> {
        let items: Vec<Item> = plan.tests.iter().map(|t| Item::Test(*t)).collect();
        let c = compile_kept(db, program, &items).map_err(Wasm::Unsupported)?;
        ready(c.kept);
        self.run_compiled(db, program, &c, plan, ran)
    }

    /// The tests of `program` that `plan` has, compiled into `c`, run as
    /// [`Hosts::run_tests_within`] says.
    fn run_compiled(
        &self,
        db: &dyn Db,
        program: Program,
        c: &Compiled<'_>,
        plan: &TestPlan<'_>,
        mut ran: impl FnMut(usize, u64, Vec<Observed>, Result<(), Wasm>) -> bool,
    ) -> Result<(), Wasm> {
        // A test that takes root capabilities runs with the OS, as `main` does (`test.cap.1`),
        // and a program with one in a host of its own.
        let all = &moddil_sema::item_tree(db, program).tests;
        let os: Vec<bool> = (plan.tests)
            .iter()
            .map(|t| !all[*t].caps.is_empty())
            .collect();
        let own = os.contains(&true);
        let seed = Some(plan.hash_seed);
        let mut host = Some(if own {
            self.start(c, seed)?
        } else {
            self.take(c, seed)?
        });
        for (k, &os) in os.iter().enumerate() {
            for &order in plan.seeds {
                let h = match &mut host {
                    Some(h) => h,
                    None => host.insert(self.start(c, seed)?),
                };
                // A test with the OS has this process's standard input, if it asks for it.
                if os && !std::mem::replace(&mut h.forwards, true) {
                    let (stdin, wants) = (Arc::clone(&h.stdin), Arc::clone(&h.wants));
                    std::thread::spawn(move || forward_stdin(&stdin, &wants));
                }
                // A host that has ended says so when the test is run.
                let _ = h.send(&format!("seed {order}"));
                let watch = plan.timeout.map(|limit| Watchdog::start(&h.child, limit));
                let (observed, mut result) = run_entry(c, h, k, os.then_some("[]"));
                if watch.is_some_and(Watchdog::fired) {
                    result = Err(Wasm::TimedOut);
                }
                // A crash, or a test ended for its time, leaves the host in no state to go on.
                if matches!(result, Err(Wasm::Crash(_) | Wasm::TimedOut)) {
                    host = None;
                }
                if !ran(k, order, observed, result.map(|_| ())) {
                    break;
                }
            }
        }
        if !own && let Some(host) = host {
            self.keep(host);
        }
        Ok(())
    }

    /// Runs `fn main()` (function `index`) of `program` in Node, in a host of its own: its
    /// result, as Moddil source, and the process's exit code if it gives an `ExitCode`
    /// (`main.exit.1`).
    ///
    /// # Errors
    ///
    /// As [`Hosts::run_tests`], and [`Wasm::Trap`] if it traps or [`Wasm::Failed`] if an error
    /// leaves it.
    pub fn run_main(
        &self,
        db: &dyn Db,
        program: Program,
        index: FnId,
        args: &[String],
    ) -> Result<(String, Option<u8>), Wasm> {
        let c = compile(db, program, &[Item::Fn(index)]).map_err(Wasm::Unsupported)?;
        self.run_main_compiled(&c, args)
    }

    /// As [`Hosts::run_main`], the module kept ([`compile_kept`]). `ready` is told, once the
    /// module is there to run, whether it was read from the cache.
    ///
    /// # Errors
    ///
    /// As [`Hosts::run_main`]'s.
    pub fn run_main_kept(
        &self,
        db: &Database,
        program: Program,
        index: FnId,
        args: &[String],
        ready: &dyn Fn(bool),
    ) -> Result<(String, Option<u8>), Wasm> {
        let c = compile_kept(db, program, &[Item::Fn(index)]).map_err(Wasm::Unsupported)?;
        ready(c.kept);
        self.run_main_compiled(&c, args)
    }

    /// `main`, the one entry of `c`, run with `args` in a host of its own.
    fn run_main_compiled(
        &self,
        c: &Compiled<'_>,
        args: &[String],
    ) -> Result<(String, Option<u8>), Wasm> {
        let mut host = self.start(c, None)?;
        host.forwards = true;
        let (stdin, wants) = (Arc::clone(&host.stdin), Arc::clone(&host.wants));
        std::thread::spawn(move || forward_stdin(&stdin, &wants));
        let json: Vec<String> = args
            .iter()
            .map(|a| format!("\"{}\"", a.replace('\\', "\\\\").replace('"', "\\\"")))
            .collect();
        run_entry(c, &mut host, 0, Some(&format!("[{}]", json.join(",")))).1
    }
}
