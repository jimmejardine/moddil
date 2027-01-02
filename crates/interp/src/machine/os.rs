//! The calls of the `core` mod's `os` module (`os.1`): through the run's OS, which only a run of
//! `main` has. Under a test there is none, and each answers as if nothing were there, the same
//! each run.

use moddil_cast::{Fit, Low};
use moddil_host::files::{CANCELLED, Files, NO_FS, OTHER};
use moddil_mir::OsOp;
use moddil_sema::{LangType, Num};

use super::Machine;
use crate::sched::{OsSource, RunOs};
use crate::value::{Pointer, Value};

/// A handle's or a file's number, as a call is given it.
fn id(v: &Value) -> usize {
    usize::try_from(v.as_int()).unwrap_or(usize::MAX)
}

/// The bytes of an array or a buffer.
fn bytes(v: &Value) -> Vec<u8> {
    let (Value::Array(xs) | Value::Buf(_, xs)) = v else {
        return Vec::new();
    };
    let byte = |x: &Value| match x {
        Value::Num(_, b) => (*b).low::<u8>(),
        _ => 0,
    };
    xs.iter().map(byte).collect()
}

/// Where the slice a call is given points.
fn slice(v: &Value) -> Option<&Pointer> {
    match v {
        Value::Ref(p, _) => Some(p),
        _ => None,
    }
}

/// Whether `op` asks the OS for something of a file: called by a cancelled task, it then does
/// nothing (`os.file.cancel.1`). Closing, seeking and naming a root do not ask.
fn asks_for_a_file(op: OsOp) -> bool {
    matches!(
        op,
        OsOp::FileOpen
            | OsOp::FileRead
            | OsOp::FileWrite
            | OsOp::FileSync
            | OsOp::FileSyncData
            | OsOp::FileReadAt
            | OsOp::FileWriteAt
            | OsOp::FileSize
            | OsOp::FileRemove
            | OsOp::FileRename
            | OsOp::DirCreate
            | OsOp::DirList
            | OsOp::FileStat
            | OsOp::LinkStat
            | OsOp::Symlink
            | OsOp::ReadLink
            | OsOp::FileStatOpen
            | OsOp::HardLink
            | OsOp::FileSetTimes
            | OsOp::FileSetReadOnly
            | OsOp::FileSetMode
            | OsOp::FileSetTimesOpen
            | OsOp::FileSetReadOnlyOpen
            | OsOp::FileSetModeOpen
    )
}

impl Machine<'_> {
    /// A call of the module's function `op`.
    pub(super) fn os_call(&mut self, op: OsOp, values: &[Value]) -> Value {
        if asks_for_a_file(op) && self.sched.cancelled(self.stack.current()) {
            return Value::Int(CANCELLED);
        }
        let int = |i: usize| values[i].as_int();
        let given = |i: usize| values.get(i).map_or(0, Value::as_int);
        match op {
            // What the program was started with.
            OsOp::ArgCount => Value::Int(self.of_os(0, |os| os.args().len().fit::<i64>())),
            OsOp::ArgLen => Value::Int(self.arg(&values[0]).len().fit::<i64>()),
            OsOp::ArgCopy => {
                let arg = self.arg(&values[0]);
                self.copy_out(&values[1], arg.as_bytes())
            }
            OsOp::EnvLen => {
                let found = self.env(&values[0]);
                Value::Int(found.map_or(-1, |v| v.len().fit::<i64>()))
            }
            OsOp::EnvCopy => {
                let found = self.env(&values[0]).unwrap_or_default();
                self.copy_out(&values[1], found.as_bytes())
            }
            OsOp::TaskTreeLen => {
                let tree = self.sched.task_words();
                let n = tree.len();
                self.tree = Some(tree);
                Value::Int(n.fit::<i64>())
            }
            OsOp::TaskTreeCopy => {
                let tree = self.tree.take().unwrap_or_default();
                self.copy_out(&values[0], &tree)
            }
            // Under a test, a number from a fixed sequence and the epoch, so a run replays.
            OsOp::Random => Value::Int(self.of_os(4, |_| moddil_host::random().max(1))),
            OsOp::WallClock => Value::Int(self.of_os(0, |_| moddil_host::wall_clock())),

            // The standard streams (`os.stdio.1`) and the terminal (`os.term.1`).
            OsOp::WriteStderr => {
                moddil_host::write_stderr(&self.text(&values[0]));
                Value::Unit
            }
            OsOp::WriteStdout => {
                moddil_host::write_stdout(&self.text(&values[0]));
                Value::Unit
            }
            OsOp::FlushStdout => {
                moddil_host::flush_stdout();
                Value::Unit
            }
            OsOp::StdinOpen => self.opened(|os| os.stdin().ok()),
            OsOp::TermOpen => self.opened(|os| os.terminal().ok()),
            OsOp::TermSize => Value::Int(self.of_os(0, |_| moddil_host::term::size())),
            OsOp::TermRaw => {
                let on = int(0) != 0;
                let set = self.of_os(false, |_| moddil_host::term::raw(on));
                Value::Int(if set { 0 } else { -1 })
            }

            // Connections (`os.net.1`).
            OsOp::Listen => {
                let port = u16::try_from(int(0)).unwrap_or(0);
                self.opened(|os| os.listen(port).ok())
            }
            OsOp::Connect => {
                let host = self.text(&values[0]);
                let port = u16::try_from(int(1)).unwrap_or(0);
                self.opened(|os| os.connect(&host, port).ok())
            }
            OsOp::Incoming => self.os_channel(OsSource::Incoming, id(&values[0])),
            OsOp::Arrivals => self.os_channel(OsSource::Arrivals, id(&values[0])),
            OsOp::Room => self.os_channel(OsSource::Room, id(&values[0])),
            OsOp::Signals => self.os_channel(OsSource::Signals, 0),
            OsOp::Take => self.taken(values, |os, conn, buf| os.take(conn, buf)),
            OsOp::TakeLine => self.taken(values, |os, conn, buf| os.take_line(conn, buf)),
            OsOp::Unsent => {
                let conn = id(&values[0]);
                Value::Int(self.of_os(0, |os| os.unsent(conn).fit::<i64>()))
            }
            OsOp::Send => {
                let (conn, data) = (id(&values[0]), self.bytes_at(&values[1]));
                Value::Bool(self.of_os(false, |os| os.write(conn, &data).is_ok()))
            }
            OsOp::Close => {
                let h = id(&values[0]);
                self.of_os((), |os| os.close(h));
                Value::Unit
            }
            // No Web Crypto here (`os.web.1`): the code that runs here uses aws-lc.
            OsOp::WebCrypto => Value::Int(-2),
            // Nor the host's `fetch` (`os.web.2`): it makes connections, and TLS over them.
            OsOp::Fetch => Value::Int(-1),

            // An open file (`os.file.1`).
            OsOp::FileClose => self.files(|f| f.close(int(0))),
            OsOp::FileSeek => self.files(|f| f.seek(int(0), int(1), int(2))),
            OsOp::FileSync => self.files(|f| f.sync(int(0), false)),
            OsOp::FileSyncData => self.files(|f| f.sync(int(0), true)),
            OsOp::FileRead => self.filled(&values[1], 1, |f, buf| f.read(int(0), buf)),
            OsOp::FileReadAt => self.filled(&values[2], 1, |f, buf| f.read_at(int(0), int(1), buf)),
            OsOp::FileStatOpen => self.filled(&values[1], 0, |f, buf| f.stat_open(int(0), buf)),
            OsOp::FileWrite => self.written(&values[1], |f, data| f.write(int(0), data)),
            OsOp::FileWriteAt => {
                self.written(&values[2], |f, data| f.write_at(int(0), int(1), data))
            }
            OsOp::FileSetTimesOpen => self.files(|f| match f.handle(int(0)) {
                Some(h) => h.set_times(int(1), given(2)),
                None => OTHER,
            }),
            OsOp::FileSetReadOnlyOpen => self.files(|f| match f.handle(int(0)) {
                Some(h) => h.set_read_only(int(1) != 0),
                None => OTHER,
            }),
            OsOp::FileSetModeOpen => self.files(|f| match f.handle(int(0)) {
                Some(h) => h.set_mode(int(1)),
                None => OTHER,
            }),

            // A path, in a root.
            OsOp::FileOpen => self.at_path(values, |f, at, path| f.open(at, path, int(2))),
            OsOp::FileRoot => self.at_path(values, |f, at, path| f.root(at, path)),
            OsOp::FileSize => self.at_path(values, |f, at, path| f.size(at, path)),
            OsOp::FileRemove => self.at_path(values, |f, at, path| f.remove(at, path)),
            OsOp::DirCreate => self.at_path(values, |f, at, path| f.create_dir(at, path)),
            OsOp::FileSetTimes => self.at_path(values, |f, at, path| {
                f.set_times(at, path, int(2), given(3))
            }),
            OsOp::FileSetReadOnly => {
                self.at_path(values, |f, at, path| f.set_read_only(at, path, int(2) != 0))
            }
            OsOp::FileSetMode => self.at_path(values, |f, at, path| f.set_mode(at, path, int(2))),
            OsOp::FileRename => self.at_paths(values, |f, at, a, b| f.rename(at, a, b)),
            OsOp::Symlink => self.at_paths(values, |f, at, a, b| f.symlink(at, a, b)),
            OsOp::HardLink => self.at_paths(values, |f, at, a, b| f.hard_link(at, a, b)),
            OsOp::DirList => self.path_into(values, |f, at, path, buf| f.list(at, path, buf)),
            OsOp::FileStat => {
                self.path_into(values, |f, at, path, buf| f.stat(at, path, true, buf))
            }
            OsOp::LinkStat => {
                self.path_into(values, |f, at, path, buf| f.stat(at, path, false, buf))
            }
            OsOp::ReadLink => self.path_into(values, |f, at, path, buf| f.read_link(at, path, buf)),
        }
    }

    /// What `ask` says of the run's OS, or `none` if it has none.
    fn of_os<T>(&mut self, none: T, ask: impl FnOnce(&mut RunOs) -> T) -> T {
        self.sched.os().map_or(none, ask)
    }

    /// The handle `open` opens, or -1.
    fn opened(&mut self, open: impl FnOnce(&mut RunOs) -> Option<usize>) -> Value {
        Value::Int(self.of_os(None, open).map_or(-1, |h| h.fit::<i64>()))
    }

    /// The `Receiver` of the channel the OS feeds from `kind`, of handle `which`.
    fn os_channel(&mut self, kind: OsSource, which: usize) -> Value {
        let c = self.sched.os_channel(kind, which);
        self.natives.handle(LangType::Receiver, c)
    }

    /// The program's argument number `i`, or none.
    fn arg(&mut self, i: &Value) -> String {
        let i = id(i);
        let found = self.of_os(None, |os| os.args().get(i).cloned());
        found.unwrap_or_default()
    }

    /// The environment's value of the name `v`.
    fn env(&mut self, v: &Value) -> Option<String> {
        let name = self.text(v);
        self.of_os(None, |os| os.env(&name))
    }

    /// The text `v` is.
    fn text(&self, v: &Value) -> String {
        match self.stack.deref(v) {
            Value::Str(s) => s.to_string(),
            _ => String::new(),
        }
    }

    /// The bytes of the slice `v`.
    fn bytes_at(&self, v: &Value) -> Vec<u8> {
        slice(v).map_or_else(Vec::new, |p| bytes(&self.stack.load(p)))
    }

    /// Puts `data` into the slice `v`.
    fn copy_out(&mut self, v: &Value, data: &[u8]) -> Value {
        if let Some(p) = slice(v) {
            self.store_bytes(p, data);
        }
        Value::Unit
    }

    /// Stores `data` where the slice `p` points: as the buffer or array that is there.
    fn store_bytes(&mut self, p: &Pointer, data: &[u8]) {
        let data = data
            .iter()
            .map(|&b| Value::Num(Num::U8, u128::from(b)))
            .collect();
        let v = match self.stack.load(p) {
            Value::Buf(cap, _) => Value::Buf(cap, data),
            _ => Value::Array(data),
        };
        self.stack.store(p, v);
    }

    /// How many bytes `take` takes from the connection a call names first into the slice it
    /// names second.
    fn taken(
        &mut self,
        values: &[Value],
        take: impl FnOnce(&mut RunOs, usize, &mut [u8]) -> usize,
    ) -> Value {
        let Some(p) = slice(&values[1]) else {
            return Value::Int(0);
        };
        let (conn, mut buf) = (id(&values[0]), bytes(&self.stack.load(p)));
        let n = self.of_os(0, |os| take(os, conn, &mut buf));
        self.store_bytes(p, &buf);
        Value::Int(n.fit::<i64>())
    }

    /// What `ask` says of the run's files: an error code if it has no file system.
    fn files(&mut self, ask: impl FnOnce(&mut Files) -> i64) -> Value {
        Value::Int(self.of_os(NO_FS, |os| ask(os.files())))
    }

    /// As [`Machine::files`], of the bytes of the slice `from`.
    fn written(&mut self, from: &Value, ask: impl FnOnce(&mut Files, &[u8]) -> i64) -> Value {
        if slice(from).is_none() {
            return Value::Int(OTHER);
        }
        let data = self.bytes_at(from);
        self.files(|f| ask(f, &data))
    }

    /// As [`Machine::files`], which fills the slice `into` if what it says is `least` or more.
    fn filled(
        &mut self,
        into: &Value,
        least: i64,
        ask: impl FnOnce(&mut Files, &mut [u8]) -> i64,
    ) -> Value {
        let Some(p) = slice(into) else {
            return Value::Int(OTHER);
        };
        let mut buf = bytes(&self.stack.load(p));
        let r = self.files(|f| ask(f, &mut buf));
        if r.as_int() >= least {
            self.store_bytes(p, &buf);
        }
        r
    }

    /// As [`Machine::files`], of the root and the path in it that a call names first.
    fn at_path(
        &mut self,
        values: &[Value],
        ask: impl FnOnce(&mut Files, i64, &str) -> i64,
    ) -> Value {
        let (at, path) = (values[0].as_int(), self.text(&values[1]));
        self.files(|f| ask(f, at, &path))
    }

    /// As [`Machine::at_path`], with the path a call names third.
    fn at_paths(
        &mut self,
        values: &[Value],
        ask: impl FnOnce(&mut Files, i64, &str, &str) -> i64,
    ) -> Value {
        let second = self.text(&values[2]);
        self.at_path(values, |f, at, path| ask(f, at, path, &second))
    }

    /// As [`Machine::at_path`], which fills the slice a call names third.
    fn path_into(
        &mut self,
        values: &[Value],
        ask: impl FnOnce(&mut Files, i64, &str, &mut [u8]) -> i64,
    ) -> Value {
        let (at, path) = (values[0].as_int(), self.text(&values[1]));
        self.filled(&values[2], 0, |f, buf| ask(f, at, &path, buf))
    }
}
