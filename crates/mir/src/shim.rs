//! The functions the host, the runtime and C call a program's code through: each in the
//! platform's C convention, catching whatever unwinds out of the code it calls, so that
//! unwinding never reaches a frame that is not compiled code's.
//!
//! A back end writes a shim in its own instructions (C's convention, and how a struct crosses
//! it, are the platform's); what a shim is called, which a program needs and what each does
//! are said here, so that no back end works them out: [`Shim::symbol`], the list
//! [`crate::collect_for`] gives ([`crate::Reached::shims`]; an entry's and an export's are
//! its roots', which the back end is given), and [`Mono::shim`].

use moddil_sema::FnId;
use moddil_sema::{CTrap, Item, Ty};

use crate::collect::Instances;
use crate::instance::{Code, Instance, Mono, Rebias};

/// A function the host, the runtime or C calls.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub enum Shim {
    /// The trampoline of an entry point, the `k`th: `fn(out, err) -> status`.
    Entry(Instance, usize),
    /// The drop of the `k`th entry point's result, of this type: `fn(out) -> status`.
    EntryDrop(Ty, usize),
    /// A task's code, for a closure's type: `fn(captures, arg, out, err) -> status`, the
    /// argument a word in 64 bits (a scope's borrow, for a scope's body).
    Task(Ty),
    /// A type's drop for the runtime, which is handed it with a value it may be left
    /// holding (a channel's, a task's result, an error): `fn(value) -> status`.
    Drop(Ty),
    /// The wrapper C calls a function through when it is given C as a function pointer
    /// (`type.fnptr.1`): C's types, in C's convention.
    Callback(FnId),
    /// An `#[export]` function's wrapper (`ffi.export.1`), under the function's own name.
    Export(FnId),
}

/// What a wrapper C calls does when the function it calls traps.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum OnTrap {
    /// Ends the process: a function pointer's call has nothing to give (`type.fnptr.1`).
    End,
    /// Gives 2: `#[export(status)]` (`ffi.export.2`).
    Status,
    /// Gives the result type's zero, or the value (`#[export(on_trap = v)]`), and records the
    /// trap for `moddil_trapped()` (`ffi.export.3`).
    Give(Option<i128>),
}

/// What a shim does, between entering the task's frames and leaving them.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Does {
    /// Calls the instance with each parameter zero (`main`'s root capabilities,
    /// `main.root.1`), its result written at `out`, its error at `err`: the status is 0, 2
    /// for an error, or what unwound out of it.
    Enter(Instance),
    /// Runs what a task is moved its captures by, if anything ([`Mono::rebias`], on the
    /// closure's type), then calls the closure's body with the captures and the argument,
    /// its result and its error written and its status given as an entry's are.
    Run(Code, Option<Rebias>),
    /// Calls the type's drop glue on the value, if the type has any: the status is 0, or
    /// what unwound out of it.
    Drop(Option<Code>),
    /// Starts the runtime if C's call is the first into the program, calls the instance
    /// with C's arguments as Moddil passes them, and gives its result as C takes it; if it
    /// traps, does as said.
    Wrap(Instance, OnTrap),
}

impl Shim {
    /// The shim's symbol. An entry's, its result's drop and an export's are names a host or
    /// C code finds them by. A task's code and a drop for the runtime are named after the
    /// closure's body and the type's drop glue, as `instances` names those (which no two
    /// share, where two closures' types read alike), with `$task` and `$c` after.
    pub fn symbol(&self, items: &moddil_sema::ItemTree, instances: &Instances) -> String {
        let numbered = |base: &str, k: usize| match k {
            0 => base.to_string(),
            k => format!("{base}_{k}"),
        };
        let after = |code: Code, what: &str| match instances.index_of(&code) {
            Some(i) => format!("{}${what}", instances.symbol(i)),
            None => format!("{}${what}", crate::symbol(items, &code)),
        };
        match self {
            Shim::Entry(_, k) => numbered("moddil_entry", *k),
            Shim::EntryDrop(_, k) => numbered("moddil_drop_result", *k),
            Shim::Task(Ty::Closure(c)) => after(Code::Item(Instance::closure(c)), "task"),
            Shim::Task(ty) => unreachable!("a task's code for `{ty}`, no closure's type"),
            Shim::Drop(ty) => after(Code::Drop(ty.clone()), "c"),
            Shim::Callback(f) => format!("moddil_callback_{f}"),
            Shim::Export(f) => items.fns[*f].name.clone(),
        }
    }

    /// Whether the symbol is one other code finds the shim by: an entry's, its result's
    /// drop and an export's. The others are the program's alone.
    pub fn exported(&self) -> bool {
        matches!(
            self,
            Shim::Entry(..) | Shim::EntryDrop(..) | Shim::Export(_)
        )
    }
}

impl Mono<'_> {
    /// What `shim` does.
    pub fn shim(&self, shim: &Shim) -> Does {
        match shim {
            Shim::Entry(instance, _) => Does::Enter(instance.clone()),
            Shim::Task(ty) => {
                let Ty::Closure(c) = ty else {
                    unreachable!("a task's code for `{ty}`, which is no closure's type")
                };
                Does::Run(self.once(c), self.rebias(ty))
            }
            Shim::EntryDrop(ty, _) | Shim::Drop(ty) => {
                Does::Drop(self.needs_drop(ty).then(|| Code::Drop(ty.clone())))
            }
            Shim::Callback(f) => Does::Wrap(Instance::new(Item::Fn(*f), Vec::new()), OnTrap::End),
            Shim::Export(f) => {
                let sig = &self.items().fns[*f];
                let on_trap = match sig.export {
                    Some(CTrap::Status) => OnTrap::Status,
                    Some(CTrap::Value(v)) => OnTrap::Give(Some(v)),
                    Some(CTrap::Zero) | None => OnTrap::Give(None),
                };
                Does::Wrap(Instance::new(Item::Fn(*f), Vec::new()), on_trap)
            }
        }
    }
}
