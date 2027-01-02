//! What running a body can do besides return: whether it can leave by unwinding, and whether
//! its task can give way while it runs. A back end need not work either out from the code it
//! makes: a call of a function that cannot unwind needs no landing pad, and a function that
//! cannot give way runs on one thread from its first instruction to its last.
//!
//! Both are facts of the body alone, not of what it calls, because a call is never free of
//! either: every call is counted, and traps where it is one too deep (`specs/compiler.md`: how
//! deep the calls are); and every call of a body with safe points compares its depth with the
//! word the runtime asks a task to give way by. So what is left to say is which bodies have
//! none of what does either: the leaves, which are the accessors and the arithmetic a
//! program calls most.

use crate::instance::{Code, Mono};
use crate::{Body, Rvalue, Statement, Terminator};

/// What running a body can do besides return (or fail with an error, which is a return).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Effects {
    /// It can leave by unwinding: a trap of its own, or whatever unwinds out of what it
    /// calls. A call of one that cannot is followed by its return, or by the end of the run
    /// (control where a correct program never is, `Terminator::Unreachable`, which runs no
    /// one's cleanup code): so it needs no landing pad.
    pub unwinds: bool,
    /// Its task can give way while it runs, to go on later, on whichever thread: at a call,
    /// at an operation that waits, or at a loop's safe point.
    pub gives_way: bool,
}

impl Body {
    /// Whether the body has anything that traps, or calls: a check, a trap, a call (one whose
    /// callee's body stands in its place too: [`Body::inlined`]), a drop
    /// (which calls the type's glue), a `select`, a const's value (computed in the run, it
    /// is a call), an error's trace or a suppressed error (which the runtime is called for). Not
    /// cleanup code's end, which every body has and only unwinding reaches.
    fn raises(&self) -> bool {
        // A call put in place is counted as any other is.
        !self.inlined.is_empty()
            || self.blocks.iter().any(|b| {
                let stmt = |s: &Statement| {
                    matches!(
                        s,
                        // A const's value: a call of its function, where it is computed
                        // in the run (which the back end knows, and this does not ask).
                        Statement::Assign(_, Rvalue::StaticRef(_))
                            | Statement::Assert { .. }
                            | Statement::Trace { .. }
                            | Statement::Suppressed(_)
                            | Statement::Observe { .. }
                    )
                };
                b.statements.iter().any(stmt)
                    || matches!(
                        b.terminator,
                        Terminator::Call { .. }
                            | Terminator::Trap(..)
                            | Terminator::Drop { .. }
                            | Terminator::Select { .. }
                            | Terminator::Escape { .. }
                    )
            })
    }

    /// Whether the body has a loop: a block that goes on at itself or one before it, which is
    /// where a body with safe points has one.
    fn loops(&self) -> bool {
        self.blocks
            .iter()
            .enumerate()
            .any(|(i, b)| b.terminator.successors().iter().any(|to| to.index() <= i))
    }
}

impl Mono<'_> {
    /// Whether `code`'s loops have safe points, where its task gives way if it is asked to
    /// (`runtime.md`): a function's and a closure's, unless the function says its loops are
    /// bounded (`attr.bounded.1`). Glue has none.
    pub fn safe_points(&self, code: &Code) -> bool {
        match code {
            Code::Item(instance) => !matches!(
                instance.item,
                moddil_sema::Item::Fn(f) if self.items().fns[f].bounded
            ),
            Code::Drop(_)
            | Code::Rebias(_)
            | Code::Shared(_)
            | Code::AnonThunk(..)
            | Code::KeptThunk(..)
            | Code::FromC(_)
            | Code::CallOnce(_) => false,
        }
    }

    /// What running `code` can do besides return.
    pub fn effects(&self, code: &Code) -> Effects {
        let Some(body) = self.code(code) else {
            return Effects {
                unwinds: true,
                gives_way: true,
            };
        };
        let raises = body.raises();
        Effects {
            unwinds: raises,
            gives_way: raises || (self.safe_points(code) && body.loops()),
        }
    }
}
