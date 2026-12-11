//! Running a compiled module in Node ([`host.cjs`](host.cjs)), as the JIT runner runs native
//! code: each entry's result or error shown, its result dropped, its allocations counted, its
//! trap reported where the interpreter reports it, and the values it observes shown while it
//! waits. Values are read from the module's memory over the pipe, a page at a time.
//!
//! [`Hosts`] runs the programs: a host (a Node process, with the runtime compiled) is kept from
//! one program's tests to the next's, each program in instances and a memory of its own. A
//! program that has the OS (`main`, or a test that takes root capabilities) and a host an engine
//! stopped a run in are the exceptions: what they leave in the process (open files and sockets,
//! timers, a stack the engine unwound) is not the next program's to find, so such a host runs
//! that program only.

use std::cell::RefCell;
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use moddil_mir::TrapClass;
use moddil_native::backend::Site;
use moddil_native::show::{Memory, Show};
use moddil_sema::{Db, Item, Program};
use moddil_syntax::TextRange;

use crate::compile::{Compiled, compile};
use crate::module::RECORD_WORDS;

/// Why a run gave no result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Wasm {
    /// Something the program reaches is not compiled to WASM yet: what.
    Unsupported(String),
    /// A check failed: its class, where (the file, by index, and its source), and, for a failed
    /// `assert`, each part of its condition with its value if it was evaluated.
    Trap(TrapClass, u32, TextRange, Vec<(TextRange, Option<String>)>),
    /// A run that returned left this many allocations unfreed: a bug in the backend.
    Leak(i64),
    /// An error left the run: where it was raised, the error as Moddil source, its trace
    /// (`err.trace.1`), and the types of the errors suppressed with it (`err.suppressed.1`).
    Failed(
        u32,
        TextRange,
        String,
        Vec<moddil_native::TraceStep>,
        Vec<String>,
    ),
    /// There is no host to run it in (Node): why.
    NoHost(String),
    /// The engine stopped it (a bug in the backend): how.
    Crash(String),
}

/// An observed `// =>` value: the file, the expression and its value as Moddil source.
pub type Observed = (u32, TextRange, String);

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
    std::env::var("MODDIL_NODE").unwrap_or_else(|_| "node".to_string())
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
        std::fs::write(files.dir.join("core.mjs"), include_str!("core.mjs"))?;
        std::fs::write(files.runtime(), crate::runtime::BYTES)?;
        std::fs::write(files.shim(), crate::module::shim())?;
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
    child: Child,
    /// Shared, so a run of `main` can be sent signals while it goes on; taken (closed) when the
    /// host ends, so its pending read of it ends.
    stdin: Arc<Mutex<Option<ChildStdin>>>,
    stdout: BufReader<ChildStdout>,
    /// Whether its Node has JSPI, which tasks suspend with (Node has it from version 26).
    jspi: bool,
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
            child,
            stdin: Arc::new(Mutex::new(Some(stdin))),
            stdout,
            jspi: false,
        };
        let l = h.line()?;
        if !l.contains_key("ready") {
            return Err(Wasm::Crash(format!("the host did not start: {l:?}")));
        }
        h.jspi = l.get("jspi").map_or(0, Value::num) != 0;
        Ok(h)
    }

    /// Loads `c`, in place of the program it had: instantiated afresh, in a memory of its own,
    /// its maps' order from `hash_seed` (`coll.hash.2`), or from a seed its runtime draws.
    /// [`Wasm::NoHost`], with the host as it was, if its Node cannot run `c`.
    fn load(&mut self, c: &Compiled<'_>, hash_seed: Option<u64>) -> Result<(), Wasm> {
        if c.layout.tasks && !self.jspi {
            return Err(Wasm::NoHost(
                "tasks need JSPI, which this Node lacks (Node 26 has it)".to_string(),
            ));
        }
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
        self.ask(&format!("load {layout} {}", hex(&c.bytes)))?;
        // The seed is the instance's, so each load starts without one.
        if let Some(seed) = hash_seed {
            self.ask(&format!("hashseed {seed}"))?;
        }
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

    /// The next line the host writes.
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
                if let Some(f) = l.get("fatal") {
                    return Err(Wasm::Crash(f.str().to_string()));
                }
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
        let _ = self.child.wait();
    }
}

/// How much of memory is read at a time.
const PAGE: u64 = 4096;

/// The module's memory, read over the pipe a page at a time while the values are there.
struct Remote<'h> {
    host: RefCell<&'h mut Host>,
    pages: RefCell<HashMap<u64, Vec<u8>>>,
}

impl<'h> Remote<'h> {
    fn new(host: &'h mut Host) -> Self {
        Remote {
            host: RefCell::new(host),
            pages: RefCell::new(HashMap::new()),
        }
    }

    fn byte(&self, addr: u64) -> u8 {
        let page = addr / PAGE;
        let mut pages = self.pages.borrow_mut();
        let p = pages.entry(page).or_insert_with(|| {
            let mut h = self.host.borrow_mut();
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

/// Runs entry `k` of `c` in `host`, as the JIT runs one.
fn run_entry(c: &Compiled<'_>, host: &mut Host, k: usize) -> Ran {
    run_command(c, host, k, &format!("run {k}"))
}

/// Runs entry `k` with host command `cmd`: as [`run_entry`].
fn run_command(c: &Compiled<'_>, host: &mut Host, k: usize, cmd: &str) -> Ran {
    let mut show = Show::new(c.items, &c.dyn_types, moddil_native::layout::WASM32_WORD);
    let mut observed = Vec::new();
    let mut parts: Vec<(TextRange, Option<String>)> = Vec::new();
    let entry = &c.entries[k];
    let status = match (|| -> Result<i64, Wasm> {
        host.send(cmd)?;
        loop {
            let l = host.line()?;
            if let Some(site) = l.get("o") {
                let addr = l.get("a").map_or(0, Value::num) as u64;
                let mem = Remote::new(host);
                match c.sites.get(site.num() as usize) {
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
                drop(mem);
                host.send("go")?;
            } else if let Some(cr) = l.get("crash") {
                return Err(Wasm::Crash(cr.str().to_string()));
            } else {
                return Ok(l.get("s").map_or(-1, Value::num));
            }
        }
    })() {
        Ok(s) => s,
        Err(e) => return (observed, Err(e)),
    };
    let out = u64::from(c.layout.out);
    let text = {
        let mem = Remote::new(host);
        match status {
            0 => Some(show.render(&mem, &entry.ret, out)),
            2 => Some(show.error(&mem, &entry.errors, u64::from(c.layout.err))),
            _ => None,
        }
    };
    let exit = if status == 0 {
        let mem = Remote::new(host);
        show.exit_code(&mem, &entry.ret, out)
    } else {
        None
    };
    // Once shown, the result is dropped; then a run that returned has freed everything.
    let mut status = status;
    let mut leaked = 0;
    let after = (|| -> Result<(), Wasm> {
        if status == 0 {
            let l = host.ask(&format!("drop {k}"))?;
            if let Some(cr) = l.get("crash") {
                return Err(Wasm::Crash(cr.str().to_string()));
            }
            status = l.get("s").map_or(-1, Value::num);
            if status == 0 {
                leaked = host.ask("live")?.get("n").map_or(0, Value::num);
            }
        }
        Ok(())
    })();
    if let Err(e) = after {
        return (observed, Err(e));
    }
    let result = match text {
        Some(_) if status == 0 && leaked != 0 => Err(Wasm::Leak(leaked)),
        Some(t) if status == 0 => Ok((t, exit)),
        _ => match record(host).and_then(|(trap, failed, trace, suppressed)| {
            // The errors suppressed with an error that left the run, shown from the module's
            // memory while they are still there, then let go (`err.suppressed.1`).
            let shown: Vec<String> = {
                let mem = Remote::new(host);
                let mut show = Show::new(c.items, &c.dyn_types, moddil_native::layout::WASM32_WORD);
                suppressed
                    .iter()
                    .map(|&(adt, at)| {
                        moddil_native::backend::show_error(
                            c.items,
                            &mut show,
                            &mem,
                            adt,
                            at as usize,
                        )
                    })
                    .collect()
            };
            host.ask("release")?;
            Ok((trap, failed, trace, shown))
        }) {
            Err(e) => Err(e),
            Ok((trap, failed, trace, suppressed)) => match (status, failed, trap) {
                (2, Some(f), _) => match (c.sites.get(f as usize), text) {
                    (Some(Site::Fail(file, range)), Some(t)) => Err(Wasm::Failed(
                        *file,
                        *range,
                        t,
                        moddil_native::backend::trace_steps(&c.sites, &trace),
                        suppressed,
                    )),
                    _ => Err(Wasm::Unsupported("an error without a site".to_string())),
                },
                (_, _, Some(t)) => Err(trap_of(&c.sites, &t, parts)),
                _ => Err(Wasm::Crash(format!(
                    "a run that ended with status {status}"
                ))),
            },
        },
    };
    (observed, result)
}

/// What a run recorded: its trap, the last `fail`'s site, its error's trace, and the types of
/// the errors suppressed with it.
type Record = (
    Option<moddil_rt::Trapped>,
    Option<u32>,
    Vec<(u32, Option<String>)>,
    Vec<(u32, u32)>,
);

/// What the run recorded.
fn record(host: &mut Host) -> Result<Record, Wasm> {
    let l = host.ask("record")?;
    let w: Vec<u32> = l
        .get("w")
        .map_or("", Value::str)
        .split(',')
        .filter_map(|x| x.parse().ok())
        .collect();
    let at = |k: usize| w.get(k).copied().unwrap_or(0);
    let trap = (at(0) == 1).then(|| moddil_rt::Trapped {
        site: at(1),
        tracked: at(2) == 1,
        stack: w.iter().skip(6).take(at(5) as usize).copied().collect(),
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
    let suppressed = (0..at(u) as usize)
        .map(|j| (at(u + 1 + 2 * j), at(u + 2 + 2 * j)))
        .collect();
    Ok((trap, failed, trace, suppressed))
}

/// The trap as the interpreter reports it, with a failed `assert`'s parts if it is reported
/// where it happened.
fn trap_of(
    sites: &[Site],
    t: &moddil_rt::Trapped,
    parts: Vec<(TextRange, Option<String>)>,
) -> Wasm {
    match moddil_native::backend::reported(sites, t) {
        moddil_native::Native::Trap(class, file, range, _) => {
            let here = t.reported_at(|_| false) == t.site && !t.tracked;
            Wasm::Trap(class, file, range, if here { parts } else { Vec::new() })
        }
        moddil_native::Native::Unsupported(why) => Wasm::Unsupported(why),
        other => Wasm::Crash(format!("{other:?}")),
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
}

impl Hosts {
    /// No host yet: the first program run starts one.
    pub fn new() -> Hosts {
        Hosts::default()
    }

    /// A new host running `c` with `hash_seed`, as [`Host::load`] loads it.
    fn start(&self, c: &Compiled<'_>, hash_seed: Option<u64>) -> Result<Host, Wasm> {
        let files = self
            .files
            .get_or_init(|| Files::write().map_err(|e| e.to_string()))
            .as_ref()
            .map_err(|e| Wasm::NoHost(e.clone()))?;
        let mut host = Host::start(files)?;
        host.load(c, hash_seed)?;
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
        match host.load(c, hash_seed) {
            Ok(()) => Ok(host),
            Err(e) => {
                // Its Node cannot run `c`, which leaves it fit for another program.
                if matches!(e, Wasm::NoHost(_)) {
                    self.keep(host);
                }
                Err(e)
            }
        }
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
        tests: &[u32],
        hash_seed: u64,
    ) -> Result<TestRuns, Wasm> {
        let items: Vec<Item> = tests.iter().map(|t| Item::Test(*t)).collect();
        let c = compile(db, program, &items).map_err(Wasm::Unsupported)?;
        // A test that takes root capabilities runs with the OS, as `main` does (`test.cap.1`),
        // and a program with one in a host of its own.
        let all = &moddil_sema::item_tree(db, program).tests;
        let os: Vec<bool> = tests
            .iter()
            .map(|t| !all[*t as usize].caps.is_empty())
            .collect();
        let own = os.contains(&true);
        let seed = Some(hash_seed);
        let mut host = Some(if own {
            self.start(&c, seed)?
        } else {
            self.take(&c, seed)?
        });
        let mut out = Vec::new();
        for (k, &os) in os.iter().enumerate() {
            let h = match &mut host {
                Some(h) => h,
                None => host.insert(self.start(&c, seed)?),
            };
            let (observed, result) = if os {
                run_command(&c, h, k, &format!("main {k} []"))
            } else {
                run_entry(&c, h, k)
            };
            // A crash leaves the host in no state to go on.
            if matches!(result, Err(Wasm::Crash(_))) {
                host = None;
            }
            out.push((observed, result.map(|_| ())));
        }
        if !own && let Some(host) = host {
            self.keep(host);
        }
        Ok(out)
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
        index: u32,
        args: &[String],
    ) -> Result<(String, Option<u8>), Wasm> {
        let c = compile(db, program, &[Item::Fn(index)]).map_err(Wasm::Unsupported)?;
        let mut host = self.start(&c, None)?;
        // A `stop` line on this process's standard input is an interrupt for the run (`os.1`).
        let stdin = Arc::clone(&host.stdin);
        std::thread::spawn(move || {
            let mut line = String::new();
            while std::io::stdin().read_line(&mut line).is_ok_and(|n| n > 0) {
                if line.trim() == "stop" {
                    let mut s = stdin.lock().unwrap_or_else(PoisonError::into_inner);
                    let Some(s) = s.as_mut() else { break };
                    if writeln!(s, "signal 1").and_then(|()| s.flush()).is_err() {
                        break;
                    }
                }
                line.clear();
            }
        });
        let json: Vec<String> = args
            .iter()
            .map(|a| format!("\"{}\"", a.replace('\\', "\\\\").replace('"', "\\\"")))
            .collect();
        run_command(&c, &mut host, 0, &format!("main 0 [{}]", json.join(","))).1
    }
}
