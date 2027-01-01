//! Programs a test runs: one run to its end ([`Run`], [`Ran`]), and one the test talks to while
//! it runs ([`Running`]).

use std::io::Read;
use std::net::{TcpListener, TcpStream};
use std::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command, Output};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// How a program ended: its exit code, and what it wrote, as text whose line breaks are `\n`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ran {
    /// Its exit code; `None` if a signal ended it.
    pub code: Option<i32>,
    /// What it wrote to standard output.
    pub stdout: String,
    /// What it wrote to standard error.
    pub stderr: String,
}

impl Ran {
    /// Whether it exited with 0.
    pub fn ok(&self) -> bool {
        self.code == Some(0)
    }

    /// All it wrote: to standard output, then to standard error.
    pub fn said(&self) -> String {
        format!("{}{}", self.stdout, self.stderr)
    }
}

impl From<Output> for Ran {
    fn from(out: Output) -> Ran {
        Ran {
            code: out.status.code(),
            stdout: text(&out.stdout),
            stderr: text(&out.stderr),
        }
    }
}

/// `bytes` as text, with line breaks as `\n`, whatever wrote them.
pub fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).replace("\r\n", "\n")
}

/// A command run to its end.
pub trait Run {
    /// Runs it, with nothing on its standard input.
    ///
    /// # Panics
    ///
    /// If it does not start.
    fn ran(&mut self) -> Ran;
}

impl Run for Command {
    fn ran(&mut self) -> Ran {
        self.output()
            .unwrap_or_else(|e| panic!("{self:?} does not start: {e}"))
            .into()
    }
}

/// How long a [`Running`] program may run.
pub const LIMIT: Duration = Duration::from_secs(300);

/// A program a test started, which is ended if it runs past [`LIMIT`] or its test is over: one
/// that hangs fails its test (the reads of its pipes end), and no process is left behind.
pub struct Running {
    child: Arc<Mutex<Child>>,
    /// The command, as a failure names it.
    what: String,
    /// It ran past the limit, and was ended.
    late: Arc<AtomicBool>,
    /// The test has its exit code, or is over.
    done: Arc<AtomicBool>,
}

impl Running {
    /// Starts `command`.
    ///
    /// # Panics
    ///
    /// If it does not start.
    pub fn start(command: &mut Command) -> Running {
        let what = format!("{command:?}");
        let child = command
            .spawn()
            .unwrap_or_else(|e| panic!("{what} does not start: {e}"));
        let running = Running {
            child: Arc::new(Mutex::new(child)),
            what,
            late: Arc::new(AtomicBool::new(false)),
            done: Arc::new(AtomicBool::new(false)),
        };
        let child = Arc::clone(&running.child);
        let (late, done) = (Arc::clone(&running.late), Arc::clone(&running.done));
        std::thread::spawn(move || {
            let until = Instant::now() + LIMIT;
            while !done.load(Ordering::Acquire) {
                if Instant::now() > until {
                    late.store(true, Ordering::Release);
                    let _ = child.lock().unwrap_or_else(PoisonError::into_inner).kill();
                    return;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        });
        running
    }

    fn child(&self) -> MutexGuard<'_, Child> {
        self.child.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Its pipes, those the command asked for and nothing has taken yet.
    pub fn pipes(&self) -> (Option<ChildStdin>, Option<ChildStdout>, Option<ChildStderr>) {
        let mut c = self.child();
        (c.stdin.take(), c.stdout.take(), c.stderr.take())
    }

    /// A connection to `port` of this machine, once the program listens there.
    ///
    /// # Panics
    ///
    /// If it ends, or runs past the limit, without listening.
    pub fn connect(&self, port: u16) -> TcpStream {
        loop {
            if let Ok(s) = TcpStream::connect(("127.0.0.1", port)) {
                return s;
            }
            let ended = self.child().try_wait().expect("a child's state");
            assert!(ended.is_none(), "{} did not listen: {ended:?}", self.what);
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// Its exit code, once it ends.
    ///
    /// # Panics
    ///
    /// If it ran past the limit.
    pub fn end(self) -> Option<i32> {
        loop {
            let ended = self.child().try_wait().expect("a child's state");
            if let Some(status) = ended {
                assert!(
                    !self.late.load(Ordering::Acquire),
                    "{} did not end within {LIMIT:?}",
                    self.what
                );
                return status.code();
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// How it ended, with what its pipes still brought: its standard input is closed, if
    /// nothing has taken it.
    ///
    /// # Panics
    ///
    /// If it ran past the limit.
    pub fn finish(self) -> Ran {
        let (stdin, stdout, stderr) = self.pipes();
        drop(stdin);
        let (stdout, stderr) = (all(stdout), all(stderr));
        let code = self.end();
        Ran {
            code,
            stdout: stdout.join().expect("its standard output"),
            stderr: stderr.join().expect("its standard error"),
        }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.done.store(true, Ordering::Release);
        let mut c = self.child();
        if matches!(c.try_wait(), Ok(None)) {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

/// All a pipe brings, as text, read on a thread of its own; nothing, where there is no pipe.
pub fn all<R: Read + Send + 'static>(pipe: Option<R>) -> JoinHandle<String> {
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        if let Some(mut p) = pipe {
            let _ = p.read_to_end(&mut bytes);
        }
        text(&bytes)
    })
}

/// A port of this machine nothing listens on, for now.
pub fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .and_then(|l| l.local_addr())
        .expect("a free port")
        .port()
}
